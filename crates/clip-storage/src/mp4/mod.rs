//! Writes an MP4 file as packets arrive.
//!
//! Video frames go straight to the file; audio is grouped into pieces of about one second.
//!
//! The sample tables of a clip stay in memory until the end. Those of a recording, which can last for hours, go to the
//! file every two seconds: see [`fragments`]. This also makes it possible to save it after a crash.
//!
//! The first video keyframe is time zero. Each audio track is a row of frames without holes: a hole of a frame or more
//! is filled with silence, because many players ignore holes in the audio and lose the sync.
//!
//! The frame that sounds at time zero has normally started a little before, up to 21 ms. The file starts there, and shows
//! the first picture for that much longer, so every player keeps sound and picture together. The other audio tracks
//! start at other moments: if needed they get one frame of silence more, and an edit list that skips what is too much.
//!
//! The reserved `free` box before `mdat` is adapted from Rewind (`src/remuxer.rs`, GPL-3.0-only).

mod bits;
mod boxes;
mod codec;
mod fragments;
mod reader;

pub use reader::{Mp4Reader, Sample};

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use clip_core::{
    AudioTrack, ClipWriter, Error, Packet, PacketKind, Result, StreamInfo, Ticks, TrackInfo, TICKS_PER_SEC,
};

use boxes::{aac_description, moov, mp4_box, push_run, video_description, Chunk, Media, SampleTable, TrackIndex};
use codec::VideoHeader;
use fragments::{Closer, Part};

const VIDEO_TIMESCALE: u32 = 90_000;
/// Samples in an AAC-LC frame.
const AAC_FRAME: i64 = 1024;
/// A frame of silence in AAC-LC, the same at every sample rate.
const SILENCE_MONO: &[u8] = &[0x00, 0xC8, 0x00, 0x80, 0x23, 0x80];
const SILENCE_STEREO: &[u8] = &[0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];
/// A longer hole in the audio means wrong times, not silence.
const MAX_GAP_SECS: i64 = 24 * 3600;
const BUFFER: usize = 256 << 10;

/// Writes one MP4 file with one video track and any number of AAC tracks.
///
/// The file has the extra extension `.part` until it is complete.
///
/// If the disk fills up, `write` returns an error. `finish` can still be called: it completes the file with what fits.
/// Dropping the writer removes the file instead. After a crash, [`crate::recover`] completes a recording.
pub struct Mp4Writer {
    path: PathBuf,
    part: PathBuf,
    /// `None` after `finish`.
    out: Option<BufWriter<File>>,
    pos: u64,
    /// Where the header of the data is, in a clip.
    mdat: u64,
    /// Only in a recording, from its first picture on.
    fragment: Option<Fragment>,
    /// Space left for the index of each fragment, or 0 in a clip.
    room: usize,
    /// Space left for the index at the start of the file.
    front: Option<(u64, u64)>,
    tracks: Vec<Track>,
    /// Display time and decoding time of the first keyframe.
    zero: Option<(Ticks, Ticks)>,
    /// What players skip at the start.
    hidden: Ticks,
    failed: Option<Error>,
}

/// The piece of a recording that is being written.
struct Fragment {
    closer: Closer,
    /// Where it starts in the file.
    at: u64,
    /// When it starts, in the time scale of the video.
    began: u64,
}

struct Track {
    /// Samples not described in the file yet.
    samples: SampleTable,
    /// Duration of all the samples before those.
    base: u64,
    media: TrackMedia,
}

enum TrackMedia {
    Video(VideoState),
    Audio(AudioState),
}

struct VideoState {
    header: VideoHeader,
    width: u32,
    height: u32,
    fps: u32,
    /// Decoding time of the last frame, and how long it lasts if no other comes. If that is 0, the frame has ended and
    /// the time is that of the next one.
    last: Option<(u64, u32)>,
    /// Media time of the first frame shown.
    start: u64,
    /// Where the last frame ends in the file.
    end: u64,
}

impl VideoState {
    /// The last frame lasts until `wanted`, when the next one starts. Returns that time, or the nearest possible.
    fn end_last(&mut self, samples: &mut SampleTable, wanted: u64) -> u64 {
        let Some((last, own)) = self.last else {
            return 0;
        };
        if own == 0 {
            // Done already, when the fragment ended.
            return last;
        }
        let duration = u32::try_from(wanted.max(last + 1) - last).unwrap_or(u32::MAX);
        push_run(&mut samples.durations, duration);
        let time = last + u64::from(duration);
        self.last = Some((time, 0));
        time
    }
}

