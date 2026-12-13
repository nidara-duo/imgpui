//! Action registry, enablement scope rules (`REQ-WIN-016`/`04 §5.1`),
//! key context hierarchy (`REQ-CFG-007`), and `Escape` priority resolver (`REQ-WIN-011`).

use serde::{Deserialize, Serialize};

/// Canonical action identifiers matching `keymap.json` (`imgpui::<Variant>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActionId {
    #[serde(rename = "imgpui::NewWindow")]
    NewWindow,
    #[serde(rename = "imgpui::Open")]
    Open,
    #[serde(rename = "imgpui::OpenUrl")]
    OpenUrl,
    #[serde(rename = "imgpui::ReloadFile")]
    ReloadFile,
    #[serde(rename = "imgpui::OpenWith")]
    OpenWith,
    #[serde(rename = "imgpui::OpenContainingFolder")]
    OpenContainingFolder,
    #[serde(rename = "imgpui::ShowFileInfo")]
    ShowFileInfo,
    #[serde(rename = "imgpui::UndoDelete")]
    UndoDelete,
    #[serde(rename = "imgpui::Copy")]
    Copy,
    #[serde(rename = "imgpui::CopyFilePath")]
    CopyFilePath,
    #[serde(rename = "imgpui::Paste")]
    Paste,
    #[serde(rename = "imgpui::Rename")]
    Rename,
    #[serde(rename = "imgpui::Delete")]
    Delete,
    #[serde(rename = "imgpui::DeletePermanent")]
    DeletePermanent,
    #[serde(rename = "imgpui::FirstFile")]
    FirstFile,
    #[serde(rename = "imgpui::PreviousFile")]
    PreviousFile,
    #[serde(rename = "imgpui::NextFile")]
    NextFile,
    #[serde(rename = "imgpui::LastFile")]
    LastFile,
    #[serde(rename = "imgpui::RandomFile")]
    RandomFile,
    #[serde(rename = "imgpui::ZoomIn")]
    ZoomIn,
    #[serde(rename = "imgpui::ZoomOut")]
    ZoomOut,
    #[serde(rename = "imgpui::ResetZoom")]
    ResetZoom,
    #[serde(rename = "imgpui::OriginalSize")]
    OriginalSize,
    #[serde(rename = "imgpui::RotateRight")]
    RotateRight,
    #[serde(rename = "imgpui::RotateLeft")]
    RotateLeft,
    #[serde(rename = "imgpui::Mirror")]
    Mirror,
    #[serde(rename = "imgpui::Flip")]
    Flip,
    #[serde(rename = "imgpui::ToggleAlwaysOnTop")]
    ToggleAlwaysOnTop,
    #[serde(rename = "imgpui::ToggleTitlebar")]
    ToggleTitlebar,
    #[serde(rename = "imgpui::ToggleMenubar")]
    ToggleMenubar,
    #[serde(rename = "imgpui::ToggleFullscreen")]
    ToggleFullscreen,
    #[serde(rename = "imgpui::SaveFrameAs")]
    SaveFrameAs,
    #[serde(rename = "imgpui::Pause")]
    Pause,
    #[serde(rename = "imgpui::NextFrame")]
    NextFrame,
    #[serde(rename = "imgpui::DecreaseSpeed")]
    DecreaseSpeed,
    #[serde(rename = "imgpui::ResetSpeed")]
    ResetSpeed,
    #[serde(rename = "imgpui::IncreaseSpeed")]
    IncreaseSpeed,
    #[serde(rename = "imgpui::ToggleSlideshow")]
    ToggleSlideshow,
    #[serde(rename = "imgpui::ClearRecents")]
    ClearRecents,
    #[serde(rename = "imgpui::OpenSettings")]
    OpenSettings,
    #[serde(rename = "imgpui::ShowAbout")]
    ShowAbout,
    #[serde(rename = "imgpui::ShowWelcome")]
    ShowWelcome,
    #[serde(rename = "imgpui::CloseWindow")]
    CloseWindow,
    #[serde(rename = "imgpui::Quit")]
    Quit,
}

