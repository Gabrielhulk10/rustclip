//! Reads a song in any format that Windows knows, a little at a time.

use std::path::Path;

use clip_core::{Error, Result, Ticks, TICKS_PER_SEC};
use windows::core::{HSTRING, PROPVARIANT};
use windows::Win32::Media::MediaFoundation::*;

use super::audio::{to_samples, to_ticks, Stereo};
use super::transform::bytes;
use super::{filled, Session, WinResult};
use crate::edit::sound::{Resampler, Source, RATE};

const STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

pub struct Song {
    reader: IMFSourceReader,
    rate: u32,
    channels: usize,
    float: bool,
    resampler: Resampler,
    /// Samples to throw away after a jump, at the rate of the file. `None` until the first ones arrive.
    skip: Option<i64>,
    /// Where the jump goes, at the rate of the file.
    target: i64,
    ended: bool,
}

/// Length of a song. An error means that it cannot be used.
pub fn song_length(path: &Path) -> Result<Ticks> {
    let _session = Session::start().map_err(explain)?;
    let song = Song::open(path)?;
    // SAFETY: plain call on a live object.
    let length = unsafe {
        song.reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).map_err(explain)?
    };
    let length = u64::try_from(&length).map_err(explain)?;
    Ok(length as Ticks)
}

fn explain(e: windows::core::Error) -> Error {
    Error::Unsupported(format!("opening the music: {} (0x{:08X})", e.message(), e.code().0))
}

impl Song {
    pub fn open(path: &Path) -> Result<Self> {
        Self::try_open(path).map_err(explain)
    }

    fn try_open(path: &Path) -> WinResult<Self> {
        // SAFETY: plain calls on live objects.
        unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), None)?;
            // Some songs have a picture of the cover as a video.
            reader.SetStreamSelection(ALL, false)?;
            reader.SetStreamSelection(STREAM, true)?;
            let ask = |format| {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, format)?;
                reader.SetCurrentMediaType(STREAM, None, &t)
            };
            let float = ask(&MFAudioFormat_Float).is_ok();
            if !float {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                reader.SetCurrentMediaType(STREAM, None, &t)?;
            }
            let mut this = Self {
                reader,
                rate: RATE,
                channels: 2,
                float,
                resampler: Resampler::new(RATE),
                skip: None,
                target: 0,
                ended: false,
            };
            this.new_format()?;
            Ok(this)
        }
    }

    fn new_format(&mut self) -> WinResult<()> {
        // SAFETY: plain calls on live objects.
        unsafe {
            let t = self.reader.GetCurrentMediaType(STREAM)?;
            self.rate = t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?.max(1);
            self.channels = t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?.max(1) as usize;
        }
        self.resampler = Resampler::new(self.rate);
        Ok(())
    }

    /// Decodes a little more.
    fn decode(&mut self) -> WinResult<()> {
        let (mut flags, mut at, mut sample) = (0, 0, None);
        // SAFETY: writes to local variables.
        unsafe { self.reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut at), Some(&mut sample))? };
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            self.new_format()?;
        }
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return filled(None);
        }
        self.ended = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
        let Some(sample) = sample else { return Ok(()) };
        let (channels, float) = (self.channels, self.float);
        let size = if float { 4 } else { 2 };
        let value = |b: &[u8]| match b {
            [a, b] => f32::from(i16::from_le_bytes([*a, *b])) / 32768.0,
            [a, b, c, d] => f32::from_le_bytes([*a, *b, *c, *d]),
            _ => 0.0,
        };
        let sound: Vec<Stereo> = bytes(&sample, |b| {
            let frames = b.chunks_exact(size * channels);
            // Left and right come first. A single channel goes on both sides.
            frames.map(|f| [value(&f[..size]), value(&f[size * (channels.min(2) - 1)..][..size])]).collect()
        })?;
        // A jump arrives a little before the place.
        let skip = self.skip.get_or_insert((self.target - to_samples(at, self.rate)).max(0));
        let unwanted = (*skip).min(sound.len() as i64);
        *skip -= unwanted;
        self.resampler.push(&sound[unwanted as usize..]);
        if self.ended {
            self.end();
        }
        Ok(())
    }

    /// The last samples come out only if something follows.
    fn end(&mut self) {
        self.resampler.push(&[[0.0; 2]; 2]);
    }
}

