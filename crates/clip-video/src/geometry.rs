//! Sizes and rectangles.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Below this it is a splash screen or a minimised window, not a game.
pub const MIN_SOURCE: (u32, u32) = (320, 240);

pub fn is_usable((w, h): (u32, u32)) -> bool {
    w >= MIN_SOURCE.0 && h >= MIN_SOURCE.1
}

/// Size of the video: the shape of the monitor, never larger than it, with even sides as encoders require.
pub fn output_size((w, h): (u32, u32), height: Option<u32>) -> (u32, u32) {
    let even = |v: u32| v.max(2) & !1;
    match height {
        Some(want) if want < h => {
            let want = even(want);
            let scaled = (u64::from(w) * u64::from(want) + u64::from(h) / 2) / u64::from(h);
            // Rounds to the nearest even number, so 16:9 at 480 gives 854 and not 852.
            (even(u32::try_from(scaled).unwrap_or(w) + 1), want)
        }
        _ => (even(w), even(h)),
    }
}

/// Where the source goes inside the video. If the shapes differ, it is centred between black bars.
pub fn fit((sw, sh): (u32, u32), (ow, oh): (u32, u32)) -> Rect {
    let (sw64, sh64, ow64, oh64) = (sw as u64, sh as u64, ow as u64, oh as u64);
    let (w, h) = if sw64 * oh64 > ow64 * sh64 {
        (ow, (sh64 * ow64 / sw64.max(1)) as u32)
    } else {
        ((sw64 * oh64 / sh64.max(1)) as u32, oh)
    };
    // A few pixels of difference come from rounding: filling them is better than a hairline bar.
    let snap = |v: u32, full: u32| {
        if full - v <= 4 {
            full
        } else {
            v.max(2) & !1
        }
    };
    let (w, h) = (snap(w, ow), snap(h, oh));
    Rect { x: ((ow - w) / 2) & !1, y: ((oh - h) / 2) & !1, w, h }
}

/// The part of a captured window that is the game, without title bar and borders.
///
/// `client` is the position of the client area relative to the visible frame, then its size. `None` if they do not
/// match the picture, for example in the middle of a resize.
pub fn client_crop(picture: (u32, u32), client: (i32, i32, i32, i32)) -> Option<Rect> {
    let x = u32::try_from(client.0.max(0)).ok()?;
    let y = u32::try_from(client.1.max(0)).ok()?;
    let w = u32::try_from(client.2).ok()?.min(picture.0.checked_sub(x)?);
    let h = u32::try_from(client.3).ok()?.min(picture.1.checked_sub(y)?);
    is_usable((w, h)).then_some(Rect { x, y, w, h })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_of_any_size_fit_in_the_shape_of_the_monitor() {
        let out = output_size((3440, 1440), Some(1080));
        assert_eq!(fit((3440, 1440), out), Rect { x: 0, y: 0, w: 2580, h: 1080 });
        // Maximised: thin bars above and below.
        assert_eq!(fit((3440, 1368), out), Rect { x: 0, y: 26, w: 2580, h: 1026 });
        assert_eq!(fit((854, 480), out), Rect { x: 330, y: 0, w: 1920, h: 1080 });
    }

    #[test]
    fn output_keeps_shape_and_never_grows() {
        assert_eq!(output_size((1920, 1080), None), (1920, 1080));
        assert_eq!(output_size((2560, 1440), Some(1080)), (1920, 1080));
        assert_eq!(output_size((1920, 1080), Some(1440)), (1920, 1080));
        assert_eq!(output_size((3440, 1440), Some(1080)), (2580, 1080));
        assert_eq!(output_size((1920, 1080), Some(480)), (854, 480));
        assert_eq!(output_size((1367, 769), None), (1366, 768));
    }

    #[test]
    fn same_shape_fills_the_video() {
        for (source, height) in [((2560, 1440), Some(1080)), ((1367, 769), None), ((1920, 1080), Some(480))] {
            let out = output_size(source, height);
            let full = Rect { x: 0, y: 0, w: out.0, h: out.1 };
            assert_eq!(fit(source, out), full);
        }
    }

    #[test]
    fn other_shapes_get_bars() {
        let r = fit((1024, 768), (1920, 1080));
        assert_eq!((r.x, r.y, r.w, r.h), (240, 0, 1440, 1080));
        let r = fit((3440, 1440), (1920, 1080));
        assert_eq!((r.x, r.w), (0, 1920));
        assert!(r.y > 0 && r.y % 2 == 0 && r.h % 2 == 0 && r.y + r.h <= 1080);
    }

    #[test]
    fn title_bar_is_cut() {
        let r = client_crop((1282, 752), (1, 31, 1280, 720)).unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (1, 31, 1280, 720));
        assert_eq!(client_crop((1280, 720), (0, 0, 160, 28)), None);
        assert_eq!(client_crop((100, 100), (200, 0, 1280, 720)), None);
    }
}
