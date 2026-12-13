//! Deterministic slideshow state machine (`REQ-WIN-015`, `AC-WIN-005`).

use std::time::Duration;

/// Step direction requested by a slideshow tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlideshowStep {
    Next,
    Previous,
}

/// Pure headless slideshow controller decoupled from OS timers for deterministic tests.
#[derive(Debug, Clone)]
pub struct SlideshowState {
    active: bool,
    reversed: bool,
    interval: Duration,
    elapsed_ms: u64,
}

impl SlideshowState {
    pub fn new(interval_secs: f64, reversed: bool) -> Self {
        Self {
            active: false,
            reversed,
            interval: clamp_interval(interval_secs),
            elapsed_ms: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn start(&mut self) {
        self.active = true;
        self.elapsed_ms = 0;
    }

    pub fn stop(&mut self) {
        self.active = false;
        self.elapsed_ms = 0;
    }

    pub fn toggle(&mut self) -> bool {
        if self.active {
            self.stop();
        } else {
            self.start();
        }
        self.active
    }

    /// Updates interval and direction live without stopping an active slideshow (`REQ-CFG-004`).
    pub fn update_settings(&mut self, interval_secs: f64, reversed: bool) {
        self.interval = clamp_interval(interval_secs);
        self.reversed = reversed;
    }

    /// Cancels slideshow when a file is explicitly opened or dropped (`REQ-WIN-015`).
    pub fn on_explicit_file_open(&mut self) {
        self.stop();
    }

    /// Cancels slideshow when navigation hits folder end with `loop_folders == false`.
    pub fn on_folder_boundary_hit(&mut self, loop_folders: bool) {
        if !loop_folders {
            self.stop();
        }
    }

    /// Advances internal clock by `delta` and returns `Some(step)` if a slide transition fires.
    pub fn advance(&mut self, delta: Duration) -> Option<SlideshowStep> {
        if !self.active {
            return None;
        }
        let target_ms = self.interval.as_millis().max(1) as u64;
        self.elapsed_ms = self.elapsed_ms.saturating_add(delta.as_millis() as u64);
        if self.elapsed_ms >= target_ms {
            self.elapsed_ms %= target_ms;
            Some(if self.reversed {
                SlideshowStep::Previous
            } else {
                SlideshowStep::Next
            })
        } else {
            None
        }
    }
}

fn clamp_interval(secs: f64) -> Duration {
    let clamped = if secs.is_finite() {
        secs.clamp(0.1, 999.9)
    } else {
        5.0
    };
    Duration::from_millis((clamped * 1000.0).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_and_backward_stepping_with_deterministic_clock() {
        let mut s = SlideshowState::new(2.0, false);
        assert!(!s.is_active());
        assert_eq!(s.advance(Duration::from_secs(5)), None);

        s.start();
        assert_eq!(s.advance(Duration::from_millis(1999)), None);
        assert_eq!(
            s.advance(Duration::from_millis(1)),
            Some(SlideshowStep::Next)
        );

        // Live direction and interval update keeps slideshow running.
        s.update_settings(0.5, true);
        assert!(s.is_active());
        assert_eq!(
            s.advance(Duration::from_millis(500)),
            Some(SlideshowStep::Previous)
        );
    }

    #[test]
    fn auto_cancels_on_explicit_open_and_unlooped_boundary() {
        let mut s = SlideshowState::new(1.0, false);
        s.start();
        s.on_folder_boundary_hit(true);
        assert!(s.is_active(), "looping folder must not cancel slideshow");

        s.on_folder_boundary_hit(false);
        assert!(!s.is_active(), "non-looping boundary must cancel slideshow");

        s.start();
        s.on_explicit_file_open();
        assert!(!s.is_active(), "explicit open must cancel slideshow");
    }

    #[test]
    fn clamps_invalid_and_extreme_intervals() {
        assert_eq!(
            SlideshowState::new(0.0, false).interval(),
            Duration::from_millis(100)
        );
        assert_eq!(
            SlideshowState::new(5000.0, false).interval(),
            Duration::from_millis(999_900)
        );
        assert_eq!(
            SlideshowState::new(f64::NAN, false).interval(),
            Duration::from_secs(5)
        );
    }
}
