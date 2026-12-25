//! Runs one export job.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use clip_core::{AudioTrack, Codec, Error, Packet, Result, Ticks, TrackInfo, TICKS_PER_SEC};
use clip_shared::{ExportJob, ExportSize, TrackVolume};
use clip_storage::{index_space, Mp4Reader};

use crate::edit::{ticks, Montage};
use crate::mux::Mux;
use crate::plan::{picture, video_kbps, Picture};

/// Shorter than this is a mistake, not a clip.
const MIN_LENGTH: Ticks = TICKS_PER_SEC / 10;
/// Sound of a new mix, and of one that has to be small.
pub(crate) const AUDIO_KBPS: u32 = 192;
pub(crate) const SMALL_AUDIO_KBPS: u32 = 96;
pub(crate) const TRIES: u32 = 4;

/// What the window shows about a clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipInfo {
    pub duration: Ticks,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// In the order of the file: the mix first, then the separate tracks.
    pub audio: Vec<AudioTrack>,
}

pub fn clip_info(path: &Path) -> Result<ClipInfo> {
    info_of(&Mp4Reader::open(path)?)
}

pub(crate) fn info_of(reader: &Mp4Reader) -> Result<ClipInfo> {
    let tracks = &reader.info().tracks;
    let audio = tracks.iter().filter_map(|t| match t {
        TrackInfo::Audio { track, .. } => Some(*track),
        TrackInfo::Video { .. } => None,
    });
    let audio = audio.collect();
    tracks
        .iter()
        .find_map(|t| match t {
            TrackInfo::Video { codec, width, height, fps, .. } => Some((*codec, *width, *height, *fps)),
            TrackInfo::Audio { .. } => None,
        })
        .map(|(codec, width, height, fps)| ClipInfo { duration: reader.duration(), codec, width, height, fps, audio })
        .ok_or_else(|| Error::Other("no video in this file".into()))
}

/// Positions of the audio tracks among all tracks.
pub(crate) fn audio_tracks(reader: &Mp4Reader) -> Vec<usize> {
    let tracks = reader.info().tracks.iter().enumerate();
    tracks.filter(|(_, t)| matches!(t, TrackInfo::Audio { .. })).map(|(i, _)| i).collect()
}

/// The part of a clip to keep.
#[derive(Clone, Copy)]
struct Cut<'a> {
    source: &'a Path,
    start: Ticks,
    end: Ticks,
}

impl Cut<'_> {
    fn length(&self) -> Ticks {
        self.end - self.start
    }
}

#[derive(Clone)]
enum Sound {
    /// Every track, as it is.
    All,
    /// The first track only, as it is.
    Mix,
    /// A track made here.
    New(TrackInfo, Arc<[Packet]>),
    None,
}

/// How to make the sound again.
pub(crate) enum Voice<'a> {
    /// Volume of each audio track, or `None` to leave the sound alone.
    Volumes(Option<Vec<f32>>),
    /// The clips of the editor, with their music.
    Montage(&'a Montage<'a>),
}

impl Voice<'_> {
    fn make(&self, cut: Cut, tracks: usize, kbps: u32) -> Result<Sound> {
        // The sound also covers the hidden frames, if the video is copied.
        let hidden = join(cut, None, &Sound::None)?.hidden();
        let (info, packets) = match self {
            Voice::Volumes(Some(gains)) => new_mix(cut, hidden, gains, kbps)?,
            Voice::Volumes(None) => new_mix(cut, hidden, &only_mix(tracks), kbps)?,
            Voice::Montage(m) => m.sound(hidden, kbps)?,
        };
        Ok(Sound::New(info, packets.into()))
    }
}

/// Does the job and returns the size of the file. `progress` gets the percentage. Copying to the clipboard is left to
/// the caller.
pub fn export(job: &ExportJob, progress: &mut dyn FnMut(u8)) -> Result<u64> {
    refuse_existing(&job.output)?;
    let info = info_of(&Mp4Reader::open(&job.source)?)?;
    let voice = Voice::Volumes(gains(&job.volumes, info.audio.len()));
    export_cut(&job.source, (job.start_ms, job.end_ms), job.size, &voice, &job.output, progress)
}

pub(crate) fn refuse_existing(output: &Path) -> Result<()> {
    if output.exists() {
        return Err(Error::Io(format!("{} already exists", output.display())));
    }
    Ok(())
}

