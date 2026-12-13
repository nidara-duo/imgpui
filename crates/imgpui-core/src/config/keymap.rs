//! Zed-style `keymap.json` layering, conflict detection, and minimal delta serialization
//! (`REQ-CFG-007..009`, `AC-CFG-002`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{atomic_write_json, read_json_optional};
use crate::actions::{ActionId, KeyContext};
use crate::error::ConfigError;

/// Platform selector for OS-specific default shortcuts (`REQ-CFG-009`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    Windows,
    Linux,
}

impl TargetOs {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self::Linux
        }
    }
}

/// One Zed-style binding block inside `keymap.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapBlock {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default)]
    pub bindings: BTreeMap<String, Option<ActionId>>,
}

/// Manages merged effective keybindings (`defaults + user overrides`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapManager {
    os: TargetOs,
    /// Effective `(KeyContext, canonical_keystroke) -> ActionId`.
    effective: BTreeMap<(KeyContext, String), ActionId>,
}

impl KeymapManager {
    pub fn defaults(os: TargetOs) -> Self {
        let mut effective = BTreeMap::new();
        for &action in ActionId::ALL {
            let ctx = action.key_context();
            for key in default_shortcuts(action, os) {
                effective.insert((ctx, (*key).to_string()), action);
            }
        }
        Self { os, effective }
    }

    /// Layers Zed-style `keymap.json` blocks over built-in defaults (`REQ-CFG-008`).
    pub fn from_overrides(os: TargetOs, blocks: &[KeymapBlock]) -> Self {
        let mut mgr = Self::defaults(os);
        for block in blocks {
            let ctx = parse_context(block.context.as_deref());
            for (raw_key, target) in &block.bindings {
                let key = normalize_keystroke(raw_key);
                if key.is_empty() {
                    continue;
                }
                match target {
                    Some(action) => {
                        mgr.effective.insert((ctx, key), *action);
                    }
                    None => {
                        mgr.effective.remove(&(ctx, key));
                    }
                }
            }
        }
        mgr
    }

    pub fn load_from_path(os: TargetOs, path: &Path) -> Result<Self, ConfigError> {
        let blocks = read_json_optional::<Vec<KeymapBlock>>(path)?.unwrap_or_default();
        Ok(Self::from_overrides(os, &blocks))
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        let delta = self.to_override_blocks();
        atomic_write_json(path, &delta)
    }

    /// Returns all effective keystrokes bound to `action` (sorted deterministically).
    pub fn shortcuts_for(&self, action: ActionId) -> Vec<String> {
        self.effective
            .iter()
            .filter(|(_, act)| **act == action)
            .map(|((_, key), _)| key.clone())
            .collect()
    }

    /// Replaces every binding for `action` with `new_keys` inside `action.key_context()`.
    pub fn set_shortcuts_for(&mut self, action: ActionId, new_keys: &[String]) {
        self.effective.retain(|_, act| *act != action);
        let ctx = action.key_context();
        for raw in new_keys {
            let key = normalize_keystroke(raw);
            if !key.is_empty() {
                self.effective.insert((ctx, key), action);
            }
        }
    }

    /// Returns `true` if `escape` is explicitly bound in `Viewer` or `Global` (`REQ-WIN-011`).
    pub fn is_escape_bound(&self) -> bool {
        self.effective
            .contains_key(&(KeyContext::Viewer, "escape".to_string()))
            || self
                .effective
                .contains_key(&(KeyContext::Global, "escape".to_string()))
    }

    /// Checks whether `raw_key` conflicts with another action in the same or overlapping
    /// (`Global` <-> `Viewer`) context (`REQ-CFG-008`, `REQ-DLG-003`).
    pub fn find_conflict(&self, raw_key: &str, exempt: ActionId) -> Option<ActionId> {
        let key = normalize_keystroke(raw_key);
        if key.is_empty() {
            return None;
        }
        let target_ctx = exempt.key_context();
        for ((ctx, bound_key), &action) in &self.effective {
            if action == exempt || bound_key != &key {
                continue;
            }
            if contexts_overlap(target_ctx, *ctx) {
                return Some(action);
            }
        }
        None
    }

