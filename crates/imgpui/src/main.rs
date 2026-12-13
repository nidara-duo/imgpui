#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
//! Desktop binary entrypoint for `imgpui` (`REQ-WIN-001`, `REQ-ARCH-014`, `REQ-I18N-001`).

rust_i18n::i18n!("../../locales", fallback = "en");

mod actions;
mod app;
mod canvas;
#[cfg(windows)]
mod console;
mod i18n;
mod window;

use std::path::PathBuf;

use clap::Parser;
use gpui_kit::QuitMode;
use gpui_kit::component::{Theme, ThemeMode};
use tracing_subscriber::EnvFilter;

/// Minimalist GPU-accelerated image viewer built with Rust & GPUI.
#[derive(Debug, Parser, PartialEq, Eq)]
#[command(name = "imgpui", version, about)]
pub struct Cli {
    /// Optional image file or directory to open on startup.
    pub path: Option<PathBuf>,
}

fn init_logging() {
    // Silence `gpui::text_system` probe warning caused by `gpui-component` checking a
    // sentinel `"gpui-kit-font-that-is-not-installed"` family at startup.
    let default_level = if cfg!(debug_assertions) {
        "info,gpui::text_system=error"
    } else {
        "warn,gpui::text_system=error"
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // `--help`, `-V` and usage errors must reach the terminal that invoked us even
            // though Windows runs this binary without a console of its own (`REQ-WIN-001`).
            #[cfg(windows)]
            console::attach_parent_console();
            error.exit();
        }
    };
    init_logging();

    // Unconditional English base locale in v1 (`REQ-I18N-001`).
    rust_i18n::set_locale("en");

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        initial_path = ?cli.path,
        "starting imgpui"
    );

    let initial_path = cli.path;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            cx.set_global(app::AppState::load_or_default());
            actions::bind_default_keymap(cx);

            app::open_viewer_window(initial_path, 0.0, cx);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;
    use std::ffi::OsString;

    #[test]
    fn ac_win_006_cli_parses_empty_unicode_os_args_help_and_version() {
        let empty = Cli::try_parse_from(["imgpui"]).expect("no args");
        assert_eq!(empty.path, None);

        let os_arg = OsString::from("C:/Фото/test image.png");
        let with_path =
            Cli::try_parse_from([OsString::from("imgpui"), os_arg]).expect("unicode path");
        assert_eq!(
            with_path.path,
            Some(PathBuf::from("C:/Фото/test image.png"))
        );

        let help_err = Cli::try_parse_from(["imgpui", "--help"]).unwrap_err();
        assert_eq!(help_err.kind(), ErrorKind::DisplayHelp);

        let ver_err = Cli::try_parse_from(["imgpui", "-V"]).unwrap_err();
        assert_eq!(ver_err.kind(), ErrorKind::DisplayVersion);
        assert!(ver_err.to_string().contains(env!("CARGO_PKG_VERSION")));
    }
}