pub(crate) fn export_cut(
    source: &Path,
    (start_ms, end_ms): (u64, Option<u64>),
    size: ExportSize,
    voice: &Voice,
    output: &Path,
    progress: &mut dyn FnMut(u8),
) -> Result<u64> {
    let info = info_of(&Mp4Reader::open(source)?)?;
    let cut = Cut { source, start: ticks(start_ms), end: end_ms.map_or(info.duration, ticks).min(info.duration) };
    if cut.length() < MIN_LENGTH {
        return Err(Error::Unsupported("the clip is too short".into()));
    }

    let tracks = info.audio.len();
    let sound = match voice {
        Voice::Volumes(None) => Sound::All,
        voice => voice.make(cut, tracks, AUDIO_KBPS)?,
    };
    let copy = |sound: &Sound| join(cut, None, sound);

    let whole = copy(&sound)?;
    let limit = match size {
        ExportSize::Original => u64::MAX,
        ExportSize::MaxBytes(bytes) => bytes,
        ExportSize::Kbps(kbps) => {
            let other = sound_bytes(cut, &sound)?;
            // Bits in a millisecond are kilobits in a second.
            let video = whole.bytes().saturating_sub(other) * 8 / (cut.length() * 1000 / TICKS_PER_SEC).max(1) as u64;
            if video <= u64::from(kbps) {
                u64::MAX
            } else {
                encode(cut, &info, &sound, kbps, None, output, progress)?;
                return size_of_file(output);
            }
        }
    };
    if whole.bytes() <= limit {
        return finish(whole, cut, output, progress);
    }
    drop(whole);

    // The separate tracks are the first thing to give up: whoever receives a small clip only hears the mix.
    let mut sound = match sound {
        Sound::All if tracks == 0 => Sound::None,
        Sound::All => Sound::Mix,
        other => other,
    };
    let small = copy(&sound)?;
    if small.bytes() <= limit {
        return finish(small, cut, output, progress);
    }
    drop(small);

    if !matches!(sound, Sound::None) && sound_bytes(cut, &sound)? > limit / 8 {
        sound = voice.make(cut, tracks, SMALL_AUDIO_KBPS)?;
    }
    let other = sound_bytes(cut, &sound)?;
    let mut kbps = video_kbps(limit, other, cut.length()).ok_or_else(too_long)?;
    for _ in 0..TRIES {
        match encode(cut, &info, &sound, kbps, Some(limit), output, progress)? {
            Encoded::Done => return size_of_file(output),
            Encoded::TooLarge(bytes) => kbps = lower(kbps, limit, other, bytes),
        }
    }
    Err(too_long())
}

pub(crate) fn too_long() -> Error {
    Error::Unsupported("the clip is too long for this size".into())
}

/// Aims lower by as much as it was over, and a little more. `other` is what is not video.
pub(crate) fn lower(kbps: u32, limit: u64, other: u64, bytes: u64) -> u32 {
    let room = limit.saturating_sub(other) as f64 / bytes.saturating_sub(other).max(1) as f64;
    (f64::from(kbps) * room.min(1.0) * 0.93) as u32
}

pub(crate) fn size_of_file(path: &Path) -> Result<u64> {
    Ok(std::fs::metadata(path)?.len())
}

/// Volume of each audio track of the file, or `None` to leave the sound alone.
pub(crate) fn gains(volumes: &[TrackVolume], tracks: usize) -> Option<Vec<f32>> {
    let percent = |i: usize| volumes.iter().find(|v| usize::from(v.track) == i).map_or(100, |v| v.percent.min(200));
    if tracks == 0 || (0..tracks).all(|i| percent(i) == 100) {
        return None;
    }
    let gain = |i| f32::from(percent(i)) / 100.0;
    if tracks == 1 {
        return Some(vec![gain(0)]);
    }
    // The mix is made again from the separate tracks, so its old version stays out. Its volume counts for all.
    Some((0..tracks).map(|i| if i == 0 { 0.0 } else { gain(0) * gain(i) }).collect())
}

/// Volumes that leave only the mix.
pub(crate) fn only_mix(tracks: usize) -> Vec<f32> {
    (0..tracks).map(|i| if i == 0 { 1.0 } else { 0.0 }).collect()
}

