//! Pure `f64` viewport math, scroll/touchpad input router, render-plan matrix,
//! visible-patch cropper, and window auto-resize math (`03-viewport-and-rendering.md`,
//! `REQ-WIN-010`).

use crate::config::{FitMode, ImageSettings, ScrollBehavior, WindowResizeMode};
use crate::decode::{PixelLayout, RgbaFrame, StaticFrame, alloc_exact_zeroed, exact_pixel_bytes};
use crate::error::DecodeError;

/// Target cap for GPU texture uploads (`REQ-VIEW-014`; verified in `SPIKE-06`).
pub const DEFAULT_MAX_GPU_UPLOAD_DIM: u32 = 8192;

/// Minimum display-fit Tier-1 underlay cap dimension (`REQ-VIEW-014`).
pub const MIN_TIER1_UNDERLAY_DIM: u32 = 1024;

/// Maximum display-fit Tier-1 underlay cap dimension (`REQ-VIEW-014`).
pub const MAX_TIER1_UNDERLAY_DIM: u32 = 2048;

/// Computes adaptive Tier-1 underlay bounding box `(max_w, max_h)` clamped to `[1024, 2048]`.
pub fn compute_tier1_underlay_box(display_phys: (u32, u32)) -> (u32, u32) {
    (
        display_phys
            .0
            .clamp(MIN_TIER1_UNDERLAY_DIM, MAX_TIER1_UNDERLAY_DIM),
        display_phys
            .1
            .clamp(MIN_TIER1_UNDERLAY_DIM, MAX_TIER1_UNDERLAY_DIM),
    )
}

/// Scales `(width, height)` uniformly to fit within `(max_w, max_h)` while preserving aspect ratio.
/// Images already inside `(max_w, max_h)` are never upscaled.
pub fn fit_within_box(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let w = width.max(1);
    let h = height.max(1);
    let mw = max_w.max(1);
    let mh = max_h.max(1);
    if w <= mw && h <= mh {
        return (w, h);
    }
    let scale = (mw as f64 / w as f64).min(mh as f64 / h as f64);
    (
        (w as f64 * scale).round().clamp(1.0, mw as f64) as u32,
        (h as f64 * scale).round().clamp(1.0, mh as f64) as u32,
    )
}

/// Relative scale threshold above which full-frame Tier-2 scaling stops (`REQ-VIEW-015`).
pub const MAX_EXPENSIVE_SCALING_SCALE: f64 = 3.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Rotation {
    #[default]
    Deg0 = 0,
    Deg90 = 90,
    Deg180 = 180,
    Deg270 = 270,
}

