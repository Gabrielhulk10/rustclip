//! Counts the pictures that the video decoder keeps in memory. Only for measures: the app does not use it.

use std::collections::BTreeSet;
use std::path::Path;

use clip_core::{Result, Ticks};
use clip_storage::Mp4Reader;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Texture2D, D3D11_TEXTURE2D_DESC};
use windows::Win32::Media::MediaFoundation::{IMFDXGIBuffer, MFVideoFormat_RGB32};

use super::video::{fit_clip, Picture, VideoDecoder};
use super::{explain, gpu, Session, WinResult};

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
}

impl DecoderPictures {
    /// True if the same pictures came out in the same order. The decoder rounds some times by one ten-millionth of a
    /// second, not always the same ones.
    pub fn same_as(&self, other: &Self) -> bool {
        self.times.len() == other.times.len() && self.times.iter().zip(&other.times).all(|(a, b)| (a - b).abs() <= 1)
    }
}

/// Decodes up to `count` pictures. `at_work` is called while everything is still open, to read the memory.
pub fn decoder_pictures(
    path: &Path,
    count: usize,
    low_latency: bool,
    at_work: impl FnOnce(),
) -> Result<DecoderPictures> {
    let _session = Session::start().map_err(explain("starting Media Foundation"))?;
    let gpu = gpu().ok();
    let clip = Mp4Reader::open(path)?;
    let size = fit_clip(&clip, (320, 320));
    let mut video = VideoDecoder::open_with(clip, gpu.as_ref(), MFVideoFormat_RGB32, size, low_latency)?;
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
    }
    found.used = places.len();
    at_work();
    Ok(found)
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
