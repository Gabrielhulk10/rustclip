//! The icons of the design, redrawn from their 16×16 SVG.

use crate::canvas::{palette, Canvas, Color, Rect};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Icon {
    Save,
    Record,
    Replay,
    Microphone,
    Library,
    Settings,
    Quit,
    Check,
    Close,
    Copy,
    Warning,
    Bookmark,
}

/// Draws `icon` in a square with side `size` and its corner in `x`, `y`.
pub fn draw(c: &mut Canvas, icon: Icon, x: f32, y: f32, size: f32, color: Color) {
    let k = size / 16.0;
    let p = |px: f32, py: f32| (x + px * k, y + py * k);
    let r = |px: f32, py: f32, w: f32, h: f32| Rect::new(x + px * k, y + py * k, w * k, h * k);
    let (cx, cy) = p(8.0, 8.0);
    match icon {
        Icon::Save => {
            c.ring(cx, cy, 6.0 * k, 1.8 * k, color);
            c.circle(cx, cy, 2.2 * k, color);
        }
        Icon::Record => {
            c.ring(cx, cy, 5.8 * k, 1.7 * k, color);
            c.circle(cx, cy, 2.4 * k, palette::DANGER);
        }
        Icon::Replay => {
            c.arc(cx, cy, 5.5 * k, (-135.0, 180.0), 1.6 * k, color);
            c.path(&[p(4.1, 4.1), p(2.0, 6.2)], 1.6 * k, color);
            c.path(&[p(2.0, 2.8), p(2.0, 6.2), p(5.4, 6.2)], 1.6 * k, color);
        }
        Icon::Microphone => {
            c.outline(r(5.5, 1.8, 5.0, 8.0), 2.5 * k, 1.6 * k, color);
            c.arc(cx, y + 7.8 * k, 5.0 * k, (0.0, 180.0), 1.6 * k, color);
            c.path(&[p(8.0, 12.8), p(8.0, 14.6)], 1.6 * k, color);
            c.path(&[p(5.5, 14.6), p(10.5, 14.6)], 1.6 * k, color);
        }
        Icon::Library => {
            for (px, py) in [(2.0, 2.5), (9.0, 2.5), (2.0, 9.0), (9.0, 9.0)] {
                c.outline(r(px, py, 5.0, 4.5), k, 1.6 * k, color);
            }
        }
        Icon::Settings => {
            c.ring(cx, cy, 2.5 * k, 1.6 * k, color);
            for i in 0..8 {
                let (sin, cos) = (i as f32 * 45.0).to_radians().sin_cos();
                let at = |d: f32| (cx + d * k * cos, cy + d * k * sin);
                c.path(&[at(4.6), at(6.2)], 1.6 * k, color);
            }
        }
        Icon::Quit => {
            c.path(&[p(8.0, 2.2), p(8.0, 7.6)], 1.6 * k, color);
            c.arc(cx, y + 8.7 * k, 5.5 * k, (-54.0, 234.0), 1.6 * k, color);
        }
        Icon::Check => c.path(&[p(3.0, 8.5), p(6.2, 11.7), p(13.0, 4.8)], 2.2 * k, color),
        Icon::Close => {
            c.path(&[p(3.5, 3.5), p(12.5, 12.5)], 2.0 * k, color);
            c.path(&[p(12.5, 3.5), p(3.5, 12.5)], 2.0 * k, color);
        }
        Icon::Copy => {
            c.outline(r(5.0, 5.0, 8.5, 8.5), 1.5 * k, 1.8 * k, color);
            let back = [
                (10.5, 5.0),
                (10.5, 2.0),
                (2.0, 2.0),
                (2.0, 10.5),
                (5.0, 10.5),
            ];
            c.path(&back.map(|(px, py)| p(px, py)), 1.8 * k, color);
        }
        Icon::Bookmark => {
            let ribbon = [
                (4.0, 2.5),
                (12.0, 2.5),
                (12.0, 13.5),
                (8.0, 10.2),
                (4.0, 13.5),
                (4.0, 2.5),
            ];
            c.path(&ribbon.map(|(px, py)| p(px, py)), 1.7 * k, color);
        }
        Icon::Warning => {
            c.ring(cx, cy, 6.2 * k, 1.7 * k, color);
            c.path(&[p(8.0, 4.8), p(8.0, 8.6)], 1.7 * k, color);
            c.circle(cx, y + 11.2 * k, 1.1 * k, color);
        }
    }
}

/// The app's mark: four corners of a frame around a dot. Used by the tray, the menu and the notification.
pub fn mark(c: &mut Canvas, x: f32, y: f32, size: f32, frame: Color, dot: Color) {
    let k = size / 20.0;
    for (fx, fy) in [(false, false), (true, false), (true, true), (false, true)] {
        let p = |px: f32, py: f32| {
            let px = if fx { 20.0 - px } else { px };
            let py = if fy { 20.0 - py } else { py };
            (x + px * k, y + py * k)
        };
        let corner = [p(3.0, 7.0), p(3.0, 3.6), p(3.6, 3.0), p(7.0, 3.0)];
        c.path(&corner, 2.0 * k, frame);
    }
    c.circle(x + 10.0 * k, y + 10.0 * k, 3.2 * k, dot);
}
