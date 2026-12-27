//! Keeps a recording readable while it is being written, and its index out of memory.
//!
//! Every two seconds of recording are a *fragment*: a small index (`moof`) and its data (`mdat`), as in streaming.
//! The room for the small index is left empty at first. It is filled only when the data is safely on the disk, so what
//! it describes always exists, even after a power cut.
//!
//! ```text
//! while recording   ftyp  free  moov(no samples)  moof mdat  moof mdat  free mdat...
//! complete          ftyp  free  mdat(everything up to here)                     moov(all samples)
//! ```
//!
//! [`seal`] turns the first form into the second, which is an ordinary MP4. It works only from the file, so a normal
//! end and the rescue after a crash are the same thing.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::thread::{self, JoinHandle};

use clip_core::{Error, Result, Ticks, TrackInfo};

use super::boxes::{aac_description, movie_header, mp4_box, push_run, trak, Bytes, Chunk, Media, SampleTable};
use super::boxes::{TrackIndex, MOVIE_HEADER_SIZE};
use super::reader::{child, children, damaged, read_track, Field};
use super::{track_name, write_at, Shift, AAC_FRAME, VIDEO_TIMESCALE};

/// Length of a fragment, in the time scale of the video. A crash loses about this much.
pub const LENGTH: u64 = 2 * VIDEO_TIMESCALE as u64;
/// Reserved near the start of the file. In the end it becomes the header of the only `mdat`.
pub const PLACEHOLDER: &[u8; 16] = b"\0\0\0\x10free\0\0\0\0\0\0\0\0";

/// When the first picture is decoded. Fragments cannot say a negative time, and the sound starts a little before.
pub const VIDEO_BASE: u64 = VIDEO_TIMESCALE as u64 / 10;

/// The same moment for an audio track that starts `origin` samples from the first picture.
pub fn audio_base(origin: i64, rate: u32) -> u64 {
    (i64::from(rate) / 10 + origin).max(0) as u64
}

/// The opposite. Recordings made before these bases existed start all tracks at 0.
fn audio_origin(base: u64, video_base: u64, rate: u32) -> i64 {
    let zero = if video_base == 0 { 0 } else { i64::from(rate) / 10 };
    // A damaged file can say anything.
    i64::try_from(base).map_or(0, |base| base.saturating_sub(zero)).clamp(-2 * AAC_FRAME, 0)
}

const KEYFRAME: u32 = 0x0200_0000;
const NOT_KEYFRAME: u32 = 0x0101_0000;
/// Size of a `moof` with no tracks, and what each track adds to it.
const HEADER: usize = 24;
const TRACK_HEADER: usize = 8 + 28 + 20;
const RUN_HEADER: usize = 20;
/// An index larger than this is not one of ours.
const MAX_MOOF: u64 = 16 << 20;

/// A track of a fragment.
pub struct Part<'a> {
    pub video: bool,
    /// When the first sample is decoded, in the time scale of the track.
    pub base: u64,
    pub samples: &'a SampleTable,
}

/// Room to leave for the index of a fragment. When a fragment does not fit, it is closed earlier.
pub fn room(tracks: &[TrackInfo]) -> usize {
    let per_track = tracks.iter().map(|t| match t {
        TrackInfo::Video { fps, .. } => (*fps as usize).clamp(30, 1000) * 16 * 3 + RUN_HEADER * 40,
        TrackInfo::Audio { sample_rate, .. } => (*sample_rate as usize / AAC_FRAME as usize + 1) * 4 * 4 + 160,
    });
    let bytes = HEADER + per_track.map(|n| n + TRACK_HEADER).sum::<usize>() + 64;
    bytes.next_multiple_of(1024)
}

/// Bytes that a track with these samples takes in a `moof`.
pub fn track_size(video: bool, runs: usize, samples: usize) -> usize {
    TRACK_HEADER + RUN_HEADER * runs + samples * if video { 16 } else { 4 }
}

