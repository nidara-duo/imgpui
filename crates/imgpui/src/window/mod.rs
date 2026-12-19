//! `ViewerWindow` + interactive GPUI `ImageCanvas` (`REQ-ARCH-005..008`,
//! `REQ-VIEW-001..017`, `REQ-WIN-002..016`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::component::TitleBar;
use gpui_kit::{
    Bounds, ContentMask, Context, Corners, ExternalPaths, FocusHandle, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, NavigationDirection, ParentElement,
    PinchEvent, Pixels, Point, Render, RenderImage, ScrollDelta, ScrollEvent, Styled, Task,
    TouchPhase, Window, canvas, div, point, px, rgb, size,
};
use imgpui_core::actions::ActiveSourceKind;
use imgpui_core::animation::AnimationController;
use imgpui_core::cache::{CacheKey, CachedImage, DecodeSubscription, LoadCoordinator, WindowId};
use imgpui_core::config::{PreloadMode, Settings, TargetOs};
use imgpui_core::decode::{
    ColorPolicy, DecodeCacheParams, DecodeOptions, DecodedImage, ImageSource, decode_path,
    probe_header_dimensions, supported_extensions,
};
use imgpui_core::error::{DecodeError, LocalizedError};
use imgpui_core::folder::{FolderNavigator, NavMode};
use imgpui_core::formatters::{
    TitleBarInput, error_overlay_uses_dark_text, format_titlebar, parse_hex_rgb,
};
use imgpui_core::viewport::{
    DEFAULT_MAX_GPU_UPLOAD_DIM, GesturePhase, RectF, RenderPlan, ResampleFilter, ScrollAction,
    ScrollInput, ScrollSource, SourcePatchRect, SwipeNavDecision, TouchpadSwipeNavigator,
    ViewTransform, ViewportState, compute_patch_screen_rect, compute_tier1_underlay_box,
    plan_render_with_underlay, route_scroll_input,
};

use crate::actions::{
    CloseWindow, CopyFilePath, DecreaseSpeed, FirstFile, Flip, IncreaseSpeed, LastFile, Mirror,
    NewWindow, NextFile, NextFrame, Open, OriginalSize, Pause, PreviousFile, Quit, RandomFile,
    ReloadFile, ResetSpeed, ResetZoom, RotateLeft, RotateRight, ToggleFullscreen, ToggleTitlebar,
    ZoomIn, ZoomOut,
};
use crate::app::{AppState, open_viewer_window};
use crate::canvas::upload::{
    build_visible_patch_render_image, into_display_ready, transform_render_image,
};
use crate::i18n::{self, keys};