impl ActionId {
    /// Ordered list of every action for the Shortcuts table and exhaustive tests.
    pub const ALL: &'static [ActionId] = &[
        Self::NewWindow,
        Self::Open,
        Self::OpenUrl,
        Self::ReloadFile,
        Self::OpenWith,
        Self::OpenContainingFolder,
        Self::ShowFileInfo,
        Self::UndoDelete,
        Self::Copy,
        Self::CopyFilePath,
        Self::Paste,
        Self::Rename,
        Self::Delete,
        Self::DeletePermanent,
        Self::FirstFile,
        Self::PreviousFile,
        Self::NextFile,
        Self::LastFile,
        Self::RandomFile,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ResetZoom,
        Self::OriginalSize,
        Self::RotateRight,
        Self::RotateLeft,
        Self::Mirror,
        Self::Flip,
        Self::ToggleAlwaysOnTop,
        Self::ToggleTitlebar,
        Self::ToggleMenubar,
        Self::ToggleFullscreen,
        Self::SaveFrameAs,
        Self::Pause,
        Self::NextFrame,
        Self::DecreaseSpeed,
        Self::ResetSpeed,
        Self::IncreaseSpeed,
        Self::ToggleSlideshow,
        Self::ClearRecents,
        Self::OpenSettings,
        Self::ShowAbout,
        Self::ShowWelcome,
        Self::CloseWindow,
        Self::Quit,
    ];

    pub fn scope(self) -> ActionScope {
        match self {
            Self::NewWindow
            | Self::Open
            | Self::OpenUrl
            | Self::Paste
            | Self::ToggleTitlebar
            | Self::ToggleMenubar
            | Self::ToggleFullscreen
            | Self::ClearRecents
            | Self::OpenSettings
            | Self::ShowAbout
            | Self::ShowWelcome
            | Self::CloseWindow
            | Self::Quit => ActionScope::Always,

            Self::Copy
            | Self::ShowFileInfo
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ResetZoom
            | Self::OriginalSize
            | Self::RotateRight
            | Self::RotateLeft
            | Self::Mirror
            | Self::Flip => ActionScope::NeedsImage,

            Self::OpenWith | Self::CopyFilePath => ActionScope::NeedsLocalPath,

            Self::ReloadFile
            | Self::OpenContainingFolder
            | Self::Rename
            | Self::Delete
            | Self::DeletePermanent => ActionScope::NeedsDiskFile,

            Self::SaveFrameAs
            | Self::Pause
            | Self::NextFrame
            | Self::DecreaseSpeed
            | Self::ResetSpeed
            | Self::IncreaseSpeed => ActionScope::NeedsAnimation,

            Self::FirstFile
            | Self::PreviousFile
            | Self::NextFile
            | Self::LastFile
            | Self::RandomFile
            | Self::ToggleSlideshow => ActionScope::NeedsFolder,

            Self::UndoDelete => ActionScope::NeedsUndoTrash,

            Self::ToggleAlwaysOnTop => ActionScope::PlatformAlwaysOnTop,
        }
    }

    pub fn key_context(self) -> KeyContext {
        match self {
            Self::NewWindow
            | Self::OpenSettings
            | Self::ShowAbout
            | Self::ShowWelcome
            | Self::CloseWindow
            | Self::Quit => KeyContext::Global,
            _ => KeyContext::Viewer,
        }
    }
}

/// Enablement category per `04-window-and-ui.md §5.1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionScope {
    Always,
    NeedsImage,
    NeedsLocalPath,
    NeedsDiskFile,
    NeedsAnimation,
    NeedsFolder,
    /// Per-window `undo_delete_stack` contains at least one `Pending` or `Resolved` entry.
    NeedsUndoTrash,
    PlatformAlwaysOnTop,
}

/// GPUI key context hierarchy (`REQ-CFG-007`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum KeyContext {
    Global,
    Viewer,
    Dialog,
    ShortcutsTable,
    TextInput,
    ShortcutCapture,
}

impl KeyContext {
    pub fn as_gpui_str(self) -> Option<&'static str> {
        match self {
            Self::Global => None,
            Self::Viewer => Some("Viewer"),
            Self::Dialog => Some("Dialog"),
            Self::ShortcutsTable => Some("ShortcutsTable"),
            Self::TextInput => Some("TextInput"),
            Self::ShortcutCapture => Some("ShortcutCapture"),
        }
    }

    /// Returns `true` when this context suppresses `Viewer` shortcuts (e.g., while typing).
    pub fn blocks_viewer_shortcuts(self) -> bool {
        matches!(
            self,
            Self::Dialog | Self::ShortcutsTable | Self::TextInput | Self::ShortcutCapture
        )
    }
}