impl Rotation {
    pub fn rotate_cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn rotate_ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    pub fn degrees(self) -> u16 {
        self as u16
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewTransform {
    pub rotation: Rotation,
    pub mirrored: bool,
    pub flipped: bool,
}

impl ViewTransform {
    pub fn is_identity(self) -> bool {
        self.rotation == Rotation::Deg0 && !self.mirrored && !self.flipped
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl RectF {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn center(self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn intersection_area(self, other: Self) -> f64 {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        if right > left && bottom > top {
            (right - left) * (bottom - top)
        } else {
            0.0
        }
    }
}

/// Pure viewport state machine (`03-viewport-and-rendering.md §1`).
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportState {
    pub viewport_size: (f64, f64),
    pub device_pixel_ratio: f64,
    pub base_image_size: (f64, f64),
    pub transform: ViewTransform,
    pub fit_mode: FitMode,
    pub past_actual_size: bool,
    pub is_original_size: bool,
    pub fit_scale: f64,
    pub relative_scale: f64,
    pub pan_offset: (f64, f64),
}

impl ViewportState {
    pub fn new(
        viewport_size: (f64, f64),
        device_pixel_ratio: f64,
        base_image_size: (f64, f64),
        fit_mode: FitMode,
        past_actual_size: bool,
    ) -> Self {
        let mut state = Self {
            viewport_size: (viewport_size.0.max(1.0), viewport_size.1.max(1.0)),
            device_pixel_ratio: device_pixel_ratio.max(0.25),
            base_image_size: (base_image_size.0.max(1.0), base_image_size.1.max(1.0)),
            transform: ViewTransform::default(),
            fit_mode,
            past_actual_size,
            is_original_size: false,
            fit_scale: 1.0,
            relative_scale: 1.0,
            pan_offset: (0.0, 0.0),
        };
        state.reset_zoom();
        state
    }

    /// Logical image dimensions after user `Rotation` (`REQ-VIEW-001`).
    pub fn logical_image_size(&self) -> (f64, f64) {
        if self.transform.rotation.swaps_axes() {
            (self.base_image_size.1, self.base_image_size.0)
        } else {
            self.base_image_size
        }
    }

    /// Physical 1:1 scale in `px_log / px_img` (`REQ-VIEW-002`).
    pub fn actual_scale(&self) -> f64 {
        1.0 / self.device_pixel_ratio
    }

    /// Current effective display scale in `px_log / px_img`.
    pub fn effective_scale(&self) -> f64 {
        self.fit_scale * self.relative_scale
    }

    /// Human-facing zoom percentage relative to physical 1:1 (`100.0` = 1:1).
    pub fn display_zoom_percent(&self) -> f64 {
        (self.effective_scale() / self.actual_scale()) * 100.0
    }

    /// Rendered logical size `(R_w, R_h)` in logical pixels.
    pub fn rendered_logical_size(&self) -> (f64, f64) {
        let (iw, ih) = self.logical_image_size();
        let s = self.effective_scale();
        (iw * s, ih * s)
    }

    /// Returns `true` when the image exceeds viewport width and can pan horizontally.
    pub fn can_pan_horizontally(&self) -> bool {
        self.rendered_logical_size().0 > self.viewport_size.0 + 0.5
    }

    /// Target physical pixel dimensions `(round(R_w * dpr), round(R_h * dpr))`.
    pub fn target_physical_size(&self) -> (u32, u32) {
        let (rw, rh) = self.rendered_logical_size();
        let pw = (rw * self.device_pixel_ratio).round().max(1.0) as u32;
        let ph = (rh * self.device_pixel_ratio).round().max(1.0) as u32;
        (pw, ph)
    }

    /// Screen rectangle of the rendered image inside the canvas viewport (`px_log`).
    pub fn screen_rect(&self) -> RectF {
        let (rw, rh) = self.rendered_logical_size();
        let cx = self.viewport_size.0 / 2.0 + self.pan_offset.0;
        let cy = self.viewport_size.1 / 2.0 + self.pan_offset.1;
        RectF::new(cx - rw / 2.0, cy - rh / 2.0, rw, rh)
    }

    /// Recomputes `fit_scale` from viewport, logical image, `fit_mode`, and `past_actual_size`.
    fn recompute_fit_scale(&mut self) {
        let (vw, vh) = self.viewport_size;
        let (iw, ih) = self.logical_image_size();
        let raw_fit = match self.fit_mode {
            FitMode::FitWhole => (vw / iw).min(vh / ih),
            FitMode::FitHeight => vh / ih,
            FitMode::FitWidth => vw / iw,
        };
        let actual = self.actual_scale();
        self.fit_scale = if self.past_actual_size {
            raw_fit
        } else {
            raw_fit.min(actual)
        }
        .max(1e-9);
    }

    /// Clamps `pan_offset` per axis (`REQ-VIEW-011`).
    pub fn clamp_pan(&mut self) {
        let (rw, rh) = self.rendered_logical_size();
        let (vw, vh) = self.viewport_size;

        self.pan_offset.0 = if rw <= vw {
            0.0
        } else {
            let max_pan = (rw - vw) / 2.0;
            self.pan_offset.0.clamp(-max_pan, max_pan)
        };

        self.pan_offset.1 = if rh <= vh {
            0.0
        } else {
            let max_pan = (rh - vh) / 2.0;
            self.pan_offset.1.clamp(-max_pan, max_pan)
        };
    }

    /// Returns to Fit mode (`REQ-VIEW-003`).
    pub fn reset_zoom(&mut self) {
        self.is_original_size = false;
        self.recompute_fit_scale();
        self.relative_scale = 1.0;
        self.pan_offset = (0.0, 0.0);
        self.clamp_pan();
    }

    /// Toggles between exact physical 1:1 Original Size and Fit mode (`REQ-VIEW-004`).
    pub fn toggle_original_size(&mut self) {
        if self.is_original_size {
            self.reset_zoom();
        } else {
            self.recompute_fit_scale();
            self.is_original_size = true;
            self.relative_scale = self.actual_scale() / self.fit_scale;
            self.pan_offset = (0.0, 0.0);
            self.clamp_pan();
        }
    }

    /// Updates viewport dimensions and/or `dpr` (`REQ-VIEW-005`).
    pub fn on_resize(&mut self, viewport_size: (f64, f64), dpr: f64) {
        self.viewport_size = (viewport_size.0.max(1.0), viewport_size.1.max(1.0));
        self.device_pixel_ratio = dpr.max(0.25);

        if self.is_original_size {
            self.recompute_fit_scale();
            self.relative_scale = self.actual_scale() / self.fit_scale;
            self.clamp_pan();
        } else {
            self.reset_zoom();
        }
    }

    /// Zooms by multiplier `factor` (`> 1.0` zoom in, `< 1.0` zoom out), optionally anchored
    /// at `cursor` (`REQ-VIEW-006`, `REQ-VIEW-008`).
    pub fn zoom_by(&mut self, factor: f64, cursor: Option<(f64, f64)>, cursor_zoom: bool) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let orig_rel = self.actual_scale() / self.fit_scale;
        let min_rel = 0.01_f64.min(orig_rel);
        let max_rel = 500.0_f64.max(orig_rel);

        let old_rel = self.relative_scale;
        let new_rel = (old_rel * factor).clamp(min_rel, max_rel);
        let k = new_rel / old_rel;

        // Every manual zoom exits pinned Original Size mode (`REQ-VIEW-006`).
        self.is_original_size = false;

        if (k - 1.0).abs() < 1e-12 {
            return;
        }

        self.relative_scale = new_rel;

        let cursor_inside = cursor.filter(|&(cx, cy)| {
            cursor_zoom
                && cx >= 0.0
                && cx <= self.viewport_size.0
                && cy >= 0.0
                && cy <= self.viewport_size.1
        });

        if let Some((cx, cy)) = cursor_inside {
            let center_x = self.viewport_size.0 / 2.0;
            let center_y = self.viewport_size.1 / 2.0;
            let p_rel_x = cx - center_x - self.pan_offset.0;
            let p_rel_y = cy - center_y - self.pan_offset.1;
            self.pan_offset.0 = cx - center_x - p_rel_x * k;
            self.pan_offset.1 = cy - center_y - p_rel_y * k;
        } else {
            self.pan_offset.0 *= k;
            self.pan_offset.1 *= k;
        }

        self.clamp_pan();
    }

    /// Discrete keyboard / mouse-wheel step zoom (`REQ-VIEW-007`).
    pub fn zoom_step(
        &mut self,
        zoom_in: bool,
        scale_factor_percent: u16,
        cursor: Option<(f64, f64)>,
        cursor_zoom: bool,
    ) {
        let step = 1.0 + (scale_factor_percent.clamp(1, 200) as f64 / 100.0);
        let factor = if zoom_in { step } else { 1.0 / step };
        self.zoom_by(factor, cursor, cursor_zoom);
    }

    /// Pans the image by logical pixel delta `(dx, dy)` and applies pan clamp (`REQ-VIEW-011`).
    pub fn pan_by(&mut self, dx: f64, dy: f64) {
        self.pan_offset.0 += dx;
        self.pan_offset.1 += dy;
        self.clamp_pan();
    }

    pub fn rotate_right(&mut self) {
        self.transform.rotation = self.transform.rotation.rotate_cw();
        self.reset_zoom();
    }

    pub fn rotate_left(&mut self) {
        self.transform.rotation = self.transform.rotation.rotate_ccw();
        self.reset_zoom();
    }

    pub fn mirror(&mut self) {
        self.transform.mirrored = !self.transform.mirrored;
        self.reset_zoom();
    }

    pub fn flip(&mut self) {
        self.transform.flipped = !self.transform.flipped;
        self.reset_zoom();
    }

    /// Loads a new image. `preserve_transform` is `true` ONLY for `Reload File` (`REQ-VIEW-013`).
    pub fn load_image(&mut self, base_image_size: (f64, f64), preserve_transform: bool) {
        self.base_image_size = (base_image_size.0.max(1.0), base_image_size.1.max(1.0));
        if !preserve_transform {
            self.transform = ViewTransform::default();
        }
        self.reset_zoom();
    }
}

/// Classified hardware source for scroll / gesture routing (`REQ-VIEW-009..010`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollSource {
    DiscreteMouseWheel,
    TouchpadSwipe,
    /// Native pinch gesture OR Windows 11 synthetic `Ctrl + smooth WM_MOUSEWHEEL`.
    TouchpadPinch,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollInput {
    pub source: ScrollSource,
    /// Raw scroll deltas (`+y` = scroll up / zoom in).
    pub delta_x: f64,
    pub delta_y: f64,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollAction {
    Zoom { factor: f64 },
    Pan { dx: f64, dy: f64 },
    NoOp,
}

/// Pixel scroll distance equivalent to one discrete wheel step when zooming with a touchpad.
const TOUCHPAD_ZOOM_PIXELS_PER_STEP: f64 = 80.0;

/// Routes mouse wheel / touchpad swipe / pinch per `REQ-VIEW-009` (Win11 Precision Touchpad fix).
///
/// Invariant: `TouchpadPinch` and `Ctrl + scroll` ALWAYS zoom — never invert to pan.
pub fn route_scroll_input(input: ScrollInput, settings: &ImageSettings) -> ScrollAction {
    let should_zoom = if input.source == ScrollSource::TouchpadPinch || input.ctrl {
        true
    } else if input.alt {
        false
    } else {
        match (settings.scroll_behavior, input.source) {
            (ScrollBehavior::Zoom, _) => true,
            (ScrollBehavior::Scroll, _) => false,
            (ScrollBehavior::Auto, ScrollSource::DiscreteMouseWheel) => true,
            (ScrollBehavior::Auto, ScrollSource::TouchpadSwipe) => false,
            (_, ScrollSource::TouchpadPinch) => true,
        }
    };

    if should_zoom {
        if input.delta_y.abs() < 1e-9 {
            return ScrollAction::NoOp;
        }
        let step_ratio = settings.scale_factor.clamp(1, 200) as f64 / 100.0;
        let use_fractional = settings.fractional_zoom
            || matches!(
                input.source,
                ScrollSource::TouchpadPinch | ScrollSource::TouchpadSwipe
            );
        let mag = if use_fractional {
            let normalized_delta = if input.source == ScrollSource::TouchpadSwipe {
                input.delta_y.abs() / TOUCHPAD_ZOOM_PIXELS_PER_STEP
            } else {
                input.delta_y.abs()
            };
            step_ratio * normalized_delta
        } else {
            step_ratio
        };
        let base_factor = 1.0 + mag;
        let factor = if input.delta_y > 0.0 {
            base_factor
        } else {
            1.0 / base_factor
        };
        ScrollAction::Zoom { factor }
    } else {
        let (dx, dy) = if input.shift {
            (input.delta_y, input.delta_x)
        } else {
            (input.delta_x, input.delta_y)
        };
        if dx.abs() < 1e-9 && dy.abs() < 1e-9 {
            ScrollAction::NoOp
        } else {
            ScrollAction::Pan { dx, dy }
        }
    }
}

/// Minimum horizontal touchpad travel (logical px) required to trigger swipe navigation.
pub const SWIPE_NAV_THRESHOLD_PX: f64 = 55.0;
/// Minimum horizontal-to-vertical ratio to disambiguate a swipe from a vertical scroll.
pub const SWIPE_HORIZONTAL_DOMINANCE: f64 = 1.4;
/// Fallback idle gap (ms) resetting gesture state if the driver omits `Ended` events.
pub const SWIPE_IDLE_RESET_MS: u64 = 240;

/// Platform-independent gesture phase for [`TouchpadSwipeNavigator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GesturePhase {
    Started,
    Moved,
    Ended,
}

/// Navigation outcome emitted by [`TouchpadSwipeNavigator::on_scroll`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwipeNavDecision {
    None,
    Previous,
    Next,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum SwipeGestureMode {
    #[default]
    Idle,
    Tracking {
        accum_x: f64,
        accum_y: f64,
    },
    LockedPan,
    Consumed,
}

/// Stateful disambiguator for two-finger touchpad swipes (`REQ-VIEW-009`, `AC-VIEW-004`).
///
/// Swipes left/right switch images (`Next` / `Previous`) naturally when the image fits
/// horizontally, fire strictly once per gesture (ignoring trailing inertia), and lock
/// to panning when the image is wider than the viewport (`can_pan_horizontally == true`).
#[derive(Debug, Default, Clone)]
pub struct TouchpadSwipeNavigator {
    mode: SwipeGestureMode,
    last_event_ms: Option<u64>,
}

impl TouchpadSwipeNavigator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets gesture state (e.g. when a scroll gesture transitions into a pinch/zoom).
    pub fn reset(&mut self) {
        self.mode = SwipeGestureMode::Idle;
        self.last_event_ms = None;
    }

    pub fn on_scroll(
        &mut self,
        phase: GesturePhase,
        dx: f64,
        dy: f64,
        can_pan_horizontally: bool,
        now_ms: u64,
    ) -> SwipeNavDecision {
        if phase == GesturePhase::Ended {
            self.mode = SwipeGestureMode::Idle;
            self.last_event_ms = Some(now_ms);
            return SwipeNavDecision::None;
        }

        let timed_out = self
            .last_event_ms
            .is_some_and(|prev| now_ms.saturating_sub(prev) >= SWIPE_IDLE_RESET_MS);

        if phase == GesturePhase::Started || timed_out || self.mode == SwipeGestureMode::Idle {
            self.mode = if can_pan_horizontally {
                SwipeGestureMode::LockedPan
            } else {
                SwipeGestureMode::Tracking {
                    accum_x: 0.0,
                    accum_y: 0.0,
                }
            };
        }
        self.last_event_ms = Some(now_ms);

        match &mut self.mode {
            SwipeGestureMode::LockedPan | SwipeGestureMode::Consumed | SwipeGestureMode::Idle => {
                SwipeNavDecision::None
            }
            SwipeGestureMode::Tracking { accum_x, accum_y } => {
                if can_pan_horizontally {
                    self.mode = SwipeGestureMode::LockedPan;
                    return SwipeNavDecision::None;
                }
                *accum_x += dx;
                *accum_y += dy;
                let ax = accum_x.abs();
                let ay = accum_y.abs();

                if ay >= SWIPE_NAV_THRESHOLD_PX && ay > ax * SWIPE_HORIZONTAL_DOMINANCE {
                    self.mode = SwipeGestureMode::LockedPan;
                    return SwipeNavDecision::None;
                }

                if ax >= SWIPE_NAV_THRESHOLD_PX && ax >= ay * SWIPE_HORIZONTAL_DOMINANCE {
                    let decision = if *accum_x < 0.0 {
                        SwipeNavDecision::Next
                    } else {
                        SwipeNavDecision::Previous
                    };
                    self.mode = SwipeGestureMode::Consumed;
                    return decision;
                }

                SwipeNavDecision::None
            }
        }
    }
}

/// Resampling filter chosen for Tier-2 CPU scaling (`REQ-VIEW-015`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResampleFilter {
    Nearest,
    Lanczos3,
    CatmullRom,
    Bilinear,
}

/// Crop rectangle in logical (post-rotation) image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourcePatchRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Deterministic render execution plan produced by `plan_render` (`REQ-VIEW-014..015`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderPlan {
    /// Draw Tier-1 base texture (capped to `<= max_gpu_dim`) with no Tier-2 rescale.
    BaseOnly { base_upload_size: (u32, u32) },
    /// Draw Tier-1 underlay, then swap/overlay a debounced full-frame CPU rescale (`<= max_gpu_dim`).
    FullFrameRescale {
        base_upload_size: (u32, u32),
        target_px: (u32, u32),
        filter: ResampleFilter,
    },
    /// Keep Tier-1 capped underlay across full image rect, overlay crisp visible viewport patch
    /// (`<= viewport_px <= max_gpu_dim`) so panning NEVER exposes blank gaps (`REQ-VIEW-014`).
    VisiblePatchOverlay {
        underlay_upload_size: (u32, u32),
        source_patch: SourcePatchRect,
        patch_output_px: (u32, u32),
        filter: ResampleFilter,
    },
}

/// Computes capped `(w, h)` strictly `<= max_dim` on both axes while preserving aspect ratio.
pub fn cap_dimensions(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let max_dim = max_dim.max(1);
    if width <= max_dim && height <= max_dim {
        return (width.max(1), height.max(1));
    }
    let scale = (max_dim as f64 / width.max(1) as f64).min(max_dim as f64 / height.max(1) as f64);
    (
        (width as f64 * scale).round().clamp(1.0, max_dim as f64) as u32,
        (height as f64 * scale).round().clamp(1.0, max_dim as f64) as u32,
    )
}

/// Computes the exact render plan against an explicit Tier-1 underlay size (`REQ-VIEW-014..015`).
///
/// When `underlay_size` is smaller than `(W_img, H_img)` (adaptive Tier-1 underlay), zooming past
/// `underlay_size + 1` enters [`RenderPlan::VisiblePatchOverlay`] so DX11 only ever uploads
/// `<= viewport_phys` pixels instead of a full 12–100 MP texture.
pub fn plan_render_with_underlay(
    state: &ViewportState,
    settings: &ImageSettings,
    underlay_size: (u32, u32),
    max_gpu_dim: u32,
) -> RenderPlan {
    let max_gpu_dim = max_gpu_dim.max(1);
    let (iw_f, ih_f) = state.logical_image_size();
    let iw = iw_f.round().max(1.0) as u32;
    let ih = ih_f.round().max(1.0) as u32;
    let base_capped = cap_dimensions(iw, ih, max_gpu_dim);
    let underlay_eff = (
        underlay_size.0.min(base_capped.0).max(1),
        underlay_size.1.min(base_capped.1).max(1),
    );

    let (tw, th) = state.target_physical_size();
    let is_oversized_source = iw > max_gpu_dim || ih > max_gpu_dim;
    let is_underlay_smaller = underlay_eff.0 < iw || underlay_eff.1 < ih;
    let target_exceeds_gpu = tw > max_gpu_dim || th > max_gpu_dim;
    let at_exact_1to1 = tw.abs_diff(iw) <= 1 && th.abs_diff(ih) <= 1;

    // Pixel-art nearest-neighbor path MUST run regardless of `image_scaling` (`REQ-VIEW-015`).
    if !settings.bilinear_filtering {
        if at_exact_1to1 && !is_oversized_source && !is_underlay_smaller {
            return RenderPlan::BaseOnly {
                base_upload_size: underlay_eff,
            };
        }
        if state.relative_scale >= MAX_EXPENSIVE_SCALING_SCALE
            || target_exceeds_gpu
            || is_oversized_source
            || is_underlay_smaller
        {
            let (source_patch, patch_output_px) = compute_visible_patch(state, iw, ih, max_gpu_dim);
            return RenderPlan::VisiblePatchOverlay {
                underlay_upload_size: underlay_eff,
                source_patch,
                patch_output_px,
                filter: ResampleFilter::Nearest,
            };
        }
        return RenderPlan::FullFrameRescale {
            base_upload_size: underlay_eff,
            target_px: (tw, th),
            filter: ResampleFilter::Nearest,
        };
    }

    // Bilinear filtering ON:
    // Check if an oversized/downscaled-underlay image is zoomed beyond its mounted Tier-1 resolution.
    if is_underlay_smaller
        && (tw > underlay_eff.0.saturating_add(1) || th > underlay_eff.1.saturating_add(1))
    {
        let (source_patch, patch_output_px) = compute_visible_patch(state, iw, ih, max_gpu_dim);
        let filter = if tw < iw || th < ih {
            ResampleFilter::Lanczos3
        } else {
            ResampleFilter::Bilinear
        };
        return RenderPlan::VisiblePatchOverlay {
            underlay_upload_size: underlay_eff,
            source_patch,
            patch_output_px,
            filter,
        };
    }

    if !settings.image_scaling {
        return RenderPlan::BaseOnly {
            base_upload_size: underlay_eff,
        };
    }

    let allow_above_fit = settings.scaling_above_window_size || state.relative_scale <= 1.00001;
    if state.relative_scale < MAX_EXPENSIVE_SCALING_SCALE
        && allow_above_fit
        && !at_exact_1to1
        && !target_exceeds_gpu
        && !is_underlay_smaller
    {
        let filter = if tw < iw || th < ih {
            ResampleFilter::Lanczos3
        } else {
            ResampleFilter::CatmullRom
        };
        return RenderPlan::FullFrameRescale {
            base_upload_size: underlay_eff,
            target_px: (tw, th),
            filter,
        };
    }

    RenderPlan::BaseOnly {
        base_upload_size: underlay_eff,
    }
}

/// Computes the exact render plan per `REQ-VIEW-014` and `REQ-VIEW-015` assuming an unreduced
/// `cap_dimensions(W_img, H_img, max_gpu_dim)` Tier-1 base texture.
pub fn plan_render(
    state: &ViewportState,
    settings: &ImageSettings,
    max_gpu_dim: u32,
) -> RenderPlan {
    let (iw_f, ih_f) = state.logical_image_size();
    let iw = iw_f.round().max(1.0) as u32;
    let ih = ih_f.round().max(1.0) as u32;
    let base_capped = cap_dimensions(iw, ih, max_gpu_dim);
    plan_render_with_underlay(state, settings, base_capped, max_gpu_dim)
}

/// Computes exact lockstep screen coordinates of `patch` over `image_rect` (`REQ-VIEW-014`).
pub fn compute_patch_screen_rect(
    image_rect: RectF,
    effective_scale: f64,
    patch: SourcePatchRect,
) -> RectF {
    RectF::new(
        image_rect.x + f64::from(patch.x) * effective_scale,
        image_rect.y + f64::from(patch.y) * effective_scale,
        f64::from(patch.width) * effective_scale,
        f64::from(patch.height) * effective_scale,
    )
}

/// Maps a logical post-`ViewTransform` `patch` back into base-image coordinates (`W_base, H_base`).
///
/// Exact inverse of `Rotate -> Screen Mirror -> Screen Flip` (`REQ-VIEW-014`).
pub fn inverse_transform_patch_rect(
    patch: SourcePatchRect,
    base_size: (u32, u32),
    transform: ViewTransform,
) -> SourcePatchRect {
    let bw = base_size.0.max(1);
    let bh = base_size.1.max(1);
    let (lw, lh) = if transform.rotation.swaps_axes() {
        (bh, bw)
    } else {
        (bw, bh)
    };

    let x0 = patch.x.min(lw - 1);
    let y0 = patch.y.min(lh - 1);
    let x1 = patch.x.saturating_add(patch.width).clamp(x0 + 1, lw);
    let y1 = patch.y.saturating_add(patch.height).clamp(y0 + 1, lh);

    // Undo screen-space mirror / flip.
    let (rx0, rx1) = if transform.mirrored {
        (lw - x1, lw - x0)
    } else {
        (x0, x1)
    };
    let (ry0, ry1) = if transform.flipped {
        (lh - y1, lh - y0)
    } else {
        (y0, y1)
    };

    // Undo clockwise rotation (matching `apply_4bpp_transform` indices).
    let (sx0, sx1, sy0, sy1) = match transform.rotation {
        Rotation::Deg0 => (rx0, rx1, ry0, ry1),
        Rotation::Deg90 => (ry0, ry1, bh - rx1, bh - rx0),
        Rotation::Deg180 => (bw - rx1, bw - rx0, bh - ry1, bh - ry0),
        Rotation::Deg270 => (bw - ry1, bw - ry0, rx0, rx1),
    };

    SourcePatchRect {
        x: sx0,
        y: sy0,
        width: sx1.saturating_sub(sx0).max(1),
        height: sy1.saturating_sub(sy0).max(1),
    }
}

fn compute_visible_patch(
    state: &ViewportState,
    iw: u32,
    ih: u32,
    max_gpu_dim: u32,
) -> (SourcePatchRect, (u32, u32)) {
    let rect = state.screen_rect();
    let eff = state.effective_scale().max(1e-9);

    let vis_left = rect.x.max(0.0);
    let vis_top = rect.y.max(0.0);
    let vis_right = (rect.x + rect.width).min(state.viewport_size.0);
    let vis_bottom = (rect.y + rect.height).min(state.viewport_size.1);

    if vis_right <= vis_left || vis_bottom <= vis_top {
        return (
            SourcePatchRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            (1, 1),
        );
    }

    let src_x0 = ((vis_left - rect.x) / eff)
        .floor()
        .clamp(0.0, (iw - 1) as f64) as u32;
    let src_y0 = ((vis_top - rect.y) / eff)
        .floor()
        .clamp(0.0, (ih - 1) as f64) as u32;
    let src_x1 = ((vis_right - rect.x) / eff).ceil().clamp(1.0, iw as f64) as u32;
    let src_y1 = ((vis_bottom - rect.y) / eff).ceil().clamp(1.0, ih as f64) as u32;

    let src_w = src_x1.saturating_sub(src_x0).max(1);
    let src_h = src_y1.saturating_sub(src_y0).max(1);

    let out_w = ((vis_right - vis_left) * state.device_pixel_ratio)
        .round()
        .max(1.0) as u32;
    let out_h = ((vis_bottom - vis_top) * state.device_pixel_ratio)
        .round()
        .max(1.0) as u32;
    let out_capped = cap_dimensions(out_w, out_h, max_gpu_dim);

    (
        SourcePatchRect {
            x: src_x0,
            y: src_y0,
            width: src_w,
            height: src_h,
        },
        out_capped,
    )
}

/// Channel-order agnostic 4-bytes-per-pixel transform (`Rotation` -> screen-space `Mirror` /
/// `Flip`) returning `(out_w, out_h, pixels)` (`03-viewport-and-rendering.md §1.1`, `REQ-VIEW-014`).
pub fn apply_4bpp_transform(
    src: &[u8],
    width: u32,
    height: u32,
    transform: ViewTransform,
) -> Option<(u32, u32, Vec<u8>)> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || src.len() < w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }

    let (out_w, out_h) = if transform.rotation.swaps_axes() {
        (h, w)
    } else {
        (w, h)
    };

    let mut out = vec![0u8; out_w * out_h * 4];
    for sy in 0..h {
        for sx in 0..w {
            let (rx, ry) = match transform.rotation {
                Rotation::Deg0 => (sx, sy),
                Rotation::Deg90 => (h - 1 - sy, sx),
                Rotation::Deg180 => (w - 1 - sx, h - 1 - sy),
                Rotation::Deg270 => (sy, w - 1 - sx),
            };
            let dx = if transform.mirrored {
                out_w - 1 - rx
            } else {
                rx
            };
            let dy = if transform.flipped {
                out_h - 1 - ry
            } else {
                ry
            };

            let src_idx = (sy * w + sx) * 4;
            let dst_idx = (dy * out_w + dx) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&src[src_idx..src_idx + 4]);
        }
    }

    Some((out_w as u32, out_h as u32, out))
}

