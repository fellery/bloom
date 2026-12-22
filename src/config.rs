//! User settings and their on-disk form.
//!
//! Config is what the app runs on; ConfigFile is what gets serialized. They
//! are separate types with conversions between them so the file format can
//! carry optional and versioned fields without the runtime type growing
//! Options for values that always have a resolved default.
//!
//! Every field has a default, and a value that does not parse is dropped on
//! its own rather than failing the whole file: one typo used to reset every
//! setting, and the next exit saved those defaults over the user's file. A
//! file that needed either fallback is copied to config.toml.bak first, and
//! load_warning tells the user. Saves write a temp file and rename it, so a
//! crash mid-write cannot leave a truncated config.
//!
//! The preferences panel owns only the fields apply_preferences copies. Saving
//! it used to replace the whole Config, which reverted state that changed while
//! the panel was open (last_media) and left the checkerboard and volume on
//! screen out of step with what was saved.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use iced::Theme;
use serde::{Deserialize, Serialize};

use crate::keybinds::{Keymap, KeymapFile};
use crate::styles;

pub const UI_SCALE_MIN: f32 = 0.5;
pub const UI_SCALE_MAX: f32 = 3.0;
pub const UI_SCALE_STEP: f32 = 0.1;
pub const UI_SCALE_DEFAULT: f32 = 1.0;

pub const PIXEL_PREVIEW_SIZE_DEFAULT: u32 = 15;
pub const PIXEL_PREVIEW_SIZE_OPTIONS: &[u32] = &[3, 5, 7, 9, 11, 13, 15];

pub const VOLUME_MAX: f32 = 2.0;
pub const VOLUME_DEFAULT: f32 = 1.0;

static ALL_THEMES: LazyLock<Vec<Theme>> = LazyLock::new(|| {
    vec![
        styles::bloom_dark(),
        styles::bloom_light(),
        Theme::Light,
        Theme::Dark,
        Theme::Dracula,
        Theme::Nord,
        Theme::SolarizedLight,
        Theme::SolarizedDark,
        Theme::GruvboxLight,
        Theme::GruvboxDark,
        Theme::CatppuccinLatte,
        Theme::CatppuccinFrappe,
        Theme::CatppuccinMacchiato,
        Theme::CatppuccinMocha,
        Theme::TokyoNight,
        Theme::TokyoNightStorm,
        Theme::TokyoNightLight,
        Theme::KanagawaWave,
        Theme::KanagawaDragon,
        Theme::KanagawaLotus,
        Theme::Moonfly,
        Theme::Nightfly,
        Theme::Oxocarbon,
        Theme::Ferra,
    ]
});

pub fn all_themes() -> &'static [Theme] {
    &ALL_THEMES
}

