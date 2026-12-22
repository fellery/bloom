//! Putting Bloom on the machine and taking it off again, for the current user.
//!
//! An install writes the files into one folder, then registers it:
//! - Apps & features: the Uninstall key, with the options chosen, so an update
//!   can repeat them.
//! - "Open with": a ProgID for images and one for videos, listed under each
//!   extension's OpenWithProgids, and the Capabilities key that Default Apps
//!   reads. No extension's default is changed. Windows only lets the user pick
//!   the default viewer, in Settings.
//! - App Paths, so Win+R "bloom" works without touching PATH.
//! - Optional: Start menu and desktop shortcuts, and the user's PATH.
//!
//! The folder keeps a list of the files it installed. An update removes the
//! ones the new version no longer ships, and uninstall removes exactly those,
//! never the whole folder, which may be one the user picked and shares.
//!
//! .ts is left out of the registration. It is MPEG transport stream to Bloom,
//! but far more often a TypeScript file, and Bloom has no business in that
//! extension's "Open with" list.

use std::fs;
use std::path::{Path, PathBuf};

use super::payload;
use super::reg::Hive;
use super::{APP_NAME, EXE, PUBLISHER, UNINSTALLER};
use crate::formats::{SUPPORTED, is_video};

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Bloom";
const APP_KEY: &str = r"Software\Bloom";
const CAPABILITIES: &str = r"Software\Bloom\Capabilities";
const REGISTERED_APPS: &str = r"Software\RegisteredApplications";
const APP_PATHS: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\bloom.exe";
const APPLICATIONS: &str = r"Software\Classes\Applications\bloom.exe";
const ENVIRONMENT: &str = "Environment";
const PROG_IMAGE: &str = "Bloom.Image";
const PROG_VIDEO: &str = "Bloom.Video";
const MANIFEST: &str = "install-files.txt";
const SHORTCUT: &str = "Bloom.lnk";
const DESCRIPTION: &str = "A hardware accelerated media viewer";

/// Where an install writes outside its own folder. `user()` is the real
/// thing; the tests point every part of it somewhere disposable.
pub struct Places {
    pub hive: Hive,
    pub start_menu: PathBuf,
    pub desktop: PathBuf,
    pub notify: bool,
}

impl Places {
    pub fn user() -> Result<Self, String> {
        let start_menu = dirs::data_dir()
            .ok_or("could not find the Start menu folder")?
            .join(r"Microsoft\Windows\Start Menu\Programs");
        let desktop = dirs::desktop_dir().ok_or("could not find the desktop folder")?;
        Ok(Self {
            hive: Hive::user(),
            start_menu,
            desktop,
            notify: true,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub dir: PathBuf,
    pub start_menu: bool,
    pub desktop: bool,
    pub path: bool,
}

impl Options {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            start_menu: true,
            desktop: false,
            path: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub options: Options,
    pub version: String,
}

pub fn default_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Programs")
        .join(APP_NAME)
}

pub fn installed(places: &Places) -> Option<Installed> {
    let key = places.hive.open(UNINSTALL_KEY)?;
    let dir = PathBuf::from(key.get_str("InstallLocation")?.0);
    let flag = |name| key.get_dword(name).unwrap_or(0) != 0;
    Some(Installed {
        options: Options {
            dir,
            start_menu: flag("BloomStartMenu"),
            desktop: flag("BloomDesktop"),
            path: flag("BloomPath"),
        },
        version: key
            .get_str("DisplayVersion")
            .map(|v| v.0)
            .unwrap_or_default(),
    })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        p.to_string_lossy().trim_end_matches('\\').to_lowercase()
    };
    norm(a) == norm(b)
}

/// The install this program runs from, if it was started from one.
pub fn running_install(places: &Places) -> Option<Installed> {
    let exe = std::env::current_exe().ok()?;
    let installed = installed(places)?;
    same_dir(exe.parent()?, &installed.options.dir).then_some(installed)
}

fn extensions() -> impl Iterator<Item = &'static str> {
    SUPPORTED.iter().copied().filter(|&e| e != "ts")
}

fn prog_id(ext: &str) -> &'static str {
    if is_video(ext) {
        PROG_VIDEO
    } else {
        PROG_IMAGE
    }
}

