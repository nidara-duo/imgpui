//! Ephemeral session state (`state.json`, `REQ-CFG-002`, `REQ-CFG-010`, `REQ-WIN-004`).

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{CURRENT_SCHEMA_VERSION, LoadedConfig, atomic_write_json, read_json_optional};
use crate::error::ConfigError;
use crate::file_ops::MAX_RECENTS;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub file_name: String,
    pub file_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppStateData {
    pub schema_version: u32,
    pub welcome_shown: bool,
    pub last_update_check_utc: i64,
    pub last_file_dialog_dir: Option<PathBuf>,
    pub options_active_tab: usize,
    pub main_window_geometry: Option<WindowGeometry>,
    pub options_window_geometry: Option<WindowGeometry>,
    pub recents: Vec<RecentEntry>,
}

impl Default for AppStateData {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            welcome_shown: false,
            last_update_check_utc: 0,
            last_file_dialog_dir: None,
            options_active_tab: 0,
            main_window_geometry: None,
            options_window_geometry: None,
            recents: Vec::new(),
        }
    }
}

/// Patch operation for `recents` during locked `state.json` read-merge-write (`REQ-CFG-010`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RecentsPatch {
    #[default]
    Unchanged,
    Clear,
    /// Prepend newly opened entries (most-recent first), deduplicate, and cap at `MAX_RECENTS`.
    Add(Vec<RecentEntry>),
    /// Remove only specific missing paths discovered during async `audit_recents_fs`.
    RemovePaths(Vec<PathBuf>),
}

/// Field-level patch applied under `state.json.lock` so concurrent processes never clobber
/// unrelated state keys (`REQ-CFG-002`, `REQ-CFG-010`, `AC-CFG-004`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatePatch {
    pub welcome_shown: bool,
    pub last_update_check_utc: Option<i64>,
    pub last_file_dialog_dir: Option<Option<PathBuf>>,
    pub options_active_tab: Option<usize>,
    pub main_window_geometry: Option<Option<WindowGeometry>>,
    pub options_window_geometry: Option<Option<WindowGeometry>>,
    pub recents: RecentsPatch,
}

impl AppStateData {
    pub fn load_from_path(path: &Path) -> Result<LoadedConfig<Self>, ConfigError> {
        let Some(loaded) = read_json_optional::<Self>(path)? else {
            return Ok(LoadedConfig {
                value: Self::default(),
                newer_schema_detected: false,
            });
        };
        let newer_schema_detected = loaded.schema_version > CURRENT_SCHEMA_VERSION;
        Ok(LoadedConfig {
            value: loaded,
            newer_schema_detected,
        })
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        let mut out = self.clone();
        out.schema_version = CURRENT_SCHEMA_VERSION;
        atomic_write_json(path, &out)
    }

    /// Applies `patch` to `self` according to `REQ-CFG-010` merge rules.
    pub fn apply_patch(&mut self, patch: &StatePatch) {
        self.welcome_shown |= patch.welcome_shown;

        if let Some(ts) = patch.last_update_check_utc {
            self.last_update_check_utc = self.last_update_check_utc.max(ts);
        }
        if let Some(ref dir) = patch.last_file_dialog_dir {
            self.last_file_dialog_dir = dir.clone();
        }
        if let Some(tab) = patch.options_active_tab {
            self.options_active_tab = tab;
        }
        if let Some(ref geom) = patch.main_window_geometry {
            self.main_window_geometry = geom.clone();
        }
        if let Some(ref geom) = patch.options_window_geometry {
            self.options_window_geometry = geom.clone();
        }

        match &patch.recents {
            RecentsPatch::Unchanged => {}
            RecentsPatch::Clear => {
                self.recents.clear();
            }
            RecentsPatch::Add(new_entries) => {
                let mut merged = Vec::with_capacity(new_entries.len() + self.recents.len());
                let mut seen = HashSet::new();
                for entry in new_entries.iter().chain(self.recents.iter()) {
                    if seen.insert(entry.file_path.clone()) {
                        merged.push(entry.clone());
                    }
                    if merged.len() >= MAX_RECENTS {
                        break;
                    }
                }
                self.recents = merged;
            }
            RecentsPatch::RemovePaths(missing) => {
                let drop_set: HashSet<&PathBuf> = missing.iter().collect();
                self.recents.retain(|e| !drop_set.contains(&e.file_path));
            }
        }
    }

