//! Pictures in memory, in the format of video encoders, and what the editor does to them.

/// A plane of brightness, then one of colour with a pair (blue, red) for each 2x2 block. No space between rows, and
/// both sides are even.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nv12 {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Black and white in the range of video.
const BLACK: u8 = 16;
const WHITE: u8 = 235;
const NO_COLOR: u8 = 128;

impl Nv12 {
    pub fn new(width: usize, height: usize) -> Self {
        assert!(width % 2 == 0 && height % 2 == 0);
        let mut data = vec![BLACK; width * height * 3 / 2];
        data[width * height..].fill(NO_COLOR);
        Self { width, height, data }
    }

    pub fn planes(&self) -> (&[u8], &[u8]) {
        self.data.split_at(self.width * self.height)
    }

    fn planes_mut(&mut self) -> (&mut [u8], &mut [u8]) {
        self.data.split_at_mut(self.width * self.height)
    }

    /// Puts `other` here. The position is rounded to even numbers, and what falls outside is left out.
    pub fn put(&mut self, other: &Nv12, x: isize, y: isize) {
        let (x, y) = (x & !1, y & !1);
        let (width, height) = (self.width, self.height);
        let (from, to) = (other.planes(), self.planes_mut());
        put_plane(to.0, (width, height), from.0, (other.width, other.height), x, y);
        put_plane(to.1, (width, height / 2), from.1, (other.width, other.height / 2), x, y / 2);
    }

    /// Melts into `other`, of the same size: 0 changes nothing, 1 becomes the other.
    pub fn melt(&mut self, other: &Nv12, amount: f32) {
        assert_eq!((self.width, self.height), (other.width, other.height));
        let a = (amount.clamp(0.0, 1.0) * 256.0).round() as u16;
        for (to, from) in self.data.iter_mut().zip(&other.data) {
            *to = ((u16::from(*to) * (256 - a) + u16::from(*from) * a + 128) >> 8) as u8;
        }
    }

    /// Towards black, or white: 1 is all black, or all white.
    pub fn cover(&mut self, white: bool, amount: f32) {
        let a = (amount.clamp(0.0, 1.0) * 256.0).round() as u16;
        if a == 0 {
            return;
        }
        let (y, uv) = self.planes_mut();
        for (plane, color) in [(y, if white { WHITE } else { BLACK }), (uv, NO_COLOR)] {
            let add = u16::from(color) * a + 128;
            plane.iter_mut().for_each(|v| *v = ((u16::from(*v) * (256 - a) + add) >> 8) as u8);
        }
    }

    /// Fills the picture with a blurred and darker copy of `other`, without changing its shape.
    pub fn fill_blurred(&mut self, other: &Nv12) {
        const SMALL: usize = 48;
        // The part of `other` with our shape, from its middle.
        let (w, h) = (self.width, self.height);
        let (seen_w, seen_h) = if other.width * h > other.height * w {
            (other.height * w / h, other.height)
        } else {
            (other.width, other.width * h / w)
        };
        let small = if w < h { (SMALL, SMALL * h / w) } else { (SMALL * w / h, SMALL) };
        let small = (small.0.clamp(2, 400), small.1.clamp(2, 400));
        let left = (other.width - seen_w) / 2;
        let top = (other.height - seen_h) / 2;
        let from = other.planes();
        let mut y = shrink::<1>(from.0, other.width, (left, top, seen_w, seen_h), small);
        // Pairs of colours, so half as many of them in each row.
        let part = (left / 2, top / 2, (seen_w / 2).max(1), (seen_h / 2).max(1));
        let mut uv = shrink::<2>(from.1, other.width / 2, part, small);
        for _ in 0..3 {
            soften::<1>(&mut y, small);
            soften::<2>(&mut uv, small);
        }
        // Darker, so that the picture in front stands out.
        y.iter_mut().for_each(|v| *v = BLACK + (u16::from(v.saturating_sub(BLACK)) * 11 / 20) as u8);
        let to = self.planes_mut();
        enlarge::<1>(&y, small, to.0, (w, h));
        enlarge::<2>(&uv, small, to.1, (w / 2, h / 2));
    }