#[derive(Debug, Clone)]
pub struct Config {
    pub theme: Theme,
    pub show_info: bool,
    pub show_edit: bool,
    pub show_bottom_bar: bool,
    pub show_checkerboard: bool,
    pub show_pixel_grid: bool,
    pub rounded: bool,
    pub decorations: bool,
    pub always_on_top: bool,
    pub autoplay: bool,
    pub loop_animations: bool,
    pub loop_video: bool,
    pub remember_last: bool,
    pub last_media: Option<PathBuf>,
    pub mipmap_zoom_out: bool,
    pub smooth_zoom_in: bool,
    pub fit_enlarges: bool,
    pub keymap: Keymap,
    pub info_collapsed: HashSet<String>,
    pub ui_scale: f32,
    pub pixel_preview_size: u32,
    pub volume: f32,
    pub muted: bool,
    pub check_updates: bool,
    pub last_update_check: u64,
    pub load_warning: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: styles::bloom_dark(),
            show_info: false,
            show_edit: false,
            show_bottom_bar: true,
            show_checkerboard: false,
            show_pixel_grid: false,
            rounded: false,
            decorations: true,
            always_on_top: false,
            autoplay: true,
            loop_animations: true,
            loop_video: false,
            remember_last: false,
            last_media: None,
            mipmap_zoom_out: true,
            smooth_zoom_in: false,
            fit_enlarges: false,
            keymap: Keymap::default(),
            info_collapsed: HashSet::new(),
            ui_scale: UI_SCALE_DEFAULT,
            pixel_preview_size: PIXEL_PREVIEW_SIZE_DEFAULT,
            volume: VOLUME_DEFAULT,
            muted: false,
            check_updates: true,
            last_update_check: 0,
            load_warning: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ConfigFile {
    #[serde(default = "default_theme")]
    theme: String,
    #[serde(default)]
    show_info: bool,
    #[serde(default)]
    show_edit: bool,
    #[serde(default = "default_true")]
    show_bottom_bar: bool,
    #[serde(default)]
    show_checkerboard: bool,
    #[serde(default)]
    show_pixel_grid: bool,
    #[serde(default)]
    rounded: bool,
    #[serde(default = "default_true")]
    decorations: bool,
    #[serde(default)]
    always_on_top: bool,
    #[serde(default = "default_true")]
    autoplay: bool,
    #[serde(default = "default_true")]
    loop_animations: bool,
    #[serde(default)]
    loop_video: bool,
    #[serde(default)]
    remember_last: bool,
    #[serde(default, alias = "last_image")]
    last_media: Option<PathBuf>,
    #[serde(default = "default_true")]
    mipmap_zoom_out: bool,
    #[serde(default)]
    smooth_zoom_in: bool,
    #[serde(default)]
    fit_enlarges: bool,
    #[serde(default)]
    keybinds: KeymapFile,
    #[serde(default)]
    info_collapsed: Vec<String>,
    #[serde(default = "default_scale")]
    ui_scale: f32,
    #[serde(default = "default_preview_size")]
    pixel_preview_size: u32,
    #[serde(default = "default_volume")]
    volume: f32,
    #[serde(default)]
    muted: bool,
    #[serde(default = "default_true")]
    check_updates: bool,
    #[serde(default)]
    last_update_check: u64,
}

fn default_theme() -> String {
    styles::bloom_dark().to_string()
}

fn default_true() -> bool {
    true
}

fn default_scale() -> f32 {
    UI_SCALE_DEFAULT
}

fn default_preview_size() -> u32 {
    PIXEL_PREVIEW_SIZE_DEFAULT
}

fn default_volume() -> f32 {
    VOLUME_DEFAULT
}

impl From<&Config> for ConfigFile {
    fn from(c: &Config) -> Self {
        let mut info_collapsed: Vec<String> = c.info_collapsed.iter().cloned().collect();
        info_collapsed.sort();
        Self {
            theme: c.theme.to_string(),
            show_info: c.show_info,
            show_edit: c.show_edit,
            show_bottom_bar: c.show_bottom_bar,
            show_checkerboard: c.show_checkerboard,
            show_pixel_grid: c.show_pixel_grid,
            rounded: c.rounded,
            decorations: c.decorations,
            always_on_top: c.always_on_top,
            autoplay: c.autoplay,
            loop_animations: c.loop_animations,
            loop_video: c.loop_video,
            remember_last: c.remember_last,
            last_media: c.last_media.clone(),
            mipmap_zoom_out: c.mipmap_zoom_out,
            smooth_zoom_in: c.smooth_zoom_in,
            fit_enlarges: c.fit_enlarges,
            keybinds: KeymapFile::from(&c.keymap),
            info_collapsed,
            ui_scale: c.ui_scale,
            pixel_preview_size: c.pixel_preview_size,
            volume: c.volume,
            muted: c.muted,
            check_updates: c.check_updates,
            last_update_check: c.last_update_check,
        }
    }
}

impl From<ConfigFile> for Config {
    fn from(f: ConfigFile) -> Self {
        let ui_scale = f.ui_scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX);
        let pixel_preview_size = if PIXEL_PREVIEW_SIZE_OPTIONS.contains(&f.pixel_preview_size) {
            f.pixel_preview_size
        } else {
            PIXEL_PREVIEW_SIZE_DEFAULT
        };
        Self {
            theme: theme_from_str(&f.theme),
            show_info: f.show_info,
            show_edit: f.show_edit,
            show_bottom_bar: f.show_bottom_bar,
            show_checkerboard: f.show_checkerboard,
            show_pixel_grid: f.show_pixel_grid,
            rounded: f.rounded,
            decorations: f.decorations,
            always_on_top: f.always_on_top,
            autoplay: f.autoplay,
            loop_animations: f.loop_animations,
            loop_video: f.loop_video,
            remember_last: f.remember_last,
            last_media: f.last_media,
            mipmap_zoom_out: f.mipmap_zoom_out,
            smooth_zoom_in: f.smooth_zoom_in,
            fit_enlarges: f.fit_enlarges,
            keymap: Keymap::from(f.keybinds),
            info_collapsed: f.info_collapsed.into_iter().collect(),
            ui_scale,
            pixel_preview_size,
            volume: f.volume.clamp(0.0, VOLUME_MAX),
            muted: f.muted,
            check_updates: f.check_updates,
            last_update_check: f.last_update_check,
            load_warning: None,
        }
    }
}

fn theme_from_str(s: &str) -> Theme {
    all_themes()
        .iter()
        .find(|t| t.to_string() == s)
        .cloned()
        .unwrap_or_else(styles::bloom_dark)
}

fn config_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    dirs::config_dir().map(|d| d.join("bloom").join("config.toml"))
}

