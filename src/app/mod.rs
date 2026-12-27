//! The application root: state, the message enum, and the update loop.
//!
//! Message is the single channel every interaction flows through, including
//! results arriving from background tasks in `tasks`.
//!
//! Config edits are staged in `editing_config` rather than applied live, so
//! the preferences panel can be cancelled, and `config_dirty` marks when the
//! committed version needs writing to disk.
//!
//! A new canvas is a blank white image opened like a clipboard paste: it
//! belongs to no folder, and the draw tool is picked so it is ready to doodle
//! on with a black 10px pen. Its size is CANVAS_SIZE, and Crop or Resize
//! change it like any image.

mod edit;
mod history;
mod transport;

pub use edit::{EditMsg, EditState, Tool};
pub use transport::{Speed, TransportMsg, TransportState, cycle_speed, speed_label};

const CANVAS_SIZE: (u32, u32) = (1080, 1080);

pub const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};
pub const MOVE_TO_TRASH: &str = if cfg!(windows) {
    "Move to Recycle Bin"
} else {
    "Move to Trash"
};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::Vec2;
use iced::time::every;
use iced::{
    Color, Element, Event, Rectangle, Subscription, Task, Theme, event,
    keyboard::{self, key::Physical},
    widget::column,
    window::{self, Mode},
};

use crate::{
    components::{
        bottom_bar,
        notifications::{Notification, NotificationEntry},
        preferences,
        preferences::{PreferenceMessage, PreferenceOutcome},
        timeline_bar, viewer,
    },
    config::{Config, UI_SCALE_DEFAULT, UI_SCALE_MAX, UI_SCALE_MIN, UI_SCALE_STEP},
    gallery::Gallery,
    keybinds::Action,
    styles, tasks, updater,
    wgpu::{
        media::image_data::{ImageId, MediaData},
        passes::checkerboard::CheckerboardUniforms,
        view_program::{Histogram, ViewProgram, hash_modifiers_for_histogram},
    },
};

pub struct App {
    program: ViewProgram,
    gallery: Gallery,
    mode: Mode,
    loading: Option<String>,
    load_generation: u64,
    pending_media: Option<PathBuf>,
    focus_scale: bool,
    config: Config,
    config_dirty: bool,
    editing_config: Option<Config>,
    preference_state: preferences::PreferenceState,
    cursor_window: Vec2,
    picked_color: Option<[u8; 4]>,
    picked_pixel: Option<(u32, u32)>,
    context_menu: Option<Vec2>,
    transport: TransportState,
    notifications: Vec<NotificationEntry>,
    export_progress: Option<f32>,
    edit: EditState,
    histogram: Option<HistogramResult>,
    histogram_inflight: Option<(ImageId, u64)>,
    os_scale: f32,
}