/// Lightweight source kind used by the enablement matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveSourceKind {
    Empty,
    DiskFile,
    TempUrl,
    Clipboard,
}

/// Snapshot of window state evaluated to enable/disable menu items & actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowActionState {
    pub source_kind: ActiveSourceKind,
    pub has_loaded_image: bool,
    pub is_animated: bool,
    pub folder_len: usize,
    pub undo_stack_len: usize,
    pub supports_always_on_top: bool,
}

impl Default for WindowActionState {
    fn default() -> Self {
        Self {
            source_kind: ActiveSourceKind::Empty,
            has_loaded_image: false,
            is_animated: false,
            folder_len: 0,
            undo_stack_len: 0,
            supports_always_on_top: true,
        }
    }
}

/// Evaluates whether `action` is enabled given the current window state (`AC-WIN-003`).
pub fn is_action_enabled(action: ActionId, state: WindowActionState) -> bool {
    match action.scope() {
        ActionScope::Always => true,
        ActionScope::NeedsImage => state.has_loaded_image,
        ActionScope::NeedsLocalPath => {
            state.has_loaded_image
                && matches!(
                    state.source_kind,
                    ActiveSourceKind::DiskFile | ActiveSourceKind::TempUrl
                )
        }
        ActionScope::NeedsDiskFile => {
            state.source_kind == ActiveSourceKind::DiskFile && state.has_loaded_image
        }
        ActionScope::NeedsAnimation => state.has_loaded_image && state.is_animated,
        ActionScope::NeedsFolder => {
            state.source_kind == ActiveSourceKind::DiskFile && state.folder_len > 0
        }
        ActionScope::NeedsUndoTrash => state.undo_stack_len > 0,
        ActionScope::PlatformAlwaysOnTop => state.supports_always_on_top,
    }
}

/// Focus/UI state evaluated when `Escape` is pressed (`REQ-WIN-011`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EscapeContext {
    pub shortcut_capture_active: bool,
    pub popup_menu_open: bool,
    pub secondary_dialog_or_modal_focused: bool,
    pub is_fullscreen: bool,
    pub escape_bound_in_keymap: bool,
}

/// Resulting action for `Escape` following the 5-tier priority chain (`REQ-WIN-011`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeOutcome {
    CancelShortcutCapture,
    ClosePopupMenu,
    CloseFocusedDialogOrModal,
    ExitFullscreen,
    NoOp,
}

