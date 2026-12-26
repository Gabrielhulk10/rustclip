//! Counts the pictures that the video decoder keeps in memory. Only for measures: the app does not use it.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use clip_core::{Result, Ticks};
use clip_storage::Mp4Reader;
use windows::core::{IUnknown, Interface};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D, D3D11_TEXTURE2D_DESC};
use windows::Win32::Media::MediaFoundation::{IMFDXGIBuffer, IMFDXGIDeviceManager, MFVideoFormat_RGB32};

use super::video::{fit_clip, Picture, VideoDecoder};
use super::{explain, gpu, Session, WinResult};

const PATIENCE: Duration = Duration::from_secs(3);

/// What the decoder did with the first pictures of a clip.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecoderPictures {
    /// False if it works with the processor. Then what is about textures stays empty.
    pub on_gpu: bool,
    /// Size of the pictures in memory, with the lines that do not show.
    pub size: (u32, u32),
    /// How many pictures each texture has room for.
    pub rooms: Vec<u32>,
    /// Different places where the pictures arrived. The others hold what the decoder needs for itself.
    pub used: usize,
    /// Packets given before the first picture came out.
    pub before_first: usize,
    /// Pictures that came out.
    pub count: usize,
    /// How many came out with a time before the one of the previous picture: always 0 if all is well.
    pub out_of_order: usize,
    /// Time of each picture, to compare two ways of decoding the same clip.
    pub times: Vec<Ticks>,
    /// Time of the picture found after each jump, and how long all the jumps took.
    pub jumps: Vec<Ticks>,
    pub jumping: Duration,
    /// Who still held the GPU just after everything was closed, and after waiting at most [`PATIENCE`] for the threads of
    /// Windows and of the driver to finish: then 0 if nothing was forgotten.
    pub left_at_once: u32,
    pub left: u32,
    /// How long it took to get there.
    pub leaving: Duration,
}

impl DecoderPictures {
    /// True if the same pictures came out in the same order. The decoder rounds some times by one ten-millionth of a
    /// second, not always the same ones.
    pub fn same_as(&self, other: &Self) -> bool {
        let same = |a: &[Ticks], b: &[Ticks]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1);
        same(&self.times, &other.times) && same(&self.jumps, &other.jumps)
    }
}

/// Decodes up to `count` pictures. `step` is called with the name of each step just after it, to read the memory.
pub fn decoder_pictures(
    path: &Path,
    count: usize,
    low_latency: bool,
    step: impl FnMut(&str),
) -> Result<DecoderPictures> {
    // All that `decode` opened is closed when it returns, in the same order as in the player.
    let (mut found, device) = decode(path, count, low_latency, step)?;
    let Some(device) = device else { return Ok(found) };
    let start = Instant::now();
    found.left_at_once = holders(&device) - 1;
    found.left = found.left_at_once;
    while found.left > 0 && start.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(5));
        found.left = holders(&device) - 1;
    }
    found.leaving = start.elapsed();
    Ok(found)
}

fn decode(
    path: &Path,
    count: usize,
    low_latency: bool,
    mut step: impl FnMut(&str),
) -> Result<(DecoderPictures, Option<ID3D11Device>)> {
    let _session = Session::start().map_err(explain("starting Media Foundation"))?;
    let gpu = gpu().ok();
    step("GPU open");
    let clip = Mp4Reader::open(path)?;
    let size = fit_clip(&clip, (320, 320));
    let mut video = VideoDecoder::open_with(clip, gpu.as_ref(), MFVideoFormat_RGB32, size, low_latency)?;
    step("decoder open");
    let mut found = DecoderPictures::default();
    let (mut textures, mut places) = (Vec::new(), BTreeSet::new());
    while found.count < count {
        let Some(picture) = video.next()? else { break };
        if found.count == 0 {
            found.before_first = video.given();
        }
        found.count += 1;
        found.out_of_order += usize::from(found.times.last().is_some_and(|last| *last > picture.pts));
        found.times.push(picture.pts);
        // The player does it too, and it can need more pictures.
        video.scale(&picture)?;
        if let Ok((texture, place)) = place(&picture) {
            let mut about = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: writes to a local variable.
            unsafe { texture.GetDesc(&mut about) };
            found.on_gpu = true;
            found.size = (about.Width, about.Height);
            // Kept until the end, so that the address of one is never used again for another.
            let known = textures.iter().position(|t| *t == texture);
            let number = known.unwrap_or_else(|| {
                textures.push(texture);
                found.rooms.push(about.ArraySize);
                textures.len() - 1
            });
            places.insert((number, place));
        }
        if found.count == 1 {
            step("first picture");
        }
    }
    found.used = places.len();
    step("many pictures");
    let start = Instant::now();
    // Forwards and backwards, never on a round time.
    for part in [7, 2, 9, 4, 1, 8, 3, 6] {
        let at = video.duration() * part / 10 + 12_345;
        video.seek(at)?;
        if let Some(picture) = video.picture_at(at)? {
            video.scale(&picture)?;
            found.jumps.push(picture.pts);
        }
    }
    found.jumping = start.elapsed();
    let device = gpu.as_ref().and_then(|gpu| device(gpu).ok());
    Ok((found, device))
}

fn device(gpu: &IMFDXGIDeviceManager) -> WinResult<ID3D11Device> {
    // SAFETY: plain calls on live objects. `LockDevice` gives a reference that `from_raw` takes.
    unsafe {
        let handle: HANDLE = gpu.OpenDeviceHandle()?;
        let mut device = std::ptr::null_mut();
        let locked = gpu.LockDevice(handle, &ID3D11Device::IID, &mut device, true);
        let device = locked.map(|()| ID3D11Device::from_raw(device));
        let _ = gpu.UnlockDevice(handle, false);
        gpu.CloseDeviceHandle(handle)?;
        device
    }
}

/// How many references there are to an object, with the one given here.
fn holders(object: &ID3D11Device) -> u32 {
    let raw = object.as_raw();
    let object: &IUnknown = object;
    let calls = Interface::vtable(object);
    // SAFETY: one reference more and one less, on a live object.
    unsafe {
        (calls.AddRef)(raw);
        (calls.Release)(raw)
    }
}

/// The texture of a picture, and where it is in there.
fn place(picture: &Picture) -> WinResult<(ID3D11Texture2D, u32)> {
    // SAFETY: plain calls on live objects. `GetResource` gives a reference that `from_raw` takes.
    unsafe {
        let buffer: IMFDXGIBuffer = picture.sample.GetBufferByIndex(0)?.cast()?;
        let mut texture = std::ptr::null_mut();
        buffer.GetResource(&ID3D11Texture2D::IID, &mut texture)?;
        Ok((ID3D11Texture2D::from_raw(texture), buffer.GetSubresourceIndex()?))
    }
}