impl App {
    fn from_config(config: Config) -> Self {
        let mut program = ViewProgram::default();
        program.show_checkerboard = config.show_checkerboard;
        if config.show_checkerboard {
            program.checker_uniforms = checker_uniforms_from_theme(&config.theme);
        }
        program.show_pixel_grid = config.show_pixel_grid;
        program.mipmap_zoom_out = config.mipmap_zoom_out;
        program.smooth_zoom_in = config.smooth_zoom_in;
        program.set_fit_enlarges(config.fit_enlarges);
        program.set_pixel_ratio(config.ui_scale);
        program.loop_animations = config.loop_animations;
        styles::set_radius(config.rounded);
        let transport = TransportState::from_config(&config);
        Self {
            program,
            gallery: Gallery::default(),
            mode: Mode::Windowed,
            loading: None,
            load_generation: 0,
            pending_media: None,
            focus_scale: false,
            config,
            config_dirty: false,
            editing_config: None,
            preference_state: preferences::PreferenceState::default(),
            cursor_window: Vec2::ZERO,
            picked_color: None,
            picked_pixel: None,
            context_menu: None,
            transport,
            notifications: Vec::new(),
            export_progress: None,
            edit: EditState::default(),
            histogram: None,
            histogram_inflight: None,
            os_scale: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HistogramResult {
    pub image_id: ImageId,
    pub modifier_hash: u64,
    pub data: Histogram,
}

#[derive(Debug, Clone)]
pub enum Message {
    Pan(Vec2),
    ScaleUp(Vec2),
    ScaleDown(Vec2),
    Fit,
    BoundsChanged(Rectangle),
    Scale(f32),
    Event(Event),
    Next,
    Previous,
    First,
    Last,
    SelectMedia,
    MediaSelected(PathBuf),
    MediaLoaded(u64, MediaData),
    MediaFailed(u64, String),
    ToggleFullscreen,
    ToggleInfoColumn,
    ToggleInfoSection(&'static str),
    TogglePreferences,
    OpenAbout,
    OpenUrl(&'static str),
    Preference(PreferenceMessage),
    ClipboardLoaded(MediaData),
    NewCanvas,
    CursorMoved(Vec2),
    CursorWindow(Vec2),
    OsScale(f32),
    ShowOriginal(bool),
    OpenContextMenu(Vec2),
    CloseContextMenu,
    PanStarted,
    ToggleFullSize(Vec2),
    PanEnded,
    CopyColor,
    CopyPixelPosition,
    CopyImage,
    Copied(Result<String, String>),
    CopyValue {
        label: String,
        value: String,
    },
    CopyEdits,
    PasteEdits(String),
    CopyPath,
    OpenFileLocation,
    MoveToTrash,
    Trashed {
        path: PathBuf,
        reload: bool,
        result: Result<(), String>,
    },
    ToggleBottomBar,
    RotateCw,
    RotateCcw,
    FlipHorizontal,
    FlipVertical,
    Exit,
    ToggleEditPanel,
    ToggleCheckerboard,
    TogglePixelGrid,
    Transport(TransportMsg),
    UiScaleUp,
    UiScaleDown,
    UiScaleReset,
    Notify(Notification),
    DismissNotification(u64),
    NotificationAction(u64),
    NotificationTick(Instant),
    CheckForUpdates {
        manual: bool,
    },
    UpdateChecked {
        manual: bool,
        result: Result<Option<crate::setup::release::Release>, String>,
    },
    InstallUpdate(crate::setup::release::Release),
    UpdateDownloaded(Result<PathBuf, String>),
    Edit(EditMsg),
    ExportImage,
    ExportFrame,
    ExportProgress(f32),
    ExportDone(Result<String, String>),
    HistogramReady(Box<HistogramResult>),
    SaveConfig,
    Noop,
}

impl From<EditMsg> for Message {
    fn from(msg: EditMsg) -> Self {
        Message::Edit(msg)
    }
}

impl From<TransportMsg> for Message {
    fn from(msg: TransportMsg) -> Self {
        Message::Transport(msg)
    }
}

impl App {
    pub fn new(path: Option<PathBuf>, mut config: Config) -> (Self, Task<Message>) {
        let warning = config.load_warning.take();
        let effective_path = path.or_else(|| {
            if config.remember_last {
                config.last_media.as_ref().filter(|p| p.exists()).cloned()
            } else {
                None
            }
        });
        let check_updates = updater::supported()
            && !cfg!(debug_assertions)
            && config.check_updates
            && updater::due(config.last_update_check, updater::now_secs())
            && updater::installed_here();
        let mut app = Self::from_config(config);
        if let Some(warning) = warning {
            app.notifications
                .push(NotificationEntry::new(Notification::warning(warning)));
        }
        let mut tasks = vec![os_scale()];
        if check_updates {
            tasks.push(Task::done(Message::CheckForUpdates { manual: false }));
        }
        if let Some(p) = effective_path {
            app.gallery = Gallery::new(&p);
            app.loading = Some(Gallery::filename(&p));
            app.load_generation = 1;
            tasks.push(tasks::load_media(p, 1));
        }
        (app, Task::batch(tasks))
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.dispatch(message);
        self.program
            .set_pixel_ratio(self.os_scale * self.config.ui_scale);
        task
    }

    fn dispatch(&mut self, message: Message) -> Task<Message> {
        self.focus_scale = false;

        match message {
            Message::Pan(delta) => {
                self.program.pan(delta);
            }
            Message::ScaleUp(cursor) => {
                self.program.scale_up(cursor);
            }
            Message::ScaleDown(cursor) => {
                self.program.scale_down(cursor);
            }
            Message::RotateCw => {
                if self.gallery.current().is_some() {
                    self.program.rotate();
                }
            }
            Message::RotateCcw => {
                if self.gallery.current().is_some() {
                    self.program.rotate_ccw();
                }
            }
            Message::FlipHorizontal => {
                if self.gallery.current().is_some() {
                    self.program.flip_horizontal();
                }
            }
            Message::FlipVertical => {
                if self.gallery.current().is_some() {
                    self.program.flip_vertical();
                }
            }
            Message::Fit => {
                if self.program.fit_active() {
                    self.program.set_fit_active(false);
                } else {
                    self.program.fit();
                }
            }
            Message::BoundsChanged(bounds) => {
                self.program.set_bounds(bounds);
            }
            Message::Scale(scale) => {
                let center = self.program.viewport_center();
                self.program.set_scale(scale, center);
            }
            Message::Next => {
                if let Some(p) = self.gallery.next() {
                    return Task::done(Message::MediaSelected(p.clone()));
                }
            }
            Message::Previous => {
                if let Some(p) = self.gallery.previous() {
                    return Task::done(Message::MediaSelected(p.clone()));
                }
            }
            Message::First => {
                if let Some(p) = self.gallery.first() {
                    return Task::done(Message::MediaSelected(p.clone()));
                }
            }
            Message::Last => {
                if let Some(p) = self.gallery.last() {
                    return Task::done(Message::MediaSelected(p.clone()));
                }
            }
            Message::SelectMedia => return tasks::select_media(),
            Message::MediaSelected(path) => {
                if let Some(p) = self.gallery.set(path) {
                    let inflight = self.loading.is_some();
                    self.loading = Some(Gallery::filename(p));
                    self.program.release_image_pixels();
                    if inflight {
                        self.pending_media = Some(p.clone());
                        return Task::none();
                    }
                    self.load_generation = self.load_generation.wrapping_add(1);
                    return tasks::load_media(p.clone(), self.load_generation);
                }
            }
            Message::MediaLoaded(generation, media) => {
                if generation == self.load_generation {
                    if let Some(p) = self.pending_media.take() {
                        self.load_generation = self.load_generation.wrapping_add(1);
                        return tasks::load_media(p, self.load_generation);
                    }
                    self.loading = None;
                    if let Err(e) = self.apply_media(media) {
                        return Task::done(Message::Notify(Notification::error(e)));
                    }
                    if self.config.remember_last {
                        self.config.last_media = self.gallery.current().cloned();
                        self.config_dirty = true;
                    }
                    return self.maybe_request_histogram();
                }
            }
            Message::ClipboardLoaded(media) => return self.show_detached(media),
            Message::NewCanvas => {
                let (w, h) = CANVAS_SIZE;
                self.edit.pen.color = [0.0; 3];
                self.edit.pen.size = 10.0;
                let blank = crate::wgpu::media::image_data::ImageData::new(
                    vec![255; (w * h * 4) as usize],
                    w,
                    h,
                );
                return self
                    .show_detached(MediaData::Image(Box::new(blank)))
                    .chain(Task::done(EditMsg::SelectTool(Tool::Draw).into()));
            }
            Message::Transport(msg) => {
                if matches!(msg, TransportMsg::CommitVolume | TransportMsg::ToggleMute) {
                    self.config_dirty = true;
                }
                let task = transport::update(
                    &mut self.transport,
                    &mut self.program,
                    &mut self.config,
                    msg,
                );
                return Task::batch([task, self.maybe_request_histogram()]);
            }
            Message::MediaFailed(generation, err) => {
                let notify = Task::done(Message::Notify(Notification::error(err)));
                if generation == self.load_generation {
                    if let Some(p) = self.pending_media.take() {
                        self.load_generation = self.load_generation.wrapping_add(1);
                        return Task::batch([notify, tasks::load_media(p, self.load_generation)]);
                    }
                    self.loading = None;
                    self.clear_media();
                }
                return notify;
            }
            Message::ToggleEditPanel => {
                self.config.show_edit = !self.config.show_edit;
                self.config_dirty = true;
            }
            Message::ToggleFullscreen => {
                self.mode = match self.mode {
                    Mode::Fullscreen => Mode::Windowed,
                    _ => Mode::Fullscreen,
                };
                return tasks::set_window_mode(self.mode);
            }
            Message::ToggleInfoColumn => {
                self.config.show_info = !self.config.show_info;
                self.config_dirty = true;
                return self.maybe_request_histogram();
            }
            Message::ToggleBottomBar => {
                self.config.show_bottom_bar = !self.config.show_bottom_bar;
                self.config_dirty = true;
            }
            Message::ToggleInfoSection(label) => {
                if !self.config.info_collapsed.remove(label) {
                    self.config.info_collapsed.insert(label.to_string());
                }
                self.config_dirty = true;
                return self.maybe_request_histogram();
            }
            Message::TogglePreferences => {
                self.editing_config = Some(self.config.clone());
                self.preference_state = preferences::PreferenceState::default();
            }
            Message::OpenAbout => {
                self.editing_config = Some(self.config.clone());
                self.preference_state = preferences::PreferenceState::default();
                self.preference_state.section = preferences::PrefSection::About;
            }
            Message::OpenUrl(url) => {
                return tasks::open_url(url);
            }
            Message::Preference(msg) => {
                let Some(pending) = self.editing_config.as_mut() else {
                    return Task::none();
                };
                let outcome = preferences::update(msg, pending, &mut self.preference_state);
                match outcome {
                    PreferenceOutcome::Open => {}
                    PreferenceOutcome::Save => {
                        let pending = self.editing_config.take().unwrap();
                        let dec = self.config.decorations != pending.decorations;
                        let aot = self.config.always_on_top != pending.always_on_top;
                        let mipmap_changed = self.config.mipmap_zoom_out != pending.mipmap_zoom_out;
                        self.config.apply_preferences(&pending);
                        self.config.save();
                        self.config_dirty = false;
                        self.program.mipmap_zoom_out = self.config.mipmap_zoom_out;
                        self.program.smooth_zoom_in = self.config.smooth_zoom_in;
                        self.program.set_fit_enlarges(self.config.fit_enlarges);
                        self.program
                            .set_loop_animations(self.config.loop_animations);
                        if self.program.show_checkerboard {
                            self.program.checker_uniforms =
                                checker_uniforms_from_theme(&self.config.theme);
                        }
                        self.program.show_pixel_grid = self.config.show_pixel_grid;
                        if mipmap_changed {
                            self.notifications
                                .push(NotificationEntry::new(Notification::warning(
                                    "Mipmapping change applies on next image load.",
                                )));
                        }
                        if dec || aot {
                            return Task::batch([
                                if dec {
                                    tasks::toggle_decorations()
                                } else {
                                    Task::none()
                                },
                                if aot {
                                    tasks::set_always_on_top(self.config.always_on_top)
                                } else {
                                    Task::none()
                                },
                            ]);
                        }
                    }
                    PreferenceOutcome::Cancel => {
                        self.editing_config = None;
                    }
                }
            }
            Message::CursorMoved(pos) => {
                if self.editing_config.is_none() && self.context_menu.is_none() {
                    self.program.set_cursor_pos(Some(pos));
                }
            }
            Message::CursorWindow(pos) => self.cursor_window = pos,
            Message::OsScale(scale) => self.os_scale = scale,
            Message::ShowOriginal(on) => self.program.set_show_original(on),
            Message::OpenContextMenu(pos) => {
                self.picked_color = self.program.color_at_window(self.cursor_window);
                self.program.set_cursor_from_window(self.cursor_window);
                self.picked_pixel = self
                    .picked_color
                    .and(self.program.cursor_info())
                    .map(|(x, y, _, _)| (x, y));
                self.context_menu = Some(pos);
            }
            Message::CloseContextMenu => {
                self.context_menu = None;
            }
            Message::PanStarted => {
                self.program.set_panning(true);
            }
            Message::PanEnded => self.program.set_panning(false),
            Message::ToggleFullSize(cursor) => {
                self.program.set_panning(true);
                if self.gallery.current().is_some() {
                    self.program.toggle_full_size(cursor);
                }
            }
            Message::CopyColor => {
                if let Some(rgba) = self.picked_color {
                    let hex = crate::ui::hex_color(rgba);
                    return tasks::copy_text(hex.clone(), hex);
                }
            }
            Message::CopyPixelPosition => {
                if let Some((x, y)) = self.picked_pixel {
                    let pos = format!("{x}, {y}");
                    return tasks::copy_text(pos.clone(), pos);
                }
            }
            Message::CopyImage => {
                if let Some(data) = self.program.export_data() {
                    return tasks::copy_image(data);
                }
            }
            Message::Copied(result) => {
                self.notifications
                    .push(NotificationEntry::new(match result {
                        Ok(what) => Notification::info(format!("Copied {what}")),
                        Err(e) => Notification::error(format!("Copy failed: {e}")),
                    }));
            }
            Message::CopyValue { label, value } => {
                let what = if value.chars().count() <= 32 {
                    value.clone()
                } else {
                    label
                };
                return tasks::copy_text(value, what);
            }
            Message::CopyEdits => {
                let n = self.program.modifiers.len();
                if n == 0 {
                    return Task::none();
                }
                let source = self.program.image_size().unwrap_or((1, 1));
                return match crate::modifiers::stack_text::to_text(&self.program.modifiers, source)
                {
                    Ok(text) => {
                        tasks::copy_text(text, format!("{n} edit{}", if n == 1 { "" } else { "s" }))
                    }
                    Err(e) => Task::done(Message::Copied(Err(e))),
                };
            }
            Message::PasteEdits(text) => {
                if self.program.image_size().is_none() {
                    return Task::done(Message::Notify(Notification::warning(
                        "Open an image to paste the edits onto.",
                    )));
                }
                return match crate::modifiers::stack_text::from_text(&text) {
                    Ok((stack, source)) => {
                        let n = stack.len();
                        Task::done(EditMsg::PasteStack(stack, source).into()).chain(Task::done(
                            Message::Notify(Notification::info(format!(
                                "Pasted {n} edit{}",
                                if n == 1 { "" } else { "s" }
                            ))),
                        ))
                    }
                    Err(e) => Task::done(Message::Notify(Notification::error(format!(
                        "Could not paste the edits: {e}"
                    )))),
                };
            }
            Message::CopyPath => {
                if let Some(path) = self.gallery.current() {
                    return tasks::copy_text(
                        path.to_string_lossy().into_owned(),
                        "file path".to_string(),
                    );
                }
            }
            Message::OpenFileLocation => {
                if let Some(path) = self.gallery.current() {
                    return tasks::open_file_location(path.clone());
                }
            }
            Message::MoveToTrash => {
                if let Some(path) = self.gallery.current().cloned()
                    && self.loading.is_none()
                {
                    let reload = self.transport.has_video();
                    self.transport.clear_video();
                    return tasks::move_to_trash(path, reload);
                }
            }
            Message::Trashed {
                path,
                reload,
                result: Err(e),
            } => {
                let name = Gallery::filename(&path);
                let toast = Task::done(Message::Notify(Notification::error(format!(
                    "Could not move {name} to the {TRASH}: {e}"
                ))));
                if reload && self.gallery.current() == Some(&path) {
                    return toast.chain(Task::done(Message::MediaSelected(path)));
                }
                return toast;
            }
            Message::Trashed {
                path,
                result: Ok(()),
                ..
            } => {
                let toast = Task::done(Message::Notify(Notification::info(format!(
                    "Moved {} to the {TRASH}",
                    Gallery::filename(&path)
                ))));
                let was_current = self.gallery.current() == Some(&path);
                return match self.gallery.remove(&path) {
                    Some(next) => toast.chain(Task::done(Message::MediaSelected(next.clone()))),
                    None => {
                        if was_current {
                            self.gallery = Gallery::default();
                            self.clear_media();
                        }
                        toast
                    }
                };
            }
            Message::Exit => {
                self.config.save();
                self.config_dirty = false;
                return tasks::close_window();
            }
            Message::UiScaleUp => {
                self.config.ui_scale = (self.config.ui_scale + UI_SCALE_STEP).min(UI_SCALE_MAX);
                self.config_dirty = true;
            }
            Message::UiScaleDown => {
                self.config.ui_scale = (self.config.ui_scale - UI_SCALE_STEP).max(UI_SCALE_MIN);
                self.config_dirty = true;
            }
            Message::UiScaleReset => {
                self.config.ui_scale = UI_SCALE_DEFAULT;
                self.config_dirty = true;
            }
            Message::ToggleCheckerboard => {
                self.program.show_checkerboard = !self.program.show_checkerboard;
                self.config.show_checkerboard = self.program.show_checkerboard;
                if self.program.show_checkerboard {
                    self.program.checker_uniforms = checker_uniforms_from_theme(&self.config.theme);
                }
                self.config_dirty = true;
            }
            Message::TogglePixelGrid => {
                self.program.show_pixel_grid = !self.program.show_pixel_grid;
                self.config.show_pixel_grid = self.program.show_pixel_grid;
                self.config_dirty = true;
            }
            Message::Notify(n) => {
                self.notifications.push(NotificationEntry::new(n));
            }
            Message::DismissNotification(id) => {
                if let Some(entry) = self.notifications.iter_mut().find(|e| e.id == id) {
                    entry.dismissing_at.get_or_insert_with(Instant::now);
                }
            }
            Message::NotificationAction(id) => {
                if let Some(entry) = self.notifications.iter_mut().find(|e| e.id == id) {
                    entry.dismissing_at.get_or_insert_with(Instant::now);
                    if let Some((_, msg)) = &entry.notification.action {
                        return Task::done((**msg).clone());
                    }
                }
            }
            Message::CheckForUpdates { manual } => {
                self.config.last_update_check = updater::now_secs();
                self.config_dirty = true;
                return Task::future(async move {
                    let result = tokio::task::spawn_blocking(updater::check)
                        .await
                        .unwrap_or_else(|_| Err("the update check stopped unexpectedly".into()));
                    Message::UpdateChecked { manual, result }
                });
            }
            Message::UpdateChecked { manual, result } => match result {
                Ok(Some(release)) => {
                    let in_place = updater::installed_here() && release.setup_url.is_some();
                    let (text, label) = if in_place {
                        ("is available. Updating restarts Bloom.", "Update")
                    } else {
                        ("is available.", "Download")
                    };
                    let notice = Notification::info(format!("Bloom {} {text}", release.version))
                        .with_action(label, Message::InstallUpdate(release));
                    return Task::done(Message::Notify(notice));
                }
                Ok(None) if manual => {
                    return Task::done(Message::Notify(Notification::info(format!(
                        "Bloom {} is the latest version.",
                        env!("CARGO_PKG_VERSION")
                    ))));
                }
                Err(e) if manual => {
                    return Task::done(Message::Notify(Notification::error(format!(
                        "Could not check for updates: {e}"
                    ))));
                }
                _ => {}
            },
            Message::InstallUpdate(release) => {
                if !updater::installed_here() || release.setup_url.is_none() {
                    return tasks::open_link(release.page);
                }
                let notice = Notification::info(format!("Downloading Bloom {}", release.version));
                let download = Task::future(async move {
                    let result = tokio::task::spawn_blocking(move || updater::download(&release))
                        .await
                        .unwrap_or_else(|_| Err("the download stopped unexpectedly".into()));
                    Message::UpdateDownloaded(result)
                });
                return Task::batch([Task::done(Message::Notify(notice)), download]);
            }
            Message::UpdateDownloaded(result) => {
                let started = result.and_then(|setup| {
                    updater::start(&setup, self.gallery.current().map(PathBuf::as_path))
                });
                return match started {
                    Ok(()) => Task::done(Message::Exit),
                    Err(e) => Task::done(Message::Notify(Notification::error(format!(
                        "Update failed: {e}"
                    )))),
                };
            }
            Message::NotificationTick(now) => {
                for entry in &mut self.notifications {
                    entry.expire_if_due(now);
                }
                self.notifications.retain(|entry| !entry.is_gone(now));
            }
            Message::Edit(msg) => {
                let timed = self.transport.media_timing(&self.program).is_some();
                let task = edit::update(&mut self.edit, &mut self.program, timed, msg);
                return Task::batch([task, self.maybe_request_histogram()]);
            }
            Message::ExportImage => {
                #[cfg(feature = "av")]
                if let Some(data) = self.transport.video_export_data(&self.program) {
                    let suggested = self.suggested_export_name("mp4");
                    return tasks::export_image(data, suggested);
                }
                if let Some(data) = self.program.export_data() {
                    let ext = if data.is_animated() { "gif" } else { "png" };
                    let suggested = self.suggested_export_name(ext);
                    return tasks::export_image(data, suggested);
                }
            }
            Message::ExportFrame => {
                if let Some(data) = self.program.export_frame_data() {
                    let suggested = self.suggested_export_name("png");
                    return tasks::export_image(data, suggested);
                }
            }
            Message::ExportProgress(p) => {
                self.export_progress = Some(p);
            }
            Message::ExportDone(result) => {
                self.export_progress = None;
                let n = match result {
                    Ok(name) => Notification::info(format!("Exported \"{name}\"")),
                    Err(e) => Notification::error(format!("Export failed: {e}")),
                };
                self.notifications.push(NotificationEntry::new(n));
            }
            Message::HistogramReady(result) => {
                if self.histogram_inflight == Some((result.image_id, result.modifier_hash)) {
                    self.histogram_inflight = None;
                    self.histogram = Some(*result);
                }
                return self.maybe_request_histogram();
            }
            Message::SaveConfig => {
                self.config.save();
                self.config_dirty = false;
            }
            Message::Noop => {}
            Message::Event(event) => return self.handle_event(event),
        }
        Task::none()
    }

    fn maybe_request_histogram(&mut self) -> Task<Message> {
        if !self.config.show_info || self.config.info_collapsed.contains("HISTOGRAM") {
            return Task::none();
        }
        let Some(image) = self.program.current_image() else {
            return Task::none();
        };
        if self.histogram_inflight.is_some() {
            return Task::none();
        }
        let key = (
            image.id,
            hash_modifiers_for_histogram(&self.program.modifiers, image.width, image.height),
        );
        if self
            .histogram
            .as_ref()
            .is_some_and(|h| (h.image_id, h.modifier_hash) == key)
        {
            return Task::none();
        }
        let pixels = image.pixels_snapshot();
        if pixels.len() < image.size_bytes() {
            return Task::none();
        }
        self.histogram_inflight = Some(key);
        tasks::compute_histogram(
            pixels,
            image.width,
            image.height,
            Arc::clone(&self.program.modifiers),
            key.0,
            key.1,
        )
    }

    fn trim_handles(&self) -> Option<timeline_bar::TrimHandles> {
        let duration = self.transport.media_timing(&self.program)?.duration;
        if duration.is_zero() {
            return None;
        }
        let (index, trim) = self
            .program
            .modifiers
            .iter()
            .enumerate()
            .find_map(|(i, m)| {
                m.enabled
                    .then(|| m.kind.as_trim())
                    .flatten()
                    .map(|t| (i, t))
            })?;
        let (start, end) = trim.resolve(duration);
        let frac =
            |d: std::time::Duration| (d.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
        Some((index, duration, (frac(start), frac(end))))
    }

    fn show_detached(&mut self, media: MediaData) -> Task<Message> {
        self.loading = None;
        self.pending_media = None;
        self.load_generation = self.load_generation.wrapping_add(1);
        self.gallery.detach();
        if let Err(e) = self.apply_media(media) {
            return Task::done(Message::Notify(Notification::error(e)));
        }
        self.maybe_request_histogram()
    }

    fn suggested_export_name(&self, ext: &str) -> String {
        self.gallery
            .current()
            .and_then(|p| p.file_stem())
            .map(|s| format!("{}.{ext}", s.to_string_lossy()))
            .unwrap_or_else(|| format!("export.{ext}"))
    }

    fn clear_media(&mut self) {
        self.histogram = None;
        self.histogram_inflight = None;
        self.transport.clear_video();
        self.program.clear_media();
    }

    fn apply_media(&mut self, media: MediaData) -> Result<(), String> {
        self.histogram = None;
        self.histogram_inflight = None;
        self.edit.history = Default::default();
        self.transport.clear_video();
        match media {
            MediaData::Image(data) => self.program.set_image(*data),
            MediaData::Animation(anim) => self.program.set_animation(anim),
            #[cfg(feature = "av")]
            MediaData::Video(info) => {
                if let Err(e) = self.transport.attach_video(*info, &mut self.program) {
                    self.clear_media();
                    return Err(e);
                }
            }
        }
        self.transport
            .on_media_applied(self.config.autoplay, &mut self.program);
        self.program.fit();
        Ok(())
    }

    fn handle_event(&mut self, event: Event) -> Task<Message> {
        match event {
            Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left))
                if self.edit.dragging.is_some() =>
            {
                Task::done(EditMsg::DragEnd.into())
            }
            Event::Window(window::Event::CloseRequested) => {
                self.config.save();
                self.config_dirty = false;
                tasks::close_window()
            }
            Event::Window(window::Event::FileDropped(path)) => {
                Task::done(Message::MediaSelected(path))
            }
            Event::Window(window::Event::Rescaled(scale)) => Task::done(Message::OsScale(scale)),
            Event::Window(window::Event::Unfocused) if self.program.show_original() => {
                Task::done(Message::ShowOriginal(false))
            }
            Event::Keyboard(keyboard::Event::KeyReleased {
                physical_key: Physical::Code(code),
                ..
            }) if self.program.show_original()
                && self
                    .config
                    .keymap
                    .binding_for(&Action::ShowOriginal)
                    .is_some_and(|b| b.code == code) =>
            {
                Task::done(Message::ShowOriginal(false))
            }
            Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Back)) => {
                Task::done(Message::Previous)
            }
            Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Forward)) => {
                Task::done(Message::Next)
            }
            Event::Mouse(iced::mouse::Event::CursorLeft) => {
                self.cursor_window = Vec2::splat(-1.0);
                Task::none()
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                physical_key,
                modifiers,
                ..
            }) => self.handle_key(physical_key, modifiers),
            _ => Task::none(),
        }
    }

    fn handle_key(
        &mut self,
        physical_key: Physical,
        modifiers: keyboard::Modifiers,
    ) -> Task<Message> {
        if self.editing_config.is_some() {
            return match preferences::capture_key(&self.preference_state, physical_key, modifiers) {
                Some(msg) => Task::done(Message::Preference(msg)),
                None => Task::none(),
            };
        }

        if let Some(msg) = self.crop_nudge(physical_key, modifiers) {
            return Task::done(msg);
        }

        match self.config.keymap.resolve(&physical_key, &modifiers) {
            Some(Action::Next) => Task::done(Message::Next),
            Some(Action::Previous) => Task::done(Message::Previous),
            Some(Action::ToggleFullscreen) => Task::done(Message::ToggleFullscreen),
            Some(Action::FocusScale) => {
                self.focus_scale = true;
                Task::none()
            }
            Some(Action::PasteFromClipboard) => tasks::load_from_clipboard(),
            Some(Action::NewCanvas) => Task::done(Message::NewCanvas),
            Some(Action::ZoomIn) => Task::done(Message::ScaleUp(self.zoom_anchor())),
            Some(Action::ZoomOut) => Task::done(Message::ScaleDown(self.zoom_anchor())),
            Some(Action::ZoomFit) => Task::done(Message::Fit),
            Some(Action::ZoomPreset(n)) => Task::done(Message::Scale(n as f32)),
            Some(Action::UiScaleUp) => Task::done(Message::UiScaleUp),
            Some(Action::UiScaleDown) => Task::done(Message::UiScaleDown),
            Some(Action::UiScaleReset) => Task::done(Message::UiScaleReset),
            Some(Action::RotateCw) => Task::done(Message::RotateCw),
            Some(Action::RotateCcw) => Task::done(Message::RotateCcw),
            Some(Action::MoveToTrash) => Task::done(Message::MoveToTrash),
            Some(Action::CopyEdits) => Task::done(Message::CopyEdits),
            Some(Action::FlipHorizontal) => Task::done(Message::FlipHorizontal),
            Some(Action::FlipVertical) => Task::done(Message::FlipVertical),
            Some(Action::ToolSelect) => Task::done(EditMsg::SelectTool(Tool::Select).into()),
            Some(Action::ToolCrop) => Task::done(EditMsg::SelectTool(Tool::Crop).into()),
            Some(Action::ToolDraw) => Task::done(EditMsg::SelectTool(Tool::Draw).into()),
            Some(Action::ToolText) => Task::done(EditMsg::SelectTool(Tool::Text).into()),
            Some(Action::BrushSizeUp) => self.adjust_brush_size(1.0),
            Some(Action::BrushSizeDown) => self.adjust_brush_size(-1.0),
            Some(Action::ToolErase) => Task::done(EditMsg::SelectTool(Tool::Erase).into()),
            Some(Action::ToolShape) => Task::done(EditMsg::SelectTool(Tool::Shape).into()),
            Some(Action::TogglePlayback) => {
                if self.transport.playback_active(&self.program) {
                    Task::done(TransportMsg::TogglePlayback.into())
                } else {
                    Task::none()
                }
            }
            Some(Action::FrameFirst) => {
                self.frame_or_file(TransportMsg::FrameFirst, Message::First)
            }
            Some(Action::FrameLast) => self.frame_or_file(TransportMsg::FrameLast, Message::Last),
            Some(Action::FrameNext) => self.transport_key(TransportMsg::FrameNext),
            Some(Action::FramePrev) => self.transport_key(TransportMsg::FramePrev),
            Some(Action::SpeedUp) => self.transport_key(TransportMsg::StepSpeed(true)),
            Some(Action::SpeedDown) => self.transport_key(TransportMsg::StepSpeed(false)),
            Some(Action::ToggleMute) => {
                if self.transport.volume_indicator().0.is_some() {
                    Task::done(TransportMsg::ToggleMute.into())
                } else {
                    Task::none()
                }
            }
            Some(Action::ToggleInfoPanel) => Task::done(Message::ToggleInfoColumn),
            Some(Action::ToggleEditPanel) => Task::done(Message::ToggleEditPanel),
            Some(Action::ToggleCheckerboard) => Task::done(Message::ToggleCheckerboard),
            Some(Action::ShowOriginal) => Task::done(Message::ShowOriginal(true)),
            Some(Action::Undo) => Task::done(EditMsg::Undo.into()),
            Some(Action::Redo) => Task::done(EditMsg::Redo.into()),
            Some(Action::TogglePixelGrid) => Task::done(Message::TogglePixelGrid),
            Some(Action::ToggleBottomBar) => Task::done(Message::ToggleBottomBar),
            Some(Action::OpenMedia) => Task::done(Message::SelectMedia),
            Some(Action::CopyImage) => Task::done(Message::CopyImage),
            Some(Action::ExportImage) => Task::done(Message::ExportImage),
            None => self.unbound_key(physical_key, modifiers),
        }
    }

    fn unbound_key(&self, physical_key: Physical, modifiers: keyboard::Modifiers) -> Task<Message> {
        self.unbound_key_message(physical_key, modifiers)
            .map_or_else(Task::none, Task::done)
    }

    fn crop_nudge(
        &self,
        physical_key: Physical,
        modifiers: keyboard::Modifiers,
    ) -> Option<Message> {
        use keyboard::key::Code;
        if self.edit.selected_tool != Tool::Crop || modifiers.control() || modifiers.alt() {
            return None;
        }
        let (dx, dy) = match physical_key {
            Physical::Code(Code::ArrowLeft) => (-1.0, 0.0),
            Physical::Code(Code::ArrowRight) => (1.0, 0.0),
            Physical::Code(Code::ArrowUp) => (0.0, -1.0),
            Physical::Code(Code::ArrowDown) => (0.0, 1.0),
            _ => return None,
        };
        let step = if modifiers.shift() { 10.0 } else { 1.0 };
        Some(EditMsg::NudgeCrop(dx * step, dy * step).into())
    }

    fn zoom_anchor(&self) -> Vec2 {
        self.program
            .window_to_viewer(self.cursor_window)
            .unwrap_or_else(|| self.program.viewport_center())
    }

    fn unbound_key_message(
        &self,
        physical_key: Physical,
        modifiers: keyboard::Modifiers,
    ) -> Option<Message> {
        use keyboard::key::Code;
        let plus_or_ctrl = !modifiers.alt() && (modifiers.control() || modifiers.shift());
        match physical_key {
            Physical::Code(Code::KeyZ)
                if modifiers.control() && modifiers.shift() && !modifiers.alt() =>
            {
                Some(EditMsg::Redo.into())
            }
            Physical::Code(Code::NumpadAdd) => Some(Message::ScaleUp(self.zoom_anchor())),
            Physical::Code(Code::NumpadSubtract) => Some(Message::ScaleDown(self.zoom_anchor())),
            Physical::Code(Code::Equal) if plus_or_ctrl => {
                Some(Message::ScaleUp(self.zoom_anchor()))
            }
            Physical::Code(Code::Minus) if modifiers.control() && !modifiers.alt() => {
                Some(Message::ScaleDown(self.zoom_anchor()))
            }
            Physical::Code(Code::Escape) => {
                if self.context_menu.is_some() {
                    Some(Message::CloseContextMenu)
                } else if self.edit.selected_tool == Tool::Crop {
                    Some(EditMsg::CancelCrop.into())
                } else if matches!(self.mode, Mode::Fullscreen) {
                    Some(Message::ToggleFullscreen)
                } else {
                    None
                }
            }
            Physical::Code(Code::Enter | Code::NumpadEnter)
                if self.edit.selected_tool == Tool::Crop =>
            {
                Some(EditMsg::SelectTool(Tool::Select).into())
            }
            _ => None,
        }
    }

    fn frame_or_file(&self, frame: TransportMsg, file: Message) -> Task<Message> {
        if self.transport.playback_active(&self.program) {
            Task::done(frame.into())
        } else {
            Task::done(file)
        }
    }

    fn transport_key(&self, msg: TransportMsg) -> Task<Message> {
        if self.transport.playback_active(&self.program) {
            Task::done(msg.into())
        } else {
            Task::none()
        }
    }

    fn adjust_brush_size(&mut self, dir: f32) -> Task<Message> {
        if !matches!(
            self.edit.selected_tool,
            Tool::Draw | Tool::Erase | Tool::Shape
        ) {
            return Task::none();
        }
        let mut pen = self.edit.pen;
        let step = (pen.size * 0.1).max(1.0);
        pen.size = (pen.size + dir * step).round().clamp(1.0, 65536.0);
        Task::done(EditMsg::SetPen(pen).into())
    }

    pub fn view(&self) -> Element<'_, Message> {
        if let Some(pending) = &self.editing_config {
            // Toasts stay visible here too, since Check now on the About page
            // answers with one, but above the bar holding Save and Cancel.
            let toasts = iced::widget::container(crate::components::notifications::view(
                &self.notifications,
            ))
            .padding(iced::Padding {
                bottom: crate::styles::BAR_HEIGHT,
                ..iced::Padding::ZERO
            });
            return iced::widget::stack![
                preferences::view(pending, &self.preference_state),
                toasts
            ]
            .into();
        }
        #[cfg(feature = "av")]
        let video_panel = self.transport.video_panel();

        let histogram = self.histogram.as_ref().map(|h| &h.data);

        let mut col = column![];
        col = col.push(viewer::view(viewer::ViewerCtx {
            program: self.program.clone(),
            loading: self.loading.as_deref(),
            show_info: self.config.show_info,
            show_edit: self.config.show_edit,
            show_bottom_bar: self.config.show_bottom_bar,
            path: self.gallery.current().map(|p| p.as_path()),
            gallery: &self.gallery,
            theme: &self.config.theme,
            info_collapsed: &self.config.info_collapsed,
            notifs: &self.notifications,
            pixel_preview_size: self.config.pixel_preview_size,
            selected_tool: &self.edit.selected_tool,
            pen: self.edit.pen,
            keymap: &self.config.keymap,
            modifiers: &self.program.modifiers,
            active_modifier: self.edit.active,
            dragging_modifier: self.edit.dragging,
            drag_hover_target: self.edit.drag_hover,
            histogram,
            context_menu: self.context_menu.map(|p| iced::Point::new(p.x, p.y)),
            on_image: self.picked_pixel.is_some(),
            timing: self.transport.media_timing(&self.program),
            #[cfg(feature = "av")]
            video_panel,
        }));

        if self.config.show_bottom_bar
            && let Some((total, position, timestamp)) = self.transport.transport_view(&self.program)
        {
            let (volume, muted) = self.transport.volume_indicator();
            col = col.push(timeline_bar::view(
                total,
                position,
                !self.transport.paused,
                timestamp,
                volume,
                muted,
                self.transport.speed(),
                &self.config.keymap,
                self.trim_handles(),
            ));
        }

        if self.config.show_bottom_bar {
            col = col.push(bottom_bar::view(
                self.mode,
                self.program.zoom(),
                self.program.rotation(),
                self.program.mirrored(),
                self.focus_scale,
                self.config.show_info,
                self.config.show_edit,
                self.program.show_checkerboard,
                self.gallery.current().is_some(),
                self.transport.playback_active(&self.program),
                self.program.fit_active(),
                self.export_progress,
                &self.config.keymap,
            ));
        }

        col.into()
    }

    pub fn title(&self) -> String {
        self.gallery
            .current()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Bloom".into())
    }

    pub fn theme(&self) -> Theme {
        self.editing_config
            .as_ref()
            .unwrap_or(&self.config)
            .theme
            .clone()
    }

    pub fn scale_factor(&self) -> f32 {
        self.config.ui_scale
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let events = event::listen_with(|event, status, _window| match (&event, status) {
            (Event::Mouse(iced::mouse::Event::CursorMoved { position }), _) => {
                Some(Message::CursorWindow(Vec2::new(position.x, position.y)))
            }
            (_, event::Status::Ignored) => Some(Message::Event(event)),
            _ => None,
        });
        let gpu_errors = Subscription::run(crate::wgpu::gpu_log::notices)
            .map(|notice| Message::Notify(Notification::error(notice)));
        let mut subs = vec![events, gpu_errors];

        if let Some(delay) = self.transport.tick_interval(&self.program) {
            let delay = delay.max(Duration::from_millis(1));
            subs.push(every(delay).map(|t| TransportMsg::Tick(t).into()));
        }

        if self.config_dirty {
            subs.push(every(Duration::from_secs(1)).map(|_| Message::SaveConfig));
        }

        if !self.notifications.is_empty() {
            let animating = self
                .notifications
                .iter()
                .any(NotificationEntry::is_animating);
            let tick_ms = if animating { 16 } else { 500 };
            subs.push(every(Duration::from_millis(tick_ms)).map(Message::NotificationTick));
        }

        if self.program.reprocess_pending() {
            subs.push(every(Duration::from_millis(16)).map(|_| Message::Noop));
        }

        Subscription::batch(subs)
    }
}

