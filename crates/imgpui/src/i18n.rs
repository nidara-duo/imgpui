//! Typed localization key registry and `LocalizedError` formatter (`REQ-I18N-001..002`,
//! `AC-I18N-001`, `AC-I18N-002`).

#![allow(dead_code)] // M0 skeleton: full registry consumed progressively in M2–M5.

use std::borrow::Cow;

use imgpui_core::error::LocalizedError;

pub mod keys {
    pub const APP_NAME: &str = "app.name";
    pub const APP_CLIPBOARD_IMAGE: &str = "app.clipboard_image";
    pub const APP_UNTITLED: &str = "app.untitled";

    pub const MENU_FILE: &str = "menu.file";
    pub const MENU_EDIT: &str = "menu.edit";
    pub const MENU_VIEW: &str = "menu.view";
    pub const MENU_GO: &str = "menu.go";
    pub const MENU_TOOLS: &str = "menu.tools";
    pub const MENU_HELP: &str = "menu.help";
    pub const MENU_OPEN_RECENT: &str = "menu.open_recent";
    pub const MENU_EMPTY: &str = "menu.empty";

    pub const ACTION_NEW_WINDOW: &str = "action.new_window";
    pub const ACTION_OPEN: &str = "action.open";
    pub const ACTION_OPEN_URL: &str = "action.open_url";
    pub const ACTION_RELOAD_FILE: &str = "action.reload_file";
    pub const ACTION_OPEN_WITH: &str = "action.open_with";
    pub const ACTION_OPEN_CONTAINING_FOLDER_WIN: &str = "action.open_containing_folder_win";
    pub const ACTION_OPEN_CONTAINING_FOLDER_UNIX: &str = "action.open_containing_folder_unix";
    pub const ACTION_SHOW_FILE_INFO: &str = "action.show_file_info";
    pub const ACTION_UNDO_DELETE_WIN: &str = "action.undo_delete_win";
    pub const ACTION_UNDO_DELETE_UNIX: &str = "action.undo_delete_unix";
    pub const ACTION_COPY: &str = "action.copy";
    pub const ACTION_COPY_FILE_PATH: &str = "action.copy_file_path";
    pub const ACTION_PASTE: &str = "action.paste";
    pub const ACTION_RENAME: &str = "action.rename";
    pub const ACTION_DELETE_WIN: &str = "action.delete_win";
    pub const ACTION_DELETE_UNIX: &str = "action.delete_unix";
    pub const ACTION_DELETE_PERMANENT: &str = "action.delete_permanent";
    pub const ACTION_FIRST_FILE: &str = "action.first_file";
    pub const ACTION_PREVIOUS_FILE: &str = "action.previous_file";
    pub const ACTION_NEXT_FILE: &str = "action.next_file";
    pub const ACTION_LAST_FILE: &str = "action.last_file";
    pub const ACTION_RANDOM_FILE: &str = "action.random_file";
    pub const ACTION_ZOOM_IN: &str = "action.zoom_in";
    pub const ACTION_ZOOM_OUT: &str = "action.zoom_out";
    pub const ACTION_RESET_ZOOM: &str = "action.reset_zoom";
    pub const ACTION_ORIGINAL_SIZE: &str = "action.original_size";
    pub const ACTION_ROTATE_RIGHT: &str = "action.rotate_right";
    pub const ACTION_ROTATE_LEFT: &str = "action.rotate_left";
    pub const ACTION_MIRROR: &str = "action.mirror";
    pub const ACTION_FLIP: &str = "action.flip";
    pub const ACTION_ALWAYS_ON_TOP: &str = "action.always_on_top";
    pub const ACTION_ALWAYS_ON_TOP_WAYLAND_UNSUPPORTED: &str =
        "action.always_on_top_wayland_unsupported";
    pub const ACTION_HIDE_TITLEBAR: &str = "action.hide_titlebar";
    pub const ACTION_SHOW_MENUBAR: &str = "action.show_menubar";
    pub const ACTION_ENTER_FULLSCREEN: &str = "action.enter_fullscreen";
    pub const ACTION_EXIT_FULLSCREEN: &str = "action.exit_fullscreen";
    pub const ACTION_SAVE_FRAME_AS: &str = "action.save_frame_as";
    pub const ACTION_PAUSE: &str = "action.pause";
    pub const ACTION_RESUME: &str = "action.resume";
    pub const ACTION_NEXT_FRAME: &str = "action.next_frame";
    pub const ACTION_DECREASE_SPEED: &str = "action.decrease_speed";
    pub const ACTION_RESET_SPEED: &str = "action.reset_speed";
    pub const ACTION_INCREASE_SPEED: &str = "action.increase_speed";
    pub const ACTION_START_SLIDESHOW: &str = "action.start_slideshow";
    pub const ACTION_STOP_SLIDESHOW: &str = "action.stop_slideshow";
    pub const ACTION_CLEAR_RECENTS: &str = "action.clear_recents";
    pub const ACTION_SETTINGS: &str = "action.settings";
    pub const ACTION_ABOUT: &str = "action.about";
    pub const ACTION_WELCOME: &str = "action.welcome";
    pub const ACTION_CLOSE_WINDOW: &str = "action.close_window";
    pub const ACTION_EXIT_WIN: &str = "action.exit_win";
    pub const ACTION_QUIT_UNIX: &str = "action.quit_unix";