/// Applies `ViewTransform` (`Rotation` -> screen-space `Mirror` / `Flip`) to an `RgbaFrame`
/// (`03-viewport-and-rendering.md §1.1`, `REQ-VIEW-014`).
///
/// Identity transform returns a zero-copy `Arc` clone of the input buffer.
pub fn apply_view_transform(frame: &RgbaFrame, transform: ViewTransform) -> RgbaFrame {
    if transform.is_identity() {
        return frame.clone();
    }

    let Some((out_w, out_h, out)) = apply_4bpp_transform(
        frame.pixels.as_slice(),
        frame.width,
        frame.height,
        transform,
    ) else {
        return frame.clone();
    };

    RgbaFrame {
        width: out_w,
        height: out_h,
        pixels: std::sync::Arc::new(out),
    }
}

/// Crops and resizes `frame` (`Rgb8` or `Rgba8`) directly into a **single** exact preallocated
/// straight-alpha `BGRA8` output vector (`dst_w * dst_h * 4`) (`REQ-VIEW-014`, `REQ-VIEW-016`).
///
/// `fir::Resizer` is created on the stack and dropped immediately so its intermediate convolution
/// scratch pages `VirtualFree` right after scaling instead of remaining committed per thread.
pub fn crop_resize_static_to_bgra8(
    frame: &StaticFrame,
    source_crop: Option<SourcePatchRect>,
    target: (u32, u32),
    filter: ResampleFilter,
) -> Result<Vec<u8>, DecodeError> {
    use fast_image_resize as fir;

    let src_w = frame.width.max(1);
    let src_h = frame.height.max(1);
    let crop = source_crop.unwrap_or(SourcePatchRect {
        x: 0,
        y: 0,
        width: src_w,
        height: src_h,
    });
    let cx = crop.x.min(src_w - 1);
    let cy = crop.y.min(src_h - 1);
    let cw = crop.width.clamp(1, src_w - cx);
    let ch = crop.height.clamp(1, src_h - cy);

    let dst_w = target.0.max(1);
    let dst_h = target.1.max(1);
    let out_len = exact_pixel_bytes(dst_w, dst_h, 4)?;
    let mut out = alloc_exact_zeroed(out_len)?;
    let bpp = frame.layout.bytes_per_pixel();

    // Direct 1:1 crop/copy without instantiating `fir::Resizer`.
    if cw == dst_w && ch == dst_h {
        let src_bytes = frame.pixels.as_slice();
        let src_stride = (src_w as usize) * bpp;
        let dst_stride = (dst_w as usize) * 4;
        for row in 0..ch as usize {
            let s_row = &src_bytes[(cy as usize + row) * src_stride + (cx as usize) * bpp..];
            let d_row = &mut out[row * dst_stride..(row + 1) * dst_stride];
            match frame.layout {
                PixelLayout::Rgb8 => {
                    for (s_px, d_px) in s_row
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .zip(d_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        d_px[0] = s_px[2];
                        d_px[1] = s_px[1];
                        d_px[2] = s_px[0];
                        d_px[3] = 255;
                    }
                }
                PixelLayout::Rgba8 => {
                    for (s_px, d_px) in s_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(d_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        d_px[0] = s_px[2];
                        d_px[1] = s_px[1];
                        d_px[2] = s_px[0];
                        d_px[3] = s_px[3];
                    }
                }
            }
        }
        return Ok(out);
    }

    let pixel_type = match frame.layout {
        PixelLayout::Rgb8 => fir::PixelType::U8x3,
        PixelLayout::Rgba8 => fir::PixelType::U8x4,
    };
    let src = fir::images::ImageRef::new(src_w, src_h, frame.pixels.as_slice(), pixel_type)
        .map_err(|e| DecodeError::Corrupt {
            detail: e.to_string(),
        })?;
    let mut resize_opts = fir::ResizeOptions::new().resize_alg(resample_alg(filter));
    if cx != 0 || cy != 0 || cw != src_w || ch != src_h {
        resize_opts = resize_opts.crop(f64::from(cx), f64::from(cy), f64::from(cw), f64::from(ch));
    }
    // `mul_div_alpha` is a no-op for opaque RGB8; keeping default true handles straight RGBA8 alpha.
    if frame.layout == PixelLayout::Rgb8 {
        resize_opts = resize_opts.use_alpha(false);
    }

    let dst_byte_prefix = (dst_w as usize) * (dst_h as usize) * bpp;
    {
        let mut dst = fir::images::Image::from_slice_u8(
            dst_w,
            dst_h,
            &mut out[..dst_byte_prefix],
            pixel_type,
        )
        .map_err(|e| DecodeError::Corrupt {
            detail: e.to_string(),
        })?;
        let mut resizer = fir::Resizer::new();
        resizer
            .resize(&src, &mut dst, &resize_opts)
            .map_err(|e| DecodeError::Corrupt {
                detail: e.to_string(),
            })?;
    }

    let pixel_count = (dst_w as usize) * (dst_h as usize);
    match frame.layout {
        PixelLayout::Rgb8 => {
            // Backwards in-place RGB8 -> BGRA8 expansion in the exact single buffer.
            for i in (0..pixel_count).rev() {
                let s = i * 3;
                let d = i * 4;
                let r = out[s];
                let g = out[s + 1];
                let b = out[s + 2];
                out[d] = b;
                out[d + 1] = g;
                out[d + 2] = r;
                out[d + 3] = 255;
            }
        }
        PixelLayout::Rgba8 => {
            for px in out.as_chunks_mut::<4>().0.iter_mut().take(pixel_count) {
                px.swap(0, 2);
            }
        }
    }

    Ok(out)
}

