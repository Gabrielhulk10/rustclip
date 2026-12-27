//! The GPU's H.264, HEVC or AV1 encoder, through Media Foundation.
//!
//! Adapted from Rewind, `src/capture.rs`. The encoder's events arrive through a callback instead of being polled
//! every millisecond, and the quality values are packed in the order Microsoft documents.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use clip_core::{Codec, Error, Packet, PacketKind, RateControl, Result, Ticks, TrackId, VideoConfig, TICKS_PER_SEC};
use windows::core::{Interface, GUID, PWSTR, VARIANT};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use super::convert::Surface;
use super::device::Adapter;
use super::events::{self, Requests};
use super::signal::{now, Done, Signal};
use super::{explain, filled, WinResult};
use crate::bitstream;
use crate::quality::{level_for_qp, qp_for_level, Ceiling, Effort, VENDOR_INTEL, VENDOR_NVIDIA};
use crate::queue::Queue;
use crate::slice_qp::QpReader;
use crate::stats::{Stats, Step};

/// How long to believe that a picture is not finished.
const LATE: Ticks = TICKS_PER_SEC / 5;
/// Frames the encoder may hold, even if it asks for more, unless it needs more to give its first packet.
pub const MAX_INSIDE: usize = 3;

/// `CODECAPI_AVEncVideoEnableSpatialAdaptiveQuantization`, which the `windows` crate does not have yet.
const SPATIAL_AQ: GUID = GUID::from_u128(0x659cb943_15ca_448d_b99a_875619db4de4);

pub struct Encoder {
    transform: IMFTransform,
    context: ID3D11DeviceContext,
    activate: IMFActivate,
    /// The encoder uses it for as long as it works.
    _manager: IMFDXGIDeviceManager,
    settings: Option<ICodecAPI>,
    signal: Arc<Signal>,
    requests: Arc<Requests>,
    pub codec: Codec,
    pub name: String,
    /// Parameter sets. Empty until the first keyframe, unless the encoder declares them before.
    pub header: Vec<u8>,
    track: TrackId,
    gop: Ticks,
    ceiling: Option<Ceiling>,
    /// Reads what the encoder really did, for the log.
    used: QpReader,
    waiting: Queue<Job>,
    inside: VecDeque<Job>,
    /// How many frames may be in `inside`. No limit until the first packet.
    limit: usize,
    /// Encoders get times from zero: some lose precision with the large values of the system clock.
    origin: Option<Ticks>,
    last_keyframe: Option<Ticks>,
}

struct Job {
    surface: Rc<Surface>,
    pts: Ticks,
    duration: Ticks,
    queued: Ticks,
    fed: Ticks,
}

impl Job {
    /// The picture is finished, or its event is so late that it may never come.
    fn is_ready(&self) -> bool {
        self.surface.done.is_set() || now() - self.queued > LATE
    }
}

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
    }
}

/// What to try when the requested codec is missing. H.264 stops at 4096 pixels on many GPUs, where HEVC goes on.
fn alternatives(codec: Codec) -> &'static [Codec] {
    match codec {
        Codec::H264 => &[Codec::H264, Codec::Hevc],
        Codec::Hevc => &[Codec::Hevc, Codec::H264],
        Codec::Av1 => &[Codec::Av1, Codec::Hevc, Codec::H264],
    }
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

