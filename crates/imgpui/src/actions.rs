//! GPUI `actions!` definitions and bridge from `imgpui_core::config::KeymapManager`
//! (`REQ-CFG-007..009`).

#![allow(dead_code)] // M0 skeleton: action handlers attached progressively in M2–M5.

use std::rc::Rc;

use gpui_kit::{Action, App, KeyBinding, KeyBindingContextPredicate, actions};
use imgpui_core::actions::ActionId;
use imgpui_core::config::{KeymapManager, TargetOs};

actions!(
    imgpui,
    [
        NewWindow,
        Open,
        OpenUrl,
        ReloadFile,
        OpenWith,
        OpenContainingFolder,
        ShowFileInfo,
        UndoDelete,
        Copy,
        CopyFilePath,
        Paste,
        Rename,
        Delete,
        DeletePermanent,
        FirstFile,
        PreviousFile,
        NextFile,
        LastFile,
        RandomFile,
        ZoomIn,
        ZoomOut,
        ResetZoom,
        OriginalSize,
        RotateRight,
        RotateLeft,
        Mirror,
        Flip,
        ToggleAlwaysOnTop,
        ToggleTitlebar,
        ToggleMenubar,
        ToggleFullscreen,
        SaveFrameAs,
        Pause,
        NextFrame,
        DecreaseSpeed,
        ResetSpeed,
        IncreaseSpeed,
        ToggleSlideshow,
        ClearRecents,
        OpenSettings,
        ShowAbout,
        ShowWelcome,
        CloseWindow,
        Quit,
    ]
);

/// Registers all effective bindings from `keymap` into GPUI's keymap table.
pub fn bind_keymap(cx: &mut App, keymap: &KeymapManager) {
    let bindings: Vec<KeyBinding> = keymap
        .effective_bindings()
        .iter()
        .filter_map(|((ctx, keystroke), &action)| {
            let predicate = ctx.as_gpui_str().and_then(|s| {
                KeyBindingContextPredicate::parse(s)
                    .map_err(|err| {
                        tracing::warn!(context = s, error = %err, "invalid keymap context");
                    })
                    .ok()
                    .map(Rc::new)
            });
            match KeyBinding::load(keystroke, boxed_action(action), predicate, false, None, cx) {
                Ok(binding) => Some(binding),
                Err(err) => {
                    tracing::warn!(
                        keystroke = keystroke.as_str(),
                        action = ?action,
                        error = %err,
                        "ignoring invalid keybinding"
                    );
                    None
                }
            }
        })
        .collect();
    cx.bind_keys(bindings);
}

/// Convenience helper for Milestone 0 bootstrap using built-in OS defaults.
pub fn bind_default_keymap(cx: &mut App) {
    let keymap = KeymapManager::defaults(TargetOs::current());
    bind_keymap(cx, &keymap);
}

fn boxed_action(action: ActionId) -> Box<dyn Action> {
    match action {
        ActionId::NewWindow => Box::new(NewWindow),
        ActionId::Open => Box::new(Open),
        ActionId::OpenUrl => Box::new(OpenUrl),
        ActionId::ReloadFile => Box::new(ReloadFile),
        ActionId::OpenWith => Box::new(OpenWith),
        ActionId::OpenContainingFolder => Box::new(OpenContainingFolder),
        ActionId::ShowFileInfo => Box::new(ShowFileInfo),
        ActionId::UndoDelete => Box::new(UndoDelete),
        ActionId::Copy => Box::new(Copy),
        ActionId::CopyFilePath => Box::new(CopyFilePath),
        ActionId::Paste => Box::new(Paste),
        ActionId::Rename => Box::new(Rename),
        ActionId::Delete => Box::new(Delete),
        ActionId::DeletePermanent => Box::new(DeletePermanent),
        ActionId::FirstFile => Box::new(FirstFile),
        ActionId::PreviousFile => Box::new(PreviousFile),
        ActionId::NextFile => Box::new(NextFile),
        ActionId::LastFile => Box::new(LastFile),
        ActionId::RandomFile => Box::new(RandomFile),
        ActionId::ZoomIn => Box::new(ZoomIn),
        ActionId::ZoomOut => Box::new(ZoomOut),
        ActionId::ResetZoom => Box::new(ResetZoom),
        ActionId::OriginalSize => Box::new(OriginalSize),
        ActionId::RotateRight => Box::new(RotateRight),
        ActionId::RotateLeft => Box::new(RotateLeft),
        ActionId::Mirror => Box::new(Mirror),
        ActionId::Flip => Box::new(Flip),
        ActionId::ToggleAlwaysOnTop => Box::new(ToggleAlwaysOnTop),
        ActionId::ToggleTitlebar => Box::new(ToggleTitlebar),
        ActionId::ToggleMenubar => Box::new(ToggleMenubar),
        ActionId::ToggleFullscreen => Box::new(ToggleFullscreen),
        ActionId::SaveFrameAs => Box::new(SaveFrameAs),
        ActionId::Pause => Box::new(Pause),
        ActionId::NextFrame => Box::new(NextFrame),
        ActionId::DecreaseSpeed => Box::new(DecreaseSpeed),
        ActionId::ResetSpeed => Box::new(ResetSpeed),
        ActionId::IncreaseSpeed => Box::new(IncreaseSpeed),
        ActionId::ToggleSlideshow => Box::new(ToggleSlideshow),
        ActionId::ClearRecents => Box::new(ClearRecents),
        ActionId::OpenSettings => Box::new(OpenSettings),
        ActionId::ShowAbout => Box::new(ShowAbout),
        ActionId::ShowWelcome => Box::new(ShowWelcome),
        ActionId::CloseWindow => Box::new(CloseWindow),
        ActionId::Quit => Box::new(Quit),
    }
}