    /// Draws a sprite with its corner at `x`, `y`, rounded to even numbers.
    pub fn draw(&mut self, sprite: &Sprite, x: isize, y: isize, opacity: f32) {
        let (x, y) = (x & !1, y & !1);
        let opacity = (opacity.clamp(0.0, 1.0) * 256.0).round() as u32;
        if opacity == 0 {
            return;
        }
        let (width, height) = (self.width, self.height);
        let to = self.planes_mut();
        draw_plane(to.0, (width, height), &sprite.y, &sprite.alpha, sprite.width, (x, y), opacity);
        draw_plane(to.1, (width, height / 2), &sprite.uv, &sprite.uv_alpha, sprite.width, (x, y / 2), opacity);
    }

    /// For the window: blue, green, red, 255.
    pub fn to_bgra(&self) -> Vec<u8> {
        let (y, uv) = self.planes();
        let mut out = Vec::with_capacity(self.width * self.height * 4);
        for (row, line) in y.chunks_exact(self.width).enumerate() {
            let colors = &uv[row / 2 * self.width..][..self.width];
            for (l, c) in line.chunks_exact(2).zip(colors.chunks_exact(2)) {
                let (u, v) = (i32::from(c[0]) - 128, i32::from(c[1]) - 128);
                for l in l {
                    let l = (i32::from(*l) - 16) * 76_309 + 32_768;
                    let value = |v: i32| (v >> 16).clamp(0, 255) as u8;
                    out.extend([
                        value(l + 138_438 * u),
                        value(l - 13_975 * u - 34_925 * v),
                        value(l + 117_489 * v),
                        255,
                    ]);
                }
            }
        }
        out
    }
}

/// Copies the part that falls inside. `x` and the widths are in bytes.
fn put_plane(
    to: &mut [u8],
    (width, height): (usize, usize),
    from: &[u8],
    (from_width, from_height): (usize, usize),
    x: isize,
    y: isize,
) {
    let Some((skip, at, len)) = inside(x, from_width, width) else { return };
    let Some((skip_rows, at_row, rows)) = inside(y, from_height, height) else { return };
    for row in 0..rows {
        let from = &from[(skip_rows + row) * from_width + skip..][..len];
        to[(at_row + row) * width + at..][..len].copy_from_slice(from);
    }
}

/// How much to skip, where to start and how much there is, for `length` put at `at` in a space of `room`.
fn inside(at: isize, length: usize, room: usize) -> Option<(usize, usize, usize)> {
    let skip = usize::try_from(-at).unwrap_or(0);
    let start = usize::try_from(at).unwrap_or(0);
    let len = length.checked_sub(skip)?.min(room.checked_sub(start)?);
    (len > 0).then_some((skip, start, len))
}

fn draw_plane(
    to: &mut [u8],
    (width, height): (usize, usize),
    color: &[u8],
    alpha: &[u8],
    sprite_width: usize,
    (x, y): (isize, isize),
    opacity: u32,
) {
    let Some((skip, at, len)) = inside(x, sprite_width, width) else { return };
    let Some((skip_rows, at_row, rows)) = inside(y, color.len() / sprite_width, height) else { return };
    for row in 0..rows {
        let from = (skip_rows + row) * sprite_width + skip;
        let line = to[(at_row + row) * width + at..][..len].iter_mut();
        for ((to, color), alpha) in line.zip(&color[from..from + len]).zip(&alpha[from..from + len]) {
            // Up to 65536.
            let a = (u32::from(*alpha) * opacity * 257) >> 8;
            *to = ((u32::from(*to) * (65_536 - a) + u32::from(*color) * a + 32_768) >> 16) as u8;
        }
    }
}

/// Averages a part (left, top, width, height) of a plane into a small one. `N` values for each point.
fn shrink<const N: usize>(
    from: &[u8],
    width: usize,
    (left, top, w, h): (usize, usize, usize, usize),
    small: (usize, usize),
) -> Vec<u8> {
    let mut out = Vec::with_capacity(small.0 * small.1 * N);
    let range = |i: usize, count: usize, length: usize| {
        let start = i * length / count;
        start..((i + 1) * length / count).max(start + 1)
    };
    for y in 0..small.1 {
        for x in 0..small.0 {
            let (columns, rows) = (range(x, small.0, w), range(y, small.1, h));
            let mut sum = [0_u32; N];
            for row in rows.clone() {
                let line = &from[((top + row) * width + left + columns.start) * N..][..columns.len() * N];
                for point in line.chunks_exact(N) {
                    (0..N).for_each(|i| sum[i] += u32::from(point[i]));
                }
            }
            let count = (columns.len() * rows.len()) as u32;
            out.extend(sum.map(|s| (s / count) as u8));
        }
    }
    out
}