impl Encoder {
    pub fn open(
        device: &ID3D11Device,
        adapter: &Adapter,
        config: &VideoConfig,
        size: (u32, u32),
        effort: Effort,
        track: TrackId,
        signal: &Arc<Signal>,
    ) -> Result<Self> {
        let mut failure = None;
        for &codec in alternatives(config.codec) {
            let candidates = candidates(adapter, codec).map_err(explain("listing the encoders"))?;
            for activate in candidates {
                // Some drivers refuse the optional settings, so the second try goes without them.
                for effort in [Some(effort), None] {
                    let opened =
                        Self::configure(device, adapter, &activate, config, codec, size, track, effort, signal);
                    match opened {
                        Ok(encoder) => return Ok(encoder),
                        Err(e) => {
                            // SAFETY: plain call. It lets the next try start from a new encoder.
                            let _ = unsafe { activate.ShutdownObject() };
                            failure.get_or_insert(e);
                        }
                    }
                }
            }
        }
        Err(match failure {
            Some(e) => match explain("starting the video encoder")(e) {
                Error::Other(text) => Error::Unsupported(text),
                lost => lost,
            },
            None => Error::Unsupported("this graphics card has no video encoder".into()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn configure(
        device: &ID3D11Device,
        adapter: &Adapter,
        activate: &IMFActivate,
        config: &VideoConfig,
        codec: Codec,
        size: (u32, u32),
        track: TrackId,
        effort: Option<Effort>,
        signal: &Arc<Signal>,
    ) -> WinResult<Self> {
        let tuned = effort.is_some();
        // SAFETY: plain calls on live objects, in the order Media Foundation asks for.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            if effort.is_some_and(|e| e.low_latency) {
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = filled(manager)?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let settings = transform.cast::<ICodecAPI>().ok();
            // Some encoders read the settings before the format is chosen, others only after.
            let apply =
                || settings.as_ref().is_some_and(|s| apply_settings(s, codec, config, size, adapter.vendor, effort));
            apply();
            transform.SetOutputType(0, &output_type(codec, config, size, tuned)?, 0)?;
            transform.SetInputType(0, &input_type(config, size, tuned)?, 0)?;
            let constant_quality = apply();

            let ceiling = match config.rate {
                RateControl::Quality { level, .. } if constant_quality => {
                    Some(Ceiling::new(level, config.rate.max_kbps(size, config.fps)))
                }
                _ => None,
            };
            let header = declared_header(&transform, codec);
            let mut used = QpReader::default();
            used.frame(&header);
            let requests = Arc::new(Requests::new(signal.clone()));
            let encoder = Self {
                context: device.GetImmediateContext()?,
                activate: activate.clone(),
                _manager: manager,
                settings,
                signal: signal.clone(),
                requests: requests.clone(),
                codec,
                name: friendly_name(activate),
                header,
                track,
                gop: Ticks::from(config.keyframe_secs.max(1)) * TICKS_PER_SEC,
                ceiling,
                used,
                waiting: Queue::default(),
                inside: VecDeque::new(),
                limit: usize::MAX,
                origin: None,
                last_keyframe: None,
                transform,
            };
            let source: IMFMediaEventGenerator = encoder.transform.cast()?;
            events::listen(&source, requests)?;
            encoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            encoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(encoder)
        }
    }

    /// False when the encoder is not keeping up and the next frame should be skipped.
    pub fn has_room(&self) -> bool {
        self.waiting.has_room()
    }

    /// True when frames pile up. One may wait: the graphics card is still making it.
    pub fn is_behind(&self) -> bool {
        self.waiting.is_behind()
    }

    /// The picture to wait for, when nothing else keeps the encoder from taking it.
    pub fn unfinished(&self) -> Option<&Done> {
        self.waiting.first().map(|j| &j.surface.done).filter(|d| !d.is_set())
    }

    /// Adds a new picture. Says how many waiting repeats left their place to it.
    pub fn submit(&mut self, surface: Rc<Surface>, pts: Ticks, duration: Ticks) -> usize {
        self.waiting.picture(Job { surface, pts, duration, queued: now(), fed: 0 })
    }

    /// Adds a copy of the last picture.
    pub fn repeat(&mut self, surface: Rc<Surface>, pts: Ticks, duration: Ticks) {
        self.waiting.repeat(Job { surface, pts, duration, queued: now(), fed: 0 });
    }

    /// Takes the packets that are ready and gives the encoder the frames that wait. Never blocks.
    pub fn pump(&mut self, stats: &mut Stats, on_packet: &mut dyn FnMut(Packet)) -> Result<()> {
        self.requests.failure().and_then(|()| self.exchange(stats, on_packet)).map_err(|e| {
            // Whatever the encoder reports, it has stopped: the engine has to build it again.
            match explain("encoding")(e) {
                Error::Other(text) => Error::DeviceLost(text),
                lost => lost,
            }
        })
    }

    fn exchange(&mut self, stats: &mut Stats, on_packet: &mut dyn FnMut(Packet)) -> WinResult<()> {
        while self.requests.take_output() {
            let begin = now();
            let packet = self.take_output(stats)?;
            stats.time(Step::Collect, now() - begin);
            if let Some(packet) = packet {
                on_packet(packet);
            }
        }
        // A picture that the graphics card is still making would keep the encoder busy just waiting, while the game has
        // the card. Outside, several can be made while the encoder works on another.
        while self.inside.len() < self.limit
            && self.waiting.first().is_some_and(Job::is_ready)
            && self.requests.take_input()
        {
            if let Some(mut job) = self.waiting.take() {
                job.fed = now();
                stats.time(Step::Wait, job.fed - job.queued);
                let begin = job.fed;
                self.feed(job)?;
                stats.time(Step::Submit, now() - begin);
                stats.inside(self.inside.len());
            }
        }
        Ok(())
    }

    fn feed(&mut self, job: Job) -> WinResult<()> {
        let origin = *self.origin.get_or_insert(job.pts);
        // The encoder counts frames, and skipped ones make its interval longer. Half a second of tolerance leaves
        // the normal keyframes to it.
        let late = self.last_keyframe.is_some_and(|k| job.pts - k > self.gop + TICKS_PER_SEC / 2);
        let forced = self.signal.force_keyframe.swap(false, Ordering::AcqRel);
        if forced || late {
            if let Some(s) = &self.settings {
                set(s, &CODECAPI_AVEncVideoForceKeyFrame, VARIANT::from(1u32));
            }
            self.last_keyframe = Some(job.pts);
        }
        // SAFETY: the texture stays alive in `inside` until the packet of this frame comes out.
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &job.surface.texture, 0, false)?;
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(job.pts - origin)?;
            sample.SetSampleDuration(job.duration)?;
            self.transform.ProcessInput(0, &sample, 0)?;
            // Some encoders copy the picture through our own context. Without this their work could wait there until
            // the next new picture.
            self.context.Flush();
        }
        self.inside.push_back(job);
        Ok(())
    }

    fn take_output(&mut self, stats: &mut Stats) -> WinResult<Option<Packet>> {
        // SAFETY: the sample and the events are owned by `output` and released exactly once, below.
        unsafe {
            let info = self.transform.GetOutputStreamInfo(0)?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let sample = if info.dwFlags & provides != 0 {
                None
            } else {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 20))?)?;
                Some(sample)
            };
            let mut output = MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(sample), ..Default::default() };
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, std::slice::from_mut(&mut output), &mut status);
            let sample = ManuallyDrop::take(&mut output.pSample);
            ManuallyDrop::drop(&mut output.pEvents);
            match result {
                Ok(()) => sample.map_or(Ok(None), |s| self.packet(&s, stats)),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder adjusted its own format. The packet comes with the next event.
                    let format = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &format, 0)?;
                    self.header = declared_header(&self.transform, self.codec);
                    Ok(None)
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(e) => Err(e),
            }
        }
    }

    fn packet(&mut self, sample: &IMFSample, stats: &mut Stats) -> WinResult<Option<Packet>> {
        // SAFETY: the bytes are read while the buffer is locked.
        let (data, info) = unsafe {
            let clean = sample.GetUINT32(&MFSampleExtension_CleanPoint).is_ok_and(|v| v != 0);
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut start, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut start, None, Some(&mut len))?;
            let bytes: &[u8] = if start.is_null() { &[] } else { std::slice::from_raw_parts(start, len as usize) };
            let info = bitstream::inspect(bytes, self.codec, clean);
            let data: Arc<[u8]> = bytes.into();
            buffer.Unlock()?;
            (data, info)
        };
        if data.is_empty() {
            return Ok(None);
        }

        if self.limit == usize::MAX {
            self.limit = MAX_INSIDE.max(self.inside.len());
        }
        let origin = self.origin.unwrap_or(0);
        // SAFETY: plain query on a live object.
        let time = unsafe { sample.GetSampleTime() }.ok().map(|t| t + origin);
        // Encoders round times to their own units, so look for the nearest frame rather than the same number.
        let nearest = time.and_then(|t| (0..self.inside.len()).min_by_key(|&i| (self.inside[i].pts - t).abs()));
        let Some(job) = self.inside.remove(nearest.unwrap_or(0)) else {
            return Ok(None);
        };
        // Not until now: if this thread was held up, that is not the encoder's time.
        stats.time(Step::Encode, self.requests.output_at().max(job.fed) - job.fed);
        if self.codec == Codec::H264 {
            if let Some(qp) = self.used.frame(&data) {
                stats.quantiser(qp);
            }
        }
        // Some encoders skip a frame without saying so. Its surface must not stay taken forever.
        self.inside.retain(|j| j.pts > job.pts - 8 * job.duration);
        if info.keyframe {
            self.last_keyframe = Some(job.pts);
            if !info.header.is_empty() {
                self.header = info.header;
            }
        }
        if let Some(qp) = self.ceiling.as_mut().and_then(|c| c.packet(job.pts, data.len())) {
            if let Some(s) = &self.settings {
                set_quality(s, self.codec, qp);
            }
        }
        Ok(Some(Packet {
            track: self.track,
            kind: if info.keyframe { PacketKind::Keyframe } else { PacketKind::Delta },
            pts: job.pts,
            // B-frames are off, so frames come out in the order they are shown.
            dts: job.pts,
            duration: job.duration,
            data,
        }))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: plain calls. Shutting down also ends the callback, which would otherwise keep the encoder alive.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(s) = self.transform.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
            let _ = self.activate.ShutdownObject();
        }
    }
}