    /// Performs locked read-merge-write of `state.json` using an advisory `state.json.lock`
    /// file (`REQ-CFG-002`, `REQ-CFG-010`, `AC-CFG-004`).
    pub fn merge_save(path: &Path, patch: &StatePatch) -> Result<Self, ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| ConfigError::Io {
                detail: e.to_string(),
            })?;
        }

        let lock_path = state_lock_path(path);
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| ConfigError::Io {
                detail: e.to_string(),
            })?;

        lock_file.lock().map_err(|e| ConfigError::Io {
            detail: e.to_string(),
        })?;

        let result = (|| {
            let mut state = match read_json_optional::<Self>(path) {
                Ok(Some(existing)) => existing,
                Ok(None) => Self::default(),
                Err(ConfigError::Parse { .. }) => Self::default(),
                Err(e) => return Err(e),
            };
            state.apply_patch(patch);
            state.schema_version = CURRENT_SCHEMA_VERSION;
            atomic_write_json(path, &state)?;
            Ok(state)
        })();

        let _ = lock_file.unlock();
        result
    }
}

fn state_lock_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;
    use tempfile::TempDir;

    #[test]
    fn ac_cfg_001_state_round_trip_supports_nullable_wayland_geometry_and_no_legacy_fields() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("state.json");

        let state = AppStateData {
            welcome_shown: true,
            last_update_check_utc: 1_700_000_000,
            last_file_dialog_dir: Some(PathBuf::from("/pics")),
            options_active_tab: 2,
            main_window_geometry: Some(WindowGeometry {
                x: None,
                y: None,
                width: 1024.0,
                height: 768.0,
                maximized: false,
            }),
            ..Default::default()
        };
        state.save_to_path(&path).unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("last_config_version"));

        let loaded = AppStateData::load_from_path(&path).unwrap();
        assert!(!loaded.newer_schema_detected);
        assert_eq!(loaded.value, state);
    }

    #[test]
    fn ac_cfg_004_concurrent_state_merge_save_preserves_distinct_writers_fields() {
        let dir = TempDir::new().unwrap();
        let path = Arc::new(dir.path().join("state.json"));

        // Writer A updates recents & welcome_shown; Writer B updates last_file_dialog_dir & geometry.
        let p_a = Arc::clone(&path);
        let t_a = thread::spawn(move || {
            for i in 0..5 {
                let patch = StatePatch {
                    welcome_shown: true,
                    recents: RecentsPatch::Add(vec![RecentEntry {
                        file_name: format!("pic_{i}.png"),
                        file_path: PathBuf::from(format!("/pics/pic_{i}.png")),
                    }]),
                    ..Default::default()
                };
                AppStateData::merge_save(&p_a, &patch).unwrap();
            }
        });

        let p_b = Arc::clone(&path);
        let t_b = thread::spawn(move || {
            for i in 0..5 {
                let patch = StatePatch {
                    last_update_check_utc: Some(100 + i),
                    last_file_dialog_dir: Some(Some(PathBuf::from("/dialogs/final"))),
                    main_window_geometry: Some(Some(WindowGeometry {
                        x: Some(50.0),
                        y: Some(60.0),
                        width: 1200.0,
                        height: 800.0,
                        maximized: false,
                    })),
                    ..Default::default()
                };
                AppStateData::merge_save(&p_b, &patch).unwrap();
            }
        });

        t_a.join().unwrap();
        t_b.join().unwrap();

        let final_state = AppStateData::load_from_path(&path).unwrap().value;
        assert!(final_state.welcome_shown);
        assert_eq!(final_state.last_update_check_utc, 104);
        assert_eq!(
            final_state.last_file_dialog_dir,
            Some(PathBuf::from("/dialogs/final"))
        );
        assert_eq!(
            final_state.main_window_geometry.as_ref().map(|g| g.width),
            Some(1200.0)
        );
        assert_eq!(final_state.recents.len(), 5);
        assert_eq!(final_state.recents[0].file_name, "pic_4.png");

        // Zero leftover .tmp files.
        let leftover_tmps = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("tmp"))
            .count();
        assert_eq!(leftover_tmps, 0);
    }
}
