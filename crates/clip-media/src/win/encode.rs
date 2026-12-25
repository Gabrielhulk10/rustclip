//! Encodes a part of a clip again: the video smaller, or the sound with other volumes.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use clip_core::{AudioTrack, Packet, PacketKind, Result, Ticks, TrackInfo, TICKS_PER_SEC};
use clip_storage::Mp4Reader;
use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use super::audio::{audio_type, to_samples, to_ticks, Mixer, Stereo};
use super::transform::{bytes, sample, Output, Transform};
use super::video::{video_type, VideoDecoder};
use super::{explain, filled, gpu, Session, WinResult};
use crate::plan::Picture;

const AAC_FRAME: usize = 1024;
/// The encoder of Windows starts with a frame of silence.
const AAC_DELAY: i64 = 1024;

/// Writes an MP4 with only the video of `part`, in H.264, which every program can play. Its times start from zero.
pub fn encode_video(
    source: &Path,
    part: (Ticks, Ticks),
    target: Picture,
    kbps: u32,
    out: &Path,
    progress: &mut dyn FnMut(Ticks),
) -> Result<()> {
    let _session = Session::start().map_err(explain("starting Media Foundation"))?;
    let on_gpu = gpu()
        .map_err(explain("opening the graphics card"))
        .and_then(|gpu| encode_on(Some(&gpu), source, part, target, kbps, out, progress));
    on_gpu.or_else(|e| {
        eprintln!("without the graphics card, because of: {e}");
        encode_on(None, source, part, target, kbps, out, progress)
    })
}

fn encode_on(
    gpu: Option<&IMFDXGIDeviceManager>,
    source: &Path,
    (start, end): (Ticks, Ticks),
    target: Picture,
    kbps: u32,
    out: &Path,
    progress: &mut dyn FnMut(Ticks),
) -> Result<()> {
    let size = (target.width, target.height);
    let mut decoder = VideoDecoder::open(Mp4Reader::open(source)?, gpu, MFVideoFormat_NV12, size)?;
    decoder.seek(start)?;
    let mut writer = None;
    let frame = TICKS_PER_SEC / i64::from(target.fps.max(1));
    // Captured pictures come in bursts and with gaps: they are left out only if the target has fewer per second.
    let keep_all = target.fps >= decoder.fps();
    let mut due = 0;
    let mut last = None;
    let mut picture = decoder.picture_at(start)?;
    while let Some(p) = picture.take().filter(|p| p.pts < end) {
        let at = (p.pts - start).max(0);
        // The first picture is time zero.
        let at = if last.is_none() { 0 } else { at };
        // Half a frame of tolerance, because captured frames are never regular.
        if last.is_none_or(|last| at > last) && (keep_all || at + frame / 2 >= due) {
            last = Some(at);
            due = (due + frame).max(at + frame / 2);
            let scaled = decoder.scale(&p)?;
            let writer = match &mut writer {
                Some(w) => w,
                None => {
                    let input = decoder.output_type();
                    let opened = input.and_then(|input| open_writer(out, gpu, true, &input, target, kbps));
                    writer.insert(opened.map_err(explain("starting the video encoder"))?)
                }
            };
            // SAFETY: plain calls on live objects.
            unsafe {
                scaled
                    .SetSampleTime(at)
                    .and_then(|()| scaled.SetSampleDuration(frame))
                    .and_then(|()| writer.WriteSample(0, &scaled))
                    .map_err(explain("encoding the video"))?;
            }
        }
        progress(at);
        picture = decoder.next()?;
    }
    let writer = writer.ok_or(clip_core::Error::NothingToSave)?;
    // SAFETY: plain call on a live object.
    unsafe { writer.Finalize() }.map_err(explain("finishing the video"))
}

/// `hardware` allows the encoder of the graphics card, also for pictures that are in memory.
pub fn open_writer(
    out: &Path,
    gpu: Option<&IMFDXGIDeviceManager>,
    hardware: bool,
    input: &IMFMediaType,
    target: Picture,
    kbps: u32,
) -> WinResult<IMFSinkWriter> {
    let url: Vec<u16> = out.as_os_str().encode_wide().chain([0]).collect();
    let bps = kbps.saturating_mul(1000);
    // SAFETY: plain calls on live objects, and `url` ends with a zero.
    unsafe {
        let options = attributes()?;
        options.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hardware.into())?;
        if let Some(gpu) = gpu {
            options.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, gpu)?;
        }
        let writer = MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &options)?;

        let format = video_type(&MFVideoFormat_H264, (target.width, target.height), target.fps)?;
        format.SetUINT32(&MF_MT_AVG_BITRATE, bps)?;
        format.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        let stream = writer.AddStream(&format)?;

        let input = copy_type(input)?;
        input.SetUINT64(&MF_MT_FRAME_RATE, super::video::pair(target.fps, 1))?;
        let tuning = attributes()?;
        let number = |key: &GUID, value: u32| tuning.SetUINT32(key, value);
        number(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32)?;
        number(&CODECAPI_AVEncCommonMeanBitRate, bps)?;
        number(&CODECAPI_AVEncMPVGOPSize, target.fps * 4)?;
        number(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
        // Nobody is playing meanwhile: quality first.
        number(&CODECAPI_AVEncCommonQualityVsSpeed, 80)?;
        if writer.SetInputMediaType(stream, &input, &tuning).is_err() {
            // Some drivers refuse what they do not know, instead of ignoring it.
            writer.SetInputMediaType(stream, &input, None)?;
        }
        writer.BeginWriting()?;
        Ok(writer)
    }
}