/// Builds a native `Open...` file dialog configured with `REQ-FILE-012` filters (`SPIKE-02`).
pub fn build_open_file_dialog(initial_dir: Option<&Path>) -> rfd::AsyncFileDialog {
    let mut dialog = rfd::AsyncFileDialog::new()
        .add_filter(
            i18n::tr(keys::DIALOG_FILTER_SUPPORTED_IMAGES).as_ref(),
            supported_extensions(),
        )
        .add_filter(i18n::tr(keys::DIALOG_FILTER_ALL_FILES).as_ref(), &["*"]);
    if let Some(dir) = initial_dir.filter(|d| d.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    dialog
}

#[derive(Debug, Clone)]
struct DisplayError {
    file_name: String,
    reason: String,
    code: u16,
}

enum LoadOutcome {
    Loaded {
        decoded: Arc<DecodedImage>,
        base_render_image: Arc<RenderImage>,
        render_image: Arc<RenderImage>,
        navigator: FolderNavigator,
        subscription: DecodeSubscription,
    },
    EmptyDir {
        navigator: FolderNavigator,
    },
    Failed {
        navigator: FolderNavigator,
        error: DisplayError,
    },
}

#[derive(Clone)]
struct ActivePatch {
    image: Arc<RenderImage>,
    source_patch: SourcePatchRect,
    transform: ViewTransform,
}

struct CanvasPaintState {
    render_image: Arc<RenderImage>,
    active_patch: Option<ActivePatch>,
    frame_index: usize,
    has_alpha: bool,
    eff_scale: f64,
    image_rect: RectF,
}

fn patch_covers_visible_rect(patch_bounds: Bounds<Pixels>, visible_image: Bounds<Pixels>) -> bool {
    const EPS: Pixels = px(0.01);
    patch_bounds.left() <= visible_image.left() + EPS
        && patch_bounds.top() <= visible_image.top() + EPS
        && patch_bounds.right() + EPS >= visible_image.right()
        && patch_bounds.bottom() + EPS >= visible_image.bottom()
}

pub struct ViewerWindow {
    window_id: WindowId,
    focus_handle: FocusHandle,
    settings: Settings,
    navigator: FolderNavigator,
    viewport: ViewportState,
    canvas_bounds: Bounds<Pixels>,
    active_decoded: Option<Arc<DecodedImage>>,
    active_base_render_image: Option<Arc<RenderImage>>,
    active_render_image: Option<Arc<RenderImage>>,
    active_patch: Option<ActivePatch>,
    patch_gen: u64,
    patch_task: Option<Task<()>>,
    active_subscription: Option<DecodeSubscription>,
    active_load_gen: u64,
    active_load_task: Option<Task<()>>,
    preload_task: Option<Task<()>>,
    preload_cancel: Option<Arc<AtomicBool>>,
    transform_task: Option<Task<()>>,
    animation: Option<AnimationController>,
    animation_gen: u64,
    animation_task: Option<Task<()>>,
    active_error: Option<DisplayError>,
    hide_titlebar: bool,
    drag_pan_last_pos: Option<Point<Pixels>>,
    swipe_nav: TouchpadSwipeNavigator,
}

impl ViewerWindow {
    pub fn new(initial_path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (window_id, settings) = {
            let app = cx.global::<AppState>();
            (app.alloc_window_id(), app.settings.clone())
        };

        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let dpr = f64::from(window.scale_factor()).max(0.25);
        let viewport = ViewportState::new(
            (960.0, 600.0),
            dpr,
            (1.0, 1.0),
            settings.image.fit_mode,
            settings.image.past_actual_size,
        );

        let hide_titlebar = settings.window.hide_titlebar;

        let mut this = Self {
            window_id,
            focus_handle,
            settings,
            navigator: FolderNavigator::default(),
            viewport,
            canvas_bounds: Bounds::default(),
            active_decoded: None,
            active_base_render_image: None,
            active_render_image: None,
            active_patch: None,
            patch_gen: 0,
            patch_task: None,
            active_subscription: None,
            active_load_gen: 0,
            active_load_task: None,
            preload_task: None,
            preload_cancel: None,
            transform_task: None,
            animation: None,
            animation_gen: 0,
            animation_task: None,
            active_error: None,
            hide_titlebar,
            drag_pan_last_pos: None,
            swipe_nav: TouchpadSwipeNavigator::new(),
        };

        this.sync_window_title(window);

        if let Some(path) = initial_path {
            this.open_path(path, None, false, false, window, cx);
        }

        this
    }

    fn replace_render_image(&mut self, next: Option<Arc<RenderImage>>, window: &mut Window) {
        if let Some(old) = std::mem::replace(&mut self.active_render_image, next) {
            let _ = window.drop_image(old);
        }
    }

    fn replace_patch(&mut self, next: Option<ActivePatch>, window: &mut Window) {
        if let Some(old) = std::mem::replace(&mut self.active_patch, next) {
            let _ = window.drop_image(old.image);
        }
    }

    fn invalidate_patch(&mut self, window: &mut Window) {
        self.patch_gen = self.patch_gen.saturating_add(1);
        self.patch_task = None;
        self.replace_patch(None, window);
    }

    fn stop_animation(&mut self) {
        self.animation_gen = self.animation_gen.saturating_add(1);
        self.animation_task = None;
        self.animation = None;
    }

    fn start_animation_for_decoded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_animation();
        let Some(delays) = self
            .active_decoded
            .as_ref()
            .and_then(|d| d.content.animation_delays())
            .filter(|d| d.len() > 1)
        else {
            return;
        };
        self.animation = Some(AnimationController::new(delays));
        self.schedule_animation_tick(window, cx);
    }

    fn schedule_animation_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.animation_gen = self.animation_gen.saturating_add(1);
        self.animation_task = None;
        let Some(mut interval) = self
            .animation
            .as_ref()
            .and_then(AnimationController::effective_interval)
        else {
            return;
        };
        let anim_gen = self.animation_gen;
        let load_gen = self.active_load_gen;
        self.animation_task = Some(cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let next = view
                    .update_in(cx, |this, _window, cx| {
                        if this.active_load_gen != load_gen || this.animation_gen != anim_gen {
                            return None;
                        }
                        let anim = this.animation.as_mut()?;
                        anim.next_frame();
                        cx.notify();
                        anim.effective_interval()
                    })
                    .ok()
                    .flatten();
                match next {
                    Some(d) => interval = d,
                    None => break,
                }
            }
        }));
    }

    fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.toggle_fullscreen();
        // On Windows, `Window::toggle_fullscreen` applies style/bounds asynchronously on the
        // foreground executor, so re-notify on the next turn after `is_fullscreen()` flips.
        cx.spawn_in(window, async move |view, cx| {
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn current_source_kind(&self) -> ActiveSourceKind {
        if let Some(decoded) = &self.active_decoded {
            decoded.source.kind()
        } else if self.active_error.is_some() {
            ActiveSourceKind::DiskFile
        } else {
            ActiveSourceKind::Empty
        }
    }

    fn current_display_name(&self) -> Option<String> {
        if let Some(err) = &self.active_error {
            return Some(err.file_name.clone());
        }
        let decoded = self.active_decoded.as_ref()?;
        match &decoded.source {
            ImageSource::File(p) | ImageSource::TempUrl { path: p, .. } => {
                p.file_name().and_then(|s| s.to_str()).map(str::to_string)
            }
            ImageSource::Clipboard => Some(i18n::tr(keys::APP_CLIPBOARD_IMAGE).into_owned()),
        }
    }

    fn formatted_title(&self) -> String {
        let app_name = i18n::tr(keys::APP_NAME);
        let display_name = self.current_display_name();
        let source_kind = self.current_source_kind();
        let folder_index = if source_kind == ActiveSourceKind::DiskFile {
            self.navigator.current_index()
        } else {
            None
        };
        let folder_total = self.navigator.entries().len();
        let (base_size, file_size_bytes) = match &self.active_decoded {
            Some(decoded) => (Some(decoded.base_size), Some(decoded.file_size)),
            None => (None, None),
        };

        format_titlebar(&TitleBarInput {
            mode: self.settings.window.titlebar_mode,
            app_name: app_name.as_ref(),
            source_kind,
            display_name: display_name.as_deref(),
            folder_index,
            folder_total,
            base_size,
            file_size_bytes,
            has_error: self.active_error.is_some(),
        })
    }

    fn sync_window_title(&self, window: &mut Window) {
        let title = self.formatted_title();
        window.set_window_title(&title);
    }

    fn compute_display_phys_size(&self, window: &Window, cx: &Context<Self>) -> (u32, u32) {
        let Some(display) = window.display(cx) else {
            return (1920, 1080);
        };
        let bounds = display.bounds();
        let dpr = f64::from(window.scale_factor()).max(1.0);
        let w = (f64::from(bounds.size.width / px(1.0)) * dpr)
            .round()
            .clamp(64.0, 8192.0) as u32;
        let h = (f64::from(bounds.size.height / px(1.0)) * dpr)
            .round()
            .clamp(64.0, 8192.0) as u32;
        (w, h)
    }

    fn handle_dropped_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = paths.first() else {
            return;
        };
        self.open_path(first.clone(), None, false, false, window, cx);
        for (idx, extra) in paths.iter().skip(1).enumerate() {
            open_viewer_window(Some(extra.clone()), ((idx + 1) as f32) * 32.0, cx);
        }
    }

    fn open_path(
        &mut self,
        path: PathBuf,
        existing_nav: Option<FolderNavigator>,
        bypass_cache: bool,
        preserve_transform: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_load_gen = self.active_load_gen.saturating_add(1);
        let load_gen = self.active_load_gen;
        self.invalidate_patch(window);

        let requested_transform = if preserve_transform {
            self.viewport.transform
        } else {
            ViewTransform::default()
        };

        let (cache, coordinator) = {
            let app = cx.global::<AppState>();
            (Arc::clone(&app.cache), Arc::clone(&app.coordinator))
        };
        let settings = self.settings.clone();
        let window_id = self.window_id;
        let display_phys = self.compute_display_phys_size(window, cx);
        let svg_target_dim = display_phys.0.max(display_phys.1);
        let tier1_box = compute_tier1_underlay_box(display_phys);
        let seed_source = epoch_nanos_u64();

        self.active_load_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    load_path_in_background(
                        window_id,
                        path,
                        existing_nav,
                        bypass_cache,
                        requested_transform,
                        svg_target_dim,
                        tier1_box,
                        seed_source,
                        &settings,
                        cache,
                        coordinator,
                    )
                })
                .await;

            let _ = view.update_in(cx, |this, window, cx| {
                if this.active_load_gen != load_gen {
                    return;
                }

                match outcome {
                    LoadOutcome::Loaded {
                        decoded,
                        base_render_image,
                        render_image,
                        navigator,
                        subscription,
                    } => {
                        this.navigator = navigator;
                        this.active_subscription = Some(subscription);
                        this.active_base_render_image = Some(base_render_image);
                        this.replace_render_image(Some(render_image), window);
                        let (w, h) = decoded.base_size;
                        this.active_decoded = Some(decoded);
                        this.active_error = None;
                        this.viewport
                            .load_image((f64::from(w), f64::from(h)), preserve_transform);
                        this.sync_canvas_bounds_into_viewport(window);
                        this.sync_window_title(window);
                        this.start_animation_for_decoded(window, cx);
                        this.schedule_neighbor_preload(window, cx);
                        this.schedule_patch_refresh(0, window, cx);
                        cx.notify();
                    }
                    LoadOutcome::EmptyDir { navigator } => {
                        this.navigator = navigator;
                        this.cancel_neighbor_preload();
                        this.stop_animation();
                        this.active_subscription = None;
                        this.active_base_render_image = None;
                        this.replace_render_image(None, window);
                        this.replace_patch(None, window);
                        this.active_decoded = None;
                        this.active_error = None;
                        this.sync_window_title(window);
                        cx.notify();
                    }
                    LoadOutcome::Failed { navigator, error } => {
                        this.navigator = navigator;
                        this.cancel_neighbor_preload();
                        this.stop_animation();
                        this.active_subscription = None;
                        this.active_base_render_image = None;
                        this.replace_render_image(None, window);
                        this.replace_patch(None, window);
                        this.active_decoded = None;
                        this.active_error = Some(error);
                        this.sync_window_title(window);
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn trigger_open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self
            .active_decoded
            .as_ref()
            .and_then(|d| d.source.local_path())
            .and_then(|p| p.parent())
            .map(Path::to_path_buf);

        cx.spawn_in(window, async move |view, cx| {
            let dialog = build_open_file_dialog(initial_dir.as_deref());
            let Some(handles) = dialog.pick_files().await else {
                return;
            };
            let paths: Vec<PathBuf> = handles
                .into_iter()
                .map(|h| h.path().to_path_buf())
                .collect();
            let _ = view.update_in(cx, |this, window, cx| {
                this.handle_dropped_paths(&paths, window, cx);
            });
        })
        .detach();
    }

    fn navigate(&mut self, mode: NavMode, window: &mut Window, cx: &mut Context<Self>) {
        let random_u64 = epoch_nanos_u64();
        let Some(outcome) =
            self.navigator
                .compute_navigation(mode, self.settings.misc.loop_folders, random_u64)
        else {
            return;
        };
        let Some(entry) = self.navigator.entries().get(outcome.target_index) else {
            return;
        };
        let target_path = entry.path.clone();

        // When no image is currently errored and navigation resolved to the active entry, do nothing.
        if self.active_error.is_none()
            && self.navigator.current_index() == Some(outcome.target_index)
        {
            return;
        }
        let mut updated_nav = self.navigator.clone();
        let _ = updated_nav.update_current_index(&target_path, TargetOs::current());
        self.open_path(target_path, Some(updated_nav), false, false, window, cx);
    }

    fn reload_active_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .active_decoded
            .as_ref()
            .and_then(|d| d.source.local_path().map(Path::to_path_buf))
            .or_else(|| {
                self.navigator
                    .current_index()
                    .and_then(|i| self.navigator.entries().get(i))
                    .map(|e| e.path.clone())
            });
        if let Some(path) = target {
            self.open_path(path, None, true, true, window, cx);
        }
    }

    fn cancel_neighbor_preload(&mut self) {
        if let Some(cancel) = self.preload_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.preload_task = None;
    }

    fn schedule_neighbor_preload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_neighbor_preload();

        let mode = self.settings.misc.preloading_mode;
        if mode == PreloadMode::Disabled || self.navigator.entries().len() <= 1 {
            return;
        }

        let indices = self
            .navigator
            .preload_indices(mode.neighbor_distance(), self.settings.misc.loop_folders);
        let paths: Vec<PathBuf> = indices
            .into_iter()
            .filter_map(|i| self.navigator.entries().get(i).map(|e| e.path.clone()))
            .collect();
        if paths.is_empty() {
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.preload_cancel = Some(Arc::clone(&cancel));

        let (cache, coordinator) = {
            let app = cx.global::<AppState>();
            (Arc::clone(&app.cache), Arc::clone(&app.coordinator))
        };
        let display_phys = self.compute_display_phys_size(window, cx);
        let svg_target_dim = display_phys.0.max(display_phys.1);
        let tier1_box = compute_tier1_underlay_box(display_phys);

        self.preload_task = Some(cx.background_executor().spawn(async move {
            preload_neighbors_in_background(
                paths,
                svg_target_dim,
                tier1_box,
                cancel,
                cache,
                coordinator,
            );
        }));
    }

    fn current_underlay_logical_size(&self) -> Option<(u32, u32)> {
        let base = self.active_base_render_image.as_ref()?;
        let sz = base.size(0);
        let w = u32::try_from(sz.width.0).ok()?.max(1);
        let h = u32::try_from(sz.height.0).ok()?.max(1);
        if self.viewport.transform.rotation.swaps_axes() {
            Some((h, w))
        } else {
            Some((w, h))
        }
    }

    fn schedule_patch_refresh(
        &mut self,
        debounce_ms: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(decoded) = self.active_decoded.clone() else {
            self.patch_task = None;
            self.replace_patch(None, window);
            return;
        };
        if decoded.content.is_animated() {
            self.invalidate_patch(window);
            return;
        }
        let Some(base_render_image) = self.active_base_render_image.clone() else {
            self.patch_task = None;
            self.replace_patch(None, window);
            return;
        };
        let Some(underlay_size) = self.current_underlay_logical_size() else {
            return;
        };

        let plan = plan_render_with_underlay(
            &self.viewport,
            &self.settings.image,
            underlay_size,
            DEFAULT_MAX_GPU_UPLOAD_DIM,
        );

        let (source_patch, patch_output_px, filter) = match plan {
            RenderPlan::VisiblePatchOverlay {
                source_patch,
                patch_output_px,
                filter,
                ..
            } => (source_patch, patch_output_px, filter),
            RenderPlan::FullFrameRescale {
                target_px,
                filter: filter @ ResampleFilter::Nearest,
                ..
            } => {
                let (iw_f, ih_f) = self.viewport.logical_image_size();
                (
                    SourcePatchRect {
                        x: 0,
                        y: 0,
                        width: iw_f.round().max(1.0) as u32,
                        height: ih_f.round().max(1.0) as u32,
                    },
                    target_px,
                    filter,
                )
            }
            RenderPlan::BaseOnly { .. } | RenderPlan::FullFrameRescale { .. } => {
                self.invalidate_patch(window);
                return;
            }
        };

        self.patch_gen = self.patch_gen.saturating_add(1);
        let patch_gen = self.patch_gen;
        let load_gen = self.active_load_gen;
        let transform = self.viewport.transform;

        self.patch_task = Some(cx.spawn_in(window, async move |view, cx| {
            if debounce_ms > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(debounce_ms))
                    .await;
            }
            let built = cx
                .background_executor()
                .spawn(async move {
                    build_visible_patch_render_image(
                        &decoded,
                        &base_render_image,
                        source_patch,
                        patch_output_px,
                        transform,
                        filter,
                        DEFAULT_MAX_GPU_UPLOAD_DIM,
                    )
                })
                .await;

            if let Some(patch_img) = built {
                let _ = view.update_in(cx, |this, window, cx| {
                    if this.active_load_gen != load_gen
                        || this.patch_gen != patch_gen
                        || this.viewport.transform != transform
                    {
                        let _ = window.drop_image(patch_img);
                        return;
                    }
                    this.replace_patch(
                        Some(ActivePatch {
                            image: patch_img,
                            source_patch,
                            transform,
                        }),
                        window,
                    );
                    cx.notify();
                });
            }
        }));
    }

    fn rebuild_transformed_texture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(base) = self.active_base_render_image.clone() else {
            return;
        };
        self.invalidate_patch(window);

        let load_gen = self.active_load_gen;
        let transform = self.viewport.transform;
        if transform.is_identity() {
            self.transform_task = None;
            self.replace_render_image(Some(base), window);
            self.schedule_patch_refresh(0, window, cx);
            cx.notify();
            return;
        }

        self.transform_task = Some(cx.spawn_in(window, async move |view, cx| {
            let built = cx
                .background_executor()
                .spawn(async move { transform_render_image(&base, transform) })
                .await;

            if let Some(next_img) = built {
                let _ = view.update_in(cx, |this, window, cx| {
                    if this.active_load_gen != load_gen || this.viewport.transform != transform {
                        let _ = window.drop_image(next_img);
                        return;
                    }
                    this.replace_render_image(Some(next_img), window);
                    this.schedule_patch_refresh(0, window, cx);
                    cx.notify();
                });
            }
        }));
    }

    fn sync_canvas_bounds_into_viewport(&mut self, window: &Window) -> bool {
        let bounds = self.canvas_bounds;
        let vw = f64::from(bounds.size.width / px(1.0));
        let vh = f64::from(bounds.size.height / px(1.0));
        let dpr = f64::from(window.scale_factor()).max(0.25);

        if vw > 1.0
            && vh > 1.0
            && ((vw - self.viewport.viewport_size.0).abs() > 0.5
                || (vh - self.viewport.viewport_size.1).abs() > 0.5
                || (dpr - self.viewport.device_pixel_ratio).abs() > 0.01)
        {
            self.viewport.on_resize((vw, vh), dpr);
            return true;
        }
        false
    }

    fn canvas_local_cursor(&self, window_pos: Point<Pixels>) -> Option<(f64, f64)> {
        let bounds = self.canvas_bounds;
        if bounds.size.width <= px(1.0) || bounds.size.height <= px(1.0) {
            return None;
        }
        Some((
            f64::from((window_pos.x - bounds.origin.x) / px(1.0)),
            f64::from((window_pos.y - bounds.origin.y) / px(1.0)),
        ))
    }

    fn canvas_background_color(&self, _cx: &Context<Self>) -> gpui_kit::Rgba {
        if self.settings.window.bg_color_enabled
            && let Some((r, g, b)) = parse_hex_rgb(&self.settings.window.bg_color)
        {
            return rgb(((u32::from(r)) << 16) | ((u32::from(g)) << 8) | u32::from(b));
        }
        rgb(0x212121)
    }

    fn handle_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let phase = match event.touch_phase {
            TouchPhase::Started => GesturePhase::Started,
            TouchPhase::Moved => GesturePhase::Moved,
            TouchPhase::Ended | TouchPhase::Cancelled => GesturePhase::Ended,
        };
        let now_ms = epoch_millis_u64();
        let can_pan_x = self.active_decoded.is_some() && self.viewport.can_pan_horizontally();

        // DirectManipulation sends zero-delta `Ended` events: forward before NoOp checks
        // so single-shot inertia suppression resets reliably for the next gesture.
        if phase == GesturePhase::Ended {
            self.swipe_nav
                .on_scroll(GesturePhase::Ended, 0.0, 0.0, can_pan_x, now_ms);
            if self.patch_task.is_some() && self.active_decoded.is_some() {
                self.schedule_patch_refresh(0, window, cx);
            }
            return;
        }

        if self.active_decoded.is_none() && self.active_error.is_none() {
            return;
        }

        // Pure horizontal wheel tilt / legacy WM_MOUSEHWHEEL without modifiers.
        if let ScrollDelta::Lines(delta) = event.delta
            && delta.y.abs() < 1e-6
            && delta.x.abs() > 1e-6
            && !event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.shift
        {
            let dx = f64::from(delta.x) * 40.0;
            if can_pan_x {
                self.viewport.pan_by(dx, 0.0);
                self.schedule_patch_refresh(50, window, cx);
                cx.notify();
            } else {
                match self.swipe_nav.on_scroll(phase, dx, 0.0, false, now_ms) {
                    SwipeNavDecision::Next => self.navigate(NavMode::Next, window, cx),
                    SwipeNavDecision::Previous => self.navigate(NavMode::Previous, window, cx),
                    SwipeNavDecision::None => {}
                }
            }
            return;
        }

        let (source, dx, dy) = match event.delta {
            ScrollDelta::Pixels(delta) => (
                ScrollSource::TouchpadSwipe,
                f64::from(delta.x / px(1.0)),
                f64::from(delta.y / px(1.0)),
            ),
            ScrollDelta::Lines(delta) => (
                ScrollSource::DiscreteMouseWheel,
                f64::from(delta.x) * 40.0,
                f64::from(delta.y) * 40.0,
            ),
        };
        let input = ScrollInput {
            source,
            delta_x: dx,
            delta_y: if source == ScrollSource::DiscreteMouseWheel {
                // Wheel notches in `route_scroll_input` use line delta magnitude.
                match event.delta {
                    ScrollDelta::Lines(d) => f64::from(d.y),
                    ScrollDelta::Pixels(d) => f64::from(d.y / px(1.0)),
                }
            } else {
                dy
            },
            ctrl: event.modifiers.control,
            alt: event.modifiers.alt,
            shift: event.modifiers.shift,
        };

        match route_scroll_input(input, &self.settings.image) {
            ScrollAction::Zoom { factor } => {
                self.swipe_nav.reset();
                if self.active_decoded.is_some() {
                    let cursor = self.canvas_local_cursor(event.position);
                    self.viewport
                        .zoom_by(factor, cursor, self.settings.image.cursor_zoom);
                    self.invalidate_patch(window);
                    self.schedule_patch_refresh(50, window, cx);
                    cx.notify();
                }
            }
            ScrollAction::Pan { dx, dy } => {
                if source == ScrollSource::TouchpadSwipe
                    && !event.modifiers.alt
                    && !event.modifiers.shift
                {
                    match self.swipe_nav.on_scroll(phase, dx, dy, can_pan_x, now_ms) {
                        SwipeNavDecision::Next => {
                            self.navigate(NavMode::Next, window, cx);
                            return;
                        }
                        SwipeNavDecision::Previous => {
                            self.navigate(NavMode::Previous, window, cx);
                            return;
                        }
                        SwipeNavDecision::None => {}
                    }
                }
                if self.active_decoded.is_some() {
                    self.viewport.pan_by(dx, dy);
                    self.schedule_patch_refresh(50, window, cx);
                    cx.notify();
                }
            }
            ScrollAction::NoOp => {}
        }
    }

    fn handle_pinch(&mut self, event: &PinchEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.swipe_nav.reset();
        if self.active_decoded.is_none() {
            return;
        }
        if event.phase == TouchPhase::Started && event.delta.abs() < 1e-6 {
            return;
        }
        if event.delta.abs() >= 1e-6 {
            let factor = (1.0 + f64::from(event.delta)).max(0.01);
            let cursor = self.canvas_local_cursor(event.position);
            self.viewport
                .zoom_by(factor, cursor, self.settings.image.cursor_zoom);
            self.invalidate_patch(window);
            let debounce_ms = if event.phase == TouchPhase::Ended {
                0
            } else {
                50
            };
            self.schedule_patch_refresh(debounce_ms, window, cx);
            cx.notify();
        } else if event.phase == TouchPhase::Ended
            && (self.patch_task.is_some() || self.active_patch.is_none())
        {
            self.schedule_patch_refresh(0, window, cx);
        }
    }
}

