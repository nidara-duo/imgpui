//! Parent-directory hot-reload watcher for `settings.json` and `keymap.json`
//! (`REQ-CFG-004`, `AC-CFG-003`).
//!
//! Watches `config_dir` non-recursively and filters events by filename so atomic
//! temp-file rename (`inode` replacement) never breaks watching.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use notify::RecursiveMode;
use notify_debouncer_mini::{DebouncedEventKind, Debouncer, new_debouncer};
use parking_lot::Mutex;

use crate::error::ConfigError;

/// Which configuration file changed on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigChangeKind {
    Settings,
    Keymap,
}

impl ConfigChangeKind {
    fn from_path(path: &Path) -> Option<Self> {
        match path.file_name().and_then(|s| s.to_str()) {
            Some("settings.json") => Some(Self::Settings),
            Some("keymap.json") => Some(Self::Keymap),
            _ => None,
        }
    }
}

/// Watches `config_dir` for `settings.json` and `keymap.json` changes while suppressing
/// self-initiated writes via content-hash tracking.
pub struct ConfigWatcher {
    _debouncer: Debouncer<notify::RecommendedWatcher>,
    rx: Receiver<ConfigChangeKind>,
    self_write_hashes: Arc<Mutex<HashMap<ConfigChangeKind, u64>>>,
}

impl ConfigWatcher {
    /// Starts watching `config_dir` non-recursively with `debounce` (default `250 ms`).
    pub fn start(config_dir: &Path, debounce: Duration) -> Result<Self, ConfigError> {
        std::fs::create_dir_all(config_dir).map_err(|e| ConfigError::Io {
            detail: e.to_string(),
        })?;

        let (tx, rx) = mpsc::channel();
        let self_write_hashes: Arc<Mutex<HashMap<ConfigChangeKind, u64>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let hashes_for_cb = Arc::clone(&self_write_hashes);
        let dir_owned = config_dir.to_path_buf();

        let mut debouncer = new_debouncer(
            debounce,
            move |res: notify_debouncer_mini::DebounceEventResult| {
                let Ok(events) = res else {
                    return;
                };
                let mut emitted = Vec::new();
                for ev in events {
                    if ev.kind != DebouncedEventKind::Any {
                        continue;
                    }
                    if let Some(kind) = ConfigChangeKind::from_path(&ev.path)
                        && !emitted.contains(&kind)
                    {
                        let target_path = match kind {
                            ConfigChangeKind::Settings => dir_owned.join("settings.json"),
                            ConfigChangeKind::Keymap => dir_owned.join("keymap.json"),
                        };
                        if is_suppressed_self_write(&hashes_for_cb, kind, &target_path) {
                            continue;
                        }
                        emitted.push(kind);
                        let _ = tx.send(kind);
                    }
                }
            },
        )
        .map_err(|e| ConfigError::Io {
            detail: e.to_string(),
        })?;

        debouncer
            .watcher()
            .watch(config_dir, RecursiveMode::NonRecursive)
            .map_err(|e| ConfigError::Io {
                detail: e.to_string(),
            })?;

        Ok(Self {
            _debouncer: debouncer,
            rx,
            self_write_hashes,
        })
    }

    /// Records the exact bytes just written by `imgpui` itself so the watcher ignores the
    /// resulting filesystem echo.
    pub fn record_self_write(&self, kind: ConfigChangeKind, bytes: &[u8]) {
        self.self_write_hashes
            .lock()
            .insert(kind, hash_bytes(bytes));
    }

    pub fn receiver(&self) -> &Receiver<ConfigChangeKind> {
        &self.rx
    }
}

fn is_suppressed_self_write(
    hashes: &Mutex<HashMap<ConfigChangeKind, u64>>,
    kind: ConfigChangeKind,
    path: &Path,
) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let disk_hash = hash_bytes(&bytes);
    let mut map = hashes.lock();
    if map.get(&kind).copied() == Some(disk_hash) {
        map.remove(&kind);
        true
    } else {
        false
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

pub fn watch_targets(config_dir: &Path) -> (PathBuf, PathBuf) {
    (
        config_dir.join("settings.json"),
        config_dir.join("keymap.json"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Settings, atomic_write_json};
    use tempfile::TempDir;

    #[test]
    fn ac_cfg_003_parent_dir_watcher_survives_atomic_rename_inode_replacement() {
        let dir = TempDir::new().unwrap();
        let (settings_path, _keymap_path) = watch_targets(dir.path());

        // Initial file before watcher starts.
        let mut s = Settings::default();
        atomic_write_json(&settings_path, &s).unwrap();

        let watcher = ConfigWatcher::start(dir.path(), Duration::from_millis(50)).unwrap();

        // First atomic save (replaces inode via temp file + rename) -> triggers reload.
        s.window.osd_enabled = false;
        atomic_write_json(&settings_path, &s).unwrap();
        let ev1 = watcher
            .receiver()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        assert_eq!(ev1, ConfigChangeKind::Settings);

        // Second atomic save (replaces inode AGAIN) -> MUST STILL trigger reload!
        s.image.scale_factor = 40;
        atomic_write_json(&settings_path, &s).unwrap();
        let ev2 = watcher
            .receiver()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        assert_eq!(ev2, ConfigChangeKind::Settings);
    }
}