fn attributes() -> WinResult<IMFAttributes> {
    let mut a = None;
    // SAFETY: writes to a local variable.
    unsafe { MFCreateAttributes(&mut a, 8)? };
    filled(a)
}

fn copy_type(t: &IMFMediaType) -> WinResult<IMFMediaType> {
    // SAFETY: plain calls on live objects.
    unsafe {
        let copy = MFCreateMediaType()?;
        t.CopyAllItems(&copy.cast::<IMFAttributes>()?)?;
        Ok(copy)
    }
}

/// Mixes the audio tracks with these volumes and compresses the result. Time zero is the start of `part`; the sound
/// begins `hidden` before it.
pub fn encode_mix(
    source: &Path,
    (start, end): (Ticks, Ticks),
    hidden: Ticks,
    gains: &[f32],
    kbps: u32,
) -> Result<(TrackInfo, Vec<Packet>)> {
    let _session = Session::start().map_err(explain("starting Media Foundation"))?;
    let mut mixer = Mixer::open(source, gains)?;
    mixer.seek(start - hidden)?;
    encode_sound(mixer.rate, end - start, hidden, kbps, &mut |out| mixer.read(out))
}

/// Compresses what `read` gives, for `length` after time zero and `hidden` before it.
pub fn encode_sound(
    rate: u32,
    length: Ticks,
    hidden: Ticks,
    kbps: u32,
    read: &mut dyn FnMut(&mut [Stereo]) -> Result<()>,
) -> Result<(TrackInfo, Vec<Packet>)> {
    let (encoder, header) = open_aac(rate, kbps).map_err(explain("starting the audio encoder"))?;

    let mut packets = Vec::new();
    let mut take = |encoder: &Transform| -> WinResult<()> {
        while let Output::Sample(s) = encoder.pull()? {
            let at = packets.len() as i64 * AAC_FRAME as i64 - AAC_DELAY;
            let pts = to_ticks(at, rate) - hidden;
            packets.push(Packet {
                track: 0,
                kind: PacketKind::Audio,
                pts,
                dts: pts,
                duration: to_ticks(AAC_FRAME as i64, rate),
                data: bytes(&s, |b| b.into())?,
            });
        }
        Ok(())
    };

    let total = to_samples(length + hidden, rate);
    let mut block = [[0.0; 2]; AAC_FRAME];
    let mut at = 0;
    while at < total {
        read(&mut block)?;
        let pcm: Vec<u8> = block.iter().flatten().flat_map(|v| ((v * 32767.0).round() as i16).to_le_bytes()).collect();
        let mut step = || -> WinResult<()> {
            let s = sample(&[&pcm], to_ticks(at, rate), to_ticks(AAC_FRAME as i64, rate))?;
            if !encoder.push(&s)? {
                take(&encoder)?;
                encoder.push(&s)?;
            }
            take(&encoder)
        };
        step().map_err(explain("encoding the sound"))?;
        at += AAC_FRAME as i64;
    }
    encoder.drain().and_then(|()| take(&encoder)).map_err(explain("encoding the sound"))?;
    Ok((TrackInfo::Audio { track: AudioTrack::Mix, sample_rate: rate, channels: 2, header }, packets))
}

/// The encoder and its AudioSpecificConfig.
fn open_aac(rate: u32, kbps: u32) -> WinResult<(Transform, Vec<u8>)> {
    let encoder = Transform::find(MFT_CATEGORY_AUDIO_ENCODER, MFMediaType_Audio, None, Some(MFAudioFormat_AAC))?;
    // SAFETY: plain calls on live objects. Windows allocates the blob, which is copied before it is freed.
    unsafe {
        let input = audio_type(&MFAudioFormat_PCM, rate, 2, 16)?;
        input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * 4)?;
        encoder.mft.SetInputType(0, &input, 0)?;
        let output = audio_type(&MFAudioFormat_AAC, rate, 2, 16)?;
        output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, kbps * 125)?;
        encoder.mft.SetOutputType(0, &output, 0)?;

        let (mut blob, mut len) = (std::ptr::null_mut(), 0);
        encoder.mft.GetOutputCurrentType(0)?.GetAllocatedBlob(&MF_MT_USER_DATA, &mut blob, &mut len)?;
        let data = std::slice::from_raw_parts(blob, len as usize).to_vec();
        CoTaskMemFree(Some(blob.cast()));
        let header = data.get(12..).unwrap_or_default().to_vec();
        Ok((encoder, header))
    }
}
