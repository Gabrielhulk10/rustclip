//! A small picture in memory, drawn with smooth edges and shown as a transparent window. No graphics library.
//!
//! The text and window parts are adapted from Rewind (`src/overlay/win32_toast.rs`), GPL-3.0-only.
//!
//! Positions and sizes are in design pixels, as in the Camera Oscura files. `scale` turns them into real pixels.

use std::ffi::c_void;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, GdiFlush, GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor,
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HBITMAP, HDC, HFONT,
    HGDIOBJ, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, UpdateLayeredWindow, HICON, ICONINFO, ULW_ALPHA,
};

use crate::Thumbnail;

/// `0xRRGGBB`
pub type Color = u32;

/// Camera Oscura (`specifiche.md`).
pub mod palette {
    use super::Color;
    pub const SURFACE: Color = 0x16191E;
    pub const CARD: Color = 0x1A1E24;
    pub const CONTROL: Color = 0x232830;
    pub const CONTROL_HOVER: Color = 0x2B313C;
    pub const LINE: Color = 0x2A3039;
    pub const LINE_STRONG: Color = 0x3D4654;
    pub const TEXT: Color = 0xEDF0F4;
    pub const MUTED: Color = 0x9BA5B4;
    pub const DISABLED: Color = 0x6F7886;
    pub const ACCENT: Color = 0x3BD686;
    pub const ACCENT_HOVER: Color = 0x53E297;
    pub const ACCENT_PRESS: Color = 0x2CB86F;
    pub const ACCENT_INK: Color = 0x09150F;
    pub const ACCENT_SOFT: Color = 0x162E23;
    pub const ACCENT_BORDER: Color = 0x2A7E53;
    pub const ACCENT_TEXT: Color = 0x79EBB0;
    pub const DANGER: Color = 0xE86363;
    pub const DANGER_TEXT: Color = 0xF58E8E;
    pub const DANGER_TITLE: Color = 0xFFD4D4;
    pub const DANGER_SOFT: Color = 0x311A1D;
    pub const DANGER_BORDER: Color = 0x7C353A;
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn inset(&self, by: f32) -> Self {
        Self::new(
            self.x + by,
            self.y + by,
            self.w - 2.0 * by,
            self.h - 2.0 * by,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Font {
    pub size: f32,
    pub weight: i32,
}

pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    /// Blue, green, red, alpha; colours already multiplied by alpha.
    pixels: *mut [u8; 4],
    width: i32,
    height: i32,
    scale: f32,
}

impl Canvas {
    pub fn new(width: f32, height: f32, scale: f32) -> Option<Self> {
        let w = (width * scale).round().max(1.0) as i32;
        let h = (height * scale).round().max(1.0) as i32;
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    // Negative: the first row is at the top.
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let previous = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Self {
                dc,
                bitmap,
                previous,
                pixels: bits.cast(),
                width: w,
                height: h,
                scale,
            })
        }
    }

