//! Builds the index (`moov`) of an MP4 file.
//!
//! Adapted from Rewind (`src/remuxer.rs`, GPL-3.0-only), with 64-bit durations, edit lists and compact sample tables.

use std::time::{SystemTime, UNIX_EPOCH};

/// Unit of the durations shared by all tracks: milliseconds.
pub const MOVIE_TIMESCALE: u32 = 1000;

/// Where the samples of a track are and how long they last. Kept small, because a long recording has many.
#[derive(Default)]
pub struct SampleTable {
    pub sizes: Vec<u32>,
    pub chunks: Vec<Chunk>,
    /// Run lengths: how many samples in a row share a duration.
    pub durations: Vec<(u32, u32)>,
    /// Run lengths of the difference between display and decoding time.
    pub offsets: Vec<(u32, i32)>,
    /// Numbers of the samples that are keyframes, from 1.
    pub keyframes: Vec<u32>,
}

/// Samples of one track that are next to each other in the file.
#[derive(Clone, Copy)]
pub struct Chunk {
    pub offset: u64,
    pub samples: u32,
}

pub fn push_run<T: PartialEq>(runs: &mut Vec<(u32, T)>, value: T) {
    match runs.last_mut() {
        Some((count, last)) if *last == value => *count += 1,
        _ => runs.push((1, value)),
    }
}

fn truncate_runs<T>(runs: &mut Vec<(u32, T)>, mut keep: u32) {
    runs.retain_mut(|(count, _)| {
        *count = (*count).min(keep);
        keep -= *count;
        *count > 0
    });
}

impl SampleTable {
    pub fn duration(&self) -> u64 {
        self.durations.iter().map(|(n, d)| u64::from(*n) * u64::from(*d)).sum()
    }

    /// The first sample lasts longer, and all the others come later.
    pub fn extend_first(&mut self, extra: u32) {
        let Some((count, duration)) = self.durations.first().copied().filter(|_| extra > 0) else {
            return;
        };
        let longer = (1, duration.saturating_add(extra));
        if count == 1 {
            self.durations[0] = longer;
        } else {
            self.durations[0].0 -= 1;
            self.durations.insert(0, longer);
        }
    }

    /// Bits per second, for a track whose time scale is `timescale`.
    pub fn bitrate(&self, timescale: u32) -> u32 {
        let bytes: u64 = self.sizes.iter().map(|s| u64::from(*s)).sum();
        (bytes * 8 * u64::from(timescale) / self.duration().max(1)) as u32
    }

    /// Forgets the samples that do not end before `end` in the file.
    pub fn truncate(&mut self, end: u64) {
        let mut kept = 0_usize;
        self.chunks.retain_mut(|chunk| {
            let mut pos = chunk.offset;
            let first = kept;
            for size in self.sizes.iter().skip(first).take(chunk.samples as usize) {
                pos += u64::from(*size);
                if pos > end {
                    break;
                }
                kept += 1;
            }
            chunk.samples = (kept - first) as u32;
            chunk.samples > 0
        });
        self.sizes.truncate(kept);
        let kept = kept as u32;
        truncate_runs(&mut self.durations, kept);
        truncate_runs(&mut self.offsets, kept);
        self.keyframes.retain(|k| *k <= kept);
    }

    /// Takes away the last sample, if its duration is not known yet.
    pub fn split_open(&mut self) -> Self {
        let known: u32 = self.durations.iter().map(|(n, _)| n).sum();
        let mut open = Self::default();
        if self.sizes.len() as u32 <= known {
            return open;
        }
        if let (Some(size), Some(chunk)) = (self.sizes.pop(), self.chunks.last_mut()) {
            chunk.samples -= 1;
            let before = self.sizes[self.sizes.len() - chunk.samples as usize..].iter();
            let offset = chunk.offset + before.map(|s| u64::from(*s)).sum::<u64>();
            if chunk.samples == 0 {
                self.chunks.pop();
            }
            open.sizes.push(size);
            open.chunks.push(Chunk { offset, samples: 1 });
        }
        if let Some((_, shift)) = self.offsets.last().copied() {
            open.offsets.push((1, shift));
            truncate_runs(&mut self.offsets, known);
        }
        if self.keyframes.last().is_some_and(|k| *k > known) {
            self.keyframes.pop();
            open.keyframes.push(1);
        }
        open
    }