fn read_manifest(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join(MANIFEST))
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn write_file(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut fresh = target.as_os_str().to_owned();
    fresh.push(".new");
    let fresh = PathBuf::from(fresh);
    fs::write(&fresh, bytes).map_err(|e| format!("{}: {e}", fresh.display()))?;
    payload::remove_or_set_aside(target)
        .and_then(|()| fs::rename(&fresh, target))
        .map_err(|e| format!("{}: {e}", target.display()))
}

/// Installs or updates. `stub` is the setup program without its payload,
/// which becomes uninstall.exe. `progress` runs from 0 to 1.
pub fn install(
    places: &Places,
    opts: &Options,
    archive: &[u8],
    stub: &[u8],
    version: &str,
    progress: &mut dyn FnMut(f32),
) -> Result<(), String> {
    let dir = &opts.dir;
    if let Some(previous) = installed(places)
        && !same_dir(&previous.options.dir, dir)
    {
        remove_files(&previous.options.dir)?;
    }
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    payload::sweep_old(dir);
    let stale = read_manifest(dir);

    let mut names = payload::extract(archive, dir, &mut |p| progress(p * 0.9))?;
    write_file(&dir.join(UNINSTALLER), stub)?;
    names.push(UNINSTALLER.to_owned());
    for name in stale.iter().filter(|n| !names.contains(n)) {
        let _ = payload::remove_or_set_aside(&dir.join(name));
    }
    let mut manifest = names.join("\n");
    manifest.push('\n');
    fs::write(dir.join(MANIFEST), manifest).map_err(|e| e.to_string())?;

    let size_kb = names
        .iter()
        .filter_map(|n| fs::metadata(dir.join(n)).ok())
        .map(|m| m.len())
        .sum::<u64>()
        / 1024;
    register(places, opts, version, size_kb)?;
    progress(0.95);

    let exe = dir.join(EXE);
    shortcut(&places.start_menu.join(SHORTCUT), &exe, opts.start_menu)?;
    shortcut(&places.desktop.join(SHORTCUT), &exe, opts.desktop)?;
    set_path(places, dir, opts.path)?;
    if places.notify {
        notify_associations();
    }
    progress(1.0);
    Ok(())
}

fn register(places: &Places, opts: &Options, version: &str, size_kb: u64) -> Result<(), String> {
    let hive = &places.hive;
    let exe = opts.dir.join(EXE).display().to_string();
    let icon = format!("\"{exe}\",0");
    let command = format!("\"{exe}\" \"%1\"");

    for (id, kind) in [(PROG_IMAGE, "image"), (PROG_VIDEO, "video")] {
        let name = format!("{APP_NAME} {kind}");
        let key = hive.create(&format!(r"Software\Classes\{id}"))?;
        key.set_str("", &name)?;
        key.set_str("FriendlyTypeName", &name)?;
        hive.create(&format!(r"Software\Classes\{id}\DefaultIcon"))?
            .set_str("", &icon)?;
        hive.create(&format!(r"Software\Classes\{id}\shell\open\command"))?
            .set_str("", &command)?;
    }

    let caps = hive.create(CAPABILITIES)?;
    caps.set_str("ApplicationName", APP_NAME)?;
    caps.set_str("ApplicationDescription", DESCRIPTION)?;
    caps.set_str("ApplicationIcon", &icon)?;
    let assoc = hive.create(&format!(r"{CAPABILITIES}\FileAssociations"))?;
    hive.create(APPLICATIONS)?
        .set_str("FriendlyAppName", APP_NAME)?;
    hive.create(&format!(r"{APPLICATIONS}\shell\open\command"))?
        .set_str("", &command)?;
    let supported = hive.create(&format!(r"{APPLICATIONS}\SupportedTypes"))?;
    for ext in extensions() {
        let dotted = format!(".{ext}");
        assoc.set_str(&dotted, prog_id(ext))?;
        supported.set_str(&dotted, "")?;
        hive.create(&format!(r"Software\Classes\{dotted}\OpenWithProgids"))?
            .set_str(prog_id(ext), "")?;
    }
    hive.create(REGISTERED_APPS)?
        .set_str(APP_NAME, CAPABILITIES)?;

    let paths = hive.create(APP_PATHS)?;
    paths.set_str("", &exe)?;
    paths.set_str("Path", &opts.dir.display().to_string())?;

    let uninstaller = opts.dir.join(UNINSTALLER).display().to_string();
    let key = hive.create(UNINSTALL_KEY)?;
    key.set_str("DisplayName", APP_NAME)?;
    key.set_str("DisplayVersion", version)?;
    key.set_str("Publisher", PUBLISHER)?;
    key.set_str("DisplayIcon", &icon)?;
    key.set_str("InstallLocation", &opts.dir.display().to_string())?;
    key.set_str("UninstallString", &format!("\"{uninstaller}\" --uninstall"))?;
    key.set_str(
        "QuietUninstallString",
        &format!("\"{uninstaller}\" --uninstall --quiet"),
    )?;
    key.set_str(
        "URLInfoAbout",
        &format!("https://github.com/{}", super::REPO),
    )?;
    key.set_str(
        "HelpLink",
        &format!("https://github.com/{}/issues", super::REPO),
    )?;
    key.set_dword("NoModify", 1)?;
    key.set_dword("NoRepair", 1)?;
    key.set_dword("EstimatedSize", size_kb.min(u64::from(u32::MAX)) as u32)?;
    key.set_dword("BloomStartMenu", opts.start_menu.into())?;
    key.set_dword("BloomDesktop", opts.desktop.into())?;
    key.set_dword("BloomPath", opts.path.into())?;
    Ok(())
}

