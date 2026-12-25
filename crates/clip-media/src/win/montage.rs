//! The montage of the editor, with the decoders and the encoders of Windows.

use std::path::Path;

use clip_core::{Packet, Result, Ticks, TrackInfo, TICKS_PER_SEC};
use clip_shared::{EditJob, TrackVolume};
use clip_storage::Mp4Reader;
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFVideoFormat_NV12};

use super::audio::{to_ticks, Mixer, Stereo};
use super::encode::{encode_sound, open_writer};
use super::letters;
use super::music::Song;
use super::transform::{bytes, sample};
use super::video::{set_hd_colors, video_type, Picture as Decoded, VideoDecoder};
use super::{explain, gpu, Session};
use crate::edit::picture::Nv12;
use crate::edit::render::{Pictures, Renderer};
use crate::edit::sound::{Input, Resampler, Sound, Source, RATE};
use crate::edit::{Montage, Placement};
use crate::export::{audio_tracks, gains, only_mix};
use crate::plan::Picture;

/// Beyond this it is faster to jump than to decode everything in between.
const JUMP: Ticks = 2 * TICKS_PER_SEC;

struct ClipPictures {
    decoder: VideoDecoder,
    half_frame: Ticks,
    picture: Nv12,
    /// Time of `picture`, and the last time that was asked for.
    shown: Option<(Ticks, Ticks)>,
    /// Decoded, but it comes later.
    waiting: Option<Decoded>,
}

impl ClipPictures {
    fn open(source: &Path, place: &Placement, gpu: Option<&IMFDXGIDeviceManager>) -> Result<Self> {
        let mut decoder = VideoDecoder::open(Mp4Reader::open(source)?, gpu, MFVideoFormat_NV12, place.size)?;
        decoder.crop(place.crop);
        Ok(Self {
            half_frame: TICKS_PER_SEC / i64::from(decoder.fps().max(1)) / 2,
            decoder,
            picture: Nv12::new(place.size.0 as usize, place.size.1 as usize),
            shown: None,
            waiting: None,
        })
    }

    fn take(&mut self, decoded: &Decoded) -> Result<()> {
        let scaled = self.decoder.scale(decoded)?;
        let copied = bytes(&scaled, |b| {
            let same = b.len() == self.picture.data.len();
            if same {
                self.picture.data.copy_from_slice(b);
            }
            same
        });
        if copied.map_err(explain("reading a picture"))? {
            Ok(())
        } else {
            Err(clip_core::Error::Unsupported("a picture has an unknown layout".into()))
        }
    }
}

impl Pictures for ClipPictures {
    fn at(&mut self, t: Ticks) -> Result<&Nv12> {
        let near = self.shown.is_some_and(|(_, asked)| (asked..asked + JUMP).contains(&t));
        let mut due = None;
        if near {
            loop {
                if self.waiting.is_none() {
                    self.waiting = self.decoder.next()?;
                }
                match self.waiting.take() {
                    Some(p) if p.pts <= t + self.half_frame => due = Some(p),
                    other => {
                        self.waiting = other;
                        break;
                    }
                }
            }
        } else {
            self.waiting = None;
            self.decoder.seek(t)?;
            due = self.decoder.picture_at(t)?;
        }
        let mut pts = self.shown.map_or(t, |(pts, _)| pts);
        if let Some(p) = due {
            self.take(&p)?;
            pts = p.pts;
        }
        self.shown = Some((pts, t));
        Ok(&self.picture)
    }
}

/// The pictures of a montage at this size. Media Foundation must stay on as long as it lives: see `Session`.
pub fn renderer<'a>(
    montage: &Montage<'a>,
    size: (u32, u32),
    gpu: Option<&IMFDXGIDeviceManager>,
) -> Result<Renderer<'a>> {
    let (job, gpu) = (montage.job, gpu.cloned());
    let open = move |piece: usize, place: &Placement| {
        let pictures = ClipPictures::open(&job.pieces[piece].source, place, gpu.as_ref())?;
        Ok(Box::new(pictures) as Box<dyn Pictures + 'a>)
    };
    Renderer::new(job, montage.timeline.clone(), &montage.sizes(), size, &letters::write, Box::new(open))
}

/// The sound of a clip, at our rate.
struct ClipSound {
    mixer: Mixer,
    resampler: Option<Resampler>,
}