struct AudioState {
    track: AudioTrack,
    config: Vec<u8>,
    sample_rate: u32,
    channels: u8,
    /// Frames not written yet.
    data: Vec<u8>,
    sizes: Vec<u32>,
    /// All frames, written or not.
    frames: i64,
    /// Where the first frame starts, in samples from time zero. Never after it. Known when the first packet arrives.
    origin: Option<i64>,
    /// The first audio track of the file, which is the one that players choose.
    main: bool,
}

fn to_timescale(t: Ticks, scale: u32) -> i64 {
    let v = i128::from(t) * i128::from(scale);
    let half = i128::from(TICKS_PER_SEC / 2);
    (v + half).div_euclid(TICKS_PER_SEC.into()) as i64
}

/// The file starts with the first frame of the main audio track, which is a little before the first picture.
struct Shift {
    /// How much longer the first picture lasts, in the time scale of the video. The rest follows by itself.
    first_picture: u32,
    hidden: Ticks,
}

impl Shift {
    /// `main` is where that track starts, in samples from the first picture, and its sample rate.
    fn new(main: Option<(i64, u32)>, hidden: Ticks) -> Self {
        // With a cut every track skips something, so each one can skip exactly what it must.
        let (origin, rate) = main.filter(|_| hidden == 0).unwrap_or((0, 1));
        let first_picture = rescale(-origin, rate, VIDEO_TIMESCALE).max(0);
        Self { first_picture: u32::try_from(first_picture).unwrap_or(0), hidden }
    }

    fn video_hidden(&self) -> u64 {
        to_timescale(self.hidden, VIDEO_TIMESCALE) as u64
    }

    /// What players skip of an audio track that starts at `origin`, which can be before the file.
    fn audio_hidden(&self, origin: i64, rate: u32) -> u64 {
        let file = rescale(self.first_picture.into(), VIDEO_TIMESCALE, rate);
        (to_timescale(self.hidden, rate) - origin - file).max(0) as u64
    }
}

fn rescale(value: i64, from: u32, to: u32) -> i64 {
    (value * i64::from(to) + i64::from(from) / 2).div_euclid(from.into())
}