impl Render for ViewerWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title_text = self.formatted_title();
        let bg_color = self.canvas_background_color(cx);
        let show_titlebar = !self.hide_titlebar && !window.is_fullscreen();
        let entity = cx.entity();

        let error_overlay = self.active_error.as_ref().map(|err| {
            let text = i18n::format_open_failed(&err.file_name, &err.reason, err.code);
            let dark_ink = if self.settings.window.bg_color_enabled {
                error_overlay_uses_dark_text(&self.settings.window.bg_color)
            } else {
                false
            };
            (text, dark_ink)
        });

        let canvas_element = canvas(
            move |bounds, window, cx| {
                entity.update(cx, |this, cx| {
                    this.canvas_bounds = bounds;
                    if this.sync_canvas_bounds_into_viewport(window) {
                        this.invalidate_patch(window);
                        this.schedule_patch_refresh(50, window, cx);
                    }
                    let decoded = this.active_decoded.as_ref()?;
                    let render_image = this.active_render_image.clone()?;
                    let active_patch = this
                        .active_patch
                        .as_ref()
                        .filter(|p| p.transform == this.viewport.transform)
                        .cloned();
                    let frame_index = this
                        .animation
                        .as_ref()
                        .map(AnimationController::current_frame)
                        .unwrap_or(0)
                        .min(render_image.frame_count().saturating_sub(1));
                    Some(CanvasPaintState {
                        render_image,
                        active_patch,
                        frame_index,
                        has_alpha: decoded.has_alpha,
                        eff_scale: this.viewport.effective_scale(),
                        image_rect: this.viewport.screen_rect(),
                    })
                })
            },
            move |bounds, prepaint, window, _cx| {
                let Some(state) = prepaint else {
                    return;
                };
                let image_bounds = Bounds::new(
                    point(
                        bounds.origin.x + px(state.image_rect.x as f32),
                        bounds.origin.y + px(state.image_rect.y as f32),
                    ),
                    size(
                        px(state.image_rect.width as f32),
                        px(state.image_rect.height as f32),
                    ),
                );
                let visible_image = bounds.intersect(&image_bounds);
                if visible_image.size.width <= Pixels::ZERO
                    || visible_image.size.height <= Pixels::ZERO
                {
                    return;
                }

                let patch_draw = state.active_patch.and_then(|patch| {
                    let patch_rect = compute_patch_screen_rect(
                        state.image_rect,
                        state.eff_scale,
                        patch.source_patch,
                    );
                    let patch_bounds = Bounds::new(
                        point(
                            bounds.origin.x + px(patch_rect.x as f32),
                            bounds.origin.y + px(patch_rect.y as f32),
                        ),
                        size(px(patch_rect.width as f32), px(patch_rect.height as f32)),
                    );
                    let visible_patch = bounds.intersect(&patch_bounds);
                    (visible_patch.size.width > Pixels::ZERO
                        && visible_patch.size.height > Pixels::ZERO)
                        .then(|| {
                            let covers = patch_covers_visible_rect(patch_bounds, visible_image);
                            (patch.image, patch_bounds, covers)
                        })
                });

                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    match patch_draw {
                        Some((patch_img, patch_bounds, true)) => {
                            let _ = window.paint_image(
                                patch_bounds,
                                patch_bounds,
                                Corners::default(),
                                patch_img,
                                0,
                                false,
                            );
                        }
                        Some((patch_img, patch_bounds, false)) if !state.has_alpha => {
                            let _ = window.paint_image(
                                image_bounds,
                                image_bounds,
                                Corners::default(),
                                state.render_image,
                                state.frame_index,
                                false,
                            );
                            let _ = window.paint_image(
                                patch_bounds,
                                patch_bounds,
                                Corners::default(),
                                patch_img,
                                0,
                                false,
                            );
                        }
                        _ => {
                            let _ = window.paint_image(
                                image_bounds,
                                image_bounds,
                                Corners::default(),
                                state.render_image,
                                state.frame_index,
                                false,
                            );
                        }
                    }
                });
            },
        )
        .size_full();

        let mut canvas_area = div()
            .id("image-canvas")
            .relative()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                this.handle_scroll(event, window, cx);
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, window, cx| {
                this.handle_pinch(event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    if event.click_count == 2 {
                        this.toggle_fullscreen(window, cx);
                    } else if event.modifiers.control
                        && this.settings.window.ctrl_drag_window
                        && !window.is_fullscreen()
                    {
                        window.start_window_move();
                    } else if this.active_decoded.is_some() {
                        this.drag_pan_last_pos = Some(event.position);
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if !event.dragging() {
                    this.drag_pan_last_pos = None;
                    return;
                }
                if let Some(prev) = this.drag_pan_last_pos {
                    let dx = f64::from((event.position.x - prev.x) / px(1.0));
                    let dy = f64::from((event.position.y - prev.y) / px(1.0));
                    this.drag_pan_last_pos = Some(event.position);
                    this.viewport.pan_by(dx, dy);
                    this.schedule_patch_refresh(50, window, cx);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.drag_pan_last_pos = None;
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, _, window, cx| {
                    if this.active_decoded.is_some() {
                        this.viewport.reset_zoom();
                        this.invalidate_patch(window);
                        this.schedule_patch_refresh(0, window, cx);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    this.navigate(NavMode::Previous, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    this.navigate(NavMode::Next, window, cx);
                }),
            )
            .child(canvas_element);

        if let Some((text, dark_ink)) = error_overlay {
            let fg = if dark_ink {
                rgb(0x000000)
            } else {
                rgb(0xFFFFFF)
            };
            canvas_area = canvas_area.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .child(div().text_center().text_color(fg).text_sm().child(text)),
            );
        }

        let mut root = div()
            .id("viewer-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(bg_color)
            .key_context("Viewer")
            .track_focus(&self.focus_handle)
            .drag_over::<ExternalPaths>(|style, _, _, _| {
                style.border_2().border_color(rgb(0x3b82f6))
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.handle_dropped_paths(paths.paths(), window, cx);
            }))
            .on_action(|_: &Quit, _, cx| cx.quit())
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_action(|_: &NewWindow, _, cx| open_viewer_window(None, 32.0, cx))
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                this.trigger_open_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ReloadFile, window, cx| {
                this.reload_active_file(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FirstFile, window, cx| {
                this.navigate(NavMode::First, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousFile, window, cx| {
                this.navigate(NavMode::Previous, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextFile, window, cx| {
                this.navigate(NavMode::Next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &LastFile, window, cx| {
                this.navigate(NavMode::Last, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RandomFile, window, cx| {
                this.navigate(NavMode::Random, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport
                        .zoom_step(true, this.settings.image.scale_factor, None, false);
                    this.invalidate_patch(window);
                    this.schedule_patch_refresh(0, window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport
                        .zoom_step(false, this.settings.image.scale_factor, None, false);
                    this.invalidate_patch(window);
                    this.schedule_patch_refresh(0, window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ResetZoom, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport.reset_zoom();
                    this.invalidate_patch(window);
                    this.schedule_patch_refresh(0, window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &OriginalSize, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport.toggle_original_size();
                    this.invalidate_patch(window);
                    this.schedule_patch_refresh(0, window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &RotateRight, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport.rotate_right();
                    this.rebuild_transformed_texture(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &RotateLeft, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport.rotate_left();
                    this.rebuild_transformed_texture(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Mirror, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport.mirror();
                    this.rebuild_transformed_texture(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Flip, window, cx| {
                if this.active_decoded.is_some() {
                    this.viewport.flip();
                    this.rebuild_transformed_texture(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Pause, window, cx| {
                if let Some(anim) = this.animation.as_mut() {
                    anim.toggle_pause();
                    this.schedule_animation_tick(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &NextFrame, window, cx| {
                if let Some(anim) = this.animation.as_mut() {
                    anim.set_paused(true);
                    anim.next_frame();
                    this.schedule_animation_tick(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &DecreaseSpeed, window, cx| {
                if let Some(anim) = this.animation.as_mut() {
                    anim.decrease_speed();
                    this.schedule_animation_tick(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ResetSpeed, window, cx| {
                if let Some(anim) = this.animation.as_mut() {
                    anim.reset_speed();
                    this.schedule_animation_tick(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &IncreaseSpeed, window, cx| {
                if let Some(anim) = this.animation.as_mut() {
                    anim.increase_speed();
                    this.schedule_animation_tick(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleTitlebar, _, cx| {
                this.hide_titlebar = !this.hide_titlebar;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleFullscreen, window, cx| {
                this.toggle_fullscreen(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyFilePath, _, cx| {
                if let Some(path) = this
                    .active_decoded
                    .as_ref()
                    .and_then(|d| d.source.local_path())
                {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                        path.to_string_lossy().into_owned(),
                    ));
                }
            }));

        if show_titlebar {
            root = root.child(TitleBar::new().child(div().text_sm().child(title_text)));
        }

        root.child(canvas_area)
    }
}

fn build_cache_key(
    target_file: &Path,
    svg_target_dim: u32,
    color_policy: ColorPolicy,
) -> (CacheKey, u64) {
    let file_meta = fs::metadata(target_file).ok();
    let file_size = file_meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified_ns = file_meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128);

    let canonical_path =
        fs::canonicalize(target_file).unwrap_or_else(|_| target_file.to_path_buf());
    let is_svg = target_file
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));

    let key = CacheKey {
        canonical_path,
        file_size,
        modified_ns,
        decode_params: DecodeCacheParams {
            svg_target_dim: is_svg.then_some(svg_target_dim),
            color_policy,
        },
    };
    (key, file_size)
}

#[allow(clippy::too_many_arguments)]
fn load_path_in_background(
    window_id: WindowId,
    input_path: PathBuf,
    existing_nav: Option<FolderNavigator>,
    bypass_cache: bool,
    requested_transform: ViewTransform,
    svg_target_dim: u32,
    tier1_box: (u32, u32),
    seed_source: u64,
    settings: &Settings,
    cache: Arc<parking_lot::Mutex<imgpui_core::cache::ImageCache<Arc<RenderImage>>>>,
    coordinator: Arc<LoadCoordinator>,
) -> LoadOutcome {
    let mut nav = existing_nav.unwrap_or_default();
    let has_existing_entries = !nav.entries().is_empty();

    let meta = match fs::metadata(&input_path) {
        Ok(m) => m,
        Err(err) => {
            let decode_err = DecodeError::Io {
                detail: err.to_string(),
            };
            return LoadOutcome::Failed {
                navigator: nav,
                error: display_error_for_decode(&input_path, &decode_err),
            };
        }
    };

    let target_file = if meta.is_dir() {
        nav.scan_directory(
            &input_path,
            settings.misc.sort_mode,
            settings.misc.sort_descending,
            settings.misc.skip_hidden,
            settings.misc.allow_mime_content_detection,
            seed_source,
        );
        let Some(first) = nav.entries().first().map(|e| e.path.clone()) else {
            return LoadOutcome::EmptyDir { navigator: nav };
        };
        let _ = nav.update_current_index(&first, TargetOs::current());
        first
    } else {
        if !has_existing_entries
            && let Some(parent) = input_path.parent()
            && !parent.as_os_str().is_empty()
        {
            nav.scan_directory(
                parent,
                settings.misc.sort_mode,
                settings.misc.sort_descending,
                settings.misc.skip_hidden,
                settings.misc.allow_mime_content_detection,
                seed_source,
            );
            let _ = nav.update_current_index(&input_path, TargetOs::current());
        } else if has_existing_entries {
            let _ = nav.update_current_index(&input_path, TargetOs::current());
        }
        input_path
    };

    let decode_opts = DecodeOptions {
        svg_target_dim,
        ..DecodeOptions::default()
    };
    let (key, _file_size) = build_cache_key(&target_file, svg_target_dim, decode_opts.color_policy);
    let ticket = coordinator.begin_window_load(window_id, key.clone());

    if !bypass_cache {
        let hit = {
            let mut guard = cache.lock();
            guard.get(&key).and_then(|entry| {
                entry
                    .display_ready
                    .clone()
                    .map(|img| (Arc::clone(&entry.decoded), img))
            })
        };
        if let Some((decoded, base_render_image)) = hit {
            let render_image = transform_render_image(&base_render_image, requested_transform)
                .unwrap_or_else(|| Arc::clone(&base_render_image));
            return LoadOutcome::Loaded {
                decoded,
                base_render_image,
                render_image,
                navigator: nav,
                subscription: ticket.subscription,
            };
        }
    }

    let raw_decoded = match decode_path(
        &target_file,
        ImageSource::File(target_file.clone()),
        &decode_opts,
    ) {
        Ok(img) => img,
        Err(err) => {
            return LoadOutcome::Failed {
                navigator: nav,
                error: display_error_for_decode(&target_file, &err),
            };
        }
    };

    let (decoded, base_render_image, byte_len) =
        match into_display_ready(raw_decoded, tier1_box, DEFAULT_MAX_GPU_UPLOAD_DIM) {
            Ok(parts) => parts,
            Err(err) => {
                return LoadOutcome::Failed {
                    navigator: nav,
                    error: display_error_for_decode(&target_file, &err),
                };
            }
        };
    let decoded = Arc::new(decoded);

    {
        let mut guard = cache.lock();
        guard.insert(
            key,
            CachedImage::with_display_ready(
                Arc::clone(&decoded),
                Arc::clone(&base_render_image),
                byte_len,
            ),
        );
    }

    let render_image = transform_render_image(&base_render_image, requested_transform)
        .unwrap_or_else(|| Arc::clone(&base_render_image));

    LoadOutcome::Loaded {
        decoded,
        base_render_image,
        render_image,
        navigator: nav,
        subscription: ticket.subscription,
    }
}

fn preload_neighbors_in_background(
    paths: Vec<PathBuf>,
    svg_target_dim: u32,
    tier1_box: (u32, u32),
    cancel: Arc<AtomicBool>,
    cache: Arc<parking_lot::Mutex<imgpui_core::cache::ImageCache<Arc<RenderImage>>>>,
    coordinator: Arc<LoadCoordinator>,
) {
    let decode_opts = DecodeOptions {
        svg_target_dim,
        ..DecodeOptions::default()
    };

    for path in paths {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let (key, file_size) = build_cache_key(&path, svg_target_dim, decode_opts.color_policy);

        // Header pre-check (`REQ-CORE-019`) without holding cache lock across disk decode.
        let skip = {
            let guard = cache.lock();
            if guard.contains(&key) {
                true
            } else if let Some((w, h)) = probe_header_dimensions(&path) {
                guard.should_skip_preload_estimated(w, h, 1)
            } else {
                guard.should_skip_preload_fallback(file_size)
            }
        };
        if skip || cancel.load(Ordering::Acquire) {
            continue;
        }

        let (is_leader, job_cancel, _subscription) = coordinator.begin_preload(key.clone());
        if !is_leader || job_cancel.load(Ordering::Acquire) {
            continue;
        }

        let Ok(raw_decoded) = decode_path(&path, ImageSource::File(path.clone()), &decode_opts)
        else {
            continue;
        };
        if cancel.load(Ordering::Acquire) || job_cancel.load(Ordering::Acquire) {
            continue;
        }
        let Ok((decoded, render_image, byte_len)) =
            into_display_ready(raw_decoded, tier1_box, DEFAULT_MAX_GPU_UPLOAD_DIM)
        else {
            continue;
        };
        if cancel.load(Ordering::Acquire) {
            return;
        }

        let mut guard = cache.lock();
        guard.insert(
            key,
            CachedImage::with_display_ready(Arc::new(decoded), render_image, byte_len),
        );
    }
}

fn display_error_for_decode(path: &Path, err: &DecodeError) -> DisplayError {
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    DisplayError {
        file_name,
        reason: i18n::format_localized_error(err),
        code: err.numeric_code(),
    }
}

fn epoch_nanos_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
}

fn epoch_millis_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_covers_visible_rect_checks_exact_tolerance_and_partial_pan() {
        let visible = Bounds::new(point(px(10.0), px(20.0)), size(px(300.0), px(200.0)));

        // Full exact coverage.
        assert!(patch_covers_visible_rect(visible, visible));

        // Slight overshoot around edges.
        let larger = Bounds::new(point(px(9.0), px(19.0)), size(px(302.0), px(202.0)));
        assert!(patch_covers_visible_rect(larger, visible));

        // Within f32 rounding tolerance (1e-3 <= 0.01).
        let almost = Bounds::new(point(px(10.001), px(20.001)), size(px(299.998), px(199.998)));
        assert!(patch_covers_visible_rect(almost, visible));

        // Partial coverage after panning past patch edge.
        let panned = Bounds::new(point(px(15.0), px(20.0)), size(px(300.0), px(200.0)));
        assert!(!patch_covers_visible_rect(panned, visible));
    }
}
