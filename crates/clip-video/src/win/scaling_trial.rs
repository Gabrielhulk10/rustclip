//! Shrinks a picture made here with the converter used for recording, and gives back what the graphics card made.

use clip_core::{CaptureTarget, Error, Result};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

use super::convert::Converter;
use super::device::{self, Monitor};
use super::pipeline::{open_device, Platform};
use super::{explain, filled, WinResult};
use crate::geometry::Rect;
use crate::scaling::Grey;

pub fn shrink_on_gpu(source: &Grey, to: (u32, u32)) -> Result<Grey> {
    let _platform = Platform::start()?;
    let monitor = Monitor::of(&CaptureTarget::Monitor(None))?;
    let adapter = device::adapters(&monitor)?.into_iter().next();
    let adapter = adapter.ok_or_else(|| Error::Unsupported("no graphics card found".into()))?;
    let (device, context) = open_device(&adapter)?;
    let mut converter = Converter::new(&device, &context, to, 60, 1.0).map_err(explain("preparing the converter"))?;
    let picture = upload(&device, source).map_err(explain("making a picture"))?;
    let whole = Rect { x: 0, y: 0, w: source.size.0, h: source.size.1 };
    let surface = converter.convert(&picture, whole).map_err(explain("converting"))?;
    let surface = surface.ok_or_else(|| Error::Other("no surface".into()))?;
    download(&device, &context, &surface.texture, to).map_err(explain("reading the picture"))
}

fn upload(device: &ID3D11Device, source: &Grey) -> WinResult<ID3D11Texture2D> {
    let pixels: Vec<u32> = source.pixels.iter().map(|p| 0xFF00_0000 | (u32::from(*p) * 0x01_0101)).collect();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: source.size.0,
        Height: source.size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let data =
        D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: source.size.0 * 4, SysMemSlicePitch: 0 };
    let mut texture = None;
    // SAFETY: `pixels` holds the whole picture and lives through the call, which copies it.
    unsafe { device.CreateTexture2D(&desc, Some(&data), Some(&mut texture))? };
    filled(texture)
}

fn download(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    size: (u32, u32),
) -> WinResult<Grey> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    let mut pixels = Vec::with_capacity((size.0 * size.1) as usize);
    // SAFETY: the copy has the description of the original, and is read only while it is mapped: the first `h` rows
    // of NV12 hold one byte of brightness for each pixel.
    unsafe {
        texture.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut copy = None;
        device.CreateTexture2D(&desc, None, Some(&mut copy))?;
        let copy = filled(copy)?;
        context.CopyResource(&copy, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        for y in 0..size.1 as usize {
            let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
            // From the 16-235 of video back to 0-255.
            let row = std::slice::from_raw_parts(row, size.0 as usize);
            pixels.extend(row.iter().map(|v| ((f32::from(*v) - 16.0) * 255.0 / 219.0).round().clamp(0.0, 255.0) as u8));
        }
        context.Unmap(&copy, 0);
    }
    Ok(Grey { size, pixels })
}