pub fn header_size() -> usize {
    HEADER
}

/// The index of a fragment. Offsets in the file count from `at`.
fn moof(number: u32, at: u64, parts: &[Part]) -> Vec<u8> {
    let mut mfhd = Bytes(vec![0; 4]);
    mfhd.u32(number);
    let mut body = mp4_box(b"mfhd", &mfhd.0);
    for (i, p) in parts.iter().enumerate().filter(|(_, p)| !p.samples.sizes.is_empty()) {
        body.extend(traf(i as u32 + 1, at, p));
    }
    mp4_box(b"moof", &body)
}

fn traf(id: u32, at: u64, part: &Part) -> Vec<u8> {
    let s = part.samples;
    // The start of the offsets, the duration of a sample and its flags.
    let mut tfhd = Bytes(Vec::with_capacity(28));
    tfhd.u32(0x01 | if part.video { 0 } else { 0x08 | 0x20 });
    tfhd.u32(id);
    tfhd.u64(at);
    if !part.video {
        tfhd.u32(AAC_FRAME as u32);
        tfhd.u32(KEYFRAME);
    }
    let mut tfdt = Bytes(vec![1, 0, 0, 0]);
    tfdt.u64(part.base);

    let mut body = mp4_box(b"tfhd", &tfhd.0);
    body.extend(mp4_box(b"tfdt", &tfdt.0));
    let mut durations = s.durations.iter().flat_map(|(n, d)| std::iter::repeat_n(*d, *n as usize));
    let mut offsets = s.offsets.iter().flat_map(|(n, o)| std::iter::repeat_n(*o, *n as usize));
    let mut keyframes = s.keyframes.iter().peekable();
    let mut sizes = s.sizes.iter().zip(1..);
    for chunk in &s.chunks {
        let mut trun = Bytes(Vec::new());
        // Version 1 allows a negative difference between display and decoding time.
        trun.u32(if part.video { 1 << 24 | 0xF01 } else { 0x201 });
        trun.u32(chunk.samples);
        // Negative for a picture whose data is in the fragment before.
        trun.u32((chunk.offset as i64 - at as i64) as i32 as u32);
        for (size, number) in sizes.by_ref().take(chunk.samples as usize) {
            if part.video {
                trun.u32(durations.next().unwrap_or(0));
                trun.u32(*size);
                trun.u32(if keyframes.next_if_eq(&&number).is_some() { KEYFRAME } else { NOT_KEYFRAME });
                trun.u32(offsets.next().unwrap_or(0) as u32);
            } else {
                trun.u32(*size);
            }
        }
        body.extend(mp4_box(b"trun", &trun.0));
    }
    mp4_box(b"traf", &body)
}

/// Fills the space before the data of a fragment, up to and including the size of its `mdat`.
fn head(number: u32, at: u64, room: usize, end: u64, parts: &[Part]) -> Result<Vec<u8>> {
    let mut out = moof(number, at, parts);
    let left = room.checked_sub(out.len()).filter(|n| *n >= 8);
    let data = u32::try_from(end - at - room as u64);
    let (Some(left), Ok(data)) = (left, data) else {
        return Err(Error::Other("a fragment of the recording is too large".into()));
    };
    out.extend((left as u32).to_be_bytes());
    out.extend(b"free");
    out.resize(room, 0);
    out.extend(data.to_be_bytes());
    Ok(out)
}

/// What starts a fragment whose index is not known yet. A `mdat` of size 0 goes on to the end of the file.
pub fn empty_head(room: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(room + 8);
    out.extend((room as u32).to_be_bytes());
    out.extend(b"free");
    out.resize(room + 4, 0);
    out.extend(b"mdat");
    out
}

type Head = (u64, Vec<u8>);

/// Writes the index of the fragments from its own thread, after the disk has confirmed their data. Waiting for the
/// disk can take long, and the capture must not wait with it.
pub struct Closer {
    room: usize,
    number: u32,
    tx: Sender<Head>,
    thread: JoinHandle<Vec<Head>>,
}