    /// A copy as an icon. The caller destroys it.
    pub fn icon(&mut self) -> Option<HICON> {
        // Icons want colours that are not multiplied by alpha.
        for p in self.pixels() {
            let a = p[3].max(1) as u32;
            for c in &mut p[..3] {
                *c = (*c as u32 * 255 / a).min(255) as u8;
            }
        }
        unsafe {
            // Windows can only copy a bitmap that no other context is using.
            SelectObject(self.dc, self.previous);
            // With 32-bit colours the alpha decides, but the mask is still required. Its rows are 16-bit aligned.
            let empty = vec![0u8; (self.width as usize).div_ceil(16) * 2 * self.height as usize];
            let mask = CreateBitmap(self.width, self.height, 1, 1, Some(empty.as_ptr().cast()));
            let icon = CreateIconIndirect(&ICONINFO {
                fIcon: true.into(),
                hbmMask: mask,
                hbmColor: self.bitmap,
                ..Default::default()
            });
            let _ = DeleteObject(mask);
            SelectObject(self.dc, self.bitmap);
            icon.ok()
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    pub fn pixels(&mut self) -> &mut [[u8; 4]] {
        // SAFETY: Windows gave us exactly this many 32-bit pixels and they live as long as the bitmap. Text already
        // sent to Windows must reach them before we do.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.pixels, (self.width * self.height) as usize)
        }
    }

    /// Colours the shape described by `distance` (in real pixels, negative inside), only near `area`.
    fn shape(&mut self, area: Rect, color: Color, distance: impl Fn(f32, f32) -> f32) {
        let (w, h, s) = (self.width, self.height, self.scale);
        let x0 = ((area.x * s).floor() as i32 - 1).clamp(0, w);
        let x1 = (((area.x + area.w) * s).ceil() as i32 + 1).clamp(0, w);
        let y0 = ((area.y * s).floor() as i32 - 1).clamp(0, h);
        let y1 = (((area.y + area.h) * s).ceil() as i32 + 1).clamp(0, h);
        let pixels = self.pixels();
        for y in y0..y1 {
            for x in x0..x1 {
                let cover = (0.5 - distance(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    blend(&mut pixels[(y * w + x) as usize], color, cover);
                }
            }
        }
    }

    pub fn fill(&mut self, r: Rect, radius: f32, color: Color) {
        let s = self.scale;
        self.shape(r, color, |x, y| rounded(r, radius, s, x, y));
    }

    /// Only the first `width` pixels of a box with round corners.
    pub fn fill_left(&mut self, r: Rect, radius: f32, width: f32, color: Color) {
        let s = self.scale;
        let end = (r.x + width) * s;
        self.shape(r, color, |x, y| rounded(r, radius, s, x, y).max(x - end));
    }

    /// A filled box with a border inside its edge.
    pub fn panel(&mut self, r: Rect, radius: f32, color: Color, border: Color) {
        self.fill(r, radius, border);
        // A border thinner than a real pixel would look faded.
        let line = self.scale.round().max(1.0) / self.scale;
        self.fill(r.inset(line), radius - line, color);
    }

    pub fn outline(&mut self, r: Rect, radius: f32, width: f32, color: Color) {
        let s = self.scale;
        let area = r.inset(-width);
        self.shape(area, color, |x, y| {
            rounded(r, radius, s, x, y).abs() - width * s / 2.0
        });
    }

    pub fn circle(&mut self, x: f32, y: f32, radius: f32, color: Color) {
        let r = Rect::new(x - radius, y - radius, radius * 2.0, radius * 2.0);
        self.fill(r, radius, color);
    }

    pub fn ring(&mut self, x: f32, y: f32, radius: f32, width: f32, color: Color) {
        let r = Rect::new(x - radius, y - radius, radius * 2.0, radius * 2.0);
        self.outline(r, radius, width, color);
    }

    /// Joined segments with round ends.
    pub fn path(&mut self, points: &[(f32, f32)], width: f32, color: Color) {
        let s = self.scale;
        let Some(&(mut x0, mut y0)) = points.first() else {
            return;
        };
        let (mut x1, mut y1) = (x0, y0);
        for &(x, y) in points {
            (x0, x1) = (x0.min(x), x1.max(x));
            (y0, y1) = (y0.min(y), y1.max(y));
        }
        let area = Rect::new(x0, y0, x1 - x0, y1 - y0).inset(-width);
        self.shape(area, color, |x, y| {
            let nearest = points
                .windows(2)
                .map(|p| segment(p[0], p[1], x / s, y / s))
                .fold(f32::MAX, f32::min);
            (nearest - width / 2.0) * s
        });
    }

    /// Part of a circle, from one angle to another in degrees, clockwise from the right.
    pub fn arc(
        &mut self,
        x: f32,
        y: f32,
        radius: f32,
        (from, to): (f32, f32),
        width: f32,
        c: Color,
    ) {
        let points: [(f32, f32); 25] = std::array::from_fn(|i| {
            let a = (from + (to - from) * i as f32 / 24.0).to_radians();
            (x + radius * a.cos(), y + radius * a.sin())
        });
        self.path(&points, width, c);
    }

    /// Fills `r`, cutting what does not fit in the proportions.
    pub fn image(&mut self, r: Rect, radius: f32, image: &Thumbnail) {
        let (iw, ih) = (image.width as usize, image.height as usize);
        if iw == 0 || ih == 0 || image.bgra.len() < iw * ih * 4 {
            return;
        }
        let s = self.scale;
        let zoom = (r.w * s / iw as f32).max(r.h * s / ih as f32);
        let (cx, cy) = ((r.x + r.w / 2.0) * s, (r.y + r.h / 2.0) * s);
        let (w, h) = self.size();
        let pixels = self.pixels();
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let cover = (0.5 - rounded(r, radius, s, fx, fy)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    let u = ((fx - cx) / zoom + iw as f32 / 2.0).clamp(0.0, iw as f32 - 1.0);
                    let v = ((fy - cy) / zoom + ih as f32 / 2.0).clamp(0.0, ih as f32 - 1.0);
                    let at = (v as usize * iw + u as usize) * 4;
                    let p = &image.bgra[at..at + 3];
                    let color = u32::from_be_bytes([0, p[2], p[1], p[0]]);
                    blend(&mut pixels[(y * w + x) as usize], color, cover);
                }
            }
        }
    }