impl Mp4Writer {
    /// Fails if `path` exists. `expected` is the likely length of the clip, or 0 for a recording: see
    /// [`crate::mp4_clip_writer`].
    pub fn create(path: &Path, info: &StreamInfo, expected: Ticks) -> Result<Self> {
        if path.exists() {
            return Err(Error::Io(format!("{} already exists", path.display())));
        }
        let mut tracks = info.tracks.iter().map(Track::new).collect::<Result<Vec<_>>>()?;
        let first_audio = tracks.iter_mut().find_map(|t| match &mut t.media {
            TrackMedia::Audio(a) => Some(a),
            TrackMedia::Video(_) => None,
        });
        if let Some(audio) = first_audio {
            audio.main = true;
        }
        if info.video_track().is_none() {
            return Err(Error::Unsupported("a clip without video".into()));
        }
        let mut part = path.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        // The index of a recording is made from the file, so it must be readable.
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&part)?;
        let out = BufWriter::with_capacity(BUFFER, file);
        let mut this = Self {
            path: path.to_owned(),
            part,
            out: Some(out),
            pos: 0,
            mdat: 0,
            fragment: None,
            room: if expected > 0 { 0 } else { fragments::room(&info.tracks) },
            front: None,
            tracks,
            zero: None,
            hidden: 0,
            failed: None,
        };
        this.write_start(index_space(info, expected))?;
        Ok(this)
    }

    /// Players will start `hidden` after the first keyframe. For a cut between two keyframes: the file still needs the
    /// earlier frames, but nobody sees them. Old players that do not know about this start from the keyframe, with
    /// sound and picture still together.
    pub fn hide_start(&mut self, hidden: Ticks) {
        self.hidden = hidden.max(0);
    }

    fn write_start(&mut self, front: u64) -> io::Result<()> {
        self.put(&mp4_box(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41"))?;
        self.mdat = self.pos;
        if self.room > 0 {
            return self.put(fragments::PLACEHOLDER);
        }
        if front > 0 {
            self.front = Some((self.pos, front));
            self.put(&(front as u32).to_be_bytes())?;
            self.put(b"free")?;
            let out = self.out.as_mut().ok_or_else(closed)?;
            io::copy(&mut io::Read::take(io::repeat(0), front - 8), out)?;
            self.pos += front - 8;
        }
        self.mdat = self.pos;
        // If the data passes 4 GB, the first box becomes part of a longer `mdat` header.
        self.put(b"\0\0\0\x08free\0\0\0\0mdat")
    }

    fn put(&mut self, data: &[u8]) -> io::Result<()> {
        let out = self.out.as_mut().ok_or_else(closed)?;
        out.write_all(data)?;
        self.pos += data.len() as u64;
        Ok(())
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        let id = usize::from(packet.track);
        match self.tracks.get(id).map(|t| &t.media) {
            Some(TrackMedia::Video(_)) => self.write_video(id, packet),
            Some(TrackMedia::Audio(_)) => self.write_audio(id, packet),
            None => Err(Error::Other(format!("packet for unknown track {id}"))),
        }
    }

    fn write_video(&mut self, id: usize, packet: &Packet) -> Result<()> {
        let keyframe = packet.kind == PacketKind::Keyframe;
        if self.zero.is_none() && !keyframe {
            return Ok(());
        }
        if self.zero.is_none() && self.room > 0 && !self.start_fragments(id, &packet.data)? {
            return Ok(());
        }
        let (_, dts_zero) = *self.zero.get_or_insert((packet.pts, packet.dts));

        // Times are computed from zero and not summed, so rounding never builds up.
        let wanted = to_timescale(packet.dts - dts_zero, VIDEO_TIMESCALE).max(0) as u64;
        let late = self.fragment.as_ref().is_some_and(|f| wanted >= f.began + fragments::LENGTH);
        if late || !self.has_room() {
            self.next_fragment_at(id, wanted, &packet.data)?;
        }

        let Self { tracks, out, pos, .. } = self;
        let Track { samples, media: TrackMedia::Video(video), .. } = &mut tracks[id] else {
            return Ok(());
        };
        if keyframe && !video.header.is_complete() {
            video.header.add_missing(&packet.data);
        }

        let out = out.as_mut().ok_or_else(closed)?;
        let offset = *pos;
        let size = video.header.sample(&packet.data, |piece| {
            out.write_all(piece)?;
            *pos += piece.len() as u64;
            Ok(())
        })?;
        if size == 0 {
            return Ok(());
        }
        let time = video.end_last(samples, wanted);

        let shown = to_timescale(packet.pts - dts_zero, VIDEO_TIMESCALE);
        let shift = i32::try_from(shown - time as i64).unwrap_or(0);
        if video.last.is_none() {
            video.start = shift.max(0) as u64;
        }
        let own = to_timescale(packet.duration, VIDEO_TIMESCALE);
        let duration = match u32::try_from(own) {
            Ok(d) if d > 0 => d,
            _ => VIDEO_TIMESCALE / video.fps.max(1),
        };
        video.last = Some((time, duration.max(1)));

        push_run(&mut samples.offsets, shift);
        samples.sizes.push(size as u32);
        if keyframe {
            samples.keyframes.push(samples.sizes.len() as u32);
        }
        match samples.chunks.last_mut() {
            Some(c) if video.end == offset => c.samples += 1,
            _ => samples.chunks.push(Chunk { offset, samples: 1 }),
        }
        video.end = offset + size;
        Ok(())
    }

    /// Starts a fragment with the video frame in `data`.
    fn next_fragment_at(&mut self, id: usize, wanted: u64, data: &[u8]) -> Result<()> {
        if let Track { samples, media: TrackMedia::Video(video), .. } = &mut self.tracks[id] {
            // An empty packet does not end the frame before it.
            if video.header.sample(data, |_| Ok(()))? == 0 {
                return Ok(());
            }
            video.end_last(samples, wanted);
        }
        self.next_fragment(wanted)
    }

    /// Writes the start of a recording. `false` if this keyframe cannot be decoded, because its header is missing.
    fn start_fragments(&mut self, id: usize, keyframe: &[u8]) -> Result<bool> {
        if let TrackMedia::Video(video) = &mut self.tracks[id].media {
            video.header.add_missing(keyframe);
            if !video.header.is_complete() {
                return Ok(false);
            }
        }
        let moov = self.index(true)?;
        self.put(&moov)?;
        self.tracks[id].base = fragments::VIDEO_BASE;
        let closer = Closer::start(&self.part, self.room)?;
        self.fragment = Some(Fragment { closer, at: self.pos, began: 0 });
        self.put(&fragments::empty_head(self.room))?;
        Ok(true)
    }

    /// Whether the index of this fragment can describe one more packet.
    fn has_room(&self) -> bool {
        if self.fragment.is_none() {
            return true;
        }
        let used = self.tracks.iter().map(|t| {
            let (video, waiting) = match &t.media {
                TrackMedia::Video(_) => (true, 0),
                TrackMedia::Audio(a) => (false, a.sizes.len()),
            };
            fragments::track_size(video, t.samples.chunks.len() + 1, t.samples.sizes.len() + waiting + 1)
        });
        fragments::header_size() + used.sum::<usize>() + 8 <= self.room
    }

    /// Completes the fragment and starts another one, which begins at `time`.
    fn next_fragment(&mut self, time: u64) -> Result<()> {
        self.end_fragment()?;
        if let Some(f) = &mut self.fragment {
            (f.at, f.began) = (self.pos, time);
        }
        Ok(self.put(&fragments::empty_head(self.room))?)
    }

    fn end_fragment(&mut self) -> Result<()> {
        for id in 0..self.tracks.len() {
            self.flush_audio(id)?;
        }
        self.out.as_mut().ok_or_else(closed)?.flush()?;
        self.describe_fragment(self.pos)
    }

    /// Hands over the sample tables. The data must have left our buffers.
    fn describe_fragment(&mut self, end: u64) -> Result<()> {
        let Some(fragment) = &mut self.fragment else {
            return Ok(());
        };
        // A frame whose duration is not known yet goes with the next fragment.
        let open: Vec<SampleTable> = self.tracks.iter_mut().map(|t| t.samples.split_open()).collect();
        let parts: Vec<Part> = self
            .tracks
            .iter()
            .map(|t| Part { video: matches!(t.media, TrackMedia::Video(_)), base: t.base, samples: &t.samples })
            .collect();
        fragment.closer.close(fragment.at, end, &parts)?;
        for (track, open) in self.tracks.iter_mut().zip(open) {
            track.base += track.samples.duration();
            track.samples = open;
        }
        Ok(())
    }

    fn write_audio(&mut self, id: usize, packet: &Packet) -> Result<()> {
        // Sound before the first image has no place in the clip.
        let Some((zero, _)) = self.zero else {
            return Ok(());
        };
        let main_origin = self.tracks.iter().find_map(|t| match &t.media {
            TrackMedia::Audio(a) if a.main => a.origin,
            _ => None,
        });
        let audio = self.tracks[id].audio();
        let rate = audio.sample_rate;
        let at = to_timescale(packet.pts - zero, rate);
        let origin = match audio.origin {
            Some(origin) => origin,
            None => {
                // The last start of a frame, on the grid of this packet, that is not after time zero.
                let mut origin = -(-at).rem_euclid(AAC_FRAME);
                if !audio.main && main_origin.is_none_or(|main| origin > main) {
                    // This track must have a sound to skip, because it cannot start after the file.
                    origin -= AAC_FRAME;
                }
                if at < origin {
                    return Ok(());
                }
                audio.origin = Some(origin);
                self.tracks[id].base = fragments::audio_base(origin, rate);
                origin
            }
        };
        let audio = self.tracks[id].audio();
        // How far this frame is from the next free place.
        let gap = at - origin - audio.frames * AAC_FRAME;
        if gap <= -AAC_FRAME {
            return Ok(());
        }
        if gap > MAX_GAP_SECS * i64::from(audio.sample_rate) {
            return Err(Error::Other("audio times do not match the video".into()));
        }
        if gap >= AAC_FRAME {
            // After a hole the packets can be anywhere between two frames: the nearest number of frames.
            for _ in 0..(gap + AAC_FRAME / 2) / AAC_FRAME {
                self.push_silence(id)?;
            }
        }
        self.push_aac(id, &packet.data)
    }

    fn push_silence(&mut self, id: usize) -> Result<()> {
        let silence = if self.tracks[id].audio().channels == 1 { SILENCE_MONO } else { SILENCE_STEREO };
        self.push_aac(id, silence)
    }

    fn push_aac(&mut self, id: usize, frame: &[u8]) -> Result<()> {
        let audio = self.tracks[id].audio();
        // Also when the picture stands still and no video arrives.
        let time = (audio.frames * AAC_FRAME + audio.origin.unwrap_or(0)).max(0) as u64 * u64::from(VIDEO_TIMESCALE)
            / u64::from(audio.sample_rate);
        let late = self.fragment.as_ref().is_some_and(|f| time >= f.began + 2 * fragments::LENGTH);
        if late || !self.has_room() {
            self.next_fragment(time)?;
        }
        let audio = self.tracks[id].audio();
        audio.data.extend_from_slice(frame);
        audio.sizes.push(frame.len() as u32);
        audio.frames += 1;
        if audio.sizes.len() as i64 * AAC_FRAME >= i64::from(audio.sample_rate) {
            self.flush_audio(id)?;
        }
        Ok(())
    }

    fn flush_audio(&mut self, id: usize) -> Result<()> {
        let Self { tracks, out, pos, .. } = self;
        let Track { samples, media: TrackMedia::Audio(audio), .. } = &mut tracks[id] else {
            return Ok(());
        };
        if audio.sizes.is_empty() {
            return Ok(());
        }
        let out = out.as_mut().ok_or_else(closed)?;
        out.write_all(&audio.data)?;
        samples.chunks.push(Chunk { offset: *pos, samples: audio.sizes.len() as u32 });
        *pos += audio.data.len() as u64;
        for _ in &audio.sizes {
            push_run(&mut samples.durations, AAC_FRAME as u32);
        }
        samples.sizes.append(&mut audio.sizes);
        audio.data.clear();
        Ok(())
    }

    /// Fills each audio track to the end of the video, and writes what is still in memory.
    fn complete_audio(&mut self) -> Result<()> {
        let video_end = self.tracks.iter().find_map(|t| match &t.media {
            TrackMedia::Video(v) => v.last.map(|(time, d)| time + u64::from(d)),
            TrackMedia::Audio(_) => None,
        });
        let video_end = video_end.unwrap_or(0) as i64;
        for id in 0..self.tracks.len() {
            let TrackMedia::Audio(audio) = &self.tracks[id].media else {
                continue;
            };
            if audio.frames == 0 {
                continue;
            }
            let rate = i64::from(audio.sample_rate);
            let wanted = (video_end * rate / i64::from(VIDEO_TIMESCALE) - audio.origin.unwrap_or(0)) / AAC_FRAME;
            for _ in audio.frames..wanted {
                self.push_silence(id)?;
            }
            self.flush_audio(id)?;
        }
        Ok(())
    }

    /// `fragmented` is for the start of a recording, when no track has samples yet.
    fn index(&self, fragmented: bool) -> Result<Vec<u8>> {
        let mut index = Vec::new();
        let mut first_audio = true;
        let shift = self.shift();
        for track in self.tracks.iter().filter(|t| fragmented || !t.samples.sizes.is_empty()) {
            index.push(match &track.media {
                TrackMedia::Video(v) => {
                    let (tag, config) = v.header.config()?;
                    TrackIndex {
                        media: Media::Video { width: v.width, height: v.height },
                        timescale: VIDEO_TIMESCALE,
                        description: video_description(&tag, &config, v.width, v.height),
                        samples: &track.samples,
                        start: v.start,
                        hidden: shift.video_hidden(),
                    }
                }
                TrackMedia::Audio(a) => {
                    let bitrate = track.samples.bitrate(a.sample_rate);
                    TrackIndex {
                        media: Media::Audio { name: track_name(a.track), enabled: std::mem::take(&mut first_audio) },
                        timescale: a.sample_rate,
                        description: aac_description(&a.config, a.sample_rate, a.channels, bitrate),
                        samples: &track.samples,
                        start: 0,
                        hidden: shift.audio_hidden(a.origin.unwrap_or(0), a.sample_rate),
                    }
                }
            });
        }
        Ok(moov(&index, fragmented))
    }

    fn finish_file(&mut self) -> Result<()> {
        if self.zero.is_none() {
            return Err(Error::NothingToSave);
        }
        let mut failed = self.failed.is_some();
        if !failed {
            failed = self.complete_audio().is_err();
        }
        for track in &mut self.tracks {
            if let TrackMedia::Video(VideoState { last: Some((_, duration @ 1..)), .. }) = track.media {
                push_run(&mut track.samples.durations, duration);
            }
        }
        let mut out = self.out.take().ok_or_else(closed)?;
        failed |= out.flush().is_err();
        // `into_parts` gives the file back without trying to write again.
        let (mut file, _) = out.into_parts();
        let mut end = self.pos;
        if failed {
            end = end.min(file.metadata()?.len());
            self.keep_until(end);
        }

        if let Some(f) = &self.fragment {
            let at = f.at;
            // Without its head, the last fragment does not exist.
            if end > at + self.room as u64 + 8 {
                self.describe_fragment(end)?;
            }
            if let Some(f) = self.fragment.take() {
                f.closer.finish(&mut file)?;
            }
            return match fragments::seal(&mut file, self.hidden)? {
                true => Ok(()),
                false => Err(Error::Io(format!("{} was changed by another program", self.part.display()))),
            };
        }

        self.extend_first_picture();
        let mut index = self.index(false)?;
        let front = self.front.filter(|(_, size)| {
            let len = index.len() as u64;
            len == *size || len + 8 <= *size
        });
        let written = match front {
            Some((at, size)) => {
                let left = size - index.len() as u64;
                if left > 0 {
                    index.extend_from_slice(&(left as u32).to_be_bytes());
                    index.extend_from_slice(b"free");
                }
                write_at(&mut file, at, &index)
            }
            None => write_at(&mut file, end, &index),
        };
        if let (Err(_), None) = (&written, front) {
            // The disk is full: gives up the last moments to make room for the index.
            let need: u64 = self.tracks.iter().map(|t| t.samples.index_size()).sum();
            end = end.saturating_sub(need + (64 << 10));
            self.keep_until(end);
            file.set_len(end)?;
            write_at(&mut file, end, &self.index(false)?)?;
        } else {
            written?;
        }
        write_at(&mut file, self.mdat, &fragments::mdat_header(end - self.mdat))?;
        Ok(())
    }

    fn shift(&self) -> Shift {
        let main = self.tracks.iter().find_map(|t| match &t.media {
            TrackMedia::Audio(a) if !t.samples.sizes.is_empty() => Some((a.origin.unwrap_or(0), a.sample_rate)),
            _ => None,
        });
        Shift::new(main, self.hidden)
    }

    fn extend_first_picture(&mut self) {
        let extra = self.shift().first_picture;
        for track in self.tracks.iter_mut().filter(|t| matches!(t.media, TrackMedia::Video(_))) {
            track.samples.extend_first(extra);
        }
    }

    /// Forgets everything after `end` in the file.
    fn keep_until(&mut self, end: u64) {
        for track in &mut self.tracks {
            track.samples.truncate(end);
        }
    }
}

/// Gives a complete file its final name. Antivirus programs often hold a new file for a moment.
fn rename(part: &Path, path: &Path) -> Result<()> {
    let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
    for attempt in 0..10 {
        if path.exists() {
            break;
        }
        if attempt > 0 {
            thread::sleep(Duration::from_millis(100));
        }
        match fs::rename(part, path) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    // The file is complete: it is worth more than a tidy folder.
    Err(Error::Io(format!("the clip is saved as {}: {last}", part.display())))
}

/// Completes a recording that was interrupted by a crash or a power cut. See [`crate::recover`].
pub fn recover_file(part: &Path) -> Result<PathBuf> {
    let name = part.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".part"));
    let Some(name) = name else {
        return Err(Error::Other(format!("{} is not a partial recording", part.display())));
    };
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    // Fails if a program is still writing it.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    let mut file = options.open(part)?;
    let sealed = fragments::seal(&mut file, 0);
    drop(file);
    match sealed {
        Ok(true) => {}
        // Complete already: only the name is missing. Any other file is not touched.
        Ok(false) => drop(Mp4Reader::open(part)?),
        Err(Error::NothingToSave) => {
            // Interrupted in the first two seconds.
            fs::remove_file(part)?;
            return Err(Error::NothingToSave);
        }
        Err(e) => return Err(e),
    }
    let path = free_name(&part.with_file_name(name));
    rename(part, &path)?;
    Ok(path)
}