/// Encoders of this very GPU. On a laptop with two, asking only for the brand or the codec could give the other one.
fn candidates(adapter: &Adapter, codec: Codec) -> WinResult<Vec<IMFActivate>> {
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let mut list = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: Windows allocates the list. Each item is moved out once, then the list is freed.
    unsafe {
        let mut filter = None;
        MFCreateAttributes(&mut filter, 1)?;
        let filter = filled(filter)?;
        filter.SetBlob(&MFT_ENUM_ADAPTER_LUID, &adapter.luid)?;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output),
            &filter,
            &mut list,
            &mut count,
        )?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let found = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

fn friendly_name(activate: &IMFActivate) -> String {
    let (mut text, mut len) = (PWSTR::null(), 0);
    // SAFETY: Windows allocates the text, which is copied before it is freed.
    unsafe {
        if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len).is_err() {
            return "encoder without a name".into();
        }
        let name = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        name
    }
}

fn declared_header(transform: &IMFTransform, codec: Codec) -> Vec<u8> {
    let (mut blob, mut len) = (std::ptr::null_mut(), 0);
    // SAFETY: Windows allocates the bytes, which are copied before they are freed.
    unsafe {
        let found = transform
            .GetOutputCurrentType(0)
            .and_then(|t| t.GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, &mut len));
        if found.is_err() || blob.is_null() {
            return Vec::new();
        }
        let header = bitstream::declared_header(std::slice::from_raw_parts(blob, len as usize), codec);
        CoTaskMemFree(Some(blob.cast()));
        header
    }
}