    pub const DIALOG_FILTER_SUPPORTED_IMAGES: &str = "dialog.filter_supported_images";
    pub const DIALOG_FILTER_ALL_FILES: &str = "dialog.filter_all_files";

    pub const ERROR_TITLE: &str = "error.title";
    pub const ERROR_OPEN_FAILED: &str = "error.open_failed";
}

/// Complete slice of UI keys verified against `locales/en.yml` by `AC-I18N-001`.
pub const ALL_KEYS: &[&str] = &[
    keys::APP_NAME,
    keys::APP_CLIPBOARD_IMAGE,
    keys::APP_UNTITLED,
    keys::MENU_FILE,
    keys::MENU_EDIT,
    keys::MENU_VIEW,
    keys::MENU_GO,
    keys::MENU_TOOLS,
    keys::MENU_HELP,
    keys::MENU_OPEN_RECENT,
    keys::MENU_EMPTY,
    keys::ACTION_NEW_WINDOW,
    keys::ACTION_OPEN,
    keys::ACTION_OPEN_URL,
    keys::ACTION_RELOAD_FILE,
    keys::ACTION_OPEN_WITH,
    keys::ACTION_OPEN_CONTAINING_FOLDER_WIN,
    keys::ACTION_OPEN_CONTAINING_FOLDER_UNIX,
    keys::ACTION_SHOW_FILE_INFO,
    keys::ACTION_UNDO_DELETE_WIN,
    keys::ACTION_UNDO_DELETE_UNIX,
    keys::ACTION_COPY,
    keys::ACTION_COPY_FILE_PATH,
    keys::ACTION_PASTE,
    keys::ACTION_RENAME,
    keys::ACTION_DELETE_WIN,
    keys::ACTION_DELETE_UNIX,
    keys::ACTION_DELETE_PERMANENT,
    keys::ACTION_FIRST_FILE,
    keys::ACTION_PREVIOUS_FILE,
    keys::ACTION_NEXT_FILE,
    keys::ACTION_LAST_FILE,
    keys::ACTION_RANDOM_FILE,
    keys::ACTION_ZOOM_IN,
    keys::ACTION_ZOOM_OUT,
    keys::ACTION_RESET_ZOOM,
    keys::ACTION_ORIGINAL_SIZE,
    keys::ACTION_ROTATE_RIGHT,
    keys::ACTION_ROTATE_LEFT,
    keys::ACTION_MIRROR,
    keys::ACTION_FLIP,
    keys::ACTION_ALWAYS_ON_TOP,
    keys::ACTION_ALWAYS_ON_TOP_WAYLAND_UNSUPPORTED,
    keys::ACTION_HIDE_TITLEBAR,
    keys::ACTION_SHOW_MENUBAR,
    keys::ACTION_ENTER_FULLSCREEN,
    keys::ACTION_EXIT_FULLSCREEN,
    keys::ACTION_SAVE_FRAME_AS,
    keys::ACTION_PAUSE,
    keys::ACTION_RESUME,
    keys::ACTION_NEXT_FRAME,
    keys::ACTION_DECREASE_SPEED,
    keys::ACTION_RESET_SPEED,
    keys::ACTION_INCREASE_SPEED,
    keys::ACTION_START_SLIDESHOW,
    keys::ACTION_STOP_SLIDESHOW,
    keys::ACTION_CLEAR_RECENTS,
    keys::ACTION_SETTINGS,
    keys::ACTION_ABOUT,
    keys::ACTION_WELCOME,
    keys::ACTION_CLOSE_WINDOW,
    keys::ACTION_EXIT_WIN,
    keys::ACTION_QUIT_UNIX,
    keys::DIALOG_FILTER_SUPPORTED_IMAGES,
    keys::DIALOG_FILTER_ALL_FILES,
    keys::ERROR_TITLE,
    keys::ERROR_OPEN_FAILED,
];

