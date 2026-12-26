//! Constant quality with a ceiling.
//!
//! At a fixed quality an encoder ignores the maximum bitrate, so a busy scene would outgrow the replay buffer. This
//! measures what comes out and lowers the quality only while the ceiling is exceeded.

use clip_core::{Ticks, TICKS_PER_SEC};

pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_INTEL: u32 = 0x8086;
pub const VENDOR_NVIDIA: u32 = 0x10DE;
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

/// How hard the encoder works on each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effort {
    /// One frame at a time, each finished before the next is taken.
    pub low_latency: bool,
    /// From 0, the fastest, to 100, the best looking for the same bitrate.
    pub quality_over_speed: u32,
}

impl Effort {
    /// A frame that is lost shows more than one compressed a little worse, so large pictures get less effort.
    ///
    /// Measured on a Radeon RX 6700 XT with low latency and 75: about 15 ms for a frame of 2580x1080, and only about
    /// 50 frames per second at 3440x1368.
    pub fn new(vendor: u32, (w, h): (u32, u32), fps: u32) -> Self {
        const FULL_HD_60: u64 = 1920 * 1080 * 60;
        let pixels = u64::from(w) * u64::from(h) * u64::from(fps);
        let quality_over_speed = if fps >= 100 || pixels > FULL_HD_60 * 3 / 2 {
            10
        } else if pixels > FULL_HD_60 * 11 / 10 {
            50
        } else {
            75
        };
        // A replay does not need the packet at once, and AMD's encoder is faster with a few frames in hand.
        Self { low_latency: vendor != VENDOR_AMD, quality_over_speed }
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
    fn large_pictures_get_less_effort() {
        let effort = |size, fps| Effort::new(VENDOR_AMD, size, fps).quality_over_speed;
        assert_eq!(effort((1920, 1080), 60), 75);
        assert_eq!(effort((2580, 1080), 60), 50);
        assert_eq!(effort((3440, 1440), 60), 10);
        assert_eq!(effort((3440, 1440), 30), 50);
        assert_eq!(effort((1280, 720), 120), 10);
        assert!(!Effort::new(VENDOR_AMD, (1920, 1080), 60).low_latency);
        assert!(Effort::new(0x10DE, (1920, 1080), 60).low_latency);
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