fn media_type(subtype: &GUID, config: &VideoConfig, size: (u32, u32), colours: bool) -> WinResult<IMFMediaType> {
    // SAFETY: plain calls on a new object.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(config.fps.max(1), 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        if colours {
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        }
        Ok(t)
    }
}

fn output_type(codec: Codec, config: &VideoConfig, size: (u32, u32), tuned: bool) -> WinResult<IMFMediaType> {
    let t = media_type(&subtype(codec), config, size, tuned)?;
    // SAFETY: plain calls on a live object.
    unsafe {
        t.SetUINT32(&MF_MT_AVG_BITRATE, mean_kbps(config, size).saturating_mul(1000))?;
        if tuned {
            match codec {
                Codec::H264 => {
                    t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
                }
                Codec::Hevc => {
                    let main = eAVEncH265VProfile_Main_420_8.0 as u32;
                    t.SetUINT32(&MF_MT_MPEG2_PROFILE, main)?;
                }
                Codec::Av1 => {}
            }
        }
    }
    Ok(t)
}

fn input_type(config: &VideoConfig, size: (u32, u32), tuned: bool) -> WinResult<IMFMediaType> {
    media_type(&MFVideoFormat_NV12, config, size, tuned)
}

fn mean_kbps(config: &VideoConfig, size: (u32, u32)) -> u32 {
    let max_kbps = config.rate.max_kbps(size, config.fps);
    match config.rate {
        RateControl::Constant { .. } => max_kbps.max(500),
        // Only used by encoders that do not support constant quality.
        RateControl::Quality { .. } => (max_kbps / 3 * 2).max(500),
    }
}