pub fn resolve_escape(ctx: EscapeContext) -> EscapeOutcome {
    if ctx.shortcut_capture_active {
        EscapeOutcome::CancelShortcutCapture
    } else if ctx.popup_menu_open {
        EscapeOutcome::ClosePopupMenu
    } else if ctx.secondary_dialog_or_modal_focused {
        EscapeOutcome::CloseFocusedDialogOrModal
    } else if ctx.is_fullscreen && !ctx.escape_bound_in_keymap {
        EscapeOutcome::ExitFullscreen
    } else {
        EscapeOutcome::NoOp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn action_all_contains_no_duplicates() {
        let mut set = HashSet::new();
        for &action in ActionId::ALL {
            assert!(set.insert(action), "duplicate ActionId: {action:?}");
        }
        assert_eq!(ActionId::ALL.len(), 44);
    }

    #[test]
    fn clipboard_disables_disk_local_and_folder_actions() {
        let state = WindowActionState {
            source_kind: ActiveSourceKind::Clipboard,
            has_loaded_image: true,
            is_animated: false,
            folder_len: 5, // Even if stale folder_len existed, Clipboard forbids folder nav.
            undo_stack_len: 0,
            supports_always_on_top: true,
        };

        assert!(is_action_enabled(ActionId::Copy, state));
        assert!(is_action_enabled(ActionId::ShowFileInfo, state));
        assert!(is_action_enabled(ActionId::ZoomIn, state));

        assert!(!is_action_enabled(ActionId::OpenWith, state));
        assert!(!is_action_enabled(ActionId::CopyFilePath, state));
        assert!(!is_action_enabled(ActionId::Rename, state));
        assert!(!is_action_enabled(ActionId::Delete, state));
        assert!(!is_action_enabled(ActionId::DeletePermanent, state));
        assert!(!is_action_enabled(ActionId::ReloadFile, state));
        assert!(!is_action_enabled(ActionId::OpenContainingFolder, state));
        assert!(!is_action_enabled(ActionId::NextFile, state));
        assert!(!is_action_enabled(ActionId::ToggleSlideshow, state));
        assert!(!is_action_enabled(ActionId::Pause, state));
    }

    #[test]
    fn temp_url_allows_local_open_with_but_forbids_destructive_disk_ops_and_slideshow() {
        let state = WindowActionState {
            source_kind: ActiveSourceKind::TempUrl,
            has_loaded_image: true,
            is_animated: true,
            folder_len: 0,
            undo_stack_len: 0,
            supports_always_on_top: true,
        };

        assert!(is_action_enabled(ActionId::Copy, state));
        assert!(is_action_enabled(ActionId::OpenWith, state));
        assert!(is_action_enabled(ActionId::CopyFilePath, state));
        assert!(is_action_enabled(ActionId::Pause, state));
        assert!(is_action_enabled(ActionId::SaveFrameAs, state));

        assert!(!is_action_enabled(ActionId::Rename, state));
        assert!(!is_action_enabled(ActionId::Delete, state));
        assert!(!is_action_enabled(ActionId::DeletePermanent, state));
        assert!(!is_action_enabled(ActionId::ReloadFile, state));
        assert!(!is_action_enabled(ActionId::OpenContainingFolder, state));
        assert!(!is_action_enabled(ActionId::ToggleSlideshow, state));
        assert!(!is_action_enabled(ActionId::NextFile, state));
    }

    #[test]
    fn wayland_disables_always_on_top() {
        let wayland = WindowActionState {
            supports_always_on_top: false,
            ..Default::default()
        };
        assert!(!is_action_enabled(ActionId::ToggleAlwaysOnTop, wayland));

        let x11 = WindowActionState {
            supports_always_on_top: true,
            ..Default::default()
        };
        assert!(is_action_enabled(ActionId::ToggleAlwaysOnTop, x11));
    }

    #[test]
    fn escape_priority_chain_strictly_orders_all_five_levels() {
        // Priority 1: ShortcutCapture beats everything.
        assert_eq!(
            resolve_escape(EscapeContext {
                shortcut_capture_active: true,
                popup_menu_open: true,
                secondary_dialog_or_modal_focused: true,
                is_fullscreen: true,
                escape_bound_in_keymap: false,
            }),
            EscapeOutcome::CancelShortcutCapture
        );

        // Priority 2: PopupMenu beats modal/dialog & fullscreen.
        assert_eq!(
            resolve_escape(EscapeContext {
                shortcut_capture_active: false,
                popup_menu_open: true,
                secondary_dialog_or_modal_focused: true,
                is_fullscreen: true,
                escape_bound_in_keymap: false,
            }),
            EscapeOutcome::ClosePopupMenu
        );

        // Priority 3: Secondary window (Settings/FileInfo/About/Welcome) or modal beats fullscreen.
        assert_eq!(
            resolve_escape(EscapeContext {
                shortcut_capture_active: false,
                popup_menu_open: false,
                secondary_dialog_or_modal_focused: true,
                is_fullscreen: true,
                escape_bound_in_keymap: false,
            }),
            EscapeOutcome::CloseFocusedDialogOrModal
        );

        // Priority 4: Fullscreen exits when Escape is NOT bound in keymap.
        assert_eq!(
            resolve_escape(EscapeContext {
                is_fullscreen: true,
                escape_bound_in_keymap: false,
                ..Default::default()
            }),
            EscapeOutcome::ExitFullscreen
        );

        // Priority 4 suppressed when Escape IS bound to a user action.
        assert_eq!(
            resolve_escape(EscapeContext {
                is_fullscreen: true,
                escape_bound_in_keymap: true,
                ..Default::default()
            }),
            EscapeOutcome::NoOp
        );

        // Priority 5: Normal window -> NoOp.
        assert_eq!(
            resolve_escape(EscapeContext::default()),
            EscapeOutcome::NoOp
        );
    }

    #[test]
    fn text_input_and_dialog_contexts_block_viewer_shortcuts() {
        assert!(KeyContext::TextInput.blocks_viewer_shortcuts());
        assert!(KeyContext::ShortcutCapture.blocks_viewer_shortcuts());
        assert!(KeyContext::Dialog.blocks_viewer_shortcuts());
        assert!(KeyContext::ShortcutsTable.blocks_viewer_shortcuts());
        assert!(!KeyContext::Viewer.blocks_viewer_shortcuts());
        assert!(!KeyContext::Global.blocks_viewer_shortcuts());
    }
}
