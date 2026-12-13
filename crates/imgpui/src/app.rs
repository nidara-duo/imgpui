//! Application-wide shared state (`AppState`), window spawning, and cascade helpers
//! (`REQ-ARCH-007..008`, `REQ-WIN-002..004`).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::component::TitleBar;
use gpui_kit::{
    App, AppContext, Bounds, Global, RenderImage, WindowBounds, WindowOptions, px, size,
};
use imgpui_core::cache::{ImageCache, LoadCoordinator, WindowId};
use imgpui_core::config::{Settings, default_config_dir};
use parking_lot::Mutex;

use crate::i18n::{self, keys};
use crate::window::ViewerWindow;

/// Global application state shared across all `ViewerWindow` instances.
pub struct AppState {
    pub settings: Settings,
    pub cache: Arc<Mutex<ImageCache<Arc<RenderImage>>>>,
    pub coordinator: Arc<LoadCoordinator>,
    next_window_id: AtomicU64,
}

impl Global for AppState {}

impl AppState {
    pub fn load_or_default() -> Self {
        let settings = default_config_dir()
            .map(|dir| dir.join("settings.json"))
            .and_then(|path| match Settings::load_from_path(&path) {
                Ok(loaded) => Some(loaded.value),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to load settings.json; using defaults");
                    None
                }
            })
            .unwrap_or_default();

        let cache = Arc::new(Mutex::new(ImageCache::new(settings.misc.preloading_mode)));
        Self {
            settings,
            cache,
            coordinator: Arc::new(LoadCoordinator::new()),
            next_window_id: AtomicU64::new(1),
        }
    }

    pub fn alloc_window_id(&self) -> WindowId {
        WindowId(self.next_window_id.fetch_add(1, Ordering::Relaxed))
    }
}

/// Spawns a new `ViewerWindow` centered (`960×640`) with optional multi-window cascade offset.
pub fn open_viewer_window(initial_path: Option<PathBuf>, cascade_offset: f32, cx: &mut App) {
    use gpui_kit::TaskExt as _;

    let mut bounds = Bounds::centered(None, size(px(960.0), px(640.0)), cx);
    if cascade_offset != 0.0 {
        bounds.origin.x += px(cascade_offset);
        bounds.origin.y += px(cascade_offset);
    }

    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(220.0), px(120.0))),
        ..TitleBar::window_options()
    };

    gpui_kit::open_window(window_options, cx, move |window, cx| {
        window.set_window_title(i18n::tr(keys::APP_NAME).as_ref());
        cx.new(|cx| ViewerWindow::new(initial_path, window, cx))
    })
    .detach_and_log_err(cx);
}
