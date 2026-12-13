//! Zed-style JSON configuration, keymap, and state persistence (`06-config-and-keymap.md`).

pub mod keymap;
pub mod settings;
pub mod state;
pub mod watcher;

pub use keymap::{KeymapBlock, KeymapManager, TargetOs};
pub use settings::{
    AfterDelete, DraftSettings, FitMode, ImageSettings, MiscSettings, PreloadMode, ScrollBehavior,
    Settings, SettingsEffects, SortMode, TitleBarMode, WindowResizeMode, WindowSettings,
    diff_settings,
};
pub use state::{AppStateData, RecentEntry, RecentsPatch, StatePatch, WindowGeometry};
pub use watcher::{ConfigChangeKind, ConfigWatcher};

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::BaseDirs;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::ConfigError;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Current JSON schema version across `settings.json` and `state.json` (`REQ-CFG-005`).
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Resolves the OS configuration directory via `BaseDirs::config_dir` (`REQ-CFG-001`):
/// - Windows: `%APPDATA%\imgpui`
/// - Linux: `$XDG_CONFIG_HOME/imgpui` (`~/.config/imgpui`)
pub fn default_config_dir() -> Option<PathBuf> {
    BaseDirs::new().map(|dirs| dirs.config_dir().join("imgpui"))
}

/// Result of loading a versioned JSON file (`REQ-CFG-005`).
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedConfig<T> {
    pub value: T,
    /// `true` if `schema_version > CURRENT_SCHEMA_VERSION` (downgrade: do not overwrite).
    pub newer_schema_detected: bool,
}

/// Atomically writes `value` as pretty-printed RFC 8259 JSON via `<file>.tmp` + rename (`REQ-CFG-002`).
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| ConfigError::Io {
            detail: e.to_string(),
        })?;
    }

    let json = serde_json::to_string_pretty(value).map_err(|e| ConfigError::Io {
        detail: e.to_string(),
    })?;

    let tmp_path = temp_path_for(path);
    {
        let mut file = File::create(&tmp_path).map_err(|e| ConfigError::Io {
            detail: e.to_string(),
        })?;
        file.write_all(json.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.sync_all())
            .map_err(|e| ConfigError::Io {
                detail: e.to_string(),
            })?;
    }

    // On Windows, `fs::rename` replaces existing destination on modern Rust / NTFS;
    // if replace fails due to target existing on an older FS, remove and retry cleanly.
    if let Err(first_err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp_path, path).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                ConfigError::Io {
                    detail: format!("{first_err}; retry failed: {e}"),
                }
            })?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(ConfigError::Io {
                detail: first_err.to_string(),
            });
        }
    }

    Ok(())
}

/// Reads and parses JSON from `path`. Missing files return `Ok(None)`.
pub fn read_json_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, ConfigError> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path).map_err(|e| ConfigError::Io {
        detail: e.to_string(),
    })?;
    let parsed = serde_json::from_str::<T>(&raw).map_err(|e| ConfigError::Parse {
        line: e.line(),
        col: e.column(),
    })?;
    Ok(Some(parsed))
}

fn temp_path_for(path: &Path) -> PathBuf {
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".{pid}.{seq}.tmp"));
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_config_dir_ends_with_imgpui_not_config_subdir() {
        if let Some(dir) = default_config_dir() {
            assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some("imgpui"));
        }
    }

    #[test]
    fn atomic_write_leaves_no_tmp_files_and_round_trips() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("settings.json");

        let mut settings = Settings::default();
        settings.window.checkerboard_enabled = true;
        settings.image.scale_factor = 40;

        atomic_write_json(&path, &settings).expect("write");

        let remaining_tmps: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("tmp"))
            .collect();
        assert!(
            remaining_tmps.is_empty(),
            ".tmp files must not remain after atomic write: {remaining_tmps:?}"
        );

        let loaded: Settings = read_json_optional(&path)
            .expect("read")
            .expect("must exist");
        assert_eq!(loaded, settings);
    }

    #[test]
    fn invalid_json_returns_line_and_column_without_modifying_file() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("settings.json");
        let broken = "{\n  \"window\": {\n    \"bg_color\": #broken\n  }\n}";
        fs::write(&path, broken).expect("write broken");

        let err = read_json_optional::<Settings>(&path).unwrap_err();
        match err {
            ConfigError::Parse { line, col } => {
                assert_eq!(line, 3);
                assert!(col >= 1);
            }
            other => panic!("expected Parse error, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }
}