/// Crops and resizes a straight-alpha `BGRA8` buffer directly into `BGRA8` (`REQ-VIEW-015`).
pub fn crop_resize_bgra8_to_bgra8(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    source_crop: Option<SourcePatchRect>,
    target: (u32, u32),
    filter: ResampleFilter,
) -> Result<Vec<u8>, DecodeError> {
    use fast_image_resize as fir;

    let src_w = src_w.max(1);
    let src_h = src_h.max(1);
    let crop = source_crop.unwrap_or(SourcePatchRect {
        x: 0,
        y: 0,
        width: src_w,
        height: src_h,
    });
    let cx = crop.x.min(src_w - 1);
    let cy = crop.y.min(src_h - 1);
    let cw = crop.width.clamp(1, src_w - cx);
    let ch = crop.height.clamp(1, src_h - cy);

    let dst_w = target.0.max(1);
    let dst_h = target.1.max(1);
    let out_len = exact_pixel_bytes(dst_w, dst_h, 4)?;
    let mut out = alloc_exact_zeroed(out_len)?;

    if cw == dst_w && ch == dst_h {
        let src_stride = (src_w as usize) * 4;
        let dst_stride = (dst_w as usize) * 4;
        for row in 0..ch as usize {
            let s_off = (cy as usize + row) * src_stride + (cx as usize) * 4;
            out[row * dst_stride..(row + 1) * dst_stride]
                .copy_from_slice(&src_bgra[s_off..s_off + dst_stride]);
        }
        return Ok(out);
    }

    let src =
        fir::images::ImageRef::new(src_w, src_h, src_bgra, fir::PixelType::U8x4).map_err(|e| {
            DecodeError::Corrupt {
                detail: e.to_string(),
            }
        })?;
    let mut resize_opts = fir::ResizeOptions::new().resize_alg(resample_alg(filter));
    if cx != 0 || cy != 0 || cw != src_w || ch != src_h {
        resize_opts = resize_opts.crop(f64::from(cx), f64::from(cy), f64::from(cw), f64::from(ch));
    }
    if filter == ResampleFilter::Nearest {
        resize_opts = resize_opts.use_alpha(false);
    }
    let mut dst = fir::images::Image::from_slice_u8(dst_w, dst_h, &mut out, fir::PixelType::U8x4)
        .map_err(|e| DecodeError::Corrupt {
        detail: e.to_string(),
    })?;
    let mut resizer = fir::Resizer::new();
    resizer
        .resize(&src, &mut dst, &resize_opts)
        .map_err(|e| DecodeError::Corrupt {
            detail: e.to_string(),
        })?;
    Ok(out)
}

