//! Decodes the video of a clip, at the size that is needed.

use std::path::Path;

use clip_core::{Codec, Result, Ticks, TrackInfo};
use clip_storage::Mp4Reader;
use windows::core::Interface;
use windows::core::GUID;
use windows::Win32::Foundation::RECT;
use windows::Win32::Media::MediaFoundation::*;

use super::transform::{bytes, sample, subtype, time, Output, Transform};
use super::{explain, Session, WinResult};
use crate::plan::fit;

/// A picture for the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pts: Ticks,
    /// Blue, green, red, 255. Rows from the top, with no space between them.
    pub bgra: Vec<u8>,
}

pub fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

pub struct VideoDecoder {
    clip: Mp4Reader,
    track: usize,
    header: Vec<u8>,
    source: (u32, u32),
    fps: u32,
    decoder: Transform,
    scaler: Scaler,
    next: usize,
    drained: bool,
}

/// A decoded picture, at the size of the clip.
pub struct Picture {
    pub sample: IMFSample,
    pub pts: Ticks,
}

struct Scaler {
    transform: Transform,
    format: GUID,
    size: (u32, u32),
    /// Left, top, width and height of the part to show. `None` is all of it.
    crop: Option<(u32, u32, u32, u32)>,
    /// Format of the decoder that is not set here yet.
    pending: Option<IMFMediaType>,
}

impl VideoDecoder {
    /// Without `gpu` it decodes with the processor.
    pub fn open(clip: Mp4Reader, gpu: Option<&IMFDXGIDeviceManager>, format: GUID, size: (u32, u32)) -> Result<Self> {
        Self::open_with(clip, gpu, format, size, false)
    }