/// `path`, or the same with a number if that name is taken.
fn free_name(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    let numbered = (2..).map(|n| path.with_file_name(format!("{stem} ({n}).{extension}")));
    std::iter::once(path.to_owned()).chain(numbered).find(|p| !p.exists()).unwrap_or_default()
}

fn closed() -> io::Error {
    io::ErrorKind::NotConnected.into()
}

fn write_at(file: &mut File, at: u64, data: &[u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(at))?;
    file.write_all(data)
}

/// Room for the index of a clip of this length, or 0 when it is unknown.
pub fn index_space(info: &StreamInfo, expected: Ticks) -> u64 {
    if expected <= 0 {
        return 0;
    }
    // A clip starts at the keyframe before the requested time.
    let secs = (expected / TICKS_PER_SEC) as u64 + 10;
    let per_sec: u64 = info
        .tracks
        .iter()
        .map(|t| match t {
            // Size and duration of each frame, and its offset with B-frames; about ten chunks.
            TrackInfo::Video { fps, .. } => u64::from(*fps) * 20 + 200,
            TrackInfo::Audio { sample_rate, .. } => u64::from(*sample_rate) / 1024 * 4 + 24,
        })
        .sum();
    (secs * per_sec + 2048 * info.tracks.len() as u64).min(4 << 20)
}

