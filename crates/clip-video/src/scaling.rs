//! Known ways to shrink a picture, to recognise the one a graphics driver uses. Only for a test program.

/// Shades of grey, one byte for each pixel, row after row.
pub struct Grey {
    pub size: (u32, u32),
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    Bilinear,
    Area,
    Bicubic,
    Lanczos,
}

pub const FILTERS: [Filter; 5] = [Filter::Nearest, Filter::Bilinear, Filter::Area, Filter::Bicubic, Filter::Lanczos];

/// For each pixel of the result, the first source pixel and the weights from there on.
fn weights(filter: Filter, from: u32, to: u32) -> Vec<(usize, Vec<f32>)> {
    let step = from as f32 / to as f32;
    let sinc = |x: f32| if x == 0.0 { 1.0 } else { (std::f32::consts::PI * x).sin() / (std::f32::consts::PI * x) };
    // The last two widen with the reduction, as a careful shader would.
    let (reach, wide) = match filter {
        Filter::Nearest | Filter::Area => (0.5, 1.0),
        Filter::Bilinear => (1.0, 1.0),
        Filter::Bicubic => (2.0, step.max(1.0)),
        Filter::Lanczos => (3.0, step.max(1.0)),
    };
    let value = |x: f32| match filter {
        Filter::Bicubic if x < 1.0 => (1.5 * x - 2.5) * x * x + 1.0,
        Filter::Bicubic if x < 2.0 => ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0,
        Filter::Lanczos if x < 3.0 => sinc(x) * sinc(x / 3.0),
        Filter::Bilinear => (1.0 - x).max(0.0),
        _ => 0.0,
    };
    let last = from as i32 - 1;
    (0..to)
        .map(|i| {
            let centre = (i as f32 + 0.5) * step;
            let range = match filter {
                Filter::Nearest => centre as i32..=centre as i32,
                Filter::Area => (centre - step / 2.0) as i32..=((centre + step / 2.0).ceil() as i32 - 1),
                _ => (centre - 0.5 - reach * wide).ceil() as i32..=(centre - 0.5 + reach * wide).floor() as i32,
            };
            let range = (*range.start()).clamp(0, last)..=(*range.end()).clamp(0, last);
            let mut list: Vec<f32> = range
                .clone()
                .map(|s| {
                    let s = s as f32;
                    match filter {
                        Filter::Nearest => 1.0,
                        Filter::Area => (centre + step / 2.0).min(s + 1.0) - (centre - step / 2.0).max(s),
                        _ => value((s + 0.5 - centre).abs() / wide),
                    }
                })
                .collect();
            let sum: f32 = list.iter().sum();
            list.iter_mut().for_each(|w| *w /= sum);
            (*range.start() as usize, list)
        })
        .collect()
}

pub fn shrink(source: &Grey, to: (u32, u32), filter: Filter) -> Grey {
    let (w, h) = (source.size.0 as usize, source.size.1 as usize);
    let (across, down) = (weights(filter, source.size.0, to.0), weights(filter, source.size.1, to.1));
    let mut rows = Vec::with_capacity(across.len() * h);
    for row in source.pixels.chunks_exact(w) {
        rows.extend(across.iter().map(|(s, l)| l.iter().zip(&row[*s..]).map(|(w, p)| w * f32::from(*p)).sum::<f32>()));
    }
    let width = across.len();
    let mut pixels = Vec::with_capacity(width * down.len());
    for (s, l) in &down {
        pixels.extend((0..width).map(|x| {
            let v: f32 = l.iter().enumerate().map(|(i, w)| w * rows[(s + i) * width + x]).sum();
            v.round().clamp(0.0, 255.0) as u8
        }));
    }
    Grey { size: to, pixels }
}

/// Average difference between two pictures of the same size, in shades of grey.
pub fn difference(a: &Grey, b: &Grey) -> f64 {
    let sum: u64 = a.pixels.iter().zip(&b.pixels).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    sum as f64 / a.pixels.len().max(1) as f64
}

/// Squares with random shades, from one pixel wide on the left to eight on the right, like a game with square textures.
pub fn squares(size: (u32, u32)) -> Grey {
    let sides = [1, 2, 3, 5, 8];
    let noise = |x: u32, y: u32| {
        let v = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
        (v ^ v >> 15).wrapping_mul(0xC2B2_AE3D) >> 8
    };
    let pixels = (0..size.1)
        .flat_map(|y| {
            (0..size.0).map(move |x| {
                let side = sides[(x * 5 / size.0) as usize];
                (noise(x / side, y / side) % 140 + 60) as u8
            })
        })
        .collect();
    Grey { size, pixels }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_picture_stays_flat() {
        let flat = Grey { size: (344, 144), pixels: vec![100; 344 * 144] };
        for f in FILTERS {
            assert!(shrink(&flat, (258, 108), f).pixels.iter().all(|p| *p == 100), "{f:?}");
        }
    }

    #[test]
    fn filters_can_be_told_apart() {
        let source = squares((688, 288));
        let made: Vec<Grey> = FILTERS.iter().map(|f| shrink(&source, (516, 216), *f)).collect();
        for (i, a) in made.iter().enumerate() {
            for b in &made[i + 1..] {
                assert!(difference(a, b) > 1.0);
            }
            assert_eq!(difference(a, a), 0.0);
        }
    }
}
