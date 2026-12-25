//! Turns the letters drawn by Windows into something readable over a game, and moves it.

use clip_core::{Ticks, TICKS_PER_SEC};
use clip_shared::{Text, TextMotion, TextStyle};

use super::picture::{Nv12, Sprite};
use super::timeline::{part, ticks};

/// How long a text takes to come and to go.
const MOTION: Ticks = TICKS_PER_SEC / 4;

/// Letters as they were drawn: rows of (blue, green, red, alpha), with the colours already multiplied by alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Letters {
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

/// What to draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Writing<'a> {
    pub text: &'a str,
    /// Empty for the standard font.
    pub font: &'a str,
    /// Height of the letters.
    pub pixels: f32,
    pub color: [u8; 3],
    /// Longer lines are broken.
    pub max_width: u32,
}

/// Draws letters. On Windows it is DirectWrite.
pub type Writer<'a> = dyn Fn(&Writing) -> clip_core::Result<Letters> + 'a;

/// A text ready for a result of a certain size.
pub struct Label {
    sprite: Sprite,
    x: isize,
    y: isize,
    start: Ticks,
    end: Ticks,
    motion: TextMotion,
    /// How far it rises.
    rise: f32,
}

impl Label {
    /// `None` if there is nothing to see.
    pub fn new(
        text: &Text,
        (width, height): (u32, u32),
        length: Ticks,
        write: &Writer,
    ) -> clip_core::Result<Option<Self>> {
        let (start, end) = (ticks(text.start_ms), text.end_ms.map_or(length, ticks).min(length));
        if text.text.trim().is_empty() || start >= end {
            return Ok(None);
        }
        let pixels = (width.min(height) * u32::from(text.size.clamp(10, 500))) as f32 / 1000.0;
        let letters = write(&Writing {
            text: text.text.trim_end(),
            font: &text.font,
            pixels,
            color: text.color,
            max_width: width * 9 / 10,
        })?;
        let sprite = decorate(&letters, text.style, pixels, is_dark(text.color));
        // In the chosen place, but not out of the picture.
        let place = |at: u16, room: u32, size: usize| {
            let middle = i64::from(at.min(1000)) * i64::from(room) / 1000;
            let last = i64::from(room) - size as i64;
            (middle - size as i64 / 2).clamp(last.min(0), last.max(0)) as isize
        };
        let (x, y) = (place(text.x, width, sprite.width), place(text.y, height, sprite.height));
        Ok(Some(Self { sprite, x, y, start, end, motion: text.motion, rise: pixels * 0.8 }))
    }

    pub fn draw(&self, picture: &mut Nv12, t: Ticks) {
        if t < self.start || t >= self.end {
            return;
        }
        // A short text has less time to move.
        let time = MOTION.min((self.end - self.start) / 3);
        let (enter, leave) = (part(t - self.start, time), part(self.end - t, time));
        let (opacity, lower) = match self.motion {
            TextMotion::None => (1.0, 0.0),
            TextMotion::Fade => (enter.min(leave), 0.0),
            // Fast at first, then slower.
            TextMotion::Rise => (enter.min(leave), (1.0 - enter).powi(3) * self.rise),
        };
        picture.draw(&self.sprite, self.x, self.y + lower.round() as isize, opacity);
    }
}

fn is_dark([r, g, b]: [u8; 3]) -> bool {
    u32::from(r) * 2 + u32::from(g) * 7 + u32::from(b) < 900
}