fn track_name(track: AudioTrack) -> &'static str {
    match track {
        AudioTrack::Mix => "Mix",
        AudioTrack::Game => "Game",
        AudioTrack::Voice => "Voice",
        AudioTrack::Music => "Music",
        AudioTrack::Microphone => "Microphone",
    }
}

impl Track {
    fn new(info: &TrackInfo) -> Result<Self> {
        let media = match info {
            TrackInfo::Video { codec, width, height, fps, header } => {
                if *width == 0 || *height == 0 || *width > 0xFFFF || *height > 0xFFFF {
                    return Err(Error::Unsupported(format!("{width}x{height} video")));
                }
                TrackMedia::Video(VideoState {
                    header: VideoHeader::new(*codec, header),
                    width: *width,
                    height: *height,
                    fps: *fps,
                    last: None,
                    start: 0,
                    end: 0,
                })
            }
            TrackInfo::Audio { track, sample_rate, channels, header } => {
                if !(1..=2).contains(channels) || *sample_rate == 0 {
                    return Err(Error::Unsupported(format!("audio with {channels} channels at {sample_rate} Hz")));
                }
                if header.is_empty() || header.len() > 64 {
                    return Err(Error::Other("audio track without a valid AAC header".into()));
                }
                TrackMedia::Audio(AudioState {
                    track: *track,
                    config: header.clone(),
                    sample_rate: *sample_rate,
                    channels: *channels,
                    data: Vec::new(),
                    sizes: Vec::new(),
                    frames: 0,
                    origin: None,
                    main: false,
                })
            }
        };
        Ok(Self { samples: SampleTable::default(), base: 0, media })
    }