impl ClipSound {
    fn open(source: &Path, volumes: &[TrackVolume]) -> Result<Self> {
        let tracks = audio_tracks(&Mp4Reader::open(source)?).len();
        let mixer = Mixer::open(source, &gains(volumes, tracks).unwrap_or_else(|| only_mix(tracks)))?;
        Ok(Self { resampler: (mixer.rate != RATE).then(|| Resampler::new(mixer.rate)), mixer })
    }
}

impl Source for ClipSound {
    fn seek(&mut self, at: i64) -> Result<()> {
        if let Some(r) = &mut self.resampler {
            r.clear();
        }
        self.mixer.seek(to_ticks(at, RATE))
    }

    /// After the end it is silent.
    fn read(&mut self, out: &mut [Stereo]) -> Result<usize> {
        let Some(resampler) = &mut self.resampler else {
            self.mixer.read(out)?;
            return Ok(out.len());
        };
        let mut done = 0;
        loop {
            done += resampler.pull(&mut out[done..]);
            if done == out.len() {
                return Ok(done);
            }
            let mut block = [[0.0; 2]; 1024];
            self.mixer.read(&mut block)?;
            resampler.push(&block);
        }
    }
}

/// The sound of a montage. Media Foundation must stay on as long as it lives: see `Session`.
pub fn sound<'a>(montage: &Montage<'a>) -> Result<Sound<'a>> {
    let job: &'a EditJob = montage.job;
    let open = move |input| -> Result<Box<dyn Source + 'a>> {
        Ok(match input {
            Input::Piece(i) => Box::new(ClipSound::open(&job.pieces[i].source, &job.pieces[i].volumes)?),
            Input::Music => {
                let music = job.music.as_ref().ok_or_else(|| clip_core::Error::Other("no music".into()))?;
                Box::new(Song::open(&music.path)?)
            }
        })
    };
    Sound::new(montage.timeline.clone(), job.music.as_ref(), Box::new(open))
}

/// The sound of a montage, compressed. It begins `hidden` before time zero.
pub fn montage_sound(montage: &Montage, hidden: Ticks, kbps: u32) -> Result<(TrackInfo, Vec<Packet>)> {
    let _session = Session::start().map_err(explain("starting Media Foundation"))?;
    let mut sound = sound(montage)?;
    sound.seek(-hidden)?;
    encode_sound(RATE, montage.timeline.length, hidden, kbps, &mut |out| sound.read(out))
}

/// Writes an MP4 with only the pictures of a montage, in H.264.
pub fn encode_montage(
    montage: &Montage,
    target: Picture,
    kbps: u32,
    out: &Path,
    progress: &mut dyn FnMut(Ticks),
) -> Result<()> {
    let _session = Session::start().map_err(explain("starting Media Foundation"))?;
    let on_gpu = gpu()
        .map_err(explain("opening the graphics card"))
        .and_then(|gpu| encode_on(Some(&gpu), montage, target, kbps, out, progress));
    on_gpu.or_else(|e| {
        eprintln!("without the graphics card, because of: {e}");
        encode_on(None, montage, target, kbps, out, progress)
    })
}

fn encode_on(
    gpu: Option<&IMFDXGIDeviceManager>,
    montage: &Montage,
    target: Picture,
    kbps: u32,
    out: &Path,
    progress: &mut dyn FnMut(Ticks),
) -> Result<()> {
    let size = (target.width, target.height);
    let mut renderer = renderer(montage, size, gpu)?;
    let open = || {
        let input = video_type(&MFVideoFormat_NV12, size, target.fps)?;
        set_hd_colors(&input)?;
        // The pictures come from memory, so the encoder does not share the device of the decoder.
        open_writer(out, None, gpu.is_some(), &input, target, kbps)
    };
    let writer = open().map_err(explain("starting the video encoder"))?;
    let fps = i64::from(target.fps);
    let time = |frame: i64| frame * TICKS_PER_SEC / fps;
    let mut frame = 0;
    while time(frame) < renderer.length() {
        let (at, next) = (time(frame), time(frame + 1));
        let picture = renderer.at(at)?;
        // SAFETY: plain calls on live objects.
        sample(&[&picture.data], at, next - at)
            .and_then(|s| unsafe { writer.WriteSample(0, &s) })
            .map_err(explain("encoding the video"))?;
        progress(at);
        frame += 1;
    }
    // SAFETY: plain call on a live object.
    unsafe { writer.Finalize() }.map_err(explain("finishing the video"))
}

