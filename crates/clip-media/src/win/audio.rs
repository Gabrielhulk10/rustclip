//! Decodes and mixes the sound of a clip.

use std::collections::VecDeque;
use std::path::Path;

use clip_core::{Error, Result, Ticks, TrackInfo, TICKS_PER_SEC};
use clip_storage::Mp4Reader;
use windows::Win32::Media::MediaFoundation::*;

use super::transform::{bytes, sample, subtype, time, Output, Transform};
use super::{explain, Session, WinResult};
pub use crate::edit::sound::Stereo;
use crate::{edit::sound::limit, export::audio_tracks};

/// One audio track, decoded a little at a time.
struct Track {
    clip: Mp4Reader,
    track: usize,
    rate: u32,
    channels: usize,
    decoder: Transform,
    next: usize,
    drained: bool,
    /// Decoded sound that nobody took yet, with the position of its first sample.
    ready: VecDeque<(i64, Vec<Stereo>)>,
}

pub fn to_samples(t: Ticks, rate: u32) -> i64 {
    (i128::from(t) * i128::from(rate) + i128::from(TICKS_PER_SEC / 2)).div_euclid(TICKS_PER_SEC.into()) as i64
}

pub fn to_ticks(samples: i64, rate: u32) -> Ticks {
    (i128::from(samples) * i128::from(TICKS_PER_SEC) / i128::from(rate.max(1))) as Ticks
}

/// The common part of every audio format.
pub fn audio_type(format: &windows::core::GUID, rate: u32, channels: u32, bits: u32) -> WinResult<IMFMediaType> {
    // SAFETY: plain calls on a new object.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bits)?;
        Ok(t)
    }
}

impl Track {
    fn open(path: &Path, track: usize) -> Result<Self> {
        let clip = Mp4Reader::open(path)?;
        let TrackInfo::Audio { sample_rate: rate, channels, header, .. } = clip.info().tracks[track].clone() else {
            return Err(Error::Other("not an audio track".into()));
        };
        let open = || -> WinResult<Transform> {
            let decoder =
                Transform::find(MFT_CATEGORY_AUDIO_DECODER, MFMediaType_Audio, Some(MFAudioFormat_AAC), None)?;
            let t = audio_type(&MFAudioFormat_AAC, rate, channels.into(), 16)?;
            // Raw frames, unknown profile, then the AudioSpecificConfig.
            let mut data = vec![0; 12];
            data[2] = 0xFE;
            data.extend_from_slice(&header);
            // SAFETY: plain calls on live objects.
            unsafe {
                t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                t.SetBlob(&MF_MT_USER_DATA, &data)?;
                decoder.mft.SetInputType(0, &t, 0)?;
            }
            choose_float(&decoder)?;
            Ok(decoder)
        };
        Ok(Self {
            track,
            rate,
            channels: channels.into(),
            decoder: open().map_err(explain("opening the audio decoder"))?,
            next: 0,
            drained: false,
            ready: VecDeque::new(),
            clip,
        })
    }

    fn seek(&mut self, at: i64) -> Result<()> {
        let at = to_ticks(at, self.rate);
        let samples = self.clip.samples(self.track);
        // Each frame needs the one before it to sound right.
        self.next = samples.partition_point(|s| s.end() <= at).saturating_sub(2);
        self.drained = false;
        self.ready.clear();
        self.decoder.flush().map_err(explain("moving in the sound"))
    }

    /// Decodes until there is something new. False at the end.
    fn decode(&mut self) -> Result<bool> {
        self.try_decode()?.map_err(explain("decoding the sound"))
    }

    /// The outer error is about the file, the inner one about the decoder.
    fn try_decode(&mut self) -> Result<WinResult<bool>> {
        loop {
            let output = match self.decoder.pull() {
                Ok(o) => o,
                Err(e) => return Ok(Err(e)),
            };
            let step = match output {
                Output::Sample(s) => return Ok(self.keep(&s).map(|()| true)),
                Output::NewFormat => choose_float(&self.decoder),
                Output::Empty if self.next < self.clip.samples(self.track).len() => {
                    let p = self.clip.packet(self.track, self.next)?;
                    sample(&[&p.data], p.pts, p.duration).and_then(|s| self.decoder.push(&s)).map(|taken| {
                        self.next += usize::from(taken);
                    })
                }
                Output::Empty if self.drained => return Ok(Ok(false)),
                Output::Empty => {
                    self.drained = true;
                    self.decoder.drain()
                }
            };
            if let Err(e) = step {
                return Ok(Err(e));
            }
        }
    }