/// Adds the border or the box.
fn decorate(letters: &Letters, style: TextStyle, pixels: f32, dark: bool) -> Sprite {
    let (margin_x, margin_y) = match style {
        TextStyle::Plain => (0.0, 0.0),
        TextStyle::Outline => (pixels * 0.09 + 1.0, pixels * 0.09 + 1.0),
        // The letters already come with some room around them.
        TextStyle::Box => (pixels * 0.25, pixels * 0.03),
    };
    let even = |v: usize| (v + 1) & !1;
    let (left, top) = (margin_x.ceil() as usize, margin_y.ceil() as usize);
    let (width, height) = (even(letters.width + 2 * left).max(2), even(letters.height + 2 * top).max(2));

    // How strong the border or the box is at each point.
    let behind = match style {
        TextStyle::Plain => vec![0; width * height],
        TextStyle::Outline => border(letters, (left, top), (width, height), margin_x - 1.0),
        TextStyle::Box => rounded(width, height, pixels * 0.25, 170),
    };
    let shade = if dark { 255 } else { 0 };
    let mut bgra: Vec<u8> = Vec::with_capacity(width * height * 4);
    for a in behind {
        let c = if shade == 0 { 0 } else { a };
        bgra.extend([c, c, c, a]);
    }
    for (row, line) in letters.bgra.chunks_exact((letters.width * 4).max(4)).enumerate() {
        let to = &mut bgra[((top + row) * width + left) * 4..][..letters.width * 4];
        for (to, from) in to.chunks_exact_mut(4).zip(line.chunks_exact(4)) {
            let rest = 255 - u32::from(from[3]);
            for (to, from) in to.iter_mut().zip(from) {
                *to = (u32::from(*from) + (u32::from(*to) * rest + 127) / 255).min(255) as u8;
            }
        }
    }
    Sprite::new(width, height, &bgra)
}

/// The letters made larger by `radius` on every side.
fn border(letters: &Letters, (left, top): (usize, usize), (width, height): (usize, usize), radius: f32) -> Vec<u8> {
    let mut out = vec![0_u8; width * height];
    let reach = radius.ceil() as isize;
    let mut disc = Vec::new();
    for y in -reach..=reach {
        for x in -reach..=reach {
            // Soft at the edge.
            let cover = (radius + 0.5 - ((x * x + y * y) as f32).sqrt()).clamp(0.0, 1.0);
            if cover > 0.0 {
                disc.push((y * width as isize + x, (cover * 256.0) as u32));
            }
        }
    }
    let alpha = |x: usize, y: usize| letters.bgra[(y * letters.width + x) * 4 + 3];
    for y in 0..letters.height {
        for x in 0..letters.width {
            let a = u32::from(alpha(x, y));
            // The inside of a letter adds nothing that its edge does not.
            let edge = x == 0 || y == 0 || x + 1 == letters.width || y + 1 == letters.height;
            let inside = |x: usize, y: usize| alpha(x, y) == 255;
            if a == 0
                || (!edge && a == 255 && inside(x - 1, y) && inside(x + 1, y) && inside(x, y - 1) && inside(x, y + 1))
            {
                continue;
            }
            let at = ((top + y) * width + left + x) as isize;
            for (offset, cover) in &disc {
                // The margin is larger than the radius, so this is always inside.
                let to = &mut out[(at + offset) as usize];
                *to = (*to).max(((a * cover) >> 8) as u8);
            }
        }
    }
    // The points that were skipped.
    for y in 0..letters.height {
        for x in 0..letters.width {
            let to = &mut out[(top + y) * width + left + x];
            *to = (*to).max(alpha(x, y));
        }
    }
    out
}

