//! When to take each frame and what time to give it.
//!
//! Adapted from Rewind, `advance_cfr_slot` in `src/capture.rs`.

use clip_core::{Ticks, TICKS_PER_SEC};

/// Constant frame rate: every frame sits on a grid of 1/fps, so small delays in waking up do not show in the video.
pub struct Pacer {
    start: Ticks,
    fps: i64,
    next: i64,
}

impl Pacer {
    pub fn new(start: Ticks, fps: u32) -> Self {
        Self { start, fps: i64::from(fps.max(1)), next: 0 }
    }

    pub fn frame_duration(&self) -> Ticks {
        TICKS_PER_SEC / self.fps
    }

    fn time_of(&self, slot: i64) -> Ticks {
        self.start + (i128::from(slot) * i128::from(TICKS_PER_SEC) / i128::from(self.fps)) as Ticks
    }

    /// When the next frame is due.
    pub fn due(&self) -> Ticks {
        self.time_of(self.next)
    }

    /// Takes the next place on the grid. Returns its time and how many places were missed because the thread woke
    /// up more than three quarters of a frame late.
    pub fn take(&mut self, now: Ticks) -> (Ticks, u64) {
        let mut slot = self.next;
        if now > self.due() + self.frame_duration() * 3 / 4 {
            let elapsed = i128::from(now - self.start) * i128::from(self.fps);
            let nearest = (elapsed + i128::from(TICKS_PER_SEC) / 2) / i128::from(TICKS_PER_SEC);
            slot = slot.max(nearest as i64);
        }
        let missed = (slot - self.next) as u64;
        self.next = slot + 1;
        (self.time_of(slot), missed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_does_not_move_frames() {
        let mut p = Pacer::new(1_000, 120);
        for i in 0..1_200i64 {
            let due = p.due();
            let (pts, missed) = p.take(due + (i % 5) * 10_000);
            assert_eq!((pts, missed), (1_000 + i * TICKS_PER_SEC / 120, 0));
        }
    }

    #[test]
    fn a_stall_skips_places_and_keeps_real_time() {
        let mut p = Pacer::new(0, 60);
        p.take(0);
        let (pts, missed) = p.take(TICKS_PER_SEC / 2);
        assert_eq!((pts, missed), (TICKS_PER_SEC / 2, 29));
        assert_eq!(p.due(), TICKS_PER_SEC * 31 / 60);
    }

    #[test]
    fn no_drift_after_an_hour() {
        let mut p = Pacer::new(0, 60);
        for _ in 0..60 * 3600 {
            let due = p.due();
            p.take(due);
        }
        assert_eq!(p.due(), 3600 * TICKS_PER_SEC);
    }
}