    /// `low_latency` asks the decoder to give each picture as soon as it can. Otherwise the H.264 one waits for about 14
    /// more, so each jump costs their time too. Microsoft does not say what it does with pictures that are stored in
    /// another order: see [`Self::is_simple`].
    pub fn open_with(
        clip: Mp4Reader,
        gpu: Option<&IMFDXGIDeviceManager>,
        format: GUID,
        size: (u32, u32),
        low_latency: bool,
    ) -> Result<Self> {
        let track = clip.info().video_track().map_or(0, usize::from);
        let TrackInfo::Video { codec, width, height, fps, header } = clip.info().tracks[track].clone() else {
            return Err(clip_core::Error::Other("no video in this file".into()));
        };
        let input = match codec {
            Codec::H264 => MFVideoFormat_H264,
            Codec::Hevc => MFVideoFormat_HEVC,
            Codec::Av1 => MFVideoFormat_AV1,
        };
        let open = || -> WinResult<Self> {
            let decoder = Transform::find(MFT_CATEGORY_VIDEO_DECODER, MFMediaType_Video, Some(input), None)?;
            let scaler = Transform::create(&CLSID_VideoProcessorMFT)?;
            // One picture out for each one in. Otherwise it follows the frame rate, and keeps back captured pictures
            // that are too close in time.
            // SAFETY: plain calls on a live object.
            unsafe { scaler.mft.GetAttributes()?.SetUINT32(&MF_XVP_DISABLE_FRC, 1)? };
            if let Some(gpu) = gpu {
                // On the GPU the scaler does not accept pictures that are in memory, so it follows the decoder.
                if decoder.use_gpu(gpu) {
                    scaler.use_gpu(gpu);
                }
            }
            // SAFETY: plain calls on live objects.
            unsafe {
                if low_latency {
                    // The same GUID as CODECAPI_AVLowLatencyMode. It counts only if it is set before the format.
                    decoder.mft.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)?;
                }
                let t = video_type(&input, (width, height), fps)?;
                decoder.mft.SetInputType(0, &t, 0)?;
            }
            let mut this = Self {
                clip,
                track,
                header,
                source: (width, height),
                fps,
                decoder,
                scaler: Scaler { transform: scaler, format, size, crop: None, pending: None },
                next: 0,
                drained: false,
            };
            this.new_format()?;
            // SAFETY: plain calls on live objects.
            unsafe {
                this.decoder.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                this.decoder.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            }
            Ok(this)
        };
        open().map_err(explain("opening the video decoder"))
    }

    /// True for H.264 with the pictures stored in the order in which they are shown, as in all the clips made here.
    pub fn is_simple(clip: &Mp4Reader) -> bool {
        let track = clip.info().video_track().map_or(0, usize::from);
        let h264 = matches!(clip.info().tracks.get(track), Some(TrackInfo::Video { codec: Codec::H264, .. }));
        h264 && clip.samples(track).windows(2).all(|s| s[0].pts <= s[1].pts)
    }

    /// Shows only a part of the clip: left, top, width and height. Call it before the first picture.
    pub fn crop(&mut self, part: (u32, u32, u32, u32)) {
        self.scaler.crop = Some(part);
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn duration(&self) -> Ticks {
        self.clip.duration()
    }

    fn new_format(&mut self) -> WinResult<()> {
        // The second is for clips in 10 bits.
        let known = [MFVideoFormat_NV12, MFVideoFormat_P010];
        let chosen = self.decoder.choose_output(|t| subtype(t).is_some_and(|s| known.contains(&s)))?;
        self.scaler.pending = Some(chosen);
        Ok(())
    }

    fn keyframe_before(&self, pts: Ticks) -> usize {
        let samples = self.clip.samples(self.track);
        samples.iter().rposition(|s| s.keyframe && s.pts <= pts).unwrap_or(0)
    }

    /// The next picture will be the keyframe at or before `pts`.
    pub fn seek(&mut self, pts: Ticks) -> Result<()> {
        self.next = self.keyframe_before(pts);
        self.drained = false;
        // The scaler too: on the GPU it gives nothing if the time goes back.
        let flushed = self.decoder.flush().and_then(|()| self.scaler.transform.flush());
        flushed.map_err(explain("moving in the video"))
    }

    /// The next picture in the order in which they are shown, or `None` at the end.
    pub fn next(&mut self) -> Result<Option<Picture>> {
        loop {
            match self.decoder.pull().map_err(explain("decoding the video"))? {
                Output::Sample(sample) => {
                    let pts = time(&sample).map_err(explain("decoding the video"))?;
                    return Ok(Some(Picture { sample, pts }));
                }
                Output::NewFormat => self.new_format().map_err(explain("choosing the format of the video"))?,
                Output::Empty if self.next < self.clip.samples(self.track).len() => self.feed()?,
                Output::Empty if self.drained => return Ok(None),
                Output::Empty => self.drain()?,
            }
        }
    }

    fn drain(&mut self) -> Result<()> {
        self.drained = true;
        self.decoder.drain().map_err(explain("decoding the video"))
    }

    fn feed(&mut self) -> Result<()> {
        let packet = self.clip.packet(self.track, self.next)?;
        let keyframe = packet.kind == clip_core::PacketKind::Keyframe;
        let header: &[u8] = if keyframe { &self.header } else { &[] };
        let pushed = sample(&[header, &packet.data], packet.pts, packet.duration).and_then(|s| self.decoder.push(&s));
        if pushed.map_err(explain("decoding the video"))? {
            self.next += 1;
        }
        Ok(())
    }

    /// The first picture that is still visible at `pts`, or the last one of the clip.
    pub fn picture_at(&mut self, pts: Ticks) -> Result<Option<Picture>> {
        let half_frame = clip_core::TICKS_PER_SEC / i64::from(self.fps.max(1)) / 2;
        let mut last = None;
        while let Some(p) = self.next()? {
            if p.pts + half_frame >= pts {
                return Ok(Some(p));
            }
            last = Some(p);
        }
        Ok(last)
    }

    /// Changes size and format.
    pub fn scale(&mut self, picture: &Picture) -> Result<IMFSample> {
        self.scaler.run(picture, self.source).map_err(explain("scaling the video"))
    }

    pub fn frame(&mut self, picture: &Picture) -> Result<Frame> {
        let scaled = self.scale(picture)?;
        let (width, height) = self.scaler.size;
        let mut bgra = bytes(&scaled, <[u8]>::to_vec).map_err(explain("reading a picture"))?;
        bgra.resize(width as usize * height as usize * 4, 0);
        bgra.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Ok(Frame { width, height, pts: picture.pts, bgra })
    }

    /// Packets of the clip given to the decoder since the last keyframe that was looked for.
    pub fn given(&self) -> usize {
        self.next
    }

    /// Another size for the pictures from now on.
    pub fn set_size(&mut self, size: (u32, u32)) -> Result<()> {
        if size != self.scaler.size {
            self.scaler.size = size;
            if self.scaler.pending.is_none() {
                // SAFETY: plain query on a live object.
                let known = unsafe { self.scaler.transform.mft.GetInputCurrentType(0) };
                self.scaler.pending = Some(known.map_err(explain("changing the size of the video"))?);
            }
        }
        Ok(())
    }

    /// Size of the clip itself.
    pub fn source(&self) -> (u32, u32) {
        self.source
    }

    /// Format of the scaled pictures.
    pub fn output_type(&self) -> WinResult<IMFMediaType> {
        // SAFETY: plain query on a live object.
        unsafe { self.scaler.transform.mft.GetOutputCurrentType(0) }
    }
}