    fn audio(&mut self) -> &mut AudioState {
        match &mut self.media {
            TrackMedia::Audio(a) => a,
            TrackMedia::Video(_) => unreachable!("only called for audio tracks"),
        }
    }
}

impl ClipWriter for Mp4Writer {
    fn write(&mut self, packet: &Packet) -> Result<()> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let result = self.write_packet(packet);
        if let Err(e @ Error::Io(_)) = &result {
            self.failed = Some(e.clone());
        }
        result
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        if let Err(e) = self.finish_file() {
            // A recording with something in it can still be recovered later.
            if self.room == 0 || e == Error::NothingToSave {
                let _ = fs::remove_file(&self.part);
            }
            return Err(e);
        }
        rename(&self.part, &self.path)
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Mp4Writer {
    fn drop(&mut self) {
        if let Some(out) = self.out.take() {
            // Windows removes a file only after it is closed.
            let (mut file, _) = out.into_parts();
            if let Some(f) = self.fragment.take() {
                let _ = f.closer.finish(&mut file);
            }
            drop(file);
            let _ = fs::remove_file(&self.part);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clip_core::Codec;

    fn info() -> StreamInfo {
        StreamInfo {
            tracks: vec![
                TrackInfo::Video {
                    codec: Codec::H264,
                    width: 64,
                    height: 64,
                    fps: 60,
                    header: [&[0, 0, 0, 1, 0x67, 66, 0, 30, 5][..], &[0, 0, 0, 1, 0x68, 5]].concat(),
                },
                TrackInfo::Audio { track: AudioTrack::Mix, sample_rate: 48_000, channels: 2, header: vec![0x11, 0x90] },
            ],
        }
    }

    fn frame(i: i64) -> Packet {
        let pts = i * TICKS_PER_SEC / 60;
        let mut data = vec![7; 5000];
        data[..5].copy_from_slice(&[0, 0, 0, 1, 0x41]);
        Packet {
            track: 0,
            kind: if i % 60 == 0 { PacketKind::Keyframe } else { PacketKind::Delta },
            pts,
            dts: pts,
            duration: TICKS_PER_SEC / 60,
            data: data.into(),
        }
    }

    #[test]
    fn a_recording_is_saved_after_a_write_failed() {
        let path = std::env::temp_dir().join(format!("clip-failed-{}.mp4", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut w = Mp4Writer::create(&path, &info(), 1).unwrap();
        // The index must go last.
        w.front = None;
        for i in 0..600 {
            w.write(&frame(i)).unwrap();
            if i % 2 == 0 {
                let p = Packet { track: 1, kind: PacketKind::Audio, data: SILENCE_STEREO.into(), ..frame(i) };
                w.write(&p).unwrap();
            }
        }
        // As if the last part of the data had never reached the disk.
        let out = w.out.as_mut().unwrap();
        out.flush().unwrap();
        out.get_ref().set_len(1_000_000).unwrap();
        w.failed = Some(Error::Io("disk full".into()));
        assert!(w.write(&frame(600)).is_err());
        Box::new(w).finish().unwrap();

        let data = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let find = |tag: &[u8]| data.windows(4).position(|w| w == tag).unwrap();
        let word = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        assert_eq!(find(b"moov"), 1_000_004, "the index follows the data that was saved");
        let frames = word(find(b"stsz") + 12);
        assert!((190..200).contains(&frames), "{frames} frames");
        assert_eq!(word(find(b"stts") + 12), frames);
        assert_eq!(word(find(b"mdat") - 4) as usize, 1_000_000 - (find(b"mdat") - 4));
    }

    #[test]
    fn the_index_of_a_recording_does_not_stay_in_memory() {
        let path = std::env::temp_dir().join(format!("clip-memory-{}.mp4", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut w = Mp4Writer::create(&path, &info(), 0).unwrap();
        for i in 0..6000 {
            // The picture stands still from second 50 to second 90.
            if !(3000..5400).contains(&i) {
                w.write(&frame(i)).unwrap();
            }
            let p = Packet { track: 1, kind: PacketKind::Audio, data: SILENCE_STEREO.into(), ..frame(i) };
            w.write(&p).unwrap();
            for t in &w.tracks {
                assert!(t.samples.sizes.len() < 400, "{} at {i}", t.samples.sizes.len());
            }
        }
        // The disk fails in the middle of a fragment.
        w.failed = Some(Error::Io("disk full".into()));
        Box::new(w).finish().unwrap();
        let mut r = Mp4Reader::open(&path).unwrap();
        let video = r.samples(0).to_vec();
        assert_eq!(video.len(), 3600);
        assert!((video[2999].duration - 2401 * TICKS_PER_SEC / 60).abs() < 1000);
        for i in [0, 1, 2999, 3000, 3599] {
            let sent = frame(if i < 3000 { i } else { i + 2400 });
            let got = r.packet(0, i as usize).unwrap();
            assert_eq!((got.kind, got.data), (sent.kind, sent.data), "{i}");
            assert!((got.pts - sent.pts).abs() < 1000, "{i}");
        }
        drop(r);
        fs::remove_file(&path).unwrap();
    }
}
