//! Constant quality with a ceiling.
//!
//! At a fixed quality an encoder ignores the maximum bitrate, so a busy scene would outgrow the replay buffer. This
//! measures what comes out and lowers the quality only while the ceiling is exceeded.

use clip_core::{Ticks, TICKS_PER_SEC};

const MIN_QP: u32 = 16;
const MAX_QP: u32 = 46;
const WINDOW: Ticks = TICKS_PER_SEC / 2;

/// Quantiser for a quality from 0 to 100. Microsoft documents quality 70 as QP 24.
pub fn qp_for_level(level: u8) -> u32 {
    let level = u32::from(level.min(100));
    if level >= 70 {
        24 - (level - 70) * 8 / 30
    } else {
        (24 + (70 - level) * 27 / 70).min(MAX_QP)
    }
}

/// The opposite, for encoders whose quantiser has another scale (AV1).
pub fn level_for_qp(qp: u32) -> u32 {
    if qp <= 24 {
        (70 + (24 - qp) * 30 / 8).min(100)
    } else {
        70u32.saturating_sub((qp - 24) * 70 / 27).max(1)
    }
}

pub struct Ceiling {
    base: u32,
    qp: u32,
    max_bps: u64,
    window_start: Option<Ticks>,
    bytes: u64,
}

impl Ceiling {
    pub fn new(level: u8, max_kbps: u32) -> Self {
        let base = qp_for_level(level);
        Self { base, qp: base, max_bps: u64::from(max_kbps.max(1)) * 1000, window_start: None, bytes: 0 }
    }

    #[cfg(test)]
    fn qp(&self) -> u32 {
        self.qp
    }

    /// Counts a packet. Returns the new quantiser when it has to change.
    pub fn packet(&mut self, pts: Ticks, bytes: usize) -> Option<u32> {
        let start = *self.window_start.get_or_insert(pts);
        let elapsed = pts - start;
        if elapsed < WINDOW {
            self.bytes += bytes as u64;
            return None;
        }
        let bps = self.bytes as f64 * 8.0 * TICKS_PER_SEC as f64 / elapsed as f64;
        self.window_start = Some(pts);
        self.bytes = bytes as u64;

        // Six steps of the quantiser halve the bitrate.
        let steps = 6.0 * (bps.max(1.0) / self.max_bps as f64).log2();
        let qp = if steps > 0.0 {
            self.qp + steps.ceil() as u32
        } else {
            // Comes back only with room to spare, or the quality would swing up and down. Half the way each time: the
            // calm picture after a busy moment must not stay coarse for seconds.
            let room = (-steps - 0.5).floor().max(0.0) as u32;
            self.qp.saturating_sub(room.div_ceil(2))
        };
        let qp = qp.clamp(self.base.max(MIN_QP), MAX_QP.max(self.base));
        (qp != self.qp).then(|| {
            self.qp = qp;
            qp
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encoder model: `mbps` at the base quantiser, halved every six steps. Returns the average of the last second.
    fn run(c: &mut Ceiling, from: Ticks, seconds: i64, mbps: f64) -> f64 {
        let mut last = 0.0;
        for i in 0..seconds * 60 {
            let bps = mbps * 1e6 / 2f64.powf((c.qp() - c.base) as f64 / 6.0);
            c.packet(from + i * TICKS_PER_SEC / 60, (bps / 8.0 / 60.0) as usize);
            if i >= (seconds - 1) * 60 {
                last += bps / 60.0;
            }
        }
        last / 1e6
    }

    #[test]
    fn levels_match_the_documented_scale() {
        assert_eq!(qp_for_level(70), 24);
        assert_eq!(qp_for_level(100), 16);
        assert!(qp_for_level(60) > qp_for_level(72) && qp_for_level(72) > qp_for_level(85));
        for level in [30, 60, 72, 85, 100] {
            assert!(level_for_qp(qp_for_level(level)).abs_diff(u32::from(level)) <= 4);
        }
    }

    #[test]
    fn quiet_scenes_keep_their_quality() {
        let mut c = Ceiling::new(72, 20_000);
        let base = c.qp();
        run(&mut c, 0, 20, 12.0);
        assert_eq!(c.qp(), base);
    }

    #[test]
    fn busy_scenes_stay_under_the_ceiling_and_quality_returns() {
        let mut c = Ceiling::new(72, 20_000);
        let base = c.qp();
        let busy = run(&mut c, 0, 5, 80.0);
        assert!(busy <= 20.5, "{busy} Mbps");
        assert!(c.qp() > base);
        run(&mut c, 5 * TICKS_PER_SEC, 20, 8.0);
        assert_eq!(c.qp(), base);
    }

    #[test]
    fn a_calm_picture_is_sharp_again_within_two_seconds() {
        let mut c = Ceiling::new(72, 20_000);
        let base = c.qp();
        run(&mut c, 0, 3, 120.0);
        assert!(c.qp() > base + 10);
        run(&mut c, 3 * TICKS_PER_SEC, 2, 8.0);
        assert!(c.qp() <= base + 1, "{} instead of {base}", c.qp());
    }

    #[test]
    fn does_not_swing_at_the_ceiling() {
        let mut c = Ceiling::new(72, 20_000);
        run(&mut c, 0, 5, 60.0);
        let settled = c.qp();
        run(&mut c, 5 * TICKS_PER_SEC, 10, 60.0);
        assert_eq!(c.qp(), settled);
    }
}