    /// Upper limit for the size of the index of this track.
    pub fn index_size(&self) -> u64 {
        let entries = 4 * self.sizes.len()
            + 20 * self.chunks.len()
            + 8 * (self.durations.len() + self.offsets.len())
            + 4 * self.keyframes.len();
        entries as u64 + 2048
    }
}

pub enum Media<'a> {
    Video { width: u32, height: u32 },
    Audio { name: &'a str, enabled: bool },
}

pub struct TrackIndex<'a> {
    pub media: Media<'a>,
    pub timescale: u32,
    /// Sample description (`stsd`).
    pub description: Vec<u8>,
    pub samples: &'a SampleTable,
    /// Media time shown first, for encoders that reorder frames.
    pub start: u64,
    /// How much more is skipped, because of a cut.
    pub hidden: u64,
}

impl TrackIndex<'_> {
    /// How long players show this track, in [`MOVIE_TIMESCALE`].
    pub fn movie_time(&self) -> u64 {
        self.samples.duration().saturating_sub(self.hidden) * u64::from(MOVIE_TIMESCALE) / u64::from(self.timescale)
    }
}

pub fn mp4_box(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&(8 + payload.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(payload);
    out
}

fn join(tag: &[u8; 4], children: &[&[u8]]) -> Vec<u8> {
    mp4_box(tag, &children.concat())
}

/// The start of a box: its own content and the size of what follows, which is written apart to avoid copying it.
fn open_box(tag: &[u8; 4], children: &[&[u8]], rest: usize) -> Vec<u8> {
    let mut out = join(tag, children);
    let size = (out.len() + rest) as u32;
    out[..4].copy_from_slice(&size.to_be_bytes());
    out
}

pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn zeros(&mut self, n: usize) {
        self.0.resize(self.0.len() + n, 0);
    }
    /// 1.0, 0, 0, 0, 1.0, 0, 0, 0, 1.0: no rotation and no scaling.
    fn matrix(&mut self) {
        for v in [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000] {
            self.u32(v);
        }
    }
}

/// Seconds since 1904, as MP4 counts them.
fn now() -> u64 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    unix + 2_082_844_800
}

/// Version and flags, creation and modification times, `middle`, and the duration. 64-bit only when needed.
fn timed_header(flags: u32, created: u64, middle: &[u32], duration: u64) -> Bytes {
    let mut b = Bytes(Vec::with_capacity(112));
    if let (Ok(created), Ok(duration)) = (u32::try_from(created), u32::try_from(duration)) {
        b.u32(flags);
        b.u32(created);
        b.u32(created);
        middle.iter().for_each(|v| b.u32(*v));
        b.u32(duration);
    } else {
        b.u32(1 << 24 | flags);
        b.u64(created);
        b.u64(created);
        middle.iter().for_each(|v| b.u32(*v));
        b.u64(duration);
    }
    b
}

/// The index of a complete file or, if `fragmented`, of one whose samples are described later.
pub fn moov(tracks: &[TrackIndex], fragmented: bool) -> Vec<u8> {
    let duration = tracks.iter().map(TrackIndex::movie_time).max().unwrap_or(0);
    let mut body = movie_header(tracks.len() as u32, duration);
    for (id, t) in (1..).zip(tracks) {
        trak(id, t).iter().for_each(|part| body.extend_from_slice(part));
    }
    if fragmented {
        let defaults = (1..=tracks.len() as u32).map(|id| {
            let mut trex = Bytes(vec![0; 4]);
            trex.u32(id);
            trex.u32(1);
            trex.zeros(12);
            mp4_box(b"trex", &trex.0)
        });
        body.extend(mp4_box(b"mvex", &defaults.collect::<Vec<_>>().concat()));
    }
    mp4_box(b"moov", &body)
}