fn unregister(places: &Places) {
    let hive = &places.hive;
    for ext in extensions() {
        let owp = format!(r"Software\Classes\.{ext}\OpenWithProgids");
        if let Some(key) = hive.open(&owp) {
            let _ = key.delete_value(prog_id(ext));
        }
        hive.remove_if_empty(&owp);
        hive.remove_if_empty(&format!(r"Software\Classes\.{ext}"));
    }
    for id in [PROG_IMAGE, PROG_VIDEO] {
        hive.delete_tree(&format!(r"Software\Classes\{id}"));
    }
    hive.delete_tree(APPLICATIONS);
    hive.delete_tree(CAPABILITIES);
    hive.remove_if_empty(APP_KEY);
    if let Some(key) = hive.open(REGISTERED_APPS) {
        let _ = key.delete_value(APP_NAME);
    }
    hive.delete_tree(APP_PATHS);
    hive.delete_tree(UNINSTALL_KEY);
}

fn shortcut(lnk: &Path, exe: &Path, wanted: bool) -> Result<(), String> {
    if !wanted {
        return match fs::remove_file(lnk) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", lnk.display()))
            }
            _ => Ok(()),
        };
    }
    if let Some(parent) = lnk.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut link = mslnk::ShellLink::new(exe).map_err(|e| format!("shortcut: {e}"))?;
    link.set_name(Some(DESCRIPTION.to_owned()));
    link.set_working_dir(exe.parent().map(|d| d.display().to_string()));
    link.set_icon_location(Some(exe.display().to_string()));
    link.create_lnk(lnk)
        .map_err(|e| format!("{}: {e}", lnk.display()))
}

/// The user's PATH with dir added or taken out. Entries are compared without
/// case or a trailing backslash, the way Windows resolves them, and empty
/// entries left by earlier edits are dropped.
pub fn path_with(existing: &str, dir: &str, add: bool) -> String {
    let norm = |s: &str| s.trim().trim_end_matches('\\').to_lowercase();
    let target = norm(dir);
    let mut parts: Vec<&str> = existing
        .split(';')
        .filter(|p| !p.trim().is_empty() && norm(p) != target)
        .collect();
    if add {
        parts.push(dir);
    }
    parts.join(";")
}