/// Encoders refuse the settings they do not know, and that is fine: each one has a sensible default.
fn set(settings: &ICodecAPI, key: &GUID, value: VARIANT) -> bool {
    // SAFETY: both arguments are read before the call returns.
    unsafe { settings.SetValue(key, &value).is_ok() }
}

/// Returns true if the encoder works at constant quality.
fn apply_settings(
    settings: &ICodecAPI,
    codec: Codec,
    config: &VideoConfig,
    size: (u32, u32),
    vendor: u32,
    effort: Option<Effort>,
) -> bool {
    let number = |key: &GUID, value: u32| set(settings, key, VARIANT::from(value));
    let mode = |m: eAVEncCommonRateControlMode| number(&CODECAPI_AVEncCommonRateControlMode, m.0 as u32);
    let bps = |kbps: u32| kbps.saturating_mul(1000);

    let constant_quality = match config.rate {
        RateControl::Constant { kbps } => {
            mode(eAVEncCommonRateControlMode_CBR);
            number(&CODECAPI_AVEncCommonMeanBitRate, bps(kbps));
            number(&CODECAPI_AVEncCommonMaxBitRate, bps(kbps));
            if effort.is_some() {
                // One second, in bits.
                number(&CODECAPI_AVEncCommonBufferSize, bps(kbps));
            }
            false
        }
        RateControl::Quality { level, .. } => {
            let supported =
                mode(eAVEncCommonRateControlMode_Quality) && set_quality(settings, codec, qp_for_level(level));
            if !supported {
                mode(eAVEncCommonRateControlMode_PeakConstrainedVBR);
                number(&CODECAPI_AVEncCommonMeanBitRate, bps(mean_kbps(config, size)));
            }
            number(&CODECAPI_AVEncCommonMaxBitRate, bps(config.rate.max_kbps(size, config.fps)));
            supported
        }
    };
    let gop = config.fps.max(1).saturating_mul(config.keyframe_secs.max(1));
    number(&CODECAPI_AVEncMPVGOPSize, gop);
    // B-frames delay the picture and hold more surfaces, for a small gain at these bitrates.
    number(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
    if let Some(effort) = effort {
        // Documented as a boolean in one place and as a number in another.
        let _ = set(settings, &CODECAPI_AVLowLatencyMode, VARIANT::from(effort.low_latency))
            || number(&CODECAPI_AVLowLatencyMode, effort.low_latency.into());
        number(&CODECAPI_AVEncCommonQualityVsSpeed, effort.quality_over_speed);
        if codec == Codec::H264 {
            set(settings, &CODECAPI_AVEncH264CABACEnable, VARIANT::from(true));
        }
        if constant_quality && matches!(vendor, VENDOR_NVIDIA | VENDOR_INTEL) {
            set(settings, &SPATIAL_AQ, VARIANT::from(true));
        }
    }
    constant_quality
}

fn set_quality(settings: &ICodecAPI, codec: Codec, qp: u32) -> bool {
    let quality = set(settings, &CODECAPI_AVEncCommonQuality, VARIANT::from(level_for_qp(qp)));
    if codec == Codec::Av1 {
        // Its quantiser goes to 255, and encoders do not agree on how to pass it.
        return quality;
    }
    // From the lowest bits: default, I, P and B frames, 16 bits each. Older encoders take only the first.
    let (all, key) = (u64::from(qp), u64::from(qp - 2));
    let packed = all | key << 16 | all << 32 | all << 48;
    set(settings, &CODECAPI_AVEncVideoEncodeQP, VARIANT::from(packed))
        || set(settings, &CODECAPI_AVEncVideoEncodeQP, VARIANT::from(qp))
        || quality
}