    fn keep(&mut self, sample: &IMFSample) -> WinResult<()> {
        let at = to_samples(time(sample)?, self.rate);
        let channels = self.channels;
        let sound = bytes(sample, |b| {
            let value = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            b.chunks_exact(4 * channels).map(|c| [value(c), value(&c[4 * (channels - 1)..])]).collect::<Vec<_>>()
        })?;
        self.ready.push_back((at, sound));
        Ok(())
    }

    /// Adds the sound from position `at` to `out`.
    fn mix(&mut self, at: i64, out: &mut [Stereo], gain: f32) -> Result<()> {
        let end = at + out.len() as i64;
        while self.ready.back().is_none_or(|(from, s)| from + (s.len() as i64) < end) {
            if !self.decode()? {
                break;
            }
        }
        for (from, sound) in &self.ready {
            let first = (at - from).max(0) as usize;
            let to = (from - at).max(0) as usize;
            if first < sound.len() && to < out.len() {
                for (o, s) in out[to..].iter_mut().zip(&sound[first..]) {
                    o[0] += s[0] * gain;
                    o[1] += s[1] * gain;
                }
            }
        }
        while self.ready.front().is_some_and(|(from, s)| from + s.len() as i64 <= end) {
            self.ready.pop_front();
        }
        Ok(())
    }
}

fn choose_float(decoder: &Transform) -> WinResult<()> {
    decoder.choose_output(|t| subtype(t) == Some(MFAudioFormat_Float)).map(drop)
}

/// The audio tracks of a clip, mixed with a volume for each.
pub struct Mixer {
    tracks: Vec<(Track, f32)>,
    pub rate: u32,
    at: i64,
}

impl Mixer {
    /// `gains` has a value for each audio track of the file. Those at zero are not even decoded.
    pub fn open(path: &Path, gains: &[f32]) -> Result<Self> {
        let ids = audio_tracks(&Mp4Reader::open(path)?);
        let used = ids.iter().zip(gains).filter(|(_, g)| **g > 0.0);
        let tracks = used.map(|(id, g)| Ok((Track::open(path, *id)?, *g))).collect::<Result<Vec<_>>>()?;
        let rate = tracks.first().map_or(48_000, |(t, _)| t.rate);
        if tracks.iter().any(|(t, _)| t.rate != rate) {
            return Err(Error::Unsupported("audio tracks at different rates".into()));
        }
        Ok(Self { tracks, rate, at: 0 })
    }

    pub fn seek(&mut self, pts: Ticks) -> Result<()> {
        self.at = to_samples(pts, self.rate);
        self.tracks.iter_mut().try_for_each(|(t, _)| t.seek(self.at))
    }

    /// Replaces `out` with what comes next.
    pub fn read(&mut self, out: &mut [Stereo]) -> Result<()> {
        out.fill([0.0; 2]);
        for (track, gain) in &mut self.tracks {
            track.mix(self.at, out, *gain)?;
        }
        self.at += out.len() as i64;
        // Several loud tracks together would be cut hard. One alone stays as it was recorded.
        let several = self.tracks.len() > 1;
        for v in out.iter_mut().flatten() {
            *v = if several { limit(*v) } else { v.clamp(-1.0, 1.0) };
        }
        Ok(())
    }
}

/// The loudest value (0 to 1) in each of `count` equal parts of an audio track, for drawing its wave. `track` counts
/// the audio tracks of the file from 0. Decodes the whole track: do it away from the thread of the window.
pub fn peaks(path: &Path, track: usize, count: usize) -> Result<Vec<f32>> {
    let _session = Session::start().map_err(explain("starting Media Foundation"))?;
    let clip = Mp4Reader::open(path)?;
    let mut gains = vec![0.0; track + 1];
    gains[track] = 1.0;
    let mut mixer = Mixer::open(path, &gains)?;
    if mixer.tracks.is_empty() || count == 0 {
        return Ok(vec![0.0; count]);
    }
    mixer.seek(0)?;
    let total = to_samples(clip.duration(), mixer.rate).max(1);
    let mut peaks = vec![0.0_f32; count];
    let mut block = [[0.0; 2]; 1024];
    let mut at = 0;
    while at < total {
        mixer.read(&mut block)?;
        for (i, s) in block.iter().enumerate() {
            let part = ((at + i as i64) * count as i64 / total) as usize;
            if let Some(p) = peaks.get_mut(part) {
                *p = p.max(s[0].abs()).max(s[1].abs());
            }
        }
        at += block.len() as i64;
    }
    Ok(peaks)
}