#[cfg(test)]
#[path = "../../../clip-storage/examples/synthetic/mod.rs"]
mod synthetic;

#[cfg(test)]
mod tests {
    use clip_core::AudioTrack;
    use clip_shared::{ExportSize, Piece, Shape, Transition, TransitionKind};

    use super::*;

    /// The test clip has a beep at each second. Needs no graphics card, so it also runs on Wine.
    #[test]
    fn the_sound_of_two_pieces_has_its_beeps_in_place() {
        let _session = Session::start().unwrap();
        let path = std::env::temp_dir().join(format!("clip-montage-{}.mp4", std::process::id()));
        let info = synthetic::stream(&[AudioTrack::Mix]);
        let mut w = clip_storage::mp4_writer(&path, &info).unwrap();
        for p in synthetic::Signal::new(0, 1).take_while(|p| p.pts < 5 * TICKS_PER_SEC) {
            w.write(&p).unwrap();
        }
        w.finish().unwrap();
        let piece = |start_ms, end_ms| Piece {
            source: path.clone(),
            start_ms,
            end_ms: Some(end_ms),
            volumes: Vec::new(),
            transition: Transition { kind: TransitionKind::Fade, ms: 500 },
        };
        let job = EditJob {
            pieces: vec![piece(0, 2000), piece(2500, 4500)],
            shape: Shape::Original,
            texts: Vec::new(),
            music: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            size: ExportSize::Original,
            output: "unused.mp4".into(),
            copy: false,
        };
        let montage = Montage::new(&job).unwrap();
        let mut sound = sound(&montage).unwrap();
        let mut out = vec![[0.0; 2]; 48 * 3500];
        out.chunks_mut(1000).for_each(|b| sound.read(b).unwrap());
        let loud: Vec<bool> = out.chunks(48 * 5).map(|c| c.iter().any(|v| v[0].abs() > 0.1)).collect();
        let starts = (10..loud.len()).filter(|&i| loud[i] && !loud[i - 10..i].contains(&true));
        let starts: Vec<i64> = starts.map(|i| i as i64 * 5).collect();
        let _ = std::fs::remove_file(&path);
        assert_eq!(starts.len(), 3, "{starts:?}");
        assert!(starts.iter().zip([1000, 2000, 3000]).all(|(a, b)| (a - b).abs() <= 30), "{starts:?}");
    }

    #[test]
    fn diag_music() {
        let _session = Session::start().unwrap();
        let path = std::env::temp_dir().join(format!("clip-diag-{}.mp4", std::process::id()));
        let info = synthetic::stream(&[AudioTrack::Mix]);
        let mut w = clip_storage::mp4_writer(&path, &info).unwrap();
        for p in synthetic::Signal::new(0, 1).take_while(|p| p.pts < 5 * TICKS_PER_SEC) {
            w.write(&p).unwrap();
        }
        w.finish().unwrap();
        for from in [0_i64, 24_000, 12_000, 40_000] {
            let mut clip = ClipSound::open(&path, &[]).unwrap();
            let mut song = Song::open(&path).unwrap();
            for (name, s) in [("clip", &mut clip as &mut dyn Source), ("song", &mut song)] {
                s.seek(from).unwrap();
                let mut out = vec![[0.0; 2]; 48 * 1500];
                out.chunks_mut(1024).for_each(|b| {
                    s.read(b).unwrap();
                });
                let first = out.iter().position(|v| v[0].abs() > 0.1);
                let last = out.iter().rposition(|v| v[0].abs() > 0.1);
                let peak = out.iter().map(|v| v[0].abs()).fold(0.0, f32::max);
                eprintln!("DIAG {name} from {from}: first {first:?} last {last:?} peak {peak}");
                if let Some(first) = first {
                    let part: Vec<_> = out[first + 1500..].iter().take(60).map(|v| (v[0] * 100.0) as i32).collect();
                    eprintln!("DIAG {part:?}");
                }
            }
        }
        let _ = std::fs::remove_file(&path);
        panic!("diagnostic");
    }
}