/// Resolves a localization key through `rust-i18n` for the active locale (`"en"` in v1).
pub fn tr<'a>(key: &'a str) -> Cow<'a, str> {
    rust_i18n::t!(key)
}

/// Resolves a `LocalizedError` from `imgpui-core` using `locales/en.yml` (`REQ-ARCH-013`).
pub fn format_localized_error(err: &dyn LocalizedError) -> String {
    let mut text = rust_i18n::t!(err.error_code()).into_owned();
    for (param, value) in err.params() {
        let placeholder = format!("%{{{param}}}");
        text = text.replace(&placeholder, &value);
    }
    text
}

/// Formats `error.open_failed` cleanly for the centered error overlay (`REQ-WIN-016`).
pub fn format_open_failed(name: &str, reason: &str, code: u16) -> String {
    rust_i18n::t!(
        keys::ERROR_OPEN_FAILED,
        name = name,
        reason = reason,
        code = code
    )
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use imgpui_core::error::{ALL_ERROR_CODES, DecodeError};

    #[test]
    fn ac_i18n_001_every_registered_ui_key_resolves_in_en_yml() {
        rust_i18n::set_locale("en");
        for &key in ALL_KEYS {
            let translated = tr(key);
            assert!(!translated.is_empty(), "empty translation for key: {key}");
            assert_ne!(
                translated.as_ref(),
                key,
                "missing translation in locales/en.yml for key: {key}"
            );
        }
    }

    #[test]
    fn ac_i18n_002_every_core_error_code_resolves_in_en_yml() {
        rust_i18n::set_locale("en");
        for &code in ALL_ERROR_CODES {
            let translated = tr(code);
            assert!(
                !translated.is_empty(),
                "empty translation for error: {code}"
            );
            assert_ne!(
                translated.as_ref(),
                code,
                "missing error translation in locales/en.yml for code: {code}"
            );
        }

        let sample = DecodeError::AllocationLimitExceeded { limit_mib: 4096 };
        let rendered = format_localized_error(&sample);
        assert!(
            rendered.contains("4096"),
            "interpolation failed: {rendered}"
        );
        assert!(!rendered.contains("%{limit_mib}"));

        let overlay = format_open_failed("broken.png", &rendered, sample.numeric_code());
        assert!(overlay.contains("broken.png"));
        assert!(overlay.contains("4096"));
        assert!(overlay.contains("105"));
    }
}
