//! Runs the encoder as fast as it goes on a picture made here, to compare its settings. Nothing is captured or kept.

use std::sync::Arc;

use clip_core::{CaptureTarget, Error, Result, Ticks, TrackId, VideoConfig, TICKS_PER_SEC};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

use super::card::Card;
use super::convert::Converter;
use super::device::{self, Monitor};
use super::encoder::Encoder;
use super::pipeline::{open_device, Platform};
use super::signal::{now, Signal, Timer};
use super::{explain, filled, WinResult};
use crate::geometry::Rect;
use crate::load::Load;
use crate::quality::Effort;
use crate::stats::Stats;

const TRACK: TrackId = 0;
/// The picture is larger than the video by this much, so that the view can move over it.
const MARGIN: u32 = 256;
/// The encoder needs a moment to reach its pace.
const WARM_UP: Ticks = TICKS_PER_SEC;

/// What came out of one trial.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// What Windows accepted when asked to put this work before the game's.
    pub priority: &'static str,
    pub encoder: String,
    pub fps: f64,
    pub mean_encode_ms: f64,
    /// The most frames that the encoder had at once.
    pub inside: usize,
    /// How much of the time each part of the card worked, for everybody and for us.
    pub card: String,
    pub bits_per_pixel: f64,
    /// Lowest, middle and highest quantiser found in the stream.
    pub qp: Option<(usize, usize, usize)>,
    /// True if a packet came out before an earlier one, which our files cannot hold.
    pub reordered: bool,
}

/// `first` puts this work before that of other programs. `measured` is called while the encoder is still open, for example to read the memory in use.
#[allow(clippy::too_many_arguments)]
pub fn encoder_trial(
    config: &VideoConfig,
    size: (u32, u32),
    low_latency: bool,
    quality_over_speed: u32,
    first: bool,
    seconds: u32,
    measured: &mut dyn FnMut(),
) -> Result<Outcome> {
    let _platform = Platform::start()?;
    let monitor = Monitor::of(&CaptureTarget::Monitor(None))?;
    let adapter = device::adapters(&monitor)?.into_iter().next();
    let adapter = adapter.ok_or_else(|| Error::Unsupported("no graphics card found".into()))?;
    let (device, context) = open_device(&adapter)?;
    let priority = device::go_first(&device, first);
    let mut converter =
        Converter::new(&device, &context, size, config.fps, 1.0).map_err(explain("preparing the converter"))?;
    let picture = picture(&device, (size.0 + MARGIN, size.1 + MARGIN)).map_err(explain("making a picture"))?;
    let signal = Arc::new(Signal::new().map_err(explain("making the signal"))?);
    let effort = Effort { low_latency, quality_over_speed };
    let mut encoder = Encoder::open(&device, &adapter, config, size, effort, TRACK, &signal)?;
    let timer = Timer::new().map_err(explain("making the timer"))?;

    let frame = TICKS_PER_SEC / Ticks::from(config.fps.max(1));
    let (begin, length) = (now(), WARM_UP + Ticks::from(seconds) * TICKS_PER_SEC);
    let (mut stats, mut frames, mut packets, mut bytes) = (Stats::default(), 0u32, 0u64, 0u64);
    let (mut last, mut reordered) = (Ticks::MIN, false);
    let (card, parts) = Card::open(adapter.luid);
    let load = Load::new(parts);
    let mut before = card.worked();
    let mut warm = false;
    loop {
        let t = now() - begin;
        if t >= length {
            break;
        }
        if !warm && t >= WARM_UP {
            warm = true;
            (stats, packets, bytes) = (Stats::default(), 0, 0);
            before = card.worked();
        }
        stats.in_front = true;
        while encoder.has_room() {
            // The view goes up and down, right and left, a few pixels at a time.
            let swing = |step: u32| (frames * step % (2 * MARGIN)).abs_diff(MARGIN) & !1;
            let crop = Rect { x: swing(6), y: swing(2), w: size.0, h: size.1 };
            let Some(surface) = converter.convert(&picture, crop).map_err(explain("converting"))? else {
                break;
            };
            encoder.submit(surface, Ticks::from(frames) * frame, frame);
            frames += 1;
        }
        encoder.pump(&mut stats, &mut |p| {
            packets += 1;
            bytes += p.data.len() as u64;
            reordered |= p.pts < last;
            last = p.pts;
        })?;
        timer.wait(&signal, encoder.unfinished(), now() + TICKS_PER_SEC / 1000).map_err(explain("waiting"))?;
    }
    let time = now() - begin - WARM_UP;
    let card = load.busy(time, &before, &card.worked());
    measured();
    let took = time as f64 / TICKS_PER_SEC as f64;
    Ok(Outcome {
        priority,
        encoder: encoder.name.clone(),
        fps: packets as f64 / took,
        mean_encode_ms: stats.mean_encode(),
        inside: stats.most_inside(),
        card,
        bits_per_pixel: bytes as f64 * 8.0 / (packets.max(1) as f64 * f64::from(size.0) * f64::from(size.1)),
        qp: stats.quantisers(),
        reordered,
    })
}

/// Coloured blocks with a fine grain, as detailed as a busy game.
fn picture(device: &ID3D11Device, (w, h): (u32, u32)) -> WinResult<ID3D11Texture2D> {
    let noise = |x: u32, y: u32| {
        let v = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
        (v ^ v >> 15).wrapping_mul(0xC2B2_AE3D) >> 8
    };
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let block = noise(x / 32, y / 32);
            let grain = noise(x / 2, y / 2) % 40;
            let channel = |shift: u32| ((block >> shift & 0x7F) + 40 + grain) & 0xFF;
            pixels.push(0xFF00_0000 | channel(0) << 16 | channel(7) << 8 | channel(14));
        }
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: w * 4, SysMemSlicePitch: 0 };
    let mut texture = None;
    // SAFETY: `pixels` holds `h` rows of `w` pixels and lives through the call, which copies them.
    unsafe { device.CreateTexture2D(&desc, Some(&data), Some(&mut texture))? };
    filled(texture)
}
