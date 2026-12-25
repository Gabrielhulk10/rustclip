//! Draws text with the fonts of Windows, emoji included.

use clip_core::Result;
use windows::core::HSTRING;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use super::{explain, WinResult};
use crate::edit::text::{Letters, Writing};

const STANDARD_FONT: &str = "Segoe UI";
/// No picture is larger than this, so neither is a text.
const MAX_SIDE: f32 = 4096.0;

/// COM must be on: see `Session`.
pub fn write(what: &Writing) -> Result<Letters> {
    draw(what).map_err(explain("writing the text"))
}

fn draw(what: &Writing) -> WinResult<Letters> {
    // SAFETY: plain calls on live objects. The slices have the sizes that are declared.
    unsafe {
        let fonts: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let family = if what.font.is_empty() { STANDARD_FONT } else { what.font };
        let format = fonts.CreateTextFormat(
            &HSTRING::from(family),
            None,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            what.pixels,
            &HSTRING::from("it-IT"),
        )?;
        format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let text: Vec<u16> = what.text.encode_utf16().collect();
        // Some letters go a little out of their line.
        let room = (what.pixels * 0.15).ceil();
        let layout = fonts.CreateTextLayout(&text, &format, what.max_width as f32 - 2.0 * room, MAX_SIDE)?;
        let mut size = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut size)?;
        let side = |v: f32| (v.ceil() + 2.0 * room).clamp(1.0, MAX_SIDE) as u32;
        let (width, height) = (side(size.width), side(size.height));

        let images: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = images.CreateBitmap(width, height, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnDemand)?;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let target = factory.CreateWicBitmapRenderTarget(
            &bitmap,
            &D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                // One point is one pixel, whatever the screen.
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            },
        )?;
        let [r, g, b] = what.color.map(|v| f32::from(v) / 255.0);
        let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a: 1.0 }, None)?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        target.BeginDraw();
        target.Clear(Some(&D2D1_COLOR_F::default()));
        let origin = D2D_POINT_2F { x: room - size.left, y: room - size.top };
        target.DrawTextLayout(origin, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        target.EndDraw(None, None)?;

        let mut bgra = vec![0; width as usize * height as usize * 4];
        bitmap.CopyPixels(std::ptr::null(), width * 4, &mut bgra)?;
        Ok(Letters { width: width as usize, height: height as usize, bgra })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::Session;

    #[test]
    fn letters_have_their_colour_and_long_lines_break() {
        let _session = Session::start().unwrap();
        let text =
            |text, max_width| write(&Writing { text, font: "", pixels: 40.0, color: [255, 0, 0], max_width }).unwrap();
        let one = text("Che colpo, perché no", 2000);
        assert_eq!(one.bgra.len(), one.width * one.height * 4);
        assert!(one.width > 200 && one.width < 700, "{}", one.width);
        let full = one.bgra.chunks_exact(4).filter(|p| *p == [0, 0, 255, 255]).count();
        assert!(full > 500, "{full}");
        // Nothing touches the edge, so nothing was cut.
        let row = one.width * 4;
        assert!(one.bgra[..row].iter().all(|v| *v == 0) && one.bgra[one.bgra.len() - row..].iter().all(|v| *v == 0));

        let broken = text("Che colpo, perché no", 250);
        assert!(broken.width <= 250 && broken.height > one.height * 3 / 2, "{} {}", broken.width, broken.height);
        assert!(text("a\nb", 2000).height > text("a", 2000).height);
    }
}