impl Closer {
    pub fn start(path: &Path, room: usize) -> io::Result<Self> {
        // Another handle, so that each has its own position in the file.
        let mut file = OpenOptions::new().write(true).open(path)?;
        let (tx, rx) = channel::<Head>();
        let work = move || {
            let mut failed = Vec::new();
            while let Ok(first) = rx.recv() {
                // One wait is enough for all those that arrived during the last one.
                let heads: Vec<Head> = std::iter::once(first).chain(rx.try_iter()).collect();
                // If the disk cannot confirm, the index is still useful unless the power goes.
                let _ = file.sync_data();
                failed.extend(heads.into_iter().filter(|(at, head)| write_at(&mut file, *at, head).is_err()));
            }
            failed
        };
        let thread = thread::Builder::new().name("recording index".into()).stack_size(128 << 10).spawn(work)?;
        Ok(Self { room, number: 0, tx, thread })
    }

    /// The fragment that starts at `at` and ends at `end` is complete, and its data is no longer in our buffers.
    pub fn close(&mut self, at: u64, end: u64, parts: &[Part]) -> Result<()> {
        self.number += 1;
        let head = head(self.number, at, self.room, end, parts)?;
        self.tx.send((at, head)).map_err(|_| Error::Io("the thread of the recording index stopped".into()))
    }

    /// Waits until all is written. `file` is for what could not be written before.
    pub fn finish(self, file: &mut File) -> Result<()> {
        drop(self.tx);
        let failed = self.thread.join().map_err(|_| Error::Other("the thread of the recording index failed".into()))?;
        for (at, head) in failed {
            write_at(file, at, &head)?;
        }
        Ok(())
    }
}

/// What a file of the first form contains.
struct Layout {
    /// Where the placeholder is.
    placeholder: u64,
    /// Content of the `moov` without samples.
    moov: Vec<u8>,
    /// Start and size of the content of each `moof` that has all its data, and where that data ends.
    fragments: Vec<(u64, u64, u64)>,
}

fn read_at(file: &mut File, at: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut data = vec![0; len as usize];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut data)?;
    Ok(data)
}

/// Reads the structure of a recording. `None` if the file is something else.
fn layout(file: &mut File) -> io::Result<Option<Layout>> {
    let len = file.metadata()?.len();
    // Name of a box, start of its content, its end.
    let mut next = |at: u64| -> io::Result<Option<([u8; 4], u64, u64)>> {
        if at + 8 > len {
            return Ok(None);
        }
        let head = read_at(file, at, 8)?;
        let size = u64::from(Field(&head).u32(0).unwrap_or(0));
        let tag = [head[4], head[5], head[6], head[7]];
        // Smaller than its own header, or cut short: the data after the last complete fragment.
        Ok((size >= 8 && at + size <= len).then_some((tag, at + 8, at + size)))
    };

    let Some((_, _, placeholder)) = next(0)?.filter(|b| b.0 == *b"ftyp") else {
        return Ok(None);
    };
    let Some((_, _, after)) = next(placeholder)?.filter(|b| b.0 == *b"free" && b.2 - b.1 == 8) else {
        return Ok(None);
    };
    let Some((_, moov, moov_end)) = next(after)?.filter(|b| b.0 == *b"moov" && b.2 - b.1 < MAX_MOOF) else {
        return Ok(None);
    };

    let mut fragments = Vec::new();
    let mut at = moov_end;
    while let Some((_, from, to)) = next(at)?.filter(|b| b.0 == *b"moof" && b.2 - b.1 < MAX_MOOF) {
        let Some((_, _, data)) = next(to)?.filter(|b| b.0 == *b"free") else {
            break;
        };
        let Some((_, _, end)) = next(data)?.filter(|b| b.0 == *b"mdat") else {
            break;
        };
        fragments.push((from, to - from, end));
        at = end;
    }
    let moov = read_at(file, moov, moov_end - moov)?;
    Ok(child(&moov, b"mvex").is_some().then_some(Layout { placeholder, moov, fragments }))
}