impl Scaler {
    fn run(&mut self, picture: &Picture, source: (u32, u32)) -> WinResult<IMFSample> {
        if let Some(input) = self.pending.take() {
            self.configure(&input, source)?;
        }
        if !self.transform.push(&picture.sample)? {
            // It takes the next picture only after it has said that the last one is over. Flushing it instead would
            // cost 10 ms each time on the GPU.
            while !matches!(self.transform.pull()?, Output::Empty) {}
            if !self.transform.push(&picture.sample)? {
                return Err(MF_E_NOTACCEPTING.into());
            }
        }
        loop {
            match self.transform.pull()? {
                Output::Sample(s) => return Ok(s),
                Output::Empty => return Err(MF_E_TRANSFORM_NEED_MORE_INPUT.into()),
                Output::NewFormat => {}
            }
        }
    }

    fn configure(&self, input: &IMFMediaType, source: (u32, u32)) -> WinResult<()> {
        let mft = &self.transform.mft;
        // SAFETY: plain calls on live objects.
        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            mft.SetInputType(0, input, 0)?;
            let rate = input.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(pair(60, 1));
            let output = video_type(&self.format, self.size, 60)?;
            // The same rate on both sides, or it would add and drop frames.
            output.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            if self.format == MFVideoFormat_RGB32 {
                output.SetUINT32(&MF_MT_DEFAULT_STRIDE, self.size.0 * 4)?;
            } else {
                set_hd_colors(&output)?;
            }
            mft.SetOutputType(0, &output, 0)?;
            // Decoders work in blocks of 16 lines: 1080 becomes 1088, and the extra lines must not show.
            if let Ok(control) = mft.cast::<IMFVideoProcessorControl>() {
                let (left, top, width, height) = self.crop.unwrap_or((0, 0, source.0, source.1));
                let (right, bottom) = (left + width, top + height);
                let visible = RECT { left: left as i32, top: top as i32, right: right as i32, bottom: bottom as i32 };
                let _ = control.SetSourceRectangle(Some(&visible));
            }
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
        }
    }
}

/// The colours of HD video, which everything we make has.
pub fn set_hd_colors(t: &IMFMediaType) -> WinResult<()> {
    // SAFETY: plain calls on a live object.
    unsafe {
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
    }
}

pub fn video_type(format: &GUID, size: (u32, u32), fps: u32) -> WinResult<IMFMediaType> {
    // SAFETY: plain calls on a new object.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps.max(1), 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(t)
    }
}

/// Still pictures of a clip, for the library and for the strip of the editor. Works with the processor, so it does
/// not need the memory of a GPU decoder. Use it on one thread that is not the one of the window.
pub struct Thumbnails {
    decoder: VideoDecoder,
    _session: Session,
}

impl Thumbnails {
    /// Pictures fit in `max` (width and height) and keep their shape.
    pub fn open(path: &Path, max: (u32, u32)) -> Result<Self> {
        let session = Session::start().map_err(explain("starting Media Foundation"))?;
        let clip = Mp4Reader::open(path)?;
        let size = fit_clip(&clip, max);
        Ok(Self { decoder: VideoDecoder::open(clip, None, MFVideoFormat_RGB32, size)?, _session: session })
    }

    /// With `exact`, the picture at that moment. Without, the keyframe before it, which is much faster.
    pub fn at(&mut self, pts: Ticks, exact: bool) -> Result<Option<Frame>> {
        let d = &mut self.decoder;
        d.seek(pts)?;
        let picture = if exact {
            d.picture_at(pts)?
        } else {
            // The decoder waits for more frames before it gives the first one, unless it is told that there are none.
            d.feed()?;
            d.drain()?;
            let end = std::mem::replace(&mut d.next, usize::MAX);
            let picture = d.next();
            d.next = end;
            picture?
        };
        picture.map(|p| d.frame(&p)).transpose()
    }
}

pub fn fit_clip(clip: &Mp4Reader, max: (u32, u32)) -> (u32, u32) {
    let size = clip.info().tracks.iter().find_map(|t| match t {
        TrackInfo::Video { width, height, .. } => Some((*width, *height)),
        TrackInfo::Audio { .. } => None,
    });
    let (width, height) = size.unwrap_or(max);
    fit(width, height, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordered_pictures_are_noticed() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reordered.mp4");
        assert!(!VideoDecoder::is_simple(&Mp4Reader::open(&path).unwrap()));
    }
}
