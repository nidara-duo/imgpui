//! Animation frame model, timing normalization, and playback controller
//! (`REQ-CORE-011..015`, `AC-CORE-005`).

use std::path::Path;
use std::time::Duration;

use crate::decode::RgbaFrame;

/// RAM budget for fully buffered animations (`512 MiB`, `REQ-CORE-014`).
pub const ANIMATION_RAM_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// Lookahead ring size when playing in streaming mode (`REQ-CORE-014`).
pub const STREAMING_RING_FRAMES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopCount {
    Infinite,
    Finite(u32),
}

#[derive(Debug, Clone)]
pub struct AnimationFrame {
    /// Full-canvas composited straight-alpha `RGBA8` frame (`REQ-CORE-011`).
    pub image: RgbaFrame,
    /// Normalized delay (`0 ms -> 100 ms`, `<20 ms -> 20 ms`, `REQ-CORE-012`).
    pub delay: Duration,
}

#[derive(Debug, Clone)]
pub struct AnimationData {
    pub canvas_size: (u32, u32),
    pub frames: Vec<AnimationFrame>,
    pub loop_count: LoopCount,
}

impl AnimationData {
    pub fn total_ram_bytes(&self) -> usize {
        self.frames
            .iter()
            .fold(0usize, |acc, f| acc.saturating_add(f.image.byte_len()))
    }
}

/// Normalizes a raw decoder frame delay (`REQ-CORE-012`):
/// - `0 ms` -> `100 ms` (browser/GIF convention)
/// - `1..20 ms` -> `20 ms`
pub fn normalize_frame_delay(raw: Duration) -> Duration {
    if raw.is_zero() {
        Duration::from_millis(100)
    } else if raw < Duration::from_millis(20) {
        Duration::from_millis(20)
    } else {
        raw
    }
}

/// Returns `true` if `frame_count * 4 * width * height` exceeds `ANIMATION_RAM_BUDGET_BYTES`.
pub fn exceeds_ram_budget(frame_count: usize, width: u32, height: u32) -> bool {
    let per_frame = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    let total = per_frame.saturating_mul(frame_count);
    total > ANIMATION_RAM_BUDGET_BYTES
}

/// Pure headless animation playback controller (`REQ-CORE-013`).
#[derive(Debug, Clone)]
pub struct AnimationController {
    frame_delays: Vec<Duration>,
    current_frame: usize,
    paused: bool,
    speed_percent: u16,
}

impl AnimationController {
    pub fn new(raw_delays: Vec<Duration>) -> Self {
        let frame_delays = raw_delays.into_iter().map(normalize_frame_delay).collect();
        Self {
            frame_delays,
            current_frame: 0,
            paused: false,
            speed_percent: 100,
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frame_delays.len()
    }

    /// 0-based active frame index.
    pub fn current_frame(&self) -> usize {
        self.current_frame
    }

    /// 1-based active frame number for human-facing OSD and Save Frame As (`REQ-CORE-015`).
    pub fn current_frame_one_based(&self) -> usize {
        self.current_frame + 1
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn speed_percent(&self) -> u16 {
        self.speed_percent
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn toggle_pause(&mut self) -> bool {
        self.paused = !self.paused;
        self.paused
    }

    pub fn next_frame(&mut self) -> usize {
        if !self.frame_delays.is_empty() {
            self.current_frame = (self.current_frame + 1) % self.frame_delays.len();
        }
        self.current_frame
    }

    pub fn set_speed(&mut self, percent: u16) {
        self.speed_percent = percent.min(1000);
    }

    pub fn decrease_speed(&mut self) -> u16 {
        self.speed_percent = self.speed_percent.saturating_sub(25);
        self.speed_percent
    }

    pub fn increase_speed(&mut self) -> u16 {
        self.speed_percent = self.speed_percent.saturating_add(25).min(1000);
        self.speed_percent
    }

    pub fn reset_speed(&mut self) -> u16 {
        self.speed_percent = 100;
        self.speed_percent
    }

    /// Computes timer delay for the current frame (`REQ-CORE-013`).
    ///
    /// Returns `None` if paused, empty, or `speed_percent == 0` (preventing division by zero!).
    pub fn effective_interval(&self) -> Option<Duration> {
        if self.paused || self.speed_percent == 0 {
            return None;
        }
        let base_ms = self.frame_delays.get(self.current_frame)?.as_millis() as u64;
        let scaled_ms = (base_ms.saturating_mul(100) / u64::from(self.speed_percent)).max(1);
        Some(Duration::from_millis(scaled_ms))
    }

    /// Suggests default filename for `Save Frame As...` using 1-based numbering (`REQ-CORE-015`).
    pub fn save_frame_filename(&self, original_path: &Path) -> String {
        let stem = original_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("frame");
        format!("{stem}-{}.png", self.current_frame_one_based())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_normalization_follows_req_core_012() {
        assert_eq!(
            normalize_frame_delay(Duration::ZERO),
            Duration::from_millis(100)
        );
        assert_eq!(
            normalize_frame_delay(Duration::from_millis(5)),
            Duration::from_millis(20)
        );
        assert_eq!(
            normalize_frame_delay(Duration::from_millis(19)),
            Duration::from_millis(20)
        );
        assert_eq!(
            normalize_frame_delay(Duration::from_millis(20)),
            Duration::from_millis(20)
        );
        assert_eq!(
            normalize_frame_delay(Duration::from_millis(80)),
            Duration::from_millis(80)
        );
    }

    #[test]
    fn ac_core_005_speed_clamping_zero_speed_safety_and_1based_save_name() {
        let mut ctrl = AnimationController::new(vec![
            Duration::ZERO,
            Duration::from_millis(10),
            Duration::from_millis(200),
        ]);

        assert_eq!(ctrl.current_frame(), 0);
        assert_eq!(ctrl.effective_interval(), Some(Duration::from_millis(100)));

        // Speed 200% halves delay.
        ctrl.set_speed(200);
        assert_eq!(ctrl.effective_interval(), Some(Duration::from_millis(50)));

        // Speed clamped to 1000%.
        ctrl.set_speed(5000);
        assert_eq!(ctrl.speed_percent(), 1000);
        assert_eq!(ctrl.increase_speed(), 1000);

        // Speed 0% MUST return None (no division by zero, does not mutate `paused`).
        ctrl.set_speed(0);
        assert_eq!(ctrl.effective_interval(), None);
        assert!(!ctrl.is_paused());
        assert_eq!(ctrl.decrease_speed(), 0);

        ctrl.reset_speed();
        assert_eq!(ctrl.speed_percent(), 100);

        // Pause returns None without changing current frame.
        ctrl.toggle_pause();
        assert!(ctrl.is_paused());
        assert_eq!(ctrl.effective_interval(), None);
        ctrl.toggle_pause();

        // Next frame wraps and Save Frame As uses 1-based frame number.
        assert_eq!(ctrl.next_frame(), 1);
        assert_eq!(ctrl.save_frame_filename(Path::new("cat.gif")), "cat-2.png");
        assert_eq!(ctrl.next_frame(), 2);
        assert_eq!(ctrl.next_frame(), 0);
        assert_eq!(ctrl.save_frame_filename(Path::new("cat.gif")), "cat-1.png");
    }

    #[test]
    fn ram_budget_detects_oversized_animations() {
        // 1000 frames @ 1920x1080 RGBA8 ≈ 7.7 GiB > 512 MiB.
        assert!(exceeds_ram_budget(1000, 1920, 1080));
        // 30 frames @ 512x512 RGBA8 = 30 MiB <= 512 MiB.
        assert!(!exceeds_ram_budget(30, 512, 512));
    }
}