fn os_scale() -> Task<Message> {
    window::oldest()
        .and_then(window::scale_factor)
        .map(Message::OsScale)
}

fn checker_uniforms_from_theme(theme: &Theme) -> CheckerboardUniforms {
    let p = theme.extended_palette();
    let to_arr = |c: Color| [c.r, c.g, c.b, c.a];
    CheckerboardUniforms {
        color_a: to_arr(p.background.weak.color),
        color_b: to_arr(p.background.base.color),
        tile_size: 12.0,
        _pad: [0.0; 3],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modifiers::kinds::CropRatio;
    use crate::wgpu::media::image_data::ImageData;

    fn app() -> App {
        App::from_config(Config::default())
    }

    fn messages(task: Task<Message>) -> Vec<Message> {
        use futures::StreamExt;
        let Some(stream) = iced_runtime::task::into_stream(task) else {
            return Vec::new();
        };
        futures::executor::block_on(stream.collect::<Vec<_>>())
            .into_iter()
            .filter_map(|a| match a {
                iced_runtime::Action::Output(m) => Some(m),
                _ => None,
            })
            .collect()
    }

    fn image(width: u32, height: u32) -> MediaData {
        MediaData::Image(Box::new(ImageData::new(
            vec![200; (width * height * 4) as usize],
            width,
            height,
        )))
    }

    fn folder(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bloom-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for file in files {
            std::fs::write(dir.join(file), b"x").unwrap();
        }
        dir
    }

    fn open(app: &mut App, path: PathBuf, media: MediaData) {
        let _ = app.update(Message::MediaSelected(path));
        let _ = app.update(Message::MediaLoaded(app.load_generation, media));
    }

    #[test]
    fn every_copy_says_what_it_copied_or_why_it_failed() {
        use crate::components::notifications::NotificationKind;
        let mut app = app();
        let last = |app: &App| {
            let n = &app.notifications.last().expect("a toast").notification;
            (n.kind.clone(), n.message.clone())
        };

        let _ = app.update(Message::Copied(Ok(crate::ui::hex_color([
            161, 178, 195, 128,
        ]))));
        assert_eq!(
            last(&app),
            (NotificationKind::Info, "Copied #A1B2C380".to_string()),
            "a translucent color lost the alpha the info panel shows"
        );

        let _ = app.update(Message::Copied(Err("clipboard busy".into())));
        assert_eq!(
            last(&app),
            (
                NotificationKind::Error,
                "Copy failed: clipboard busy".to_string()
            )
        );
        assert_eq!(crate::ui::hex_color([1, 2, 3, 255]), "#010203");
    }

    #[test]
    fn keyboard_zoom_keeps_the_pixel_under_the_cursor() {
        let dir = folder("zoomkey", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(800, 600));
        app.program.set_bounds(iced::Rectangle {
            x: 100.0,
            y: 40.0,
            width: 400.0,
            height: 300.0,
        });
        app.program.fit();
        let _ = app.update(Message::CursorWindow(Vec2::new(150.0, 90.0)));
        let local = Vec2::new(50.0, 50.0);
        let before = app.program.screen_to_stage_uv(0, local).unwrap();
        let task = app.handle_key(
            Physical::Code(keyboard::key::Code::Equal),
            keyboard::Modifiers::empty(),
        );
        for msg in messages(task) {
            let _ = app.update(msg);
        }
        assert!(app.program.zoom() > 0.5, "the key did not zoom in");
        let after = app.program.screen_to_stage_uv(0, local).unwrap();
        assert!(
            (after - before).length() < 1e-3,
            "zooming moved the pixel under the cursor from {before:?} to {after:?}"
        );
        let _ = app.handle_event(Event::Mouse(iced::mouse::Event::CursorLeft));
        assert_eq!(app.zoom_anchor(), app.program.viewport_center());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_mouse_side_buttons_and_home_end_move_through_the_folder() {
        use iced::mouse::{Button, Event as Mouse};
        use keyboard::key::Code;
        let dir = folder("sidebuttons", &["a.png", "b.png", "c.png"]);
        let mut app = app();
        open(&mut app, dir.join("b.png"), image(4, 4));
        let run = |app: &mut App, task: Task<Message>| {
            for msg in messages(task) {
                let _ = app.update(msg);
            }
            app.gallery.position()
        };
        let press = |b| Event::Mouse(Mouse::ButtonPressed(b));
        let key = |c| Physical::Code(c);
        let none = keyboard::Modifiers::empty();

        let t = app.handle_event(press(Button::Forward));
        assert_eq!(run(&mut app, t), 2, "Forward did not go to the next file");
        let t = app.handle_event(press(Button::Back));
        assert_eq!(run(&mut app, t), 1, "Back did not go to the previous file");
        let t = app.handle_key(key(Code::Home), none);
        assert_eq!(run(&mut app, t), 0, "Home did not go to the first file");
        let t = app.handle_key(key(Code::End), none);
        assert_eq!(run(&mut app, t), 2, "End did not go to the last file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn numpad_and_ctrl_plus_minus_still_zoom_when_nothing_else_claims_them() {
        use keyboard::key::Code;
        let app = app();
        let none = keyboard::Modifiers::empty();
        let ctrl = keyboard::Modifiers::CTRL;
        let shift = keyboard::Modifiers::SHIFT;
        let up = |k, m| {
            matches!(
                app.unbound_key_message(Physical::Code(k), m),
                Some(Message::ScaleUp(_))
            )
        };
        let down = |k, m| {
            matches!(
                app.unbound_key_message(Physical::Code(k), m),
                Some(Message::ScaleDown(_))
            )
        };
        assert!(up(Code::NumpadAdd, none));
        assert!(down(Code::NumpadSubtract, none));
        assert!(up(Code::Equal, ctrl));
        assert!(
            up(Code::Equal, shift),
            "Shift+= is the + key on most layouts"
        );
        assert!(down(Code::Minus, ctrl));
        assert!(!up(Code::Equal, keyboard::Modifiers::ALT));
    }

    #[test]
    fn pasted_edits_keep_their_framing_on_another_size_and_undo() {
        use crate::modifiers::kinds::{Crop, Exposure};
        use crate::modifiers::{Modifier, ModifierKind, stack_text};
        let stack = vec![
            Modifier::new(ModifierKind::Exposure(Exposure { exposure: 0.5 })),
            Modifier::new(ModifierKind::Crop(Crop {
                x: 100.0,
                y: 75.0,
                width: 200.0,
                height: 150.0,
            })),
        ];
        let text = stack_text::to_text(&stack, (400, 300)).unwrap();

        let mut app = app();
        let refused = messages(app.update(Message::PasteEdits(text.clone())));
        assert!(matches!(&refused[..], [Message::Notify(_)]), "{refused:?}");
        assert!(app.program.modifiers.is_empty());

        let dir = folder("paste-edits", &["a.png"]);
        open(&mut app, dir.join("a.png"), image(800, 600));
        let _ = app.update(EditMsg::Add(crate::modifiers::ModifierType::Invert).into());
        let _ = app.update(EditMsg::SelectTool(Tool::Select).into());
        for msg in messages(app.update(Message::PasteEdits(text))) {
            let _ = app.update(msg);
        }
        assert_eq!(app.program.modifiers.len(), 2);
        assert_eq!(
            app.program.crop_overlay_rect(1),
            Some((200.0, 150.0, 400.0, 300.0)),
            "the crop kept its pixels instead of its framing"
        );
        let _ = app.update(EditMsg::Undo.into());
        assert!(
            matches!(
                app.program.modifiers[..],
                [Modifier {
                    kind: ModifierKind::Invert(_),
                    ..
                }]
            ),
            "undo did not bring back the stack the paste replaced"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn u_opens_the_shape_tool_and_one_undo_takes_back_a_whole_drag() {
        use crate::modifiers::{
            ModifierKind, ModifierParam,
            kinds::{Pen, Shape},
        };
        let dir = folder("shapes", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(40, 40));
        for msg in messages(app.handle_key(
            Physical::Code(keyboard::key::Code::KeyU),
            keyboard::Modifiers::empty(),
        )) {
            let _ = app.update(msg);
        }
        assert_eq!(app.edit.selected_tool, Tool::Shape);
        assert!(matches!(
            app.program.modifiers.as_slice(),
            [m] if matches!(m.kind, ModifierKind::Drawing(_))
        ));
        let pen = Pen {
            shape: Shape::Ellipse,
            ..app.edit.pen
        };
        let _ = app.update(EditMsg::SetPen(pen).into());
        let _ = app.update(
            EditMsg::Update(
                0,
                ModifierParam::DrawingShapeStart([0.2, 0.2], app.edit.pen),
            )
            .into(),
        );
        for end in [[0.4, 0.4], [0.6, 0.5], [0.7, 0.8]] {
            let _ =
                app.update(EditMsg::Update(0, ModifierParam::DrawingShapeEnd(end, false)).into());
        }
        let ModifierKind::Drawing(d) = &app.program.modifiers[0].kind else {
            panic!("no drawing");
        };
        assert_eq!(d.strokes.len(), 1);
        assert_eq!(d.strokes[0].shape, Shape::Ellipse);
        assert_eq!(d.strokes[0].points, [[0.2, 0.2], [0.7, 0.8]]);
        let _ = app.update(EditMsg::Undo.into());
        let ModifierKind::Drawing(d) = &app.program.modifiers[0].kind else {
            panic!("no drawing");
        };
        assert!(d.strokes.is_empty(), "undo left part of the drag behind");
        assert_eq!(
            app.edit.pen.shape,
            Shape::Ellipse,
            "undo also took back the shape choice"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pen_settings_are_not_edits_and_follow_the_brackets() {
        use crate::modifiers::{ModifierKind, ModifierParam, kinds::Pen};
        let dir = folder("pen", &["a.png", "b.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(40, 40));
        let press = |app: &mut App, code| {
            for msg in messages(app.handle_key(Physical::Code(code), keyboard::Modifiers::empty()))
            {
                let _ = app.update(msg);
            }
        };
        press(&mut app, keyboard::key::Code::BracketRight);
        assert_eq!(
            app.edit.pen,
            Pen::default(),
            "] changed the pen outside a paint tool"
        );

        let _ = app.update(EditMsg::SelectTool(Tool::Draw).into());
        press(&mut app, keyboard::key::Code::BracketRight);
        assert!(
            app.edit.pen.size > Pen::default().size,
            "] did not grow the brush"
        );
        let _ = app.update(
            EditMsg::Update(
                0,
                ModifierParam::DrawingStrokeStart([0.5, 0.5], app.edit.pen),
            )
            .into(),
        );
        let pen = Pen {
            opacity: 0.3,
            ..app.edit.pen
        };
        let _ = app.update(EditMsg::SetPen(pen).into());
        let _ = app.update(EditMsg::Undo.into());
        let ModifierKind::Drawing(d) = &app.program.modifiers[0].kind else {
            panic!("no drawing");
        };
        assert!(
            d.strokes.is_empty(),
            "the first undo after a pen change did not take back the stroke"
        );
        assert_eq!(app.edit.pen.opacity, 0.3, "undo reverted a pen setting");

        open(&mut app, dir.join("b.png"), image(40, 40));
        assert_eq!(
            app.edit.pen.opacity, 0.3,
            "the pen did not carry to the next image"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn x_picks_the_eraser_tool_which_rubs_out_strokes() {
        use crate::modifiers::{ModifierKind, ModifierParam, kinds::Pen};
        let dir = folder("eraser", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(40, 40));
        let press_x = |app: &mut App| {
            for msg in messages(app.handle_key(
                Physical::Code(keyboard::key::Code::KeyX),
                keyboard::Modifiers::empty(),
            )) {
                let _ = app.update(msg);
            }
        };
        press_x(&mut app);
        assert!(
            app.program.modifiers.is_empty() && app.edit.selected_tool == Tool::Select,
            "the eraser opened with nothing to erase"
        );

        let _ = app.update(EditMsg::SelectTool(Tool::Draw).into());
        let _ = app.update(
            EditMsg::Update(
                0,
                ModifierParam::DrawingStrokeStart([0.5, 0.5], Pen::default()),
            )
            .into(),
        );
        let _ = app.update(EditMsg::SelectTool(Tool::Select).into());
        press_x(&mut app);
        assert_eq!(app.edit.selected_tool, Tool::Erase);
        assert_eq!(app.edit.active, Some(0), "the eraser lost the drawing");
        let _ = app.update(
            EditMsg::Update(
                0,
                ModifierParam::DrawingEraseStart([0.2, 0.2], Pen::default()),
            )
            .into(),
        );
        let ModifierKind::Drawing(d) = &app.program.modifiers[0].kind else {
            panic!("no drawing");
        };
        assert_eq!(
            d.strokes.iter().map(|s| s.erase).collect::<Vec<_>>(),
            [false, true],
            "each stroke should keep the tool it was drawn with"
        );
        assert_eq!(app.program.modifiers.len(), 1, "the eraser added a layer");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_moved_to_the_trash_gives_way_to_the_next_one() {
        let dir = folder("trash", &["a.png", "b.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(4, 4));
        let trashed = |app: &mut App, name: &str, result: Result<(), String>| {
            messages(app.update(Message::Trashed {
                path: dir.join(name),
                reload: true,
                result,
            }))
        };

        let msgs = trashed(&mut app, "a.png", Err("in use".into()));
        assert!(
            matches!(&msgs[..], [Message::Notify(_), Message::MediaSelected(p)] if *p == dir.join("a.png")),
            "a failed move should say so and put the released video back: {msgs:?}"
        );
        assert_eq!(app.gallery.len(), 2);

        let msgs = trashed(&mut app, "a.png", Ok(()));
        assert!(
            matches!(&msgs[..], [Message::Notify(_), Message::MediaSelected(p)] if *p == dir.join("b.png")),
            "{msgs:?}"
        );
        let _ = app.update(Message::MediaLoaded(app.load_generation, image(4, 4)));
        let _ = app.update(msgs[1].clone());
        let _ = app.update(Message::MediaLoaded(app.load_generation, image(4, 4)));
        assert_eq!(app.gallery.current(), Some(&dir.join("b.png")));

        let msgs = trashed(&mut app, "b.png", Ok(()));
        assert!(matches!(&msgs[..], [Message::Notify(_)]), "{msgs:?}");
        assert!(app.gallery.current().is_none());
        assert!(
            app.program.image_size().is_none(),
            "the last file in the folder stayed on screen after it was deleted"
        );

        let delete = messages(app.handle_key(
            Physical::Code(keyboard::key::Code::Delete),
            keyboard::Modifiers::empty(),
        ));
        assert!(matches!(&delete[..], [Message::MoveToTrash]), "{delete:?}");
        assert!(
            messages(app.update(Message::MoveToTrash)).is_empty(),
            "with nothing on show, Delete must not touch the disk"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn arrows_in_the_crop_tool_nudge_the_rect_the_way_it_looks_on_screen() {
        use keyboard::key::Code;
        let dir = folder("nudge", &["a.png", "b.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(400, 300));
        app.program.set_bounds(iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 800.0,
        });
        for orientation in 0..8u8 {
            let rotation = orientation % 4;
            app.program.set_base_rotation(rotation);
            if orientation >= 4 {
                let flip = messages(
                    app.handle_key(Physical::Code(Code::KeyH), keyboard::Modifiers::SHIFT),
                );
                assert!(matches!(flip[..], [Message::FlipHorizontal]), "{flip:?}");
                let _ = app.update(Message::FlipHorizontal);
                assert!(app.program.mirrored());
            }
            let _ = app.update(EditMsg::SelectTool(Tool::Crop).into());
            let i = app.program.crop_edit_target().unwrap();
            let _ = app.update(EditMsg::SetCropRect(i, 100.0, 100.0, 100.0, 100.0).into());
            let center = |app: &App| {
                let (x, y, w, h) = app.program.crop_overlay_rect(i).unwrap();
                app.program
                    .image_uv_to_screen(Vec2::new((x + w / 2.0) / 400.0, (y + h / 2.0) / 300.0))
                    .unwrap()
            };
            for (code, shift, want) in [
                (Code::ArrowRight, false, Vec2::X),
                (Code::ArrowLeft, true, -Vec2::X),
                (Code::ArrowDown, false, Vec2::Y),
                (Code::ArrowUp, false, -Vec2::Y),
            ] {
                let before = center(&app);
                let mods = if shift {
                    keyboard::Modifiers::SHIFT
                } else {
                    keyboard::Modifiers::empty()
                };
                for msg in messages(app.handle_key(Physical::Code(code), mods)) {
                    let _ = app.update(msg);
                }
                let moved = (center(&app) - before).normalize_or_zero();
                assert!(
                    (moved - want).length() < 1e-3,
                    "orientation {orientation}: {code:?} moved the crop {moved:?} on screen"
                );
            }
            assert_eq!(app.gallery.position(), 0, "an arrow changed the image");
            let _ = app.update(EditMsg::ResetCrop(i).into());
            let _ = app.update(EditMsg::SelectTool(Tool::Select).into());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_crop_ratio_reshapes_the_rect_and_holds_while_typing_a_size() {
        let dir = folder("ratio", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(400, 300));
        let _ = app.update(EditMsg::SelectTool(Tool::Crop).into());
        let i = app.program.crop_edit_target().unwrap();
        let _ = app.update(EditMsg::SetCropRatio(i, CropRatio::Square).into());
        assert_eq!(
            app.program.crop_overlay_rect(i),
            Some((50.0, 0.0, 300.0, 300.0))
        );
        let _ = app
            .update(EditMsg::Update(i, crate::modifiers::ModifierParam::CropWidth(120.0)).into());
        let (_, _, w, h) = app.program.crop_overlay_rect(i).unwrap();
        assert_eq!((w, h), (120.0, 120.0), "typing a width broke the 1:1 lock");
        let _ = app.update(EditMsg::ResetCrop(i).into());
        assert_eq!(
            app.program.crop_overlay_rect(i),
            Some((0.0, 0.0, 400.0, 300.0))
        );
        assert_eq!(app.program.crop_ratio, CropRatio::Free);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_text_box_started_by_a_click_lands_there_and_is_selected() {
        use crate::modifiers::ModifierKind;
        let dir = folder("addtext", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(400, 300));
        let _ = app.update(EditMsg::SelectTool(Tool::Text).into());
        let _ = app.update(EditMsg::AddTextAt(0.2, 0.7).into());
        let i = app.edit.active.expect("the new box is selected");
        match &app.program.modifiers[i].kind {
            ModifierKind::Text(t) => assert_eq!((t.x, t.y), (0.2, 0.7)),
            other => panic!("selected {other:?}, not the new text"),
        }
        assert_eq!(app.edit.selected_tool, Tool::Text);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_card_reset_restores_the_defaults_and_keeps_the_card_as_it_was() {
        use crate::modifiers::{ModifierKind, ModifierParam, ModifierType, kinds::Pen};
        let dir = folder("cardreset", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(40, 30));
        let _ = app.update(EditMsg::Add(ModifierType::Exposure).into());
        let i = app.program.modifiers.len() - 1;
        assert!(
            !app.program.modifiers[i].kind.can_reset(),
            "a fresh card offers a reset"
        );
        let _ = app.update(EditMsg::Update(i, ModifierParam::Exposure(2.0)).into());
        let _ = app.update(EditMsg::ToggleEnabled(i).into());
        assert!(app.program.modifiers[i].kind.can_reset());
        let _ = app.update(EditMsg::ResetModifier(i).into());
        let m = &app.program.modifiers[i];
        assert!(matches!(&m.kind, ModifierKind::Exposure(e) if e.exposure == 0.0));
        assert!(!m.enabled, "the reset switched the card back on");

        let _ = app.update(EditMsg::Add(ModifierType::Drawing).into());
        let d = app.program.modifiers.len() - 1;
        let _ = app.update(
            EditMsg::Update(
                d,
                ModifierParam::DrawingStrokeStart([0.5, 0.5], Pen::default()),
            )
            .into(),
        );
        assert!(app.program.modifiers[d].kind.can_reset());
        let _ = app.update(EditMsg::ResetModifier(d).into());
        assert!(
            matches!(&app.program.modifiers[d].kind, ModifierKind::Drawing(k) if k.strokes.is_empty())
        );
        let _ = app.update(EditMsg::Undo.into());
        assert!(
            matches!(&app.program.modifiers[d].kind, ModifierKind::Drawing(k) if k.strokes.len() == 1),
            "undo did not bring the strokes back"
        );

        let _ = app.update(EditMsg::SelectTool(Tool::Text).into());
        let _ = app.update(EditMsg::AddTextAt(0.2, 0.7).into());
        let t = app.edit.active.unwrap();
        assert!(
            !app.program.modifiers[t].kind.can_reset(),
            "a box that was only placed offers a reset"
        );
        let _ = app.update(EditMsg::Update(t, ModifierParam::TextContent("hi".into())).into());
        assert!(app.program.modifiers[t].kind.can_reset());
        let _ = app.update(EditMsg::Update(t, ModifierParam::TextSize(90.0)).into());
        let _ = app.update(EditMsg::ResetModifier(t).into());
        match &app.program.modifiers[t].kind {
            ModifierKind::Text(k) => {
                assert_eq!((k.content.as_str(), k.x, k.y), ("", 0.2, 0.7));
                assert_eq!(k.size, crate::modifiers::kinds::Text::default().size);
            }
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn holding_backslash_shows_the_image_without_its_edits() {
        use crate::modifiers::kinds::Crop;
        use crate::modifiers::{Modifier, ModifierKind};
        use keyboard::key::Code;
        let dir = folder("original", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(400, 300));
        app.program
            .modifiers_mut()
            .push(Modifier::new(ModifierKind::Crop(Crop {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            })));
        assert_eq!(
            app.program.effective_display_size(),
            Vec2::new(100.0, 100.0)
        );
        let none = keyboard::Modifiers::empty();
        for msg in messages(app.handle_key(Physical::Code(Code::Backslash), none)) {
            let _ = app.update(msg);
        }
        assert_eq!(
            app.program.effective_display_size(),
            Vec2::new(400.0, 300.0),
            "the crop still applied"
        );
        let release = Event::Keyboard(keyboard::Event::KeyReleased {
            key: keyboard::Key::Unidentified,
            modified_key: keyboard::Key::Unidentified,
            physical_key: Physical::Code(Code::Backslash),
            location: keyboard::Location::Standard,
            modifiers: none,
        });
        for msg in messages(app.handle_event(release)) {
            let _ = app.update(msg);
        }
        assert_eq!(
            app.program.effective_display_size(),
            Vec2::new(100.0, 100.0),
            "letting go left it on"
        );

        for msg in messages(app.handle_key(Physical::Code(Code::Backslash), none)) {
            let _ = app.update(msg);
        }
        for msg in messages(app.handle_event(Event::Window(window::Event::Unfocused))) {
            let _ = app.update(msg);
        }
        assert!(
            !app.program.show_original(),
            "switching windows left it stuck on"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn escape_backs_out_of_the_innermost_thing_first() {
        use keyboard::key::Code;
        let esc = Physical::Code(Code::Escape);
        let dir = folder("escape", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(40, 30));
        let press = |app: &mut App| match app.unbound_key_message(esc, keyboard::Modifiers::empty())
        {
            Some(msg) => {
                let _ = app.update(msg);
                true
            }
            None => false,
        };

        app.mode = Mode::Fullscreen;
        let _ = app.update(EditMsg::SelectTool(Tool::Crop).into());
        let _ = app.update(Message::OpenContextMenu(Vec2::ZERO));

        assert!(press(&mut app));
        assert!(
            app.context_menu.is_none(),
            "Escape did not close the open menu"
        );
        assert_eq!(
            app.edit.selected_tool,
            Tool::Crop,
            "it closed more than the menu"
        );

        assert!(press(&mut app));
        assert_eq!(
            app.edit.selected_tool,
            Tool::Select,
            "Escape did not leave the crop tool"
        );
        assert!(
            matches!(app.mode, Mode::Fullscreen),
            "it left fullscreen too early"
        );

        assert!(press(&mut app));
        assert!(
            matches!(app.mode, Mode::Windowed),
            "Escape did not leave fullscreen"
        );
        assert!(
            !press(&mut app),
            "Escape in a plain window should do nothing"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn full_size_counts_the_display_scale_and_the_ui_scale() {
        let mut app = app();
        let _ = app.update(Message::OsScale(1.5));
        let _ = app.update(Message::UiScaleUp);
        let ratio = 1.5 * app.config.ui_scale;
        let _ = app.update(Message::Scale(1.0));
        assert!(
            (app.program.scale() - 1.0 / ratio).abs() < 1e-5,
            "100% at a {ratio}x pixel ratio drew image pixels {} logical pixels wide",
            app.program.scale()
        );
    }

    #[test]
    fn right_click_offers_the_pixel_under_the_cursor_only_over_the_image() {
        let dir = folder("pixel", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(100, 50));
        app.program.set_bounds(iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 1000.0,
        });
        app.program.set_fit_enlarges(true);

        let right_click = |app: &mut App, x: f32, y: f32| {
            let _ = app.update(Message::CursorWindow(Vec2::new(x, y)));
            let _ = app.update(Message::OpenContextMenu(Vec2::new(x, y)));
            let _ = app.update(Message::CloseContextMenu);
            app.picked_pixel
        };

        assert_eq!(
            right_click(&mut app, 155.0, 255.0),
            Some((15, 0)),
            "the 100x50 image fills 1000x500 centered in 1000x1000, so \
             (155, 255) is ten screen pixels per image pixel past its corner"
        );
        assert_eq!(
            right_click(&mut app, 155.0, 255.0),
            app.program.cursor_info().map(|(x, y, _, _)| (x, y)),
            "the copied position differs from the one the info panel shows"
        );
        assert_eq!(
            right_click(&mut app, 500.0, 100.0),
            None,
            "above the image there is no pixel, so the menu must not offer one"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_load_does_not_leave_the_previous_image_half_released() {
        let dir = folder("failed", &["a.png", "b.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(4, 4));
        assert!(app.program.current_image().is_some());

        let _ = app.update(Message::Next);
        let _ = app.update(Message::MediaSelected(dir.join("b.png")));
        let _ = app.update(Message::MediaFailed(app.load_generation, "corrupt".into()));

        assert!(app.loading.is_none());
        assert!(
            app.program.current_image().is_none(),
            "a.png is still described while its pixels are gone and b.png is in the title"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_canvas_is_blank_white_detached_and_ready_to_draw() {
        let dir = folder("new-canvas", &["a.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(4, 4));
        for msg in messages(app.update(Message::NewCanvas)) {
            let _ = app.update(msg);
        }
        let shown = app.program.current_image().unwrap();
        assert_eq!((shown.width, shown.height), CANVAS_SIZE);
        assert!(shown.pixels_snapshot().iter().all(|&p| p == 255));
        assert_eq!(app.gallery.current(), None, "a.png is not what is shown");
        assert_eq!(app.edit.selected_tool, Tool::Draw);
        assert_eq!((app.edit.pen.color, app.edit.pen.size), ([0.0; 3], 10.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_paste_during_a_load_is_not_replaced_when_the_load_finishes() {
        let dir = folder("paste", &["a.png", "b.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(4, 4));

        let _ = app.update(Message::MediaSelected(dir.join("b.png")));
        let stale = app.load_generation;
        let _ = app.update(Message::ClipboardLoaded(image(8, 8)));
        let _ = app.update(Message::MediaLoaded(stale, image(4, 4)));

        let shown = app.program.current_image().unwrap();
        assert_eq!(
            (shown.width, shown.height),
            (8, 8),
            "the paste was replaced"
        );
        assert_eq!(app.gallery.current(), None, "b.png is not what is shown");
        assert_eq!(app.suggested_export_name("png"), "export.png");

        let _ = app.update(Message::Next);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn next_after_a_paste_returns_to_the_folder() {
        let dir = folder("paste-next", &["a.png", "b.png"]);
        let mut app = app();
        open(&mut app, dir.join("a.png"), image(4, 4));
        let _ = app.update(Message::ClipboardLoaded(image(8, 8)));
        assert_eq!(app.gallery.next(), Some(&dir.join("b.png")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ui_scale_change_is_saved_with_the_next_settings_write() {
        let mut app = app();
        let _ = app.update(Message::UiScaleUp);
        assert!(app.config_dirty);
    }

    #[test]
    fn dismissing_a_toast_finds_it_by_identity_and_does_not_restart_its_fade() {
        let mut app = app();
        for text in ["first", "second", "third"] {
            let _ = app.update(Message::Notify(Notification::info(text)));
        }
        let second = app.notifications[1].id;
        let _ = app.update(Message::DismissNotification(app.notifications[0].id));
        app.notifications[0].dismissing_at = Some(Instant::now() - Duration::from_secs(5));
        let _ = app.update(Message::NotificationTick(Instant::now()));
        assert_eq!(app.notifications.len(), 2);

        let _ = app.update(Message::DismissNotification(second));
        let started = app.notifications[0]
            .dismissing_at
            .expect("second is fading");
        assert_eq!(
            app.notifications[1].dismissing_at, None,
            "third was untouched"
        );

        let _ = app.update(Message::DismissNotification(second));
        assert_eq!(app.notifications[0].dismissing_at, Some(started));
    }

    #[test]
    fn saving_preferences_keeps_state_the_panel_does_not_own() {
        let dir = folder("prefs", &["a.png"]);
        let mut app = app();
        app.config.remember_last = true;
        let _ = app.update(Message::ToggleCheckerboard);
        let _ = app.update(Message::TogglePreferences);
        open(&mut app, dir.join("a.png"), image(4, 4));

        let _ = app.update(Message::Preference(PreferenceMessage::ResetAll));
        let _ = app.update(Message::Preference(PreferenceMessage::Save));

        assert!(app.program.show_checkerboard);
        assert!(
            app.config.show_checkerboard,
            "the screen shows a checkerboard the saved config says is off"
        );
        assert_eq!(app.config.last_media, Some(dir.join("a.png")));
        assert!(
            !app.config.remember_last,
            "Reset all still resets preferences"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