/// Adds the samples that a fragment has for a track.
fn add_samples(table: &mut SampleTable, moof: &[u8], id: u32, end: u64) -> Option<()> {
    for traf in children(moof).filter(|b| b.0 == *b"traf").map(|b| b.1) {
        let tfhd = Field(child(traf, b"tfhd")?);
        if tfhd.u32(4)? != id {
            continue;
        }
        let at = tfhd.u64(8)? as i64;
        for run in children(traf).filter(|b| b.0 == *b"trun").map(|b| Field(b.1)) {
            let video = run.u32(0)? & 0xF00 == 0xF00;
            let offset = u64::try_from(at + i64::from(run.u32(8)? as i32)).ok()?;
            let count = run.u32(4)?;
            let mut data = offset;
            for i in 0..count as usize {
                let size = if video {
                    let e = 12 + 16 * i;
                    push_run(&mut table.durations, run.u32(e)?);
                    push_run(&mut table.offsets, run.u32(e + 12)? as i32);
                    if run.u32(e + 8)? == KEYFRAME {
                        table.keyframes.push(table.sizes.len() as u32 + 1);
                    }
                    run.u32(e + 4)?
                } else {
                    push_run(&mut table.durations, AAC_FRAME as u32);
                    run.u32(12 + 4 * i)?
                };
                table.sizes.push(size);
                data += u64::from(size);
            }
            if data > end {
                return None;
            }
            table.chunks.push(Chunk { offset, samples: count });
        }
    }
    Some(())
}

/// When the first sample of a track is decoded, if the fragment has any.
fn base_time(moof: &[u8], id: u32) -> Option<u64> {
    let trafs = children(moof).filter(|b| b.0 == *b"traf").map(|b| b.1);
    let mut own = trafs.filter(|t| child(t, b"tfhd").and_then(|b| Field(b).u32(4)) == Some(id));
    Field(child(own.next()?, b"tfdt")?).u64(4)
}

/// Turns a recording into an ordinary MP4. Players skip `hidden` at the start.
///
/// `false` if the file is not a recording in the first form. On error the file can still be recovered later.
pub fn seal(file: &mut File, hidden: Ticks) -> Result<bool> {
    let Some(mut layout) = layout(file)? else {
        return Ok(false);
    };
    let mut give_up = 1 << 20;
    loop {
        let Some((_, _, end)) = layout.fragments.last().copied() else {
            return Err(Error::NothingToSave);
        };
        // What follows was never completed.
        file.set_len(end)?;
        match write_index(file, &layout, end, hidden) {
            Ok(()) => {
                file.sync_data()?;
                // One small write makes the file complete. Until then it is still in the first form.
                write_at(file, layout.placeholder, &mdat_header(end - layout.placeholder))?;
                return Ok(true);
            }
            // The disk is full: gives up the last moments to make room for the index.
            Err(Error::Io(_)) if layout.fragments.len() > 1 && give_up < 1 << 40 => {
                let first = layout.fragments[0];
                layout.fragments.retain(|f| f.2 + give_up <= end);
                if layout.fragments.is_empty() {
                    layout.fragments.push(first);
                }
                give_up *= 2;
            }
            Err(e) => {
                let _ = file.set_len(end);
                return Err(e);
            }
        }
    }
}

/// 16 bytes. With more than 4 GB it needs all of them.
pub fn mdat_header(size: u64) -> [u8; 16] {
    let mut out = *b"\0\0\0\x08free\0\0\0\0mdat";
    match u32::try_from(size - 8) {
        Ok(size) => out[8..12].copy_from_slice(&size.to_be_bytes()),
        Err(_) => {
            out[..8].copy_from_slice(b"\0\0\0\x01mdat");
            out[8..].copy_from_slice(&size.to_be_bytes());
        }
    }
    out
}