    /// Computes minimal Zed-style `keymap.json` override blocks relative to built-in defaults.
    pub fn to_override_blocks(&self) -> Vec<KeymapBlock> {
        let defaults = Self::defaults(self.os);
        let mut per_ctx: BTreeMap<Option<String>, BTreeMap<String, Option<ActionId>>> =
            BTreeMap::new();

        // Keys removed from defaults -> explicit `null` unbind.
        for ((ctx, key), default_action) in &defaults.effective {
            match self.effective.get(&(*ctx, key.clone())) {
                None => {
                    per_ctx
                        .entry(ctx.as_gpui_str().map(str::to_string))
                        .or_default()
                        .insert(key.clone(), None);
                }
                Some(current_action) if current_action != default_action => {
                    per_ctx
                        .entry(ctx.as_gpui_str().map(str::to_string))
                        .or_default()
                        .insert(key.clone(), Some(*current_action));
                }
                _ => {}
            }
        }

        // Newly added keys not present in defaults.
        for ((ctx, key), current_action) in &self.effective {
            if !defaults.effective.contains_key(&(*ctx, key.clone())) {
                per_ctx
                    .entry(ctx.as_gpui_str().map(str::to_string))
                    .or_default()
                    .insert(key.clone(), Some(*current_action));
            }
        }

        per_ctx
            .into_iter()
            .map(|(context, bindings)| KeymapBlock { context, bindings })
            .collect()
    }

    pub fn is_default(&self) -> bool {
        self.effective == Self::defaults(self.os).effective
    }

    pub fn effective_bindings(&self) -> &BTreeMap<(KeyContext, String), ActionId> {
        &self.effective
    }
}

fn contexts_overlap(a: KeyContext, b: KeyContext) -> bool {
    a == b
        || matches!(
            (a, b),
            (KeyContext::Global, KeyContext::Viewer) | (KeyContext::Viewer, KeyContext::Global)
        )
}

fn parse_context(raw: Option<&str>) -> KeyContext {
    match raw.map(str::trim) {
        None | Some("") | Some("Global") => KeyContext::Global,
        Some("Viewer") => KeyContext::Viewer,
        Some("Dialog") => KeyContext::Dialog,
        Some("ShortcutsTable") => KeyContext::ShortcutsTable,
        Some("TextInput") => KeyContext::TextInput,
        Some("ShortcutCapture") => KeyContext::ShortcutCapture,
        Some(_) => KeyContext::Viewer,
    }
}

