//! The setup program's window and its three jobs: install, update, uninstall.
//!
//! The work runs on a plain thread and reports progress back as messages, so
//! the window keeps drawing while files are written. Each job ends on a screen
//! that says what happened. Update is the exception: it starts the new Bloom
//! by itself and closes, since the user only asked for the update and should
//! land back in Bloom.
//!
//! Uninstall cannot delete the program that is running it, so when started
//! from the install folder it first copies itself to the temp folder, starts
//! the copy and exits. The copy removes the install, then leaves a short
//! cmd.exe behind it that deletes the copy a moment after it has exited.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};

use clap::Parser;
use futures::{SinkExt, StreamExt};
use iced::alignment::Vertical;
use iced::widget::{
    Space, button, column, container, image, progress_bar, row, rule, text, toggler,
};
use iced::{Background, Border, Element, Length, Size, Task, Theme, window};

use crate::setup::install::{self, Installed, Options, Places};

static LOGO: LazyLock<image::Handle> = LazyLock::new(|| {
    image::Handle::from_bytes(include_bytes!("../assets/logo/bloom64.png").as_slice())
});
use crate::setup::{EXE, msi, payload, reg};
use crate::styles::{
    self, MONO_MEDIUM, PAD, modifier_add_button_style, muted_text, pref_section_rule_style,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Parser, Debug, Default)]
#[command(name = "bloom-setup", version, about = "Installs Bloom")]
struct Args {
    /// Remove Bloom
    #[arg(long)]
    uninstall: bool,
    /// Update an existing install, then start Bloom
    #[arg(long)]
    update: bool,
    /// Work without a window
    #[arg(long)]
    quiet: bool,
    /// Process to wait for before updating
    #[arg(long, value_name = "PID")]
    wait: Option<u32>,
    /// File for Bloom to open once updated
    #[arg(long, value_name = "FILE")]
    open: Option<PathBuf>,
    /// Write OUT: this program with DIR appended as its payload
    #[arg(long, num_args = 2, value_names = ["DIR", "OUT"])]
    pack: Option<Vec<PathBuf>>,
    #[arg(long, hide = true)]
    from_temp: bool,
}

fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn main() {
    attach_console();
    let args = Args::parse();
    let code = match run(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("bloom-setup: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn run(args: Args) -> Result<(), String> {
    let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Some(pack) = &args.pack {
        return pack_into(&exe_path, &pack[0], &pack[1]);
    }
    let places = Places::user()?;
    if args.uninstall && !args.from_temp && install::running_install(&places).is_some() {
        return relaunch_from_temp(&exe_path);
    }
    let exe = std::fs::read(&exe_path).map_err(|e| format!("{}: {e}", exe_path.display()))?;
    let exe = Arc::new(exe);
    let mode = if args.uninstall {
        Mode::Uninstall
    } else if args.update {
        Mode::Update
    } else {
        Mode::Install
    };
    if args.quiet {
        let result = quiet(&mode, &places, &exe, &args);
        if args.from_temp {
            delete_self_later(&exe_path);
        }
        return result;
    }
    let state = Setup::new(mode, places, exe, args);
    let from_temp = state.args.from_temp;
    let window = window::Settings {
        size: Size::new(540.0, 450.0),
        resizable: false,
        icon: window::icon::from_file_data(include_bytes!("../assets/logo/bloom32.png"), None).ok(),
        ..Default::default()
    };
    let boot = std::sync::Mutex::new(Some(state));
    let result = iced::application(
        move || {
            let state = boot.lock().ok().and_then(|mut s| s.take());
            let state = state.expect("the window boots once");
            // An update was already asked for in Bloom; it starts at once.
            let first = if state.mode == Mode::Update {
                Task::done(Msg::Start)
            } else {
                Task::none()
            };
            (state, first)
        },
        Setup::update,
        Setup::view,
    )
    .title(Setup::title)
    .theme(Setup::theme)
    .window(window)
    .centered()
    .font(styles::FONTS[0])
    .font(styles::FONTS[1])
    .run()
    .map_err(|e| e.to_string());
    if from_temp {
        delete_self_later(&exe_path);
    }
    result
}

fn pack_into(exe_path: &Path, dir: &Path, out: &Path) -> Result<(), String> {
    let exe = std::fs::read(exe_path).map_err(|e| e.to_string())?;
    let (stub, _) = payload::split(&exe);
    let archive = payload::pack_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let names = payload::names(&archive)?;
    if !names.iter().any(|n| n == EXE) {
        return Err(format!("{} has no {EXE}", dir.display()));
    }
    std::fs::write(out, payload::join(stub, &archive))
        .map_err(|e| format!("{}: {e}", out.display()))?;
    println!(
        "packed {} files ({} MB compressed) into {}",
        names.len(),
        archive.len() >> 20,
        out.display()
    );
    Ok(())
}

fn relaunch_from_temp(exe_path: &Path) -> Result<(), String> {
    let copy = std::env::temp_dir().join(format!("bloom-uninstall-{}.exe", std::process::id()));
    std::fs::copy(exe_path, &copy).map_err(|e| e.to_string())?;
    let passthrough = std::env::args_os().skip(1);
    Command::new(&copy)
        .args(passthrough)
        .arg("--from-temp")
        .arg("--wait")
        .arg(std::process::id().to_string())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn delete_self_later(exe_path: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = Command::new("cmd.exe")
        .arg("/d")
        .arg("/c")
        .raw_arg(format!(
            "ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"",
            exe_path.display()
        ))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn wait_for(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !handle.is_null() {
            WaitForSingleObject(handle, 30_000);
            CloseHandle(handle);
        }
    }
}

fn launch(dir: &Path, open: Option<&Path>) {
    let mut cmd = Command::new(dir.join(EXE));
    cmd.current_dir(dir);
    if let Some(file) = open {
        cmd.arg(file);
    }
    let _ = cmd.spawn();
}

fn windows_uses_light_theme() -> bool {
    reg::Hive::user()
        .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_dword("AppsUseLightTheme"))
        == Some(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Install,
    Update,
    Uninstall,
}

/// What a job needs, captured so it can move to the worker thread.
struct Job {
    mode: Mode,
    exe: Arc<Vec<u8>>,
    opts: Options,
    old_msi: Option<String>,
    remove_settings: bool,
    wait: Option<u32>,
}

fn work(job: Job, places: &Places, report: &mut dyn FnMut(f32, &str)) -> Result<(), String> {
    // The process waited for is Bloom when updating, and the uninstaller in
    // the install folder when uninstalling from a temp copy; either holds
    // files this job is about to replace or remove.
    if let Some(pid) = job.wait {
        report(0.0, "Waiting for Bloom to close");
        wait_for(pid);
    }
    match job.mode {
        Mode::Uninstall => {
            report(0.5, "Removing Bloom");
            install::uninstall(places, job.remove_settings)
        }
        Mode::Install | Mode::Update => {
            if let Some(code) = &job.old_msi {
                report(0.0, "Removing the old MSI install");
                msi::uninstall(code)?;
            }
            let (stub, archive) = payload::split(&job.exe);
            let archive = archive.ok_or(
                "This copy of the setup program carries no files to install. \
                 Download bloom-windows-x86_64-setup.exe from the releases page.",
            )?;
            let label = if job.mode == Mode::Update {
                "Updating"
            } else {
                "Installing"
            };
            install::install(places, &job.opts, archive, stub, VERSION, &mut |p| {
                report(p, label)
            })
        }
    }
}

fn quiet(mode: &Mode, places: &Places, exe: &Arc<Vec<u8>>, args: &Args) -> Result<(), String> {
    let existing = install::installed(places);
    let opts = existing
        .as_ref()
        .map(|e| e.options.clone())
        .unwrap_or_else(|| Options::new(install::default_dir()));
    let job = Job {
        mode: *mode,
        exe: exe.clone(),
        opts: opts.clone(),
        old_msi: (*mode == Mode::Install)
            .then(msi::installed_product)
            .flatten(),
        remove_settings: false,
        wait: args.wait,
    };
    work(job, places, &mut |_, _| {})?;
    if *mode == Mode::Update {
        launch(&opts.dir, args.open.as_deref());
    }
    Ok(())
}

enum Screen {
    Ready,
    Working { progress: f32, label: String },
    Done,
    Failed(String),
}

struct Setup {
    mode: Mode,
    screen: Screen,
    places: Arc<Places>,
    exe: Arc<Vec<u8>>,
    args: Args,
    opts: Options,
    existing: Option<Installed>,
    old_msi: Option<String>,
    remove_settings: bool,
    light: bool,
}

#[derive(Debug, Clone)]
enum Msg {
    Browse,
    Picked(Option<PathBuf>),
    StartMenu(bool),
    Desktop(bool),
    AddToPath(bool),
    RemoveSettings(bool),
    Start,
    Progress(f32, String),
    Finished(Result<(), String>),
    Launch,
    DefaultApps,
    Close,
}

impl Setup {
    fn new(mode: Mode, places: Places, exe: Arc<Vec<u8>>, args: Args) -> Self {
        let existing = install::installed(&places);
        let opts = existing
            .as_ref()
            .map(|e| e.options.clone())
            .unwrap_or_else(|| Options::new(install::default_dir()));
        let old_msi = (mode != Mode::Uninstall)
            .then(msi::installed_product)
            .flatten();
        Self {
            mode,
            screen: Screen::Ready,
            places: Arc::new(places),
            exe,
            args,
            opts,
            existing,
            old_msi,
            remove_settings: false,
            light: windows_uses_light_theme(),
        }
    }

    fn title(&self) -> String {
        match self.mode {
            Mode::Install => "Bloom Setup".into(),
            Mode::Update => "Updating Bloom".into(),
            Mode::Uninstall => "Uninstall Bloom".into(),
        }
    }

    fn theme(&self) -> Theme {
        if self.light {
            styles::bloom_light()
        } else {
            styles::bloom_dark()
        }
    }

    fn start(&mut self) -> Task<Msg> {
        let job = Job {
            mode: self.mode,
            exe: self.exe.clone(),
            opts: self.opts.clone(),
            old_msi: self.old_msi.clone(),
            remove_settings: self.remove_settings,
            wait: self.args.wait,
        };
        self.screen = Screen::Working {
            progress: 0.0,
            label: String::new(),
        };
        let places = self.places.clone();
        Task::stream(iced::stream::channel(32, async move |mut out| {
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            std::thread::spawn(move || {
                let mut shown = -1i32;
                let progress_tx = tx.clone();
                let result = work(job, &places, &mut |p, label| {
                    let step = (p * 100.0) as i32;
                    if step != shown {
                        shown = step;
                        let _ = progress_tx.unbounded_send(Msg::Progress(p, label.to_owned()));
                    }
                });
                let _ = tx.unbounded_send(Msg::Finished(result));
            });
            while let Some(msg) = rx.next().await {
                let _ = out.send(msg).await;
            }
        }))
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Browse => {
                let start = self.opts.dir.clone();
                return Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .set_directory(start.parent().unwrap_or(&start))
                            .pick_folder()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    Msg::Picked,
                );
            }
            Msg::Picked(Some(dir)) => {
                let named = dir
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case(crate::setup::APP_NAME));
                self.opts.dir = if named {
                    dir
                } else {
                    dir.join(crate::setup::APP_NAME)
                };
            }
            Msg::Picked(None) => {}
            Msg::StartMenu(v) => self.opts.start_menu = v,
            Msg::Desktop(v) => self.opts.desktop = v,
            Msg::AddToPath(v) => self.opts.path = v,
            Msg::RemoveSettings(v) => self.remove_settings = v,
            Msg::Start => return self.start(),
            Msg::Progress(progress, label) => {
                self.screen = Screen::Working { progress, label };
            }
            Msg::Finished(Ok(())) => {
                if self.mode == Mode::Update {
                    launch(&self.opts.dir, self.args.open.as_deref());
                    return iced::exit();
                }
                self.screen = Screen::Done;
            }
            Msg::Finished(Err(e)) => self.screen = Screen::Failed(e),
            Msg::Launch => {
                launch(&self.opts.dir, None);
                return iced::exit();
            }
            Msg::DefaultApps => {
                let _ = open::that_detached("ms-settings:defaultapps?registeredAppUser=Bloom");
            }
            Msg::Close => return iced::exit(),
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Msg> {
        let theme = self.theme();
        let muted = muted_text(&theme);
        let header = row![
            image(LOGO.clone()).width(44).height(44),
            column![
                text("Bloom").size(22).font(MONO_MEDIUM),
                text(format!("Version {VERSION}")).size(11).color(muted),
            ]
            .spacing(2),
        ]
        .spacing(PAD * 3.0)
        .align_y(Vertical::Center);

        let (body, buttons) = match &self.screen {
            Screen::Ready => self.ready(&theme),
            Screen::Working { progress, label } => (
                column![
                    text(if label.is_empty() { "Starting" } else { label }).size(13),
                    progress_bar(0.0..=1.0, *progress).girth(4),
                ]
                .spacing(PAD * 2.0)
                .into(),
                row![].into(),
            ),
            Screen::Done => self.done(muted),
            Screen::Failed(error) => (
                column![
                    text(match self.mode {
                        Mode::Uninstall => "Bloom could not be removed",
                        _ => "Bloom could not be installed",
                    })
                    .size(13),
                    text(error.clone()).size(11).color(theme.palette().danger),
                ]
                .spacing(PAD)
                .into(),
                row![
                    secondary("Close", Msg::Close),
                    primary("Try again", Msg::Start)
                ]
                .spacing(PAD * 2.0)
                .into(),
            ),
        };

        container(
            column![
                header,
                rule::horizontal(1).style(pref_section_rule_style),
                container(body).height(Length::Fill),
                row![Space::new().width(Length::Fill), buttons].align_y(Vertical::Center),
            ]
            .spacing(PAD * 4.0),
        )
        .padding(PAD * 6.0)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn ready(&self, theme: &Theme) -> (Element<'_, Msg>, Element<'_, Msg>) {
        let muted = muted_text(theme);
        if self.mode == Mode::Uninstall && self.existing.is_none() {
            let body =
                text("Bloom is not installed for this account, so there is nothing to remove.")
                    .size(13);
            return (body.into(), primary("Close", Msg::Close));
        }
        if self.mode == Mode::Uninstall {
            let body = column![
                text("Remove Bloom from this computer?").size(13),
                text(format!(
                    "Removes the program from {} along with its shortcuts and file types.",
                    self.opts.dir.display()
                ))
                .size(11)
                .color(muted),
                Space::new().height(PAD * 2.0),
                setting(
                    "Remove my settings too",
                    "Preferences, keyboard shortcuts and the crash log",
                    toggler(self.remove_settings).on_toggle(Msg::RemoveSettings),
                    muted,
                ),
            ]
            .spacing(PAD);
            let buttons = row![
                secondary("Cancel", Msg::Close),
                primary("Uninstall", Msg::Start)
            ]
            .spacing(PAD * 2.0);
            return (body.into(), buttons.into());
        }

        let updating = self.existing.is_some();
        let mut location = row![
            container(text(self.opts.dir.display().to_string()).size(12))
                .width(Length::Fill)
                .clip(true),
        ]
        .spacing(PAD * 2.0)
        .align_y(Vertical::Center);
        if !updating {
            location = location.push(secondary("Change", Msg::Browse));
        }
        let mut body = column![
            text("INSTALL TO").size(10).font(MONO_MEDIUM).color(muted),
            location,
            Space::new().height(PAD),
            setting(
                "Start menu shortcut",
                "Find Bloom by searching the Start menu",
                toggler(self.opts.start_menu).on_toggle(Msg::StartMenu),
                muted,
            ),
            setting(
                "Desktop shortcut",
                "Put a Bloom icon on the desktop",
                toggler(self.opts.desktop).on_toggle(Msg::Desktop),
                muted,
            ),
            setting(
                "Add to PATH",
                "Open files from a terminal with: bloom photo.jpg",
                toggler(self.opts.path).on_toggle(Msg::AddToPath),
                muted,
            ),
        ]
        .spacing(PAD * 2.0);
        let note = match (&self.existing, &self.old_msi) {
            (_, Some(_)) => Some(
                "The older MSI version of Bloom will be removed first. \
                 Windows will ask for permission to do that."
                    .to_owned(),
            ),
            (Some(e), None) if e.version == VERSION => Some(format!(
                "Bloom {VERSION} is already installed here. Installing again repairs it."
            )),
            (Some(e), None) => Some(format!(
                "Bloom {} is installed and will be updated to {VERSION}.",
                e.version
            )),
            (None, None) => None,
        };
        if let Some(note) = note {
            body = body.push(text(note).size(11).color(muted));
        }
        let label = if updating { "Update" } else { "Install" };
        let buttons =
            row![secondary("Cancel", Msg::Close), primary(label, Msg::Start)].spacing(PAD * 2.0);
        (body.into(), buttons.into())
    }

    fn done(&self, muted: iced::Color) -> (Element<'_, Msg>, Element<'_, Msg>) {
        if self.mode == Mode::Uninstall {
            return (
                text("Bloom has been removed.").size(13).into(),
                primary("Close", Msg::Close),
            );
        }
        let body = column![
            text(format!("Bloom {VERSION} is installed.")).size(13),
            text(
                "Bloom now appears in \"Open with\" for images and videos. To open them \
                 with Bloom on a double-click, choose it in Windows' default apps."
            )
            .size(11)
            .color(muted),
        ]
        .spacing(PAD);
        let buttons = row![
            secondary("Default apps", Msg::DefaultApps),
            primary("Open Bloom", Msg::Launch),
        ]
        .spacing(PAD * 2.0);
        (body.into(), buttons.into())
    }
}

fn setting<'a>(
    label: &'a str,
    description: &'a str,
    control: impl Into<Element<'a, Msg>>,
    muted: iced::Color,
) -> Element<'a, Msg> {
    row![
        column![
            text(label).size(13),
            text(description).size(11).color(muted)
        ]
        .spacing(PAD / 2.0)
        .width(Length::Fill),
        control.into(),
    ]
    .spacing(PAD * 2.0)
    .align_y(Vertical::Center)
    .into()
}

fn secondary(label: &str, msg: Msg) -> Element<'_, Msg> {
    button(text(label).size(12))
        .padding([6.0, 14.0])
        .style(modifier_add_button_style)
        .on_press(msg)
        .into()
}

fn primary(label: &str, msg: Msg) -> Element<'_, Msg> {
    button(text(label).size(12))
        .padding([6.0, 14.0])
        .style(|theme: &Theme, status| {
            let palette = theme.extended_palette();
            let ink = palette.background.base.text;
            let fill = match status {
                button::Status::Hovered | button::Status::Pressed => ink.scale_alpha(0.85),
                button::Status::Disabled => ink.scale_alpha(0.4),
                button::Status::Active => ink,
            };
            button::Style {
                background: Some(Background::Color(fill)),
                text_color: palette.background.base.color,
                border: Border {
                    radius: styles::radius().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(msg)
        .into()
}