    fn with_font<T>(&self, font: Font, f: impl FnOnce(HDC) -> T) -> T {
        unsafe {
            let font = self.font(font);
            let before = SelectObject(self.dc, font);
            let out = f(self.dc);
            SelectObject(self.dc, before);
            let _ = DeleteObject(font);
            out
        }
    }

    unsafe fn font(&self, font: Font) -> HFONT {
        // Negative: the size of the letters, as in CSS, not of the line.
        let height = -(font.size * self.scale).round() as i32;
        let quality = ANTIALIASED_QUALITY.0 as u32;
        let face = w!("Segoe UI");
        CreateFontW(
            height,
            0,
            0,
            0,
            font.weight,
            0,
            0,
            0,
            1,
            0,
            0,
            quality,
            0,
            face,
        )
    }

    pub fn text_width(&self, text: &str, font: Font) -> f32 {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        self.with_font(font, |dc| unsafe {
            let _ = GetTextExtentPoint32W(dc, &text, &mut size);
        });
        // Rounded up, so that the text fits when it gets exactly this space.
        (size.cx + 1) as f32 / self.scale
    }

    /// One line, centred vertically, with dots if it is too long. What is behind must already be opaque.
    pub fn text(&mut self, r: Rect, text: &str, font: Font, color: Color) {
        let mut text: Vec<u16> = text.encode_utf16().collect();
        if text.is_empty() {
            return;
        }
        let s = self.scale;
        let mut area = RECT {
            left: (r.x * s).round() as i32,
            top: (r.y * s).round() as i32,
            right: ((r.x + r.w) * s).round() as i32,
            bottom: ((r.y + r.h) * s).round() as i32,
        };
        let format = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
        self.with_font(font, |dc| unsafe {
            let [_, r, g, b] = color.to_be_bytes();
            SetTextColor(dc, COLORREF(u32::from_le_bytes([r, g, b, 0])));
            DrawTextW(dc, &mut text, &mut area, format);
        });
        // Windows clears the alpha of the pixels it writes text on.
        let (w, h) = self.size();
        let (x0, x1) = (area.left.clamp(0, w), area.right.clamp(0, w));
        let (y0, y1) = (area.top.clamp(0, h), area.bottom.clamp(0, h));
        let pixels = self.pixels();
        for y in y0..y1 {
            for p in &mut pixels[(y * w + x0) as usize..(y * w + x1.max(x0)) as usize] {
                p[3] = 255;
            }
        }
    }

    /// Shows the picture as the content of a layered window whose corner is at `at` on the screen.
    pub fn present(&self, window: HWND, at: POINT, alpha: u8) {
        let size = SIZE {
            cx: self.width,
            cy: self.height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = GdiFlush();
            let _ = UpdateLayeredWindow(
                window,
                None,
                Some(&at),
                Some(&size),
                self.dc,
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

fn blend(pixel: &mut [u8; 4], color: Color, cover: f32) {
    let [_, r, g, b] = color.to_be_bytes();
    for (p, c) in pixel.iter_mut().zip([b, g, r, 255]) {
        *p = (c as f32 * cover + *p as f32 * (1.0 - cover)).round() as u8;
    }
}

/// Distance in real pixels from the edge of a box with round corners.
fn rounded(r: Rect, radius: f32, s: f32, x: f32, y: f32) -> f32 {
    let (half_w, half_h, radius) = (r.w * s / 2.0, r.h * s / 2.0, radius.max(0.0) * s);
    let dx = (x - r.x * s - half_w).abs() - half_w + radius;
    let dy = (y - r.y * s - half_h).abs() - half_h + radius;
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius
}

fn segment(a: (f32, f32), b: (f32, f32), x: f32, y: f32) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (px, py) = (x - a.0, y - a.1);
    let len = dx * dx + dy * dy;
    let t = if len > 0.0 {
        ((px * dx + py * dy) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - dx * t).hypot(py - dy * t)
}

/// Width needed by [`key_chip`].
pub fn key_chip_width(c: &Canvas, label: &str, size: f32) -> f32 {
    let padding = if size < 11.0 { 5.0 } else { 7.0 };
    c.text_width(label, Font { size, weight: 700 }) + padding * 2.0
}

/// A key's label, right-aligned to `right` and centred on `middle`.
pub fn key_chip(
    c: &mut Canvas,
    (right, middle): (f32, f32),
    label: &str,
    size: f32,
    [fill, border, text]: [Color; 3],
) {
    let width = key_chip_width(c, label, size);
    let height = size + 8.0;
    let r = Rect::new(right - width, middle - height / 2.0, width, height);
    c.panel(r, 4.0, fill, border);
    let text_width = c.text_width(label, Font { size, weight: 700 });
    let at = Rect::new(r.x + (width - text_width) / 2.0, r.y, text_width, height);
    c.text(at, label, Font { size, weight: 700 }, text);
}