fn rounded(width: usize, height: usize, radius: f32, strength: u8) -> Vec<u8> {
    let radius = radius.min(width.min(height) as f32 / 2.0);
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            // Distance from the rectangle where the corners have their centre.
            let far = |v: usize, size: usize| {
                let v = v as f32 + 0.5;
                (radius - v).max(v - (size as f32 - radius)).max(0.0)
            };
            let distance = far(x, width).hypot(far(y, height));
            out.push((f32::from(strength) * (radius + 0.5 - distance).clamp(0.0, 1.0)) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(style: TextStyle, motion: TextMotion) -> Text {
        Text {
            text: "ciao".into(),
            start_ms: 1000,
            end_ms: Some(3000),
            x: 500,
            y: 500,
            size: 200,
            color: [255; 3],
            style,
            motion,
            font: String::new(),
        }
    }

    /// Full squares instead of letters.
    fn write(w: &Writing) -> clip_core::Result<Letters> {
        let (width, height) = (w.pixels as usize * 2, w.pixels as usize);
        let [r, g, b] = w.color;
        Ok(Letters { width, height, bgra: [b, g, r, 255].repeat(width * height) })
    }

    fn label(t: &Text) -> Option<Label> {
        Label::new(t, (100, 200), 10 * TICKS_PER_SEC, &write).unwrap()
    }

    /// Brightness of a point of a grey picture with the text on it.
    fn light(label: &Label, ms: i64, x: usize, y: usize) -> u8 {
        let mut p = Nv12::new(100, 200);
        p.data[..20_000].fill(100);
        label.draw(&mut p, ms * TICKS_PER_SEC / 1000);
        p.data[y * 100 + x]
    }

    #[test]
    fn a_text_shows_only_in_its_time_and_in_its_place() {
        let l = label(&text(TextStyle::Plain, TextMotion::None)).unwrap();
        for (ms, seen) in [(999, false), (1000, true), (2999, true), (3000, false)] {
            assert_eq!(light(&l, ms, 50, 100), if seen { 235 } else { 100 }, "{ms}");
        }
        assert_eq!((light(&l, 2000, 32, 92), light(&l, 2000, 28, 100), light(&l, 2000, 50, 86)), (235, 100, 100));
    }

    #[test]
    fn a_text_fades_and_rises() {
        let l = label(&text(TextStyle::Plain, TextMotion::Fade)).unwrap();
        assert_eq!((light(&l, 1000, 50, 100), light(&l, 2000, 50, 100)), (100, 235));
        assert!((160..175).contains(&light(&l, 1125, 50, 100)));
        assert!((160..175).contains(&light(&l, 2875, 50, 100)));
        let l = label(&text(TextStyle::Plain, TextMotion::Rise)).unwrap();
        // Its top comes later than its middle.
        assert_eq!(light(&l, 1040, 50, 92), 100);
        assert!(light(&l, 1040, 50, 106) > 110);
        assert_eq!(light(&l, 2000, 50, 92), 235);
    }

    #[test]
    fn borders_and_boxes_go_around_the_letters() {
        let l = label(&text(TextStyle::Outline, TextMotion::None)).unwrap();
        assert_eq!((light(&l, 2000, 50, 100), light(&l, 2000, 50, 88)), (235, 16));
        assert_eq!(light(&l, 2000, 50, 84), 100);
        let l = label(&Text { color: [0; 3], ..text(TextStyle::Outline, TextMotion::None) }).unwrap();
        assert_eq!((light(&l, 2000, 50, 100), light(&l, 2000, 50, 88)), (16, 235));
        let l = label(&text(TextStyle::Box, TextMotion::None)).unwrap();
        let around = light(&l, 2000, 28, 100);
        assert!((40..50).contains(&around), "{around}");
    }

    #[test]
    fn a_text_at_the_edge_stays_in_the_picture_and_an_empty_one_is_nothing() {
        let l = label(&Text { x: 1000, y: 0, ..text(TextStyle::Plain, TextMotion::None) }).unwrap();
        assert_eq!((light(&l, 2000, 99, 0), light(&l, 2000, 58, 0)), (235, 100));
        for t in [
            Text { text: " \n".into(), ..text(TextStyle::Box, TextMotion::Fade) },
            Text { start_ms: 60_000, end_ms: None, ..text(TextStyle::Box, TextMotion::Fade) },
            Text { end_ms: Some(0), ..text(TextStyle::Box, TextMotion::Fade) },
        ] {
            assert!(label(&t).is_none());
        }
        // Larger than the picture: cut, without failing.
        let l = label(&Text { size: 9999, ..text(TextStyle::Outline, TextMotion::Rise) }).unwrap();
        assert_eq!(light(&l, 2000, 50, 100), 235);
    }
}