fn resample_alg(filter: ResampleFilter) -> fast_image_resize::ResizeAlg {
    use fast_image_resize as fir;
    match filter {
        ResampleFilter::Nearest => fir::ResizeAlg::Nearest,
        ResampleFilter::Bilinear => fir::ResizeAlg::Convolution(fir::FilterType::Bilinear),
        ResampleFilter::CatmullRom => fir::ResizeAlg::Convolution(fir::FilterType::CatmullRom),
        ResampleFilter::Lanczos3 => fir::ResizeAlg::Convolution(fir::FilterType::Lanczos3),
    }
}

/// Resizes `frame` to `target` `(width, height)` using `fast_image_resize` (`REQ-VIEW-015`).
pub fn resize_rgba_frame(
    frame: &RgbaFrame,
    target: (u32, u32),
    filter: ResampleFilter,
) -> Result<RgbaFrame, DecodeError> {
    use fast_image_resize as fir;

    let dst_w = target.0.max(1);
    let dst_h = target.1.max(1);
    if frame.width == dst_w && frame.height == dst_h {
        return Ok(frame.clone());
    }

    let src = fir::images::ImageRef::new(
        frame.width.max(1),
        frame.height.max(1),
        frame.pixels.as_slice(),
        fir::PixelType::U8x4,
    )
    .map_err(|e| DecodeError::Corrupt {
        detail: e.to_string(),
    })?;
    let mut dst = fir::images::Image::new(dst_w, dst_h, fir::PixelType::U8x4);

    let mut resizer = fir::Resizer::new();
    resizer
        .resize(
            &src,
            &mut dst,
            &fir::ResizeOptions::new().resize_alg(resample_alg(filter)),
        )
        .map_err(|e| DecodeError::Corrupt {
            detail: e.to_string(),
        })?;

    Ok(RgbaFrame {
        width: dst_w,
        height: dst_h,
        pixels: std::sync::Arc::new(dst.into_vec()),
    })
}

