//! AAC-LC through the encoder included in Windows, one packet at a time.
//!
//! Adapted from Rewind (https://github.com/BioBuch/Rewind), src/remuxer.rs, GPL-3.0-only.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;

use clip_core::{Error, Result, Ticks, TICKS_PER_SEC};
use windows::core::Result as WinResult;
use windows::Win32::Media::MediaFoundation::{
    AACMFTEncoder, IMFMediaType, IMFSample, IMFTransform, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_USER_DATA,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};

use crate::compress::Encode;
use crate::mixer::BLOCK;
use crate::timeline::SAMPLE_RATE;
use crate::writer::AAC_HEADER;

pub const CHANNELS: u32 = 2;
pub const PACKET_TICKS: Ticks = BLOCK as Ticks * TICKS_PER_SEC / SAMPLE_RATE;

pub struct Encoder {
    transform: IMFTransform,
    /// Reused for every packet. `None` when the encoder brings its own.
    output: Option<IMFSample>,
    /// Times of the blocks that went in and have not come out yet.
    waiting: VecDeque<Ticks>,
    header: Vec<u8>,
}

// SAFETY: the encoder lives in the multithreaded apartment, where any thread may call it, and `&mut` keeps the calls one
// at a time.
unsafe impl Send for Encoder {}

fn create() -> Result<IMFTransform> {
    unsafe { CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| Error::Unsupported(format!("no AAC encoder; on Windows N install the Media Feature Pack ({e})")))
}

/// Fails if this PC has no encoder. Without a format the encoder has not reserved its memory yet, so this is cheap.
pub fn check() -> Result<()> {
    create().map(drop)
}

impl Encoder {
    pub fn new(kbps: u32) -> Result<Self> {
        let transform = create()?;
        unsafe { Self::set_up(transform, kbps) }
            .map_err(|e| Error::Unsupported(format!("the AAC encoder refused the format: {e}")))
    }

    unsafe fn set_up(transform: IMFTransform, kbps: u32) -> WinResult<Self> {
        let input = media_type()?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, SAMPLE_RATE as u32 * CHANNELS * 2)?;
        transform.SetInputType(0, &input, 0)?;

        let output = media_type()?;
        output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, kbps * 1000 / 8)?;
        output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        transform.SetOutputType(0, &output, 0)?;

        let header = header(&transform).unwrap_or_else(|| AAC_HEADER.to_vec());

        let info = transform.GetOutputStreamInfo(0)?;
        let own_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let output = if own_samples {
            None
        } else {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(8192))?)?;
            Some(sample)
        };

        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Self { transform, output, waiting: VecDeque::new(), header })
    }

    /// AudioSpecificConfig for the MP4 file.
    pub fn header(&self) -> &[u8] {
        &self.header
    }

    unsafe fn put(&mut self, pcm: &[u8], time: Ticks) -> WinResult<()> {
        debug_assert_eq!(pcm.len(), BLOCK * CHANNELS as usize * 2);
        let buffer = MFCreateMemoryBuffer(pcm.len() as u32)?;
        let mut data = std::ptr::null_mut();
        buffer.Lock(&mut data, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr(), data, pcm.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(pcm.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(PACKET_TICKS)?;
        self.transform.ProcessInput(0, &sample, 0)?;
        self.waiting.push_back(time);
        Ok(())
    }

    unsafe fn take_packets(&mut self, packet: &mut dyn FnMut(Ticks, &[u8])) -> WinResult<()> {
        loop {
            if let Some(sample) = &self.output {
                sample.GetBufferByIndex(0)?.SetCurrentLength(0)?;
            }
            let mut out =
                MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(self.output.clone()), ..Default::default() };
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, std::slice::from_mut(&mut out), &mut status);
            let sample = ManuallyDrop::into_inner(out.pSample);
            drop(ManuallyDrop::into_inner(out.pEvents));
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e),
            }
            let Some(sample) = sample else { continue };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len))?;
            if len > 0 {
                // Draining can add a packet for a block that never went in.
                if let Some(time) = self.waiting.pop_front() {
                    packet(time, std::slice::from_raw_parts(data, len as usize));
                }
            }
            buffer.Unlock()?;
        }
    }
}

impl Encode for Encoder {
    /// The packet comes out one block later but keeps the time of its block: the encoder adds no delay to the sound
    /// itself (measured on Windows 11 with `encoder_check`).
    fn encode(&mut self, pcm: &[u8], time: Ticks, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()> {
        unsafe { self.put(pcm, time).and_then(|()| self.take_packets(packet)) }.map_err(failed)
    }

    fn finish(mut self, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()> {
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).and_then(|()| self.take_packets(packet)) }
            .map_err(failed)
    }
}

fn failed(e: windows::core::Error) -> Error {
    Error::Other(e.to_string())
}

unsafe fn media_type() -> WinResult<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE as u32)?;
    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
    Ok(t)
}

unsafe fn header(transform: &IMFTransform) -> Option<Vec<u8>> {
    // The AudioSpecificConfig follows the 12 bytes of HEAACWAVEINFO that are not in WAVEFORMATEX.
    const BEFORE_CONFIG: usize = 12;
    let current = transform.GetOutputCurrentType(0).ok()?;
    let (mut data, mut len) = (std::ptr::null_mut(), 0);
    current.GetAllocatedBlob(&MF_MT_USER_DATA, &mut data, &mut len).ok()?;
    if data.is_null() {
        return None;
    }
    let config = std::slice::from_raw_parts(data, len as usize)
        .get(BEFORE_CONFIG..)
        .filter(|c| c.len() >= 2)
        .map(<[u8]>::to_vec);
    CoTaskMemFree(Some(data.cast()));
    config
}