fn join(cut: Cut, video: Option<Mp4Reader>, sound: &Sound) -> Result<Mux> {
    let mut mux = Mux::new(cut.length());
    let source = mux.add_clip(Mp4Reader::open(cut.source)?);
    let audio = audio_tracks_of(&mux, source);
    match video {
        Some(video) => {
            let video = mux.add_clip(video);
            mux.add_new_video(video);
        }
        None => mux.add_video(source, cut.start, cut.end),
    }
    match sound {
        Sound::All => audio.iter().for_each(|t| mux.add_audio(source, *t, cut.start, cut.end)),
        Sound::Mix => audio.iter().take(1).for_each(|t| mux.add_audio(source, *t, cut.start, cut.end)),
        Sound::New(info, packets) => mux.add_new_audio(info.clone(), packets.clone()),
        Sound::None => {}
    }
    Ok(mux)
}

fn audio_tracks_of(mux: &Mux, clip: usize) -> Vec<usize> {
    audio_tracks(mux.clip(clip))
}

/// Bytes of everything but the video.
fn sound_bytes(cut: Cut, sound: &Sound) -> Result<u64> {
    let mux = join(cut, None, sound)?;
    let without = join(cut, None, &Sound::None)?;
    // The index of a video at 60 frames, which is part of the size too.
    let index = index_space(&mux.info(), cut.length());
    let data = mux.bytes().saturating_sub(without.bytes());
    Ok(data + index + 1024)
}

fn finish(mux: Mux, cut: Cut, output: &Path, progress: &mut dyn FnMut(u8)) -> Result<u64> {
    let total = (cut.length() + mux.hidden()).max(1);
    mux.write(output, &mut |at| progress((at * 100 / total).clamp(0, 99) as u8))?;
    size_of_file(output)
}

enum Encoded {
    Done,
    /// Size it would have had.
    TooLarge(u64),
}

/// Encodes the video again and joins it with the sound.
fn encode(
    cut: Cut,
    info: &ClipInfo,
    sound: &Sound,
    kbps: u32,
    limit: Option<u64>,
    output: &Path,
    progress: &mut dyn FnMut(u8),
) -> Result<Encoded> {
    let source = Picture { width: info.width, height: info.height, fps: info.fps };
    let target = picture(source, kbps);
    let temp = TempFile::new();
    encode_video(cut, target, kbps, &temp.0, &mut |at| {
        progress((at * 97 / cut.length()).clamp(0, 97) as u8);
    })?;
    let mux = join(cut, Some(Mp4Reader::open(&temp.0)?), sound)?;
    let bytes = mux.bytes();
    if limit.is_some_and(|l| bytes > l) {
        return Ok(Encoded::TooLarge(bytes));
    }
    mux.write(output, &mut |_| {})?;
    Ok(Encoded::Done)
}

/// Video being encoded. It is in the temporary folder, and not next to the clips, because the window ends this
/// process to cancel: what stays behind is removed by the next export.
pub(crate) struct TempFile(pub std::path::PathBuf);

impl TempFile {
    pub fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        const PREFIX: &str = "clip-export-";
        let dir = std::env::temp_dir();
        let ours = format!("{PREFIX}{}-", std::process::id());
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Another job of this process may be between writing its file and reading it.
            if name.starts_with(PREFIX) && !name.starts_with(&ours) {
                // Windows refuses while another export is using it.
                let _ = std::fs::remove_file(entry.path());
            }
        }
        Self(dir.join(format!("{ours}{}.mp4", COUNT.fetch_add(1, Ordering::Relaxed))))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(windows)]
fn encode_video(cut: Cut, target: Picture, kbps: u32, out: &Path, progress: &mut dyn FnMut(Ticks)) -> Result<()> {
    crate::win::encode_video(cut.source, (cut.start, cut.end), target, kbps, out, progress)
}

#[cfg(not(windows))]
fn encode_video(_: Cut, _: Picture, _: u32, _: &Path, _: &mut dyn FnMut(Ticks)) -> Result<()> {
    Err(Error::Unsupported("encoding needs Windows".into()))
}

/// `gains` has one value for each audio track of the file.
#[cfg(windows)]
fn new_mix(cut: Cut, hidden: Ticks, gains: &[f32], kbps: u32) -> Result<(TrackInfo, Vec<Packet>)> {
    crate::win::encode_mix(cut.source, (cut.start, cut.end), hidden, gains, kbps)
}

#[cfg(not(windows))]
fn new_mix(_: Cut, _: Ticks, _: &[f32], _: u32) -> Result<(TrackInfo, Vec<Packet>)> {
    Err(Error::Unsupported("encoding needs Windows".into()))
}