impl Source for Song {
    fn seek(&mut self, at: i64) -> Result<()> {
        let at = to_ticks(at.max(0), RATE);
        self.target = to_samples(at, self.rate);
        self.resampler.clear();
        self.skip = None;
        self.ended = false;
        // A little before, because some formats need a moment to sound right.
        let place = PROPVARIANT::from((at - TICKS_PER_SEC / 10).max(0));
        // SAFETY: plain call on live objects. The empty id means times in 100 ns.
        unsafe { self.reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &place) }.map_err(explain)
    }

    fn read(&mut self, out: &mut [Stereo]) -> Result<usize> {
        let mut done = 0;
        loop {
            done += self.resampler.pull(&mut out[done..]);
            if done == out.len() {
                return Ok(done);
            }
            if self.ended {
                out[done..].fill([0.0; 2]);
                return Ok(done);
            }
            self.decode().map_err(explain)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::Session;

    /// A second and a half of a note, twice as loud on the left.
    fn wave(t: f64) -> f32 {
        (t * 300.0 * std::f64::consts::TAU).sin() as f32 * 0.8
    }

    fn wav(rate: u32, channels: u16) -> std::path::PathBuf {
        let mut data = Vec::new();
        for i in 0..rate * 3 / 2 {
            let v = (wave(f64::from(i) / f64::from(rate)) * 32_767.0) as i16;
            data.extend(v.to_le_bytes());
            if channels == 2 {
                data.extend((v / 2).to_le_bytes());
            }
        }
        let mut file = b"RIFF".to_vec();
        file.extend((36 + data.len() as u32).to_le_bytes());
        file.extend(b"WAVEfmt ");
        file.extend(16_u32.to_le_bytes());
        file.extend([1, 0]);
        file.extend(channels.to_le_bytes());
        file.extend(rate.to_le_bytes());
        file.extend((rate * u32::from(channels) * 2).to_le_bytes());
        file.extend((channels * 2).to_le_bytes());
        file.extend([16, 0]);
        file.extend(b"data");
        file.extend((data.len() as u32).to_le_bytes());
        file.extend(data);
        let path = std::env::temp_dir().join(format!("clip-song-{rate}-{channels}-{}.wav", std::process::id()));
        std::fs::write(&path, file).unwrap();
        path
    }

    #[test]
    fn a_song_is_read_from_any_place_at_our_rate() {
        let _session = Session::start().unwrap();
        for (rate, channels) in [(44_100, 2), (48_000, 2), (22_050, 1)] {
            let path = wav(rate, channels);
            let mut song = Song::open(&path).unwrap();
            for start in [0, 48_000, 12_345, 0] {
                song.seek(start).unwrap();
                let mut out = vec![[0.0; 2]; 80_000];
                let mut count = 0;
                for block in out.chunks_mut(999) {
                    count += song.read(block).unwrap() as i64;
                }
                assert!((count - (72_000 - start)).abs() < 40, "{rate} {channels} from {start}: {count}");
                for (i, v) in out[..count as usize - 40].iter().enumerate() {
                    let expected = wave((i as i64 + start) as f64 / 48_000.0);
                    let right = if channels == 2 { expected / 2.0 } else { expected };
                    let same = (v[0] - expected).abs() < 0.02 && (v[1] - right).abs() < 0.02;
                    assert!(same, "{rate} {channels} from {start}, {i}: {v:?} instead of {expected}");
                }
            }
            drop(song);
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn a_file_that_is_not_a_song_is_a_clear_error() {
        let _session = Session::start().unwrap();
        let error = Song::open(Path::new("missing.mp3")).err().unwrap();
        assert!(matches!(&error, Error::Unsupported(m) if m.contains("music")), "{error}");
    }
}