/// Averages each point with those around it.
fn soften<const N: usize>(plane: &mut [u8], (w, h): (usize, usize)) {
    const REACH: usize = 2;
    let average = |old: &[u8], at: &dyn Fn(usize) -> usize, i: usize, len: usize| {
        let near = i.saturating_sub(REACH)..(i + REACH + 1).min(len);
        let count = near.len() as u32;
        (near.map(|i| u32::from(old[at(i)])).sum::<u32>() / count) as u8
    };
    let old = plane.to_vec();
    for (i, v) in plane.iter_mut().enumerate() {
        let (point, value) = (i / N, i % N);
        let row = point / w * w;
        *v = average(&old, &|x| (row + x) * N + value, point % w, w);
    }
    let old = plane.to_vec();
    for (i, v) in plane.iter_mut().enumerate() {
        let (point, value) = (i / N, i % N);
        *v = average(&old, &|y| (y * w + point % w) * N + value, point / w, h);
    }
}

/// Smoothly enlarges a small plane.
fn enlarge<const N: usize>(small: &[u8], (sw, sh): (usize, usize), to: &mut [u8], (w, h): (usize, usize)) {
    // For each point, the one before it in the small plane and how far it is from it, out of 256.
    let steps = |count: usize, from: usize| -> Vec<(usize, u32)> {
        let place = |i: usize| {
            let at = ((2 * i + 1) * from * 128 / count).saturating_sub(128).min((from - 1) * 256);
            (at / 256, (at % 256) as u32)
        };
        (0..count).map(place).collect()
    };
    let columns = steps(w, sw);
    let mut line = vec![0_u32; sw * N];
    for (out, (row, far)) in to.chunks_exact_mut(w * N).zip(steps(h, sh)) {
        let above = &small[row * sw * N..][..sw * N];
        let below = &small[(row + 1).min(sh - 1) * sw * N..][..sw * N];
        for ((v, a), b) in line.iter_mut().zip(above).zip(below) {
            *v = u32::from(*a) * (256 - far) + u32::from(*b) * far;
        }
        for (point, (column, far)) in out.chunks_exact_mut(N).zip(&columns) {
            let next = (column + 1).min(sw - 1);
            for i in 0..N {
                let value = line[column * N + i] * (256 - far) + line[next * N + i] * far;
                point[i] = ((value + 32_768) >> 16) as u8;
            }
        }
    }
}

/// A small picture with transparency, ready to be drawn on video. The sides are even.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sprite {
    pub width: usize,
    pub height: usize,
    y: Vec<u8>,
    alpha: Vec<u8>,
    uv: Vec<u8>,
    /// Same places as `uv`.
    uv_alpha: Vec<u8>,
}

impl Sprite {
    /// From rows of (blue, green, red, alpha), with the colours already multiplied by alpha.
    pub fn new(width: usize, height: usize, bgra: &[u8]) -> Self {
        assert!(width % 2 == 0 && height % 2 == 0 && bgra.len() == width * height * 4);
        let mut this = Self {
            width,
            height,
            y: Vec::with_capacity(width * height),
            alpha: Vec::with_capacity(width * height),
            uv: Vec::with_capacity(width * height / 2),
            uv_alpha: Vec::with_capacity(width * height / 2),
        };
        for p in bgra.chunks_exact(4) {
            let (y, _, _) = to_yuv(p.iter().map(|v| f32::from(*v)));
            this.y.push(y);
            this.alpha.push(p[3]);
        }
        for y in (0..height).step_by(2) {
            for x in (0..width).step_by(2) {
                let mut sum = [0.0; 4];
                for i in [y * width + x, y * width + x + 1, (y + 1) * width + x, (y + 1) * width + x + 1] {
                    (0..4).for_each(|c| sum[c] += f32::from(bgra[i * 4 + c]) / 4.0);
                }
                let (_, u, v) = to_yuv(sum.into_iter());
                this.uv.extend([u, v]);
                this.uv_alpha.extend([sum[3].round() as u8; 2]);
            }
        }
        this
    }
}

