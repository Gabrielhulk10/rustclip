//! Chooses bitrate and picture size for a clip that has to fit in a limit.

use clip_core::{Ticks, TICKS_PER_SEC};

/// Below this the picture is not worth looking at.
const MIN_KBPS: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Video rate that leaves room for `other` bytes. `None` if the clip is too long for the limit.
pub fn video_kbps(limit: u64, other: u64, duration: Ticks) -> Option<u32> {
    // Encoders go a few percent over the rate, and starting again takes longer than this costs in quality.
    let bits = limit.checked_sub(other)? * 8 / 100 * 90;
    let ms = (duration * 1000 / TICKS_PER_SEC).max(1) as u64;
    let kbps = bits / ms;
    (kbps >= MIN_KBPS).then(|| u32::try_from(kbps).unwrap_or(u32::MAX))
}

/// The largest picture that still looks clean at this rate. A smaller sharp picture is better than a large one full of
/// blocks, and games look better at 60 frames, so the frame rate goes down only when the picture is already at 720.
pub fn picture(source: Picture, kbps: u32) -> Picture {
    let steps = [(1440, 60), (1080, 60), (720, 60), (720, 30), (540, 30), (480, 30), (360, 30)];
    let options = std::iter::once((source.height, source.fps)).chain(steps);
    let mut smallest = source;
    for (height, fps) in options {
        let height = height.min(source.height);
        let option = Picture {
            width: even(u64::from(source.width) * u64::from(height) / u64::from(source.height.max(1))),
            height: even(height.into()),
            fps: fps.min(source.fps),
        };
        let pixels = u64::from(option.width) * u64::from(option.height) * u64::from(option.fps);
        // 0.055 bits for each pixel.
        if u64::from(kbps) * 1_000_000 >= pixels * 55 {
            return option;
        }
        smallest = option;
    }
    smallest
}

/// The same for a result of the editor, which can be taller than it is wide.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn picture_any_way_up(source: Picture, kbps: u32) -> Picture {
    let turn = |p: Picture| Picture { width: p.height, height: p.width, fps: p.fps };
    if source.width < source.height {
        turn(picture(turn(source), kbps))
    } else {
        picture(source, kbps)
    }
}

/// Rate at which H.264 looks like the original.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn best_kbps(p: Picture) -> u32 {
    let pixels = u64::from(p.width) * u64::from(p.height) * u64::from(p.fps);
    // 0.11 bits for each pixel.
    u32::try_from(pixels * 11 / 100_000).unwrap_or(u32::MAX).clamp(2000, 60_000)
}

/// Fits the picture in a box, without making it larger.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fit(width: u32, height: u32, max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let (max_w, max_h) = (u64::from(max.0).min(w), u64::from(max.1).min(h));
    if max_w * h <= max_h * w {
        (even(max_w), even(max_w * h / w))
    } else {
        (even(max_h * w / h), even(max_h))
    }
}

/// Encoders want even sizes.
fn even(v: u64) -> u32 {
    (v as u32 & !1).max(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_HD: Picture = Picture { width: 1920, height: 1080, fps: 60 };

    #[test]
    fn a_discord_clip_of_30_seconds_keeps_60_frames() {
        let kbps = video_kbps(20_000_000, 700_000, 30 * TICKS_PER_SEC).unwrap();
        assert!((4300..5000).contains(&kbps), "{kbps}");
        assert_eq!(picture(FULL_HD, kbps), Picture { width: 1280, height: 720, fps: 60 });
    }

    #[test]
    fn the_picture_shrinks_with_the_rate_and_never_grows() {
        assert_eq!(picture(FULL_HD, 20_000), FULL_HD);
        assert_eq!(picture(FULL_HD, 2_000), Picture { width: 1280, height: 720, fps: 30 });
        assert_eq!(picture(FULL_HD, 100).height, 360);
        let small = Picture { width: 640, height: 352, fps: 30 };
        for kbps in [100, 500, 5000] {
            assert_eq!(picture(small, kbps), small);
        }
        let mut last = u64::MAX;
        for kbps in (100..30_000).rev().step_by(100) {
            let p = picture(Picture { width: 3440, height: 1440, fps: 144 }, kbps);
            let size = u64::from(p.width * p.height * p.fps);
            assert!(size <= last);
            last = size;
        }
    }

    #[test]
    fn a_vertical_picture_shrinks_like_a_wide_one() {
        let vertical = Picture { width: 1080, height: 1920, fps: 60 };
        assert_eq!(best_kbps(vertical), 13_685);
        assert_eq!(picture_any_way_up(vertical, best_kbps(vertical)), vertical);
        assert_eq!(picture_any_way_up(vertical, 4000), Picture { width: 720, height: 1280, fps: 60 });
    }

    #[test]
    fn too_long_for_the_limit() {
        assert_eq!(video_kbps(10_000_000, 0, 3600 * TICKS_PER_SEC), None);
        assert_eq!(video_kbps(1000, 2000, TICKS_PER_SEC), None);
    }

    #[test]
    fn fits_in_a_box() {
        assert_eq!(fit(1920, 1080, (640, 640)), (640, 360));
        assert_eq!(fit(1920, 1080, (4000, 540)), (960, 540));
        assert_eq!(fit(320, 176, (4000, 4000)), (320, 176));
    }
}