pub const MOVIE_HEADER_SIZE: usize = 108;

/// The `mvhd` box. A duration in milliseconds fits 32 bits for 49 days.
pub fn movie_header(tracks: u32, duration: u64) -> Vec<u8> {
    let mut mvhd = timed_header(0, now(), &[MOVIE_TIMESCALE], duration);
    mvhd.u32(0x1_0000);
    mvhd.u16(0x100);
    mvhd.zeros(10);
    mvhd.matrix();
    mvhd.zeros(24);
    mvhd.u32(tracks + 1);
    mp4_box(b"mvhd", &mvhd.0)
}

/// The description of a track, in two parts to write one after the other. The second is large in a long recording.
pub fn trak(id: u32, t: &TrackIndex) -> [Vec<u8>; 2] {
    let (created, movie_duration) = (now(), t.movie_time());
    let (enabled, group, volume, width, height) = match t.media {
        Media::Video { width, height } => (true, 0, 0, width, height),
        // Players choose one audio track of the group: the first, unless the viewer changes it.
        Media::Audio { enabled, .. } => (enabled, 1, 0x100, 0, 0),
    };
    let mut tkhd = timed_header(2 | u32::from(enabled), created, &[id, 0], movie_duration);
    tkhd.zeros(10);
    tkhd.u16(group);
    tkhd.u16(volume);
    tkhd.u16(0);
    tkhd.matrix();
    tkhd.u32(width << 16);
    tkhd.u32(height << 16);

    let edits = if t.start + t.hidden > 0 {
        let mut b = Bytes(vec![1, 0, 0, 0]);
        b.u32(1);
        b.u64(movie_duration);
        b.u64(t.start + t.hidden);
        b.u32(0x1_0000);
        mp4_box(b"edts", &mp4_box(b"elst", &b.0))
    } else {
        Vec::new()
    };

    let mut mdhd = timed_header(0, created, &[t.timescale], t.samples.duration());
    // Language "und" (not specified).
    mdhd.u16(0x55C4);
    mdhd.u16(0);

    let (handler, name, media_header) = match t.media {
        Media::Video { .. } => (b"vide", "Video", mp4_box(b"vmhd", &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])),
        Media::Audio { name, .. } => (b"soun", name, mp4_box(b"smhd", &[0; 8])),
    };
    let mut hdlr = Bytes(vec![0; 8]);
    hdlr.0.extend_from_slice(handler);
    hdlr.zeros(12);
    hdlr.0.extend_from_slice(name.as_bytes());
    hdlr.zeros(1);

    let url = mp4_box(b"url ", &[0, 0, 0, 1]);
    let dref = join(b"dref", &[&[0, 0, 0, 0, 0, 0, 0, 1], &url]);
    let dinf = mp4_box(b"dinf", &dref);
    let stbl = stbl(t);
    let minf = open_box(b"minf", &[&media_header, &dinf], stbl.len());
    let mdia = open_box(b"mdia", &[&mp4_box(b"mdhd", &mdhd.0), &mp4_box(b"hdlr", &hdlr.0), &minf], stbl.len());
    [open_box(b"trak", &[&mp4_box(b"tkhd", &tkhd.0), &edits, &mdia], stbl.len()), stbl]
}

/// A table: version, count, entries.
fn table<T>(tag: &[u8; 4], version: u8, entries: &[T], entry_size: usize, put: impl Fn(&mut Bytes, &T)) -> Vec<u8> {
    let mut b = Bytes(Vec::with_capacity(8 + entries.len() * entry_size));
    b.0.extend_from_slice(&[version, 0, 0, 0]);
    b.u32(entries.len() as u32);
    entries.iter().for_each(|e| put(&mut b, e));
    mp4_box(tag, &b.0)
}