fn parse_lenient(text: &str) -> Result<(ConfigFile, Vec<String>), String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut kept = toml::Table::new();
    let mut rejected = Vec::new();
    for (key, value) in table {
        kept.insert(key.clone(), value);
        if toml::Value::Table(kept.clone())
            .try_into::<ConfigFile>()
            .is_err()
        {
            kept.remove(&key);
            rejected.push(key);
        }
    }
    let file = toml::Value::Table(kept)
        .try_into::<ConfigFile>()
        .map_err(|e| e.to_string())?;
    Ok((file, rejected))
}

impl Config {
    pub fn apply_preferences(&mut self, from: &Config) {
        self.theme = from.theme.clone();
        self.rounded = from.rounded;
        self.decorations = from.decorations;
        self.always_on_top = from.always_on_top;
        self.ui_scale = from.ui_scale;
        self.autoplay = from.autoplay;
        self.loop_animations = from.loop_animations;
        self.loop_video = from.loop_video;
        self.remember_last = from.remember_last;
        self.mipmap_zoom_out = from.mipmap_zoom_out;
        self.smooth_zoom_in = from.smooth_zoom_in;
        self.fit_enlarges = from.fit_enlarges;
        self.show_pixel_grid = from.show_pixel_grid;
        self.pixel_preview_size = from.pixel_preview_size;
        self.keymap = from.keymap.clone();
        self.check_updates = from.check_updates;
    }

    pub fn load() -> Self {
        match config_path() {
            Some(path) => Self::load_from(&path),
            None => Self::default(),
        }
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let backup = path.with_extension("toml.bak");
        let keep_original = || std::fs::copy(path, &backup).is_ok();
        match parse_lenient(&text) {
            Ok((file, rejected)) if rejected.is_empty() => file.into(),
            Ok((file, rejected)) => {
                let kept = keep_original();
                Self {
                    load_warning: Some(format!(
                        "Ignored invalid settings: {}.{}",
                        rejected.join(", "),
                        if kept {
                            " The original file was kept as config.toml.bak."
                        } else {
                            ""
                        }
                    )),
                    ..file.into()
                }
            }
            Err(e) => {
                let kept = keep_original();
                Self {
                    load_warning: Some(format!(
                        "Settings could not be read, so defaults are in use ({}).{}",
                        e.lines().next().unwrap_or_default().trim(),
                        if kept {
                            " The original file was kept as config.toml.bak."
                        } else {
                            ""
                        }
                    )),
                    ..Self::default()
                }
            }
        }
    }

    pub fn save(&self) {
        match config_path() {
            Some(path) => self.save_to(&path),
            None => eprintln!("bloom: could not determine config directory"),
        }
    }

    pub fn save_to(&self, path: &Path) {
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            eprintln!("bloom: could not create config dir: {e}");
            return;
        }
        let text = match toml::to_string_pretty(&ConfigFile::from(self)) {
            Ok(text) => text,
            Err(e) => {
                eprintln!("bloom: failed to serialize config: {e}");
                return;
            }
        };
        let tmp = path.with_extension("toml.tmp");
        if let Err(e) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)) {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("bloom: failed to write config: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bloom-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn the_custom_themes_survive_a_save_and_load() {
        for theme in [styles::bloom_dark(), styles::bloom_light()] {
            let path = scratch("custom-theme", "");
            let config = Config {
                theme: theme.clone(),
                ..Config::default()
            };
            config.save_to(&path);
            assert_eq!(Config::load_from(&path).theme, theme);
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn a_missing_field_keeps_every_other_setting() {
        let path = scratch("missing", "theme = \"Nord\"\nshow_info = true\n");
        let config = Config::load_from(&path);
        assert_eq!(config.theme, Theme::Nord);
        assert!(config.show_info);
        assert!(!config.rounded);
        assert_eq!(config.load_warning, None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_bad_value_drops_only_that_setting_and_says_so() {
        let path = scratch(
            "bad-value",
            "theme = \"Nord\"\nshow_info = \"yes\"\nrounded = false\n",
        );
        let config = Config::load_from(&path);
        assert_eq!(config.theme, Theme::Nord);
        assert!(!config.rounded);
        assert!(!config.show_info);
        let warning = config.load_warning.expect("the user is told");
        assert!(warning.contains("show_info"), "{warning}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_unreadable_file_is_backed_up_before_it_can_be_overwritten() {
        let original = "theme = \"Nord\"\nshow_info = [\n";
        let path = scratch("broken", original);
        let config = Config::load_from(&path);
        assert_eq!(config.theme, styles::bloom_dark());
        assert!(config.load_warning.is_some());
        config.save_to(&path);
        let backup = path.with_extension("toml.bak");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn settings_survive_a_save_and_load() {
        let path = scratch("roundtrip", "");
        let config = Config {
            theme: Theme::Ferra,
            ui_scale: 1.3,
            muted: true,
            ..Config::default()
        };
        config.save_to(&path);
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.theme, Theme::Ferra);
        assert_eq!(loaded.ui_scale, 1.3);
        assert!(loaded.muted);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
