//! `settings.json` schema, clamping, `DraftSettings`, and hot-reload diff effects
//! (`REQ-CFG-003..006`, `REQ-DLG-002`, `AC-CFG-001`, `AC-CFG-005`, `AC-DLG-002`).

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{CURRENT_SCHEMA_VERSION, LoadedConfig, atomic_write_json, read_json_optional};
use crate::error::ConfigError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleBarMode {
    Basic,
    #[default]
    Minimal,
    Practical,
    Verbose,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowResizeMode {
    Never,
    #[default]
    WhenLaunching,
    WhenOpeningImages,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollBehavior {
    Zoom,
    #[default]
    Auto,
    Scroll,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitMode {
    #[default]
    FitWhole,
    FitHeight,
    FitWidth,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortMode {
    #[default]
    Name,
    DateModified,
    DateCreated,
    Size,
    Type,
    Random,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreloadMode {
    Disabled,
    #[default]
    Adjacent,
    Extended,
}

impl PreloadMode {
    pub fn neighbor_distance(self) -> usize {
        match self {
            Self::Disabled => 0,
            Self::Adjacent => 1,
            Self::Extended => 4,
        }
    }

    pub fn max_cache_bytes(self) -> usize {
        match self {
            Self::Disabled => 0,
            Self::Adjacent => 256 * 1024 * 1024,
            Self::Extended => 2048 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterDelete {
    MoveBack,
    DoNothing,
    #[default]
    MoveForward,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    pub bg_color_enabled: bool,
    pub bg_color: String,
    pub checkerboard_enabled: bool,
    pub checkerboard_size: u32,
    pub titlebar_mode: TitleBarMode,
    pub window_resize_mode: WindowResizeMode,
    pub min_window_resized_percentage: u8,
    pub max_window_resized_percentage: u8,
    pub hide_titlebar: bool,
    pub menubar_enabled: bool,
    pub fullscreen_details: bool,
    pub ctrl_drag_window: bool,
    pub osd_enabled: bool,
}

impl Default for WindowSettings {
    fn default() -> Self {
        Self {
            bg_color_enabled: true,
            bg_color: "#212121".to_string(),
            checkerboard_enabled: false,
            checkerboard_size: 12,
            titlebar_mode: TitleBarMode::Minimal,
            window_resize_mode: WindowResizeMode::WhenLaunching,
            min_window_resized_percentage: 20,
            max_window_resized_percentage: 70,
            hide_titlebar: false,
            menubar_enabled: false,
            fullscreen_details: false,
            ctrl_drag_window: false,
            osd_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageSettings {
    pub bilinear_filtering: bool,
    pub image_scaling: bool,
    pub scaling_above_window_size: bool,
    pub scale_factor: u16,
    pub scroll_behavior: ScrollBehavior,
    pub fractional_zoom: bool,
    pub cursor_zoom: bool,
    pub fit_mode: FitMode,
    pub past_actual_size: bool,
}

impl Default for ImageSettings {
    fn default() -> Self {
        Self {
            bilinear_filtering: true,
            image_scaling: true,
            scaling_above_window_size: true,
            scale_factor: 25,
            scroll_behavior: ScrollBehavior::Auto,
            fractional_zoom: false,
            cursor_zoom: true,
            fit_mode: FitMode::FitWhole,
            past_actual_size: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MiscSettings {
    /// Reserved no-op in v1 (`REQ-I18N-001`).
    pub language: String,
    pub sort_mode: SortMode,
    pub sort_descending: bool,
    pub preloading_mode: PreloadMode,
    pub loop_folders: bool,
    pub slideshow_reversed: bool,
    pub slideshow_timer_secs: f64,
    pub after_delete: AfterDelete,
    pub ask_delete: bool,
    pub allow_mime_content_detection: bool,
    pub save_recents: bool,
    pub update_notifications: bool,
    pub skip_hidden: bool,
}

impl Default for MiscSettings {
    fn default() -> Self {
        Self {
            language: "en".to_string(),
            sort_mode: SortMode::Name,
            sort_descending: false,
            preloading_mode: PreloadMode::Adjacent,
            loop_folders: true,
            slideshow_reversed: false,
            slideshow_timer_secs: 5.0,
            after_delete: AfterDelete::MoveForward,
            ask_delete: true,
            allow_mime_content_detection: false,
            save_recents: true,
            update_notifications: false,
            skip_hidden: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    pub window: WindowSettings,
    pub image: ImageSettings,
    pub misc: MiscSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            window: WindowSettings::default(),
            image: ImageSettings::default(),
            misc: MiscSettings::default(),
        }
    }
}

impl Settings {
    /// Enforces all numeric and hex-color constraints (`REQ-CFG-003`, `REQ-CFG-006`).
    pub fn normalize(&mut self) {
        self.window.checkerboard_size = self.window.checkerboard_size.clamp(4, 64);
        self.window.min_window_resized_percentage =
            self.window.min_window_resized_percentage.min(100);
        self.window.max_window_resized_percentage =
            self.window.max_window_resized_percentage.min(100);
        if self.window.min_window_resized_percentage > self.window.max_window_resized_percentage {
            self.window.max_window_resized_percentage = self.window.min_window_resized_percentage;
        }
        if !is_valid_hex_rgb(&self.window.bg_color) {
            self.window.bg_color = WindowSettings::default().bg_color;
        }

        self.image.scale_factor = self.image.scale_factor.clamp(1, 200);

        if !self.misc.slideshow_timer_secs.is_finite() {
            self.misc.slideshow_timer_secs = 5.0;
        } else {
            self.misc.slideshow_timer_secs = self.misc.slideshow_timer_secs.clamp(0.1, 999.9);
        }

        if self.misc.language.trim().is_empty() {
            self.misc.language = "en".to_string();
        }
    }

    pub fn load_from_path(path: &Path) -> Result<LoadedConfig<Self>, ConfigError> {
        let Some(mut loaded) = read_json_optional::<Self>(path)? else {
            return Ok(LoadedConfig {
                value: Self::default(),
                newer_schema_detected: false,
            });
        };

        let newer_schema_detected = loaded.schema_version > CURRENT_SCHEMA_VERSION;
        loaded.normalize();
        Ok(LoadedConfig {
            value: loaded,
            newer_schema_detected,
        })
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        let mut normalized = self.clone();
        normalized.schema_version = CURRENT_SCHEMA_VERSION;
        normalized.normalize();
        atomic_write_json(path, &normalized)
    }
}

/// Validates `#RRGGBB` hex colors.
pub fn is_valid_hex_rgb(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
}

/// Parses `#RRGGBB` into `(r, g, b)`.
pub fn parse_hex_rgb(s: &str) -> Option<(u8, u8, u8)> {
    if !is_valid_hex_rgb(s) {
        return None;
    }
    let r = u8::from_str_radix(&s[1..3], 16).ok()?;
    let g = u8::from_str_radix(&s[3..5], 16).ok()?;
    let b = u8::from_str_radix(&s[5..7], 16).ok()?;
    Some((r, g, b))
}

/// Deterministic side-effect flags produced when settings change (`REQ-CFG-004`, `AC-CFG-005`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SettingsEffects {
    pub repaint_and_titlebar: bool,
    pub sync_window_chrome: bool,
    pub reset_viewport_fit: bool,
    pub invalidate_scaled_textures: bool,
    pub rescan_folder: bool,
    pub resize_cache_and_preload: bool,
    pub update_slideshow: bool,
    pub clear_recents: bool,
}

/// Computes exact live side effects of transitioning from `old` to `new` (`REQ-CFG-004`).
pub fn diff_settings(old: &Settings, new: &Settings) -> SettingsEffects {
    let repaint_and_titlebar = old.window.bg_color_enabled != new.window.bg_color_enabled
        || old.window.bg_color != new.window.bg_color
        || old.window.checkerboard_enabled != new.window.checkerboard_enabled
        || old.window.checkerboard_size != new.window.checkerboard_size
        || old.window.osd_enabled != new.window.osd_enabled
        || old.window.titlebar_mode != new.window.titlebar_mode
        || old.window.fullscreen_details != new.window.fullscreen_details;

    let sync_window_chrome = old.window.hide_titlebar != new.window.hide_titlebar
        || old.window.menubar_enabled != new.window.menubar_enabled;

    let reset_viewport_fit = old.image.fit_mode != new.image.fit_mode
        || old.image.past_actual_size != new.image.past_actual_size;

    let invalidate_scaled_textures = old.image.bilinear_filtering != new.image.bilinear_filtering
        || old.image.image_scaling != new.image.image_scaling
        || old.image.scaling_above_window_size != new.image.scaling_above_window_size;

    let rescan_folder = old.misc.sort_mode != new.misc.sort_mode
        || old.misc.sort_descending != new.misc.sort_descending
        || old.misc.skip_hidden != new.misc.skip_hidden
        || old.misc.allow_mime_content_detection != new.misc.allow_mime_content_detection;

    let resize_cache_and_preload = old.misc.preloading_mode != new.misc.preloading_mode;

    let update_slideshow = old.misc.slideshow_reversed != new.misc.slideshow_reversed
        || (old.misc.slideshow_timer_secs - new.misc.slideshow_timer_secs).abs() > f64::EPSILON;

    let clear_recents = old.misc.save_recents && !new.misc.save_recents;

    SettingsEffects {
        repaint_and_titlebar,
        sync_window_chrome,
        reset_viewport_fit,
        invalidate_scaled_textures,
        rescan_folder,
        resize_cache_and_preload,
        update_slideshow,
        clear_recents,
    }
}

/// Transient draft buffer for the Settings dialog (`REQ-DLG-002`, `AC-DLG-002`).
#[derive(Debug, Clone)]
pub struct DraftSettings {
    saved: Settings,
    draft: Settings,
    keymap_modified_from_saved: bool,
    keymap_modified_from_defaults: bool,
}

impl DraftSettings {
    pub fn new(saved: Settings, keymap_modified_from_defaults: bool) -> Self {
        Self {
            draft: saved.clone(),
            saved,
            keymap_modified_from_saved: false,
            keymap_modified_from_defaults,
        }
    }

    pub fn current(&self) -> &Settings {
        &self.draft
    }

    pub fn current_mut(&mut self) -> &mut Settings {
        &mut self.draft
    }

    pub fn set_keymap_dirty(&mut self, from_saved: bool, from_defaults: bool) {
        self.keymap_modified_from_saved = from_saved;
        self.keymap_modified_from_defaults = from_defaults;
    }

    /// Drives the **Apply** button enablement (`REQ-DLG-002`).
    pub fn is_modified_from_saved(&self) -> bool {
        self.draft != self.saved || self.keymap_modified_from_saved
    }

    /// Drives the **Restore Defaults** button enablement (`REQ-DLG-002`).
    pub fn is_modified_from_defaults(&self) -> bool {
        self.draft != Settings::default() || self.keymap_modified_from_defaults
    }

    /// Loads built-in defaults into the transient draft without saving.
    pub fn restore_defaults(&mut self) {
        self.draft = Settings::default();
        self.keymap_modified_from_defaults = false;
    }

    /// Marks current draft as committed (e.g., after clicking **Apply**).
    pub fn mark_committed(&mut self) {
        self.draft.normalize();
        self.saved = self.draft.clone();
        self.keymap_modified_from_saved = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn empty_json_loads_full_defaults_and_ignores_unknown_keys() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"unknown_future_key": 123}"#).unwrap();

        let loaded = Settings::load_from_path(&path).unwrap();
        assert!(!loaded.newer_schema_detected);
        assert_eq!(loaded.value, Settings::default());
    }

    #[test]
    fn out_of_range_values_and_invalid_color_are_clamped() {
        let mut s = Settings::default();
        s.window.checkerboard_size = 1;
        s.window.min_window_resized_percentage = 85;
        s.window.max_window_resized_percentage = 40;
        s.window.bg_color = "not-a-hex".to_string();
        s.image.scale_factor = 999;
        s.misc.slideshow_timer_secs = -5.0;

        s.normalize();

        assert_eq!(s.window.checkerboard_size, 4);
        assert_eq!(s.window.min_window_resized_percentage, 85);
        assert_eq!(s.window.max_window_resized_percentage, 85);
        assert_eq!(s.window.bg_color, "#212121");
        assert_eq!(s.image.scale_factor, 200);
        assert!((s.misc.slideshow_timer_secs - 0.1).abs() < 1e-9);
    }

    #[test]
    fn newer_schema_version_sets_downgrade_flag() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"schema_version": 99}"#).unwrap();

        let loaded = Settings::load_from_path(&path).unwrap();
        assert!(loaded.newer_schema_detected);
    }

    #[test]
    fn diff_settings_emits_exact_side_effects() {
        let old = Settings::default();
        let mut new = old.clone();
        assert_eq!(diff_settings(&old, &new), SettingsEffects::default());

        new.window.bg_color = "#000000".into();
        new.window.hide_titlebar = true;
        new.image.fit_mode = FitMode::FitWidth;
        new.image.bilinear_filtering = false;
        new.misc.sort_mode = SortMode::Size;
        new.misc.preloading_mode = PreloadMode::Extended;
        new.misc.slideshow_timer_secs = 2.5;
        new.misc.save_recents = false;

        let fx = diff_settings(&old, &new);
        assert!(fx.repaint_and_titlebar);
        assert!(fx.sync_window_chrome);
        assert!(fx.reset_viewport_fit);
        assert!(fx.invalidate_scaled_textures);
        assert!(fx.rescan_folder);
        assert!(fx.resize_cache_and_preload);
        assert!(fx.update_slideshow);
        assert!(fx.clear_recents);

        // Changing window_resize_mode alone must NOT jolt open windows.
        let mut resize_only = old.clone();
        resize_only.window.window_resize_mode = WindowResizeMode::Never;
        assert_eq!(
            diff_settings(&old, &resize_only),
            SettingsEffects::default()
        );
    }

    #[test]
    fn draft_settings_tracks_saved_and_defaults_dirty_state() {
        let mut draft = DraftSettings::new(Settings::default(), false);
        assert!(!draft.is_modified_from_saved());
        assert!(!draft.is_modified_from_defaults());

        draft.current_mut().window.osd_enabled = false;
        assert!(draft.is_modified_from_saved());
        assert!(draft.is_modified_from_defaults());

        draft.mark_committed();
        assert!(!draft.is_modified_from_saved());
        assert!(draft.is_modified_from_defaults());

        draft.restore_defaults();
        assert!(draft.is_modified_from_saved());
        assert!(!draft.is_modified_from_defaults());
    }
}