/// Writes the complete `moov` at `end`. The samples of one track at a time are in memory.
fn write_index(file: &mut File, layout: &Layout, end: u64, hidden: Ticks) -> Result<()> {
    let start = MOVIE_HEADER_SIZE as u64 + 8;
    let mut size = start;
    let mut duration = 0;
    let mut id = 0;
    let mut first_audio = true;
    let traks: Vec<(&[u8], TrackInfo)> = children(&layout.moov)
        .filter(|b| b.0 == *b"trak")
        .map(|b| Some((b.1, read_track(b.1, 1)?.0)))
        .collect::<Option<_>>()
        .ok_or_else(damaged)?;

    let mut bases: Vec<Option<u64>> = vec![None; traks.len()];
    for (at, len, _) in layout.fragments.iter().take_while(|f| f.2 <= end) {
        let moof = read_at(file, *at, *len)?;
        for (id, base) in (1..).zip(&mut bases).filter(|(_, base)| base.is_none()) {
            *base = base_time(&moof, id);
        }
        if bases.iter().all(Option::is_some) {
            break;
        }
    }
    let is_video = |t: &TrackInfo| matches!(t, TrackInfo::Video { .. });
    let video_base = traks.iter().zip(&bases).find(|(t, _)| is_video(&t.1)).and_then(|(_, b)| *b).unwrap_or(0);
    let origin = |info: &TrackInfo, base: Option<u64>| match info {
        TrackInfo::Audio { sample_rate, .. } => Some((audio_origin(base?, video_base, *sample_rate), *sample_rate)),
        TrackInfo::Video { .. } => None,
    };
    let shift = Shift::new(traks.iter().zip(&bases).find_map(|(t, base)| origin(&t.1, *base)), hidden);

    for ((number, (trak_box, info)), base) in (1..).zip(&traks).zip(&bases) {
        let mut samples = SampleTable::default();
        for (at, len, data_end) in layout.fragments.iter().take_while(|f| f.2 <= end) {
            let moof = read_at(file, *at, *len)?;
            add_samples(&mut samples, &moof, number, *data_end).ok_or_else(damaged)?;
        }
        if samples.sizes.is_empty() {
            continue;
        }
        let index = match info {
            TrackInfo::Video { width, height, .. } => TrackIndex {
                media: Media::Video { width: *width, height: *height },
                timescale: VIDEO_TIMESCALE,
                description: video_description(trak_box).ok_or_else(damaged)?,
                start: samples.offsets.first().map_or(0, |(_, o)| (*o).max(0) as u64),
                hidden: shift.video_hidden(),
                samples: {
                    samples.extend_first(shift.first_picture);
                    &samples
                },
            },
            TrackInfo::Audio { track, sample_rate, channels, header } => TrackIndex {
                media: Media::Audio { name: track_name(*track), enabled: std::mem::take(&mut first_audio) },
                timescale: *sample_rate,
                description: aac_description(header, *sample_rate, *channels, samples.bitrate(*sample_rate)),
                start: 0,
                hidden: shift.audio_hidden(origin(info, *base).map_or(0, |o| o.0), *sample_rate),
                samples: &samples,
            },
        };
        id += 1;
        duration = duration.max(index.movie_time());
        for part in trak(id, &index) {
            write_at(file, end + size, &part)?;
            size += part.len() as u64;
        }
    }
    let size = u32::try_from(size).map_err(|_| damaged())?;
    let mut first = size.to_be_bytes().to_vec();
    first.extend(b"moov");
    first.extend(movie_header(id, duration));
    Ok(write_at(file, end, &first)?)
}

/// The whole `stsd` box of a track.
fn video_description(trak: &[u8]) -> Option<Vec<u8>> {
    let stbl = child(child(child(trak, b"mdia")?, b"minf")?, b"stbl")?;
    Some(mp4_box(b"stsd", child(stbl, b"stsd")?))
}