fn stbl(t: &TrackIndex) -> Vec<u8> {
    let s = t.samples;
    let mut body = Vec::with_capacity(s.index_size() as usize);
    body.extend(b"\0\0\0\0stbl");
    body.extend_from_slice(&t.description);
    body.extend(table(b"stts", 0, &s.durations, 8, |b, (n, d)| {
        b.u32(*n);
        b.u32(*d);
    }));
    if s.offsets.iter().any(|(_, o)| *o != 0) {
        // Version 1 allows negative values, which old players do not know.
        let version = u8::from(s.offsets.iter().any(|(_, o)| *o < 0));
        body.extend(table(b"ctts", version, &s.offsets, 8, |b, (n, o)| {
            b.u32(*n);
            b.u32(*o as u32);
        }));
    }
    if matches!(t.media, Media::Video { .. }) {
        body.extend(table(b"stss", 0, &s.keyframes, 4, |b, k| b.u32(*k)));
    }

    // Only the chunks where the number of samples changes.
    let mut groups: Vec<(u32, u32)> = Vec::new();
    for (i, c) in s.chunks.iter().enumerate() {
        if groups.last().is_none_or(|(_, n)| *n != c.samples) {
            groups.push((i as u32 + 1, c.samples));
        }
    }
    body.extend(table(b"stsc", 0, &groups, 12, |b, (first, n)| {
        b.u32(*first);
        b.u32(*n);
        b.u32(1);
    }));

    let mut stsz = Bytes(Vec::with_capacity(12 + 4 * s.sizes.len()));
    stsz.zeros(8);
    stsz.u32(s.sizes.len() as u32);
    s.sizes.iter().for_each(|v| stsz.u32(*v));
    body.extend(mp4_box(b"stsz", &stsz.0));

    if s.chunks.last().is_some_and(|c| c.offset > u64::from(u32::MAX)) {
        body.extend(table(b"co64", 0, &s.chunks, 8, |b, c| b.u64(c.offset)));
    } else {
        body.extend(table(b"stco", 0, &s.chunks, 4, |b, c| b.u32(c.offset as u32)));
    }
    let size = body.len() as u32;
    body[..4].copy_from_slice(&size.to_be_bytes());
    body
}

fn description(entry_tag: &[u8; 4], entry: &[u8]) -> Vec<u8> {
    join(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1], &mp4_box(entry_tag, entry)])
}

pub fn video_description(tag: &[u8; 4], config: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut b = Bytes(vec![0, 0, 0, 0, 0, 0, 0, 1]);
    b.zeros(16);
    b.u16(width as u16);
    b.u16(height as u16);
    // 72 dpi, as every writer does.
    b.u32(0x48_0000);
    b.u32(0x48_0000);
    b.zeros(4);
    b.u16(1);
    b.zeros(32);
    b.u16(24);
    b.u16(0xFFFF);
    b.0.extend_from_slice(config);
    // Square pixels.
    b.0.extend(mp4_box(b"pasp", &[0, 0, 0, 1, 0, 0, 0, 1]));
    description(tag, &b.0)
}

pub fn aac_description(config: &[u8], sample_rate: u32, channels: u8, bitrate: u32) -> Vec<u8> {
    // Descriptors nested in one another: tag, length, content.
    let descriptor = |tag: u8, body: &[&[u8]]| {
        let body = body.concat();
        let mut out = vec![tag, body.len() as u8];
        out.extend(body);
        out
    };
    let specific = descriptor(5, &[config]);
    let rate = bitrate.to_be_bytes();
    let decoder = descriptor(4, &[&[0x40, 0x15, 0, 0, 0], &rate, &rate, &specific]);
    let sync = descriptor(6, &[&[2]]);
    let stream = descriptor(3, &[&[0, 0, 0], &decoder, &sync]);

    let mut b = Bytes(vec![0, 0, 0, 0, 0, 0, 0, 1]);
    b.zeros(8);
    b.u16(channels.into());
    b.u16(16);
    b.zeros(4);
    b.u32(u16::try_from(sample_rate).map_or(0, u32::from) << 16);
    b.0.extend(join(b"esds", &[&[0; 4], &stream]));
    description(b"mp4a", &b.0)
}