fn set_path(places: &Places, dir: &Path, add: bool) -> Result<(), String> {
    let dir = dir.display().to_string();
    let key = match places.hive.open(ENVIRONMENT) {
        Some(key) => key,
        None if add => places.hive.create(ENVIRONMENT)?,
        None => return Ok(()),
    };
    let (existing, expand) = key.get_str("Path").unwrap_or_default();
    let updated = path_with(&existing, &dir, add);
    if updated == existing {
        return Ok(());
    }
    if updated.is_empty() {
        key.delete_value("Path")?;
    } else if expand {
        key.set_expand_str("Path", &updated)?;
    } else {
        key.set_str("Path", &updated)?;
    }
    drop(key);
    if places.notify {
        broadcast_environment();
    }
    Ok(())
}

fn broadcast_environment() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    };
    let what = super::reg::wide(ENVIRONMENT);
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            what.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            2000,
            std::ptr::null_mut(),
        );
    }
}

fn notify_associations() {
    use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

/// Removes the installed files, then any folders the install left empty.
/// Fails before touching anything when bloom.exe is still running, so an
/// uninstall never stops halfway.
fn remove_files(dir: &Path) -> Result<(), String> {
    let exe = dir.join(EXE);
    if let Err(e) = fs::remove_file(&exe)
        && exe.exists()
    {
        return Err(format!(
            "Bloom is still running. Close every Bloom window and try again. ({e})"
        ));
    }
    let names = read_manifest(dir);
    for name in &names {
        let _ = payload::remove_or_set_aside(&dir.join(name));
    }
    let _ = fs::remove_file(dir.join(MANIFEST));
    payload::sweep_old(dir);
    let mut folders: Vec<PathBuf> = names
        .iter()
        .flat_map(|n| {
            dir.join(n)
                .ancestors()
                .skip(1)
                .map(Path::to_path_buf)
                .collect::<Vec<_>>()
        })
        .filter(|p| p.starts_with(dir))
        .collect();
    folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    folders.dedup();
    for folder in folders {
        let _ = fs::remove_dir(folder);
    }
    let _ = fs::remove_dir(dir);
    Ok(())
}

pub fn uninstall(places: &Places, remove_settings: bool) -> Result<(), String> {
    let Some(installed) = installed(places) else {
        return Err("Bloom is not installed.".into());
    };
    let opts = installed.options;
    remove_files(&opts.dir)?;
    unregister(places);
    let _ = shortcut(&places.start_menu.join(SHORTCUT), Path::new(""), false);
    let _ = shortcut(&places.desktop.join(SHORTCUT), Path::new(""), false);
    set_path(places, &opts.dir, false)?;
    if remove_settings {
        for dir in [dirs::config_dir(), dirs::data_local_dir()]
            .into_iter()
            .flatten()
        {
            let _ = fs::remove_dir_all(dir.join("bloom"));
        }
    }
    if places.notify {
        notify_associations();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bloom-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn places(name: &str) -> (Places, PathBuf) {
        let root = temp(name);
        let places = Places {
            hive: Hive::scratch(name),
            start_menu: root.join("start"),
            desktop: root.join("desktop"),
            notify: false,
        };
        (places, root)
    }

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let src = temp(&format!("src-{n}"));
        for (name, bytes) in files {
            let path = src.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let packed = payload::pack_dir(&src).unwrap();
        let _ = fs::remove_dir_all(src);
        packed
    }

    #[test]
    fn path_entries_are_added_once_and_removed_without_touching_others() {
        let dir = r"C:\Users\u\AppData\Local\Programs\Bloom";
        assert_eq!(path_with("", dir, true), dir);
        assert_eq!(
            path_with(
                r"C:\bin;;C:\Users\u\AppData\Local\Programs\bloom\",
                dir,
                true
            ),
            format!(r"C:\bin;{dir}")
        );
        assert_eq!(
            path_with(&format!(r"C:\bin;{dir};D:\x"), dir, false),
            r"C:\bin;D:\x"
        );
        assert_eq!(path_with(r"C:\bin", dir, false), r"C:\bin");
    }

    #[test]
    fn install_update_and_uninstall_leave_nothing_behind() {
        let (places, root) = places("cycle");
        let dir = root.join("Bloom");
        let mut opts = Options::new(dir.clone());
        opts.desktop = true;
        opts.path = true;

        let first = archive(&[("bloom.exe", b"v1"), ("avcodec-61.dll", b"codec")]);
        let mut last = 0.0;
        install(&places, &opts, &first, b"stub", "0.5.0", &mut |p| last = p).unwrap();
        assert_eq!(last, 1.0);
        assert_eq!(fs::read(dir.join("bloom.exe")).unwrap(), b"v1");
        assert_eq!(fs::read(dir.join("uninstall.exe")).unwrap(), b"stub");
        assert!(places.start_menu.join(SHORTCUT).exists());
        assert!(places.desktop.join(SHORTCUT).exists());

        let found = installed(&places).unwrap();
        assert_eq!(found.version, "0.5.0");
        assert_eq!(found.options, opts);
        let hive = &places.hive;
        let png = hive.open(r"Software\Classes\.png\OpenWithProgids").unwrap();
        assert_eq!(png.get_str(PROG_IMAGE), Some((String::new(), false)));
        assert!(hive.open(r"Software\Classes\.ts\OpenWithProgids").is_none());
        let command = hive
            .open(&format!(
                r"Software\Classes\{PROG_IMAGE}\shell\open\command"
            ))
            .unwrap()
            .get_str("")
            .unwrap()
            .0;
        assert_eq!(command, format!("\"{}\" \"%1\"", dir.join(EXE).display()));
        let path = hive.open(ENVIRONMENT).unwrap().get_str("Path").unwrap().0;
        assert_eq!(path, dir.display().to_string());

        // An update that drops a DLL and the desktop shortcut.
        opts.desktop = false;
        let second = archive(&[("bloom.exe", b"v2"), ("avcodec-62.dll", b"codec")]);
        install(&places, &opts, &second, b"stub2", "0.6.0", &mut |_| {}).unwrap();
        assert_eq!(fs::read(dir.join("bloom.exe")).unwrap(), b"v2");
        assert!(!dir.join("avcodec-61.dll").exists(), "stale file removed");
        assert!(dir.join("avcodec-62.dll").exists());
        assert!(!places.desktop.join(SHORTCUT).exists());
        assert_eq!(installed(&places).unwrap().version, "0.6.0");

        // Someone else's file in the folder survives uninstall, and so does
        // another program's value on a shared extension key.
        fs::write(dir.join("notes.txt"), b"mine").unwrap();
        hive.create(r"Software\Classes\.jpg")
            .unwrap()
            .set_str("", "OtherApp.Jpeg")
            .unwrap();

        uninstall(&places, false).unwrap();
        assert!(installed(&places).is_none());
        assert!(!dir.join("bloom.exe").exists());
        assert!(!dir.join("uninstall.exe").exists());
        assert!(!dir.join(MANIFEST).exists());
        assert_eq!(fs::read(dir.join("notes.txt")).unwrap(), b"mine");
        assert!(!places.start_menu.join(SHORTCUT).exists());
        assert_eq!(
            hive.open(r"Software\Classes\.jpg").unwrap().get_str(""),
            Some(("OtherApp.Jpeg".into(), false))
        );
        assert_eq!(
            hive.values_under(""),
            [r"Software\Classes\.jpg\"],
            "only the other program's value is left"
        );
        hive.delete_tree("");
        Hive::user().remove_if_empty("Software\\BloomSetupTest");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn uninstall_refuses_while_bloom_is_running_and_changes_nothing() {
        let (places, root) = places("running");
        let dir = root.join("Bloom");
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let ping = fs::read(Path::new(&system).join(r"System32\PING.EXE")).unwrap();
        let files = archive(&[("bloom.exe", &ping)]);
        install(
            &places,
            &Options::new(dir.clone()),
            &files,
            b"stub",
            "0.5.0",
            &mut |_| {},
        )
        .unwrap();
        let mut child = std::process::Command::new(dir.join(EXE))
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let refused = uninstall(&places, false);
        let _ = child.kill();
        let _ = child.wait();
        assert!(refused.unwrap_err().contains("still running"));
        assert!(installed(&places).is_some());
        assert!(dir.join("uninstall.exe").exists());
        uninstall(&places, false).unwrap();
        assert!(!dir.exists());
        places.hive.delete_tree("");
        Hive::user().remove_if_empty("Software\\BloomSetupTest");
        let _ = fs::remove_dir_all(root);
    }
}