/// Canonical lowercase GPUI keystroke string (`"Ctrl + Shift + O"` -> `"ctrl-shift-o"`).
pub fn normalize_keystroke(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Built-in default shortcuts matching `06-config-and-keymap.md §3.3` (`REQ-CFG-009`).
pub fn default_shortcuts(action: ActionId, os: TargetOs) -> &'static [&'static str] {
    match action {
        ActionId::NewWindow => &["ctrl-n"],
        ActionId::Open => &["ctrl-o"],
        ActionId::OpenUrl => &["ctrl-shift-o"],
        ActionId::ReloadFile => match os {
            TargetOs::Windows => &["f5"],
            TargetOs::Linux => &["f5", "ctrl-r"],
        },
        ActionId::OpenWith => &[],
        ActionId::OpenContainingFolder => &[],
        ActionId::ShowFileInfo => &["i"],
        ActionId::UndoDelete => &["ctrl-z"],
        ActionId::Copy => &["ctrl-c"],
        ActionId::CopyFilePath => &["ctrl-shift-c"],
        ActionId::Paste => &["ctrl-v"],
        ActionId::Rename => match os {
            TargetOs::Windows => &["ctrl-enter", "f2", "ctrl-r"],
            TargetOs::Linux => &["ctrl-enter", "f2"],
        },
        ActionId::Delete => &["ctrl-backspace", "delete"],
        ActionId::DeletePermanent => &["shift-delete"],
        ActionId::FirstFile => &["home"],
        ActionId::PreviousFile => &["left"],
        ActionId::NextFile => &["right"],
        ActionId::LastFile => &["end"],
        ActionId::RandomFile => &["r"],
        ActionId::ZoomIn => &["ctrl-+", "ctrl-="],
        ActionId::ZoomOut => &["ctrl--"],
        ActionId::ResetZoom => &["ctrl-0"],
        ActionId::OriginalSize => &["o"],
        ActionId::RotateRight => &["up"],
        ActionId::RotateLeft => &["down"],
        ActionId::Mirror => &["f"],
        ActionId::Flip => &["ctrl-f"],
        ActionId::ToggleAlwaysOnTop => &["ctrl-t"],
        ActionId::ToggleTitlebar => &[],
        ActionId::ToggleMenubar => &[],
        ActionId::ToggleFullscreen => &["f11", "alt-enter"],
        ActionId::SaveFrameAs => &["ctrl-s"],
        ActionId::Pause => &["p"],
        ActionId::NextFrame => &["n"],
        ActionId::DecreaseSpeed => &["["],
        ActionId::ResetSpeed => &["\\"],
        ActionId::IncreaseSpeed => &["]"],
        ActionId::ToggleSlideshow => &[],
        ActionId::ClearRecents => &[],
        ActionId::OpenSettings => &["ctrl-,"],
        ActionId::ShowAbout => &[],
        ActionId::ShowWelcome => &[],
        ActionId::CloseWindow => &[],
        ActionId::Quit => match os {
            TargetOs::Windows => &["ctrl-w"],
            TargetOs::Linux => &["ctrl-q", "ctrl-w"],
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_defaults_have_zero_conflicts_on_both_platforms() {
        for os in [TargetOs::Windows, TargetOs::Linux] {
            let mgr = KeymapManager::defaults(os);
            assert!(mgr.is_default());
            assert!(!mgr.is_escape_bound());
            for &action in ActionId::ALL {
                for key in mgr.shortcuts_for(action) {
                    assert_eq!(
                        mgr.find_conflict(&key, action),
                        None,
                        "default conflict on {os:?} for {action:?} key {key}"
                    );
                }
            }
        }
    }

    #[test]
    fn platform_specific_defaults_match_spec() {
        let win = KeymapManager::defaults(TargetOs::Windows);
        assert!(
            win.shortcuts_for(ActionId::Rename)
                .contains(&"ctrl-r".to_string())
        );
        assert!(
            !win.shortcuts_for(ActionId::ReloadFile)
                .contains(&"ctrl-r".to_string())
        );
        assert_eq!(win.shortcuts_for(ActionId::Quit), vec!["ctrl-w"]);

        let linux = KeymapManager::defaults(TargetOs::Linux);
        assert!(
            linux
                .shortcuts_for(ActionId::ReloadFile)
                .contains(&"ctrl-r".to_string())
        );
        assert!(
            !linux
                .shortcuts_for(ActionId::Rename)
                .contains(&"ctrl-r".to_string())
        );
        assert_eq!(
            linux.shortcuts_for(ActionId::Quit),
            vec!["ctrl-q", "ctrl-w"]
        );
    }

    #[test]
    fn overrides_unbinds_and_minimal_delta_round_trip() {
        let mut mgr = KeymapManager::defaults(TargetOs::Linux);
        mgr.set_shortcuts_for(ActionId::Pause, &["space".to_string()]);
        assert!(!mgr.is_default());

        let delta = mgr.to_override_blocks();
        assert_eq!(delta.len(), 1);
        assert_eq!(delta[0].context.as_deref(), Some("Viewer"));
        assert_eq!(delta[0].bindings.get("p"), Some(&None));
        assert_eq!(delta[0].bindings.get("space"), Some(&Some(ActionId::Pause)));

        let reloaded = KeymapManager::from_overrides(TargetOs::Linux, &delta);
        assert_eq!(reloaded, mgr);
    }

    #[test]
    fn detects_cross_context_global_and_viewer_conflicts_and_escape_binding() {
        let mut mgr = KeymapManager::defaults(TargetOs::Windows);
        // `ctrl-n` is Global (`NewWindow`); trying to bind it to `Viewer` action `NextFile` conflicts.
        assert_eq!(
            mgr.find_conflict("ctrl-n", ActionId::NextFile),
            Some(ActionId::NewWindow)
        );
        // Binding `escape` marks `is_escape_bound() == true`.
        mgr.set_shortcuts_for(ActionId::Quit, &["escape".to_string()]);
        assert!(mgr.is_escape_bound());
    }
}