/// Monitor geometry used for window auto-resize (`REQ-WIN-010`).
///
/// `work_area` is `None` when the backend does not expose panel-excluded work area (e.g., Wayland).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorGeometry {
    pub full_rect: RectF,
    pub work_area: Option<RectF>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowResizeInput {
    pub mode: WindowResizeMode,
    pub just_launched_with_image: bool,
    pub is_maximized: bool,
    pub is_fullscreen: bool,
    pub min_pct: u8,
    pub max_pct: u8,
    pub logical_image_size: (f64, f64),
    /// For SVG/SVGZ, the intrinsic size rotated if `Deg90`/`Deg270` (`REQ-CORE-007`, `REQ-WIN-010`).
    pub svg_intrinsic_size: Option<(f64, f64)>,
    pub dpr: f64,
    pub current_window_rect: RectF,
    pub chrome_height: f64,
    pub titlebar_height: f64,
    /// `true` on Windows/X11; `false` on Wayland where Step 9 repositioning is skipped (`REQ-WIN-010`).
    pub supports_window_positioning: bool,
    pub monitors: Vec<MonitorGeometry>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowResizeOutput {
    pub size: (f64, f64),
    pub position: Option<(f64, f64)>,
}

/// Computes target window size and optional position for auto-resize (`REQ-WIN-010`, `AC-WIN-001`).
/// Returns `None` if auto-resize should not occur.
pub fn compute_window_auto_resize(input: &WindowResizeInput) -> Option<WindowResizeOutput> {
    let should_resize = match input.mode {
        WindowResizeMode::Never => false,
        WindowResizeMode::WhenLaunching => input.just_launched_with_image,
        WindowResizeMode::WhenOpeningImages => true,
    };
    if !should_resize || input.is_maximized || input.is_fullscreen || input.monitors.is_empty() {
        return None;
    }

    // Select monitor with largest intersection area (fallback: index 0).
    let monitor = input
        .monitors
        .iter()
        .copied()
        .max_by(|a, b| {
            let area_a = a.full_rect.intersection_area(input.current_window_rect);
            let area_b = b.full_rect.intersection_area(input.current_window_rect);
            area_a
                .partial_cmp(&area_b)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(input.monitors[0]);

    let work_area = monitor.work_area.unwrap_or(monitor.full_rect);
    let hard_w = work_area.width.max(220.0);
    let hard_h = (work_area.height - input.chrome_height).max(120.0);

    let min_w = (monitor.full_rect.width * (input.min_pct.min(100) as f64 / 100.0)).min(hard_w);
    let min_h = (monitor.full_rect.height * (input.min_pct.min(100) as f64 / 100.0)).min(hard_h);
    let max_w =
        (monitor.full_rect.width * (input.max_pct.min(100) as f64 / 100.0)).clamp(min_w, hard_w);
    let max_h =
        (monitor.full_rect.height * (input.max_pct.min(100) as f64 / 100.0)).clamp(min_h, hard_h);

    let dpr = input.dpr.max(0.25);
    let (mut tw, mut th) = if let Some((iw, ih)) = input.svg_intrinsic_size {
        (iw.max(1.0), ih.max(1.0))
    } else {
        (
            (input.logical_image_size.0 / dpr).max(1.0),
            (input.logical_image_size.1 / dpr).max(1.0),
        )
    };

    // `&&` for min prevents skinny panoramas (e.g. 10x2000) from blowing up,
    // while `||` for max constrains oversized images.
    if tw < min_w && th < min_h {
        let scale = (min_w / tw).min(min_h / th);
        tw *= scale;
        th *= scale;
    } else if tw > max_w || th > max_h {
        let scale = (max_w / tw).min(max_h / th);
        tw *= scale;
        th *= scale;
    }

    // Step 7: usability floor prevents unusable narrow slivers.
    tw = tw.max(220.0).min(hard_w);
    th = th.max(120.0).min(hard_h);

    let new_w = tw;
    let new_h = th + input.chrome_height;

    if !input.supports_window_positioning {
        return Some(WindowResizeOutput {
            size: (new_w, new_h),
            position: None,
        });
    }

    let (old_cx, old_cy) = input.current_window_rect.center();
    let mut new_x = old_cx - new_w / 2.0;
    let mut new_y = old_cy - new_h / 2.0;

    // Clamp top edge inside work area so titlebar is always reachable.
    let min_y = work_area.y;
    let max_y = (work_area.y + work_area.height - input.titlebar_height.max(32.0)).max(min_y);
    new_y = new_y.clamp(min_y, max_y);

    // Keep at least 100 logical px horizontally reachable on monitor.
    let min_x = work_area.x - new_w + 100.0;
    let max_x = work_area.x + work_area.width - 100.0;
    if min_x <= max_x {
        new_x = new_x.clamp(min_x, max_x);
    } else {
        new_x = work_area.x;
    }

    Some(WindowResizeOutput {
        size: (new_w, new_h),
        position: Some((new_x, new_y)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() <= eps, "expected {a} ≈ {b} (eps={eps})");
    }

    /// Verifies the exact golden numerical worked example in `03-viewport-and-rendering.md §1.2`.
    #[test]
    fn golden_worked_example_matches_spec_to_sub_nanometer_precision() {
        let mut vp = ViewportState::new(
            (1200.0, 800.0),
            1.5,
            (3000.0, 2000.0),
            FitMode::FitWhole,
            true,
        );
        vp.rotate_right();

        assert_eq!(vp.logical_image_size(), (2000.0, 3000.0));
        approx_eq(vp.actual_scale(), 2.0 / 3.0, 1e-9);
        approx_eq(vp.fit_scale, 800.0 / 3000.0, 1e-9);
        approx_eq(vp.display_zoom_percent(), 40.0, 1e-6);
        assert_eq!(vp.target_physical_size(), (800, 1200));

        // Zoom to 250% relative to fit anchored at cursor (900, 200).
        vp.zoom_by(2.5, Some((900.0, 200.0)), true);

        approx_eq(vp.effective_scale(), 2.0 / 3.0, 1e-9);
        approx_eq(vp.display_zoom_percent(), 100.0, 1e-6);
        assert_eq!(vp.target_physical_size(), (2000, 3000));

        // X is clamped flush to right edge (-66.6667); Y stays anchored at +300.0.
        approx_eq(vp.pan_offset.0, -200.0 / 3.0, 1e-6);
        approx_eq(vp.pan_offset.1, 300.0, 1e-6);

        let rect = vp.screen_rect();
        approx_eq(rect.x, -400.0 / 3.0, 1e-6);
        approx_eq(rect.y, -300.0, 1e-6);
        approx_eq(rect.width, 4000.0 / 3.0, 1e-6);
        approx_eq(rect.height, 2000.0, 1e-6);
        // Right edge flush with viewport width 1200.0.
        approx_eq(rect.x + rect.width, 1200.0, 1e-6);
    }

    #[test]
    fn ac_view_001_fit_modes_and_past_actual_size_across_dpr() {
        // Small 200x100 image in 1000x800 viewport at dpr=2.0 -> actual_scale = 0.5 (100x50 log).
        let vp_capped = ViewportState::new(
            (1000.0, 800.0),
            2.0,
            (200.0, 100.0),
            FitMode::FitWhole,
            false,
        );
        approx_eq(vp_capped.fit_scale, 0.5, 1e-9);
        assert_eq!(vp_capped.target_physical_size(), (200, 100));

        let vp_upscaled = ViewportState::new(
            (1000.0, 800.0),
            2.0,
            (200.0, 100.0),
            FitMode::FitWhole,
            true,
        );
        approx_eq(vp_upscaled.fit_scale, 5.0, 1e-9);

        let vp_h = ViewportState::new(
            (1000.0, 800.0),
            1.0,
            (2000.0, 1000.0),
            FitMode::FitHeight,
            true,
        );
        approx_eq(vp_h.fit_scale, 0.8, 1e-9);

        let vp_w = ViewportState::new(
            (1000.0, 800.0),
            1.0,
            (2000.0, 1000.0),
            FitMode::FitWidth,
            true,
        );
        approx_eq(vp_w.fit_scale, 0.5, 1e-9);
    }

    #[test]
    fn ac_view_002_interior_cursor_zoom_keeps_image_point_pinned_within_1e6() {
        let mut vp = ViewportState::new(
            (1000.0, 800.0),
            1.0,
            (4000.0, 3200.0),
            FitMode::FitWhole,
            true,
        );
        // Zoom in first so image is much larger than viewport on both axes (interior unclamped).
        vp.zoom_by(4.0, None, false);
        let cursor = (560.0, 440.0);

        let image_point_under_cursor = |v: &ViewportState| -> (f64, f64) {
            let cx = v.viewport_size.0 / 2.0 + v.pan_offset.0;
            let cy = v.viewport_size.1 / 2.0 + v.pan_offset.1;
            let s = v.effective_scale();
            ((cursor.0 - cx) / s, (cursor.1 - cy) / s)
        };

        let initial_pt = image_point_under_cursor(&vp);
        for _ in 0..10 {
            vp.zoom_step(true, 25, Some(cursor), true);
            let cur = image_point_under_cursor(&vp);
            approx_eq(cur.0, initial_pt.0, 1e-6);
            approx_eq(cur.1, initial_pt.1, 1e-6);
        }
        for _ in 0..10 {
            vp.zoom_step(false, 25, Some(cursor), true);
            let cur = image_point_under_cursor(&vp);
            approx_eq(cur.0, initial_pt.0, 1e-6);
            approx_eq(cur.1, initial_pt.1, 1e-6);
        }
    }

    #[test]
    fn ac_view_003_original_size_extreme_ratios_and_manual_zoom_exit() {
        // Extreme tiny 16x16 icon on 4K display (actual_scale / fit_scale ≈ 0.0042 < 0.01!).
        let mut tiny =
            ViewportState::new((3840.0, 2160.0), 1.0, (16.0, 16.0), FitMode::FitWhole, true);
        tiny.toggle_original_size();
        assert!(tiny.is_original_size);
        approx_eq(tiny.effective_scale(), 1.0, 1e-9);
        assert_eq!(tiny.target_physical_size(), (16, 16));

        // Pressing Original Size again MUST toggle cleanly back to Fit!
        tiny.toggle_original_size();
        assert!(!tiny.is_original_size);
        approx_eq(tiny.relative_scale, 1.0, 1e-9);

        // Extreme giant 20000x20000 in 400x300 window.
        let mut huge = ViewportState::new(
            (400.0, 300.0),
            1.0,
            (20_000.0, 20_000.0),
            FitMode::FitWhole,
            true,
        );
        huge.toggle_original_size();
        assert!(huge.is_original_size);
        approx_eq(huge.effective_scale(), 1.0, 1e-9);

        // Manual zoom after Original Size clears `is_original_size` so resize does not snap to 100%.
        huge.zoom_step(true, 25, None, false);
        assert!(!huge.is_original_size);
        huge.on_resize((500.0, 400.0), 1.0);
        assert!(!huge.is_original_size);
        approx_eq(huge.relative_scale, 1.0, 1e-9);
    }

    #[test]
    fn ac_view_004_win11_touchpad_pinch_and_ctrl_scroll_always_zoom() {
        for behavior in [
            ScrollBehavior::Auto,
            ScrollBehavior::Scroll,
            ScrollBehavior::Zoom,
        ] {
            let settings = ImageSettings {
                scroll_behavior: behavior,
                ..Default::default()
            };

            // Touchpad pinch ALWAYS zooms in every mode!
            let pinch = route_scroll_input(
                ScrollInput {
                    source: ScrollSource::TouchpadPinch,
                    delta_x: 0.0,
                    delta_y: 0.5,
                    ctrl: true,
                    alt: false,
                    shift: false,
                },
                &settings,
            );
            assert!(
                matches!(pinch, ScrollAction::Zoom { factor } if factor > 1.0),
                "pinch must always zoom in {behavior:?}"
            );

            // Ctrl + mouse wheel ALWAYS zooms (never inverts to pan!).
            let ctrl_wheel = route_scroll_input(
                ScrollInput {
                    source: ScrollSource::DiscreteMouseWheel,
                    delta_x: 0.0,
                    delta_y: 1.0,
                    ctrl: true,
                    alt: false,
                    shift: false,
                },
                &settings,
            );
            assert!(matches!(ctrl_wheel, ScrollAction::Zoom { .. }));

            // Alt + wheel ALWAYS pans.
            let alt_wheel = route_scroll_input(
                ScrollInput {
                    source: ScrollSource::DiscreteMouseWheel,
                    delta_x: 0.0,
                    delta_y: 10.0,
                    ctrl: false,
                    alt: true,
                    shift: false,
                },
                &settings,
            );
            assert_eq!(alt_wheel, ScrollAction::Pan { dx: 0.0, dy: 10.0 });
        }

        // In Auto mode: 2-finger touchpad swipe pans; discrete mouse wheel zooms.
        let auto = ImageSettings {
            scroll_behavior: ScrollBehavior::Auto,
            ..Default::default()
        };
        assert_eq!(
            route_scroll_input(
                ScrollInput {
                    source: ScrollSource::TouchpadSwipe,
                    delta_x: -12.0,
                    delta_y: 24.0,
                    ctrl: false,
                    alt: false,
                    shift: false,
                },
                &auto,
            ),
            ScrollAction::Pan {
                dx: -12.0,
                dy: 24.0
            }
        );
        assert!(matches!(
            route_scroll_input(
                ScrollInput {
                    source: ScrollSource::DiscreteMouseWheel,
                    delta_x: 0.0,
                    delta_y: 1.0,
                    ctrl: false,
                    alt: false,
                    shift: false,
                },
                &auto,
            ),
            ScrollAction::Zoom { factor } if (factor - 1.25).abs() < 1e-9
        ));
    }

    #[test]
    fn touchpad_pixel_scroll_zoom_is_normalized_without_affecting_pan() {
        let auto = ImageSettings {
            scroll_behavior: ScrollBehavior::Auto,
            ..Default::default()
        };
        let zoom_mode = ImageSettings {
            scroll_behavior: ScrollBehavior::Zoom,
            ..Default::default()
        };

        // Ctrl + touchpad pixel scroll (`delta_y = 16 px`): 16 / 80 * 0.25 = 0.05 -> 1.05x.
        let ctrl_zoom_in = route_scroll_input(
            ScrollInput {
                source: ScrollSource::TouchpadSwipe,
                delta_x: 0.0,
                delta_y: 16.0,
                ctrl: true,
                alt: false,
                shift: false,
            },
            &auto,
        );
        match ctrl_zoom_in {
            ScrollAction::Zoom { factor } => approx_eq(factor, 1.05, 1e-9),
            other => panic!("expected Zoom, got {other:?}"),
        }

        // ScrollBehavior::Zoom with negative pixel delta (`delta_y = -16 px`) -> 1 / 1.05x.
        let mode_zoom_out = route_scroll_input(
            ScrollInput {
                source: ScrollSource::TouchpadSwipe,
                delta_x: 0.0,
                delta_y: -16.0,
                ctrl: false,
                alt: false,
                shift: false,
            },
            &zoom_mode,
        );
        match mode_zoom_out {
            ScrollAction::Zoom { factor } => approx_eq(factor, 1.0 / 1.05, 1e-9),
            other => panic!("expected Zoom, got {other:?}"),
        }

        // Pan path remains unscaled pixel deltas.
        assert_eq!(
            route_scroll_input(
                ScrollInput {
                    source: ScrollSource::TouchpadSwipe,
                    delta_x: 12.0,
                    delta_y: -16.0,
                    ctrl: false,
                    alt: false,
                    shift: false,
                },
                &auto,
            ),
            ScrollAction::Pan {
                dx: 12.0,
                dy: -16.0,
            }
        );
    }

    #[test]
    fn ac_view_005_and_008_pixel_art_nearest_and_40000px_gpu_cap() {
        // Pixel-art with `image_scaling = false` MUST still pick CPU Nearest / patch Nearest!
        let mut pixel_art =
            ViewportState::new((1200.0, 800.0), 1.0, (64.0, 64.0), FitMode::FitWhole, true);
        let pixel_settings = ImageSettings {
            bilinear_filtering: false,
            image_scaling: false,
            ..Default::default()
        };
        assert!(matches!(
            plan_render(&pixel_art, &pixel_settings, DEFAULT_MAX_GPU_UPLOAD_DIM),
            RenderPlan::FullFrameRescale {
                filter: ResampleFilter::Nearest,
                ..
            }
        ));

        pixel_art.zoom_by(10.0, None, false);
        match plan_render(&pixel_art, &pixel_settings, DEFAULT_MAX_GPU_UPLOAD_DIM) {
            RenderPlan::VisiblePatchOverlay {
                underlay_upload_size,
                patch_output_px,
                filter,
                ..
            } => {
                assert_eq!(filter, ResampleFilter::Nearest);
                assert!(underlay_upload_size.0 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                assert!(patch_output_px.0 <= 1200 && patch_output_px.1 <= 800);
            }
            other => panic!("expected VisiblePatchOverlay, got {other:?}"),
        }

        // 24 MP (6000x4000) photo at 100% physical zoom fits inside 8192 without patch mode!
        let mut photo_24mp = ViewportState::new(
            (1200.0, 800.0),
            1.0,
            (6000.0, 4000.0),
            FitMode::FitWhole,
            true,
        );
        photo_24mp.toggle_original_size();
        assert!(matches!(
            plan_render(
                &photo_24mp,
                &ImageSettings {
                    image_scaling: false,
                    ..Default::default()
                },
                DEFAULT_MAX_GPU_UPLOAD_DIM
            ),
            RenderPlan::BaseOnly {
                base_upload_size: (6000, 4000)
            }
        ));

        // Giant 40000x40000 panorama NEVER exceeds MAX_GPU_UPLOAD_DIM at any zoom!
        let mut pano = ViewportState::new(
            (1200.0, 800.0),
            1.0,
            (40_000.0, 40_000.0),
            FitMode::FitWhole,
            true,
        );
        let default_settings = ImageSettings::default();
        for factor in [0.05, 1.0, 5.0, 50.0, 400.0] {
            pano.reset_zoom();
            pano.zoom_by(factor, None, false);
            match plan_render(&pano, &default_settings, DEFAULT_MAX_GPU_UPLOAD_DIM) {
                RenderPlan::BaseOnly { base_upload_size } => {
                    assert!(base_upload_size.0 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                    assert!(base_upload_size.1 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                }
                RenderPlan::FullFrameRescale {
                    base_upload_size,
                    target_px,
                    ..
                } => {
                    assert!(base_upload_size.0 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                    assert!(target_px.0 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                }
                RenderPlan::VisiblePatchOverlay {
                    underlay_upload_size,
                    patch_output_px,
                    ..
                } => {
                    assert!(underlay_upload_size.0 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                    assert!(underlay_upload_size.1 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                    assert!(patch_output_px.0 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                    assert!(patch_output_px.1 <= DEFAULT_MAX_GPU_UPLOAD_DIM);
                }
            }
        }
    }

    #[test]
    fn ac_view_009_transform_resets_on_new_file_and_persists_on_reload() {
        let mut vp = ViewportState::new(
            (800.0, 600.0),
            1.0,
            (1000.0, 500.0),
            FitMode::FitWhole,
            true,
        );
        vp.rotate_right();
        vp.mirror();
        vp.flip();
        assert_eq!(vp.transform.rotation, Rotation::Deg90);
        assert!(vp.transform.mirrored);
        assert!(vp.transform.flipped);

        // Reload preserves transform.
        vp.load_image((1000.0, 500.0), true);
        assert_eq!(vp.transform.rotation, Rotation::Deg90);
        assert!(vp.transform.mirrored);
        assert!(vp.transform.flipped);

        // Different file resets transform.
        vp.load_image((800.0, 600.0), false);
        assert!(vp.transform.is_identity());
    }

    #[test]
    fn ac_win_001_window_auto_resize_handles_svg_panoramas_icons_and_wayland() {
        let monitor = MonitorGeometry {
            full_rect: RectF::new(0.0, 0.0, 1920.0, 1080.0),
            work_area: Some(RectF::new(0.0, 0.0, 1920.0, 1040.0)),
        };
        let base_input = WindowResizeInput {
            mode: WindowResizeMode::WhenOpeningImages,
            just_launched_with_image: false,
            is_maximized: false,
            is_fullscreen: false,
            min_pct: 20, // 384 x 216
            max_pct: 70, // 1344 x 756
            logical_image_size: (800.0, 600.0),
            svg_intrinsic_size: None,
            dpr: 1.0,
            current_window_rect: RectF::new(400.0, 200.0, 800.0, 600.0),
            chrome_height: 36.0,
            titlebar_height: 36.0,
            supports_window_positioning: true,
            monitors: vec![monitor],
        };

        // 1. 24x24.svg rasterized to 2560x2560 MUST resize using intrinsic_size (upscaled to 216x216 -> clamped to 220x216 + chrome).
        let svg_out = compute_window_auto_resize(&WindowResizeInput {
            logical_image_size: (2560.0, 2560.0),
            svg_intrinsic_size: Some((24.0, 24.0)),
            ..base_input.clone()
        })
        .unwrap();
        approx_eq(svg_out.size.0, 220.0, 1e-6);
        approx_eq(svg_out.size.1, 216.0 + 36.0, 1e-6);
        assert!(svg_out.position.is_some());

        // 2. 16x16 icon at default 20% -> 220x216 (+ chrome); at min_pct=0% -> hits full 220x120 (+ chrome) floor.
        let icon_default = compute_window_auto_resize(&WindowResizeInput {
            logical_image_size: (16.0, 16.0),
            ..base_input.clone()
        })
        .unwrap();
        approx_eq(icon_default.size.0, 220.0, 1e-6);
        approx_eq(icon_default.size.1, 216.0 + 36.0, 1e-6);

        let icon_floor = compute_window_auto_resize(&WindowResizeInput {
            min_pct: 0,
            logical_image_size: (16.0, 16.0),
            ..base_input.clone()
        })
        .unwrap();
        approx_eq(icon_floor.size.0, 220.0, 1e-6);
        approx_eq(icon_floor.size.1, 120.0 + 36.0, 1e-6);

        // 3. Vertical panorama 10x2000 -> clamps height to 756 and width floor to 220 (+ chrome).
        let vert_pano = compute_window_auto_resize(&WindowResizeInput {
            logical_image_size: (10.0, 2000.0),
            ..base_input.clone()
        })
        .unwrap();
        approx_eq(vert_pano.size.0, 220.0, 1e-6);
        approx_eq(vert_pano.size.1, 756.0 + 36.0, 1e-6);

        // 4. Horizontal panorama 2000x10 -> clamps width to 1344 and height floor to 120 (+ chrome).
        let horiz_pano = compute_window_auto_resize(&WindowResizeInput {
            logical_image_size: (2000.0, 10.0),
            ..base_input.clone()
        })
        .unwrap();
        approx_eq(horiz_pano.size.0, 1344.0, 1e-6);
        approx_eq(horiz_pano.size.1, 120.0 + 36.0, 1e-6);

        // 5. Wayland degradation: work_area == None falls back to full_rect; supports_window_positioning == false returns position: None.
        let wayland_out = compute_window_auto_resize(&WindowResizeInput {
            supports_window_positioning: false,
            monitors: vec![MonitorGeometry {
                full_rect: RectF::new(0.0, 0.0, 1920.0, 1080.0),
                work_area: None,
            }],
            ..base_input.clone()
        })
        .unwrap();
        approx_eq(wayland_out.size.0, 800.0, 1e-6);
        approx_eq(wayland_out.size.1, 600.0 + 36.0, 1e-6);
        assert_eq!(wayland_out.position, None);

        // 6. Maximized / Fullscreen / Never must return None.
        assert_eq!(
            compute_window_auto_resize(&WindowResizeInput {
                is_maximized: true,
                ..base_input.clone()
            }),
            None
        );
        assert_eq!(
            compute_window_auto_resize(&WindowResizeInput {
                mode: WindowResizeMode::Never,
                ..base_input
            }),
            None
        );
    }

    #[test]
    fn ac_view_009_apply_view_transform_identity_and_canonical_order() {
        // 3x1 pixels: Red (0,0), Green (1,0), Blue (2,0)
        let frame = RgbaFrame {
            width: 3,
            height: 1,
            pixels: std::sync::Arc::new(vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255]),
        };

        let id = apply_view_transform(&frame, ViewTransform::default());
        assert!(std::sync::Arc::ptr_eq(&id.pixels, &frame.pixels));

        // Rotate 90 CW -> 1x3 column: top Red, mid Green, bottom Blue
        let r90 = apply_view_transform(
            &frame,
            ViewTransform {
                rotation: Rotation::Deg90,
                mirrored: false,
                flipped: false,
            },
        );
        assert_eq!((r90.width, r90.height), (1, 3));
        assert_eq!(&r90.pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&r90.pixels[8..12], &[0, 0, 255, 255]);

        // Rotate 90 CW + screen flip -> Blue on top, Red on bottom
        let r90_flip = apply_view_transform(
            &frame,
            ViewTransform {
                rotation: Rotation::Deg90,
                mirrored: false,
                flipped: true,
            },
        );
        assert_eq!((r90_flip.width, r90_flip.height), (1, 3));
        assert_eq!(&r90_flip.pixels[0..4], &[0, 0, 255, 255]);
        assert_eq!(&r90_flip.pixels[8..12], &[255, 0, 0, 255]);

        // 270 CW on 3x1 -> Blue on top, Red on bottom
        let r270 = apply_view_transform(
            &frame,
            ViewTransform {
                rotation: Rotation::Deg270,
                mirrored: false,
                flipped: false,
            },
        );
        assert_eq!((r270.width, r270.height), (1, 3));
        assert_eq!(&r270.pixels[0..4], &[0, 0, 255, 255]);
        assert_eq!(&r270.pixels[8..12], &[255, 0, 0, 255]);
    }

    #[test]
    fn ac_view_004_touchpad_swipe_navigates_naturally_once_and_respects_pan_lock() {
        let mut nav = TouchpadSwipeNavigator::new();

        // 1. Natural swipe left (dx < 0) when fitted -> Next, firing once while inertia is ignored.
        assert_eq!(
            nav.on_scroll(GesturePhase::Started, -25.0, 2.0, false, 100),
            SwipeNavDecision::None
        );
        assert_eq!(
            nav.on_scroll(GesturePhase::Moved, -35.0, 3.0, false, 116),
            SwipeNavDecision::Next
        );
        // Trailing inertia must not trigger a second switch.
        assert_eq!(
            nav.on_scroll(GesturePhase::Moved, -80.0, 0.0, false, 132),
            SwipeNavDecision::None
        );
        assert_eq!(
            nav.on_scroll(GesturePhase::Ended, 0.0, 0.0, false, 148),
            SwipeNavDecision::None
        );

        // 2. Natural swipe right (dx > 0) after Ended -> Previous once.
        assert_eq!(
            nav.on_scroll(GesturePhase::Started, 60.0, -5.0, false, 300),
            SwipeNavDecision::Previous
        );
        assert_eq!(
            nav.on_scroll(GesturePhase::Ended, 0.0, 0.0, false, 320),
            SwipeNavDecision::None
        );

        // 3. When horizontally pannable (zoomed in), horizontal swipe locks to pan and never flips.
        assert_eq!(
            nav.on_scroll(GesturePhase::Started, -120.0, 0.0, true, 500),
            SwipeNavDecision::None
        );
        // Even if can_pan_horizontally becomes false mid-gesture, stays LockedPan until Ended.
        assert_eq!(
            nav.on_scroll(GesturePhase::Moved, -120.0, 0.0, false, 516),
            SwipeNavDecision::None
        );
        nav.on_scroll(GesturePhase::Ended, 0.0, 0.0, false, 532);

        // 4. Vertical scroll locks to pan and never triggers horizontal navigation.
        assert_eq!(
            nav.on_scroll(GesturePhase::Started, -5.0, -60.0, false, 700),
            SwipeNavDecision::None
        );
        assert_eq!(
            nav.on_scroll(GesturePhase::Moved, -80.0, -5.0, false, 716),
            SwipeNavDecision::None
        );
        nav.on_scroll(GesturePhase::Ended, 0.0, 0.0, false, 732);

        // 5. Drivers without Started/Ended reset after SWIPE_IDLE_RESET_MS idle gap.
        assert_eq!(
            nav.on_scroll(GesturePhase::Moved, -60.0, 0.0, false, 1000),
            SwipeNavDecision::Next
        );
        assert_eq!(
            nav.on_scroll(GesturePhase::Moved, -60.0, 0.0, false, 1020),
            SwipeNavDecision::None
        );
        assert_eq!(
            nav.on_scroll(GesturePhase::Moved, 60.0, 0.0, false, 1300),
            SwipeNavDecision::Previous
        );
    }

    #[test]
    fn adaptive_tier1_underlay_patch_plan_and_exhaustive_inverse_transform() {
        assert_eq!(compute_tier1_underlay_box((1920, 1080)), (1920, 1080));
        assert_eq!(compute_tier1_underlay_box((3840, 2160)), (2048, 2048));
        assert_eq!(compute_tier1_underlay_box((800, 600)), (1024, 1024));
        assert_eq!(fit_within_box(4000, 3000, 1920, 1080), (1440, 1080));
        assert_eq!(fit_within_box(800, 600, 1920, 1080), (800, 600));

        // 12 MP photo fitted on 1080p stays BaseOnly (1440x1080 Tier-1 underlay); zooming to 100% triggers VisiblePatchOverlay.
        let mut vp = ViewportState::new(
            (1200.0, 800.0),
            1.0,
            (4000.0, 3000.0),
            FitMode::FitWhole,
            true,
        );
        let settings = ImageSettings::default();
        assert!(matches!(
            plan_render_with_underlay(&vp, &settings, (1440, 1080), DEFAULT_MAX_GPU_UPLOAD_DIM),
            RenderPlan::BaseOnly {
                base_upload_size: (1440, 1080)
            }
        ));
        vp.toggle_original_size();
        match plan_render_with_underlay(&vp, &settings, (1440, 1080), DEFAULT_MAX_GPU_UPLOAD_DIM) {
            RenderPlan::VisiblePatchOverlay {
                underlay_upload_size,
                patch_output_px,
                ..
            } => {
                assert_eq!(underlay_upload_size, (1440, 1080));
                assert!(patch_output_px.0 <= 1200 && patch_output_px.1 <= 800);
            }
            other => panic!("expected VisiblePatchOverlay, got {other:?}"),
        }

        // Exhaustive 16-combination proof (4 rotations x 2 mirror x 2 flip) that inverse_transform_patch_rect
        // + crop + apply_4bpp_transform equals full-image transform + crop pixel-for-pixel!
        let (bw, bh) = (5u32, 3u32);
        let mut base_rgb = Vec::new();
        let mut base_rgba = Vec::new();
        for y in 0..bh {
            for x in 0..bw {
                let r = (x * 40 + y * 10) as u8;
                let g = (y * 70 + 15) as u8;
                let b = ((x + y) * 30) as u8;
                base_rgb.extend_from_slice(&[r, g, b]);
                base_rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let static_rgb = StaticFrame::from_rgb8(bw, bh, base_rgb);

        for rot in [
            Rotation::Deg0,
            Rotation::Deg90,
            Rotation::Deg180,
            Rotation::Deg270,
        ] {
            for mirrored in [false, true] {
                for flipped in [false, true] {
                    let tr = ViewTransform {
                        rotation: rot,
                        mirrored,
                        flipped,
                    };
                    let (lw, lh, full_rgba) = apply_4bpp_transform(&base_rgba, bw, bh, tr).unwrap();
                    let patch = SourcePatchRect {
                        x: 1,
                        y: 1,
                        width: 2,
                        height: 1,
                    };
                    let base_crop = inverse_transform_patch_rect(patch, (bw, bh), tr);
                    let cropped_pre = crop_resize_static_to_bgra8(
                        &static_rgb,
                        Some(base_crop),
                        (base_crop.width, base_crop.height),
                        ResampleFilter::Nearest,
                    )
                    .unwrap();
                    let (_, _, patch_bgra) =
                        apply_4bpp_transform(&cropped_pre, base_crop.width, base_crop.height, tr)
                            .unwrap();

                    for py in 0..patch.height {
                        for px in 0..patch.width {
                            let fx = ((patch.x + px) as usize
                                + (patch.y + py) as usize * lw as usize)
                                * 4;
                            let kx = (px as usize + py as usize * patch.width as usize) * 4;
                            assert_eq!(
                                patch_bgra[kx..kx + 4],
                                [
                                    full_rgba[fx + 2],
                                    full_rgba[fx + 1],
                                    full_rgba[fx],
                                    full_rgba[fx + 3]
                                ],
                                "mismatch for {tr:?} patch ({px},{py}) in ({lw}x{lh})"
                            );
                        }
                    }
                }
            }
        }
    }
}