/// From blue, green, red and alpha to the colours of HD video.
fn to_yuv(mut bgra: impl Iterator<Item = f32>) -> (u8, u8, u8) {
    let [b, g, r, a] = std::array::from_fn(|_| bgra.next().unwrap_or(0.0));
    if a <= 0.0 {
        return (BLACK, NO_COLOR, NO_COLOR);
    }
    let [b, g, r] = [b, g, r].map(|v| (v / a).min(1.0));
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let value = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (value(16.0 + 219.0 * y), value(128.0 + 224.0 * (b - y) / 1.8556), value(128.0 + 224.0 * (r - y) / 1.5748))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(width: usize, height: usize, y: u8, uv: u8) -> Nv12 {
        let mut p = Nv12::new(width, height);
        p.data[..width * height].fill(y);
        p.data[width * height..].fill(uv);
        p
    }

    #[test]
    fn pictures_are_cut_at_the_edges() {
        for (x, y) in [(-4, -4), (6, 6), (0, 0), (-100, 0), (0, 100), (8, 0), (2, -2)] {
            let mut p = Nv12::new(8, 8);
            p.put(&flat(6, 6, 200, 60), x, y);
            let (luma, color) = p.planes();
            for row in 0..8_isize {
                for column in 0..8_isize {
                    let covered = (x..x + 6).contains(&column) && (y..y + 6).contains(&row);
                    let i = (row * 8 + column) as usize;
                    assert_eq!(luma[i], if covered { 200 } else { 16 }, "{x} {y} {row} {column}");
                    let i = (row / 2 * 8 + column) as usize;
                    assert_eq!(color[i], if covered { 60 } else { 128 }, "{x} {y} {row} {column}");
                }
            }
        }
    }

    #[test]
    fn melting_and_covering_reach_both_ends() {
        let (a, b) = (flat(4, 4, 30, 90), flat(4, 4, 210, 160));
        let melt = |amount| {
            let mut p = a.clone();
            p.melt(&b, amount);
            p
        };
        assert_eq!((melt(0.0), melt(1.0)), (a.clone(), b.clone()));
        assert_eq!(melt(0.5), flat(4, 4, 120, 125));
        let mut p = a.clone();
        p.cover(true, 1.0);
        assert_eq!(p, flat(4, 4, 235, 128));
        p.cover(false, 1.0);
        assert_eq!(p, flat(4, 4, 16, 128));
    }

    #[test]
    fn the_blurred_background_keeps_a_flat_colour_and_fills_everything() {
        for (w, h) in [(108, 192), (192, 108), (64, 64), (2, 2)] {
            for (sw, sh) in [(108, 60), (60, 108), (2, 2), (640, 352)] {
                let mut p = Nv12::new(w, h);
                p.fill_blurred(&flat(sw, sh, 116, 90));
                assert_eq!(p, flat(w, h, 16 + 55, 90), "{w}x{h} from {sw}x{sh}");
            }
        }
    }

    #[test]
    fn a_sprite_has_its_own_colours() {
        // Half red, then half nothing.
        let red: Vec<u8> = [[0, 0, 255, 255]; 4].concat();
        let sprite = Sprite::new(4, 2, &[&red[..8], &[0; 8], &red[..8], &[0; 8]].concat());
        let mut p = flat(4, 2, 100, 128);
        p.draw(&sprite, 0, 0, 1.0);
        assert_eq!(p.data, [63, 63, 100, 100, 63, 63, 100, 100, 102, 240, 128, 128]);
        let bgra = p.to_bgra();
        assert!(bgra[0] < 3 && bgra[1] < 3 && bgra[2] > 252, "{:?}", &bgra[..4]);
        // Seen by half, and outside.
        let mut p = flat(4, 2, 100, 128);
        p.draw(&sprite, 0, 0, 0.5);
        assert_eq!(p.data[0], 82);
        p.draw(&sprite, -4, 0, 1.0);
        p.draw(&sprite, 400, 7, 1.0);
        assert_eq!(p.data[0], 82);
    }
}
