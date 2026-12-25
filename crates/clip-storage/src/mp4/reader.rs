//! Reads the MP4 files that this app and Windows write: H.264, HEVC or AV1 with AAC.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use clip_core::{AudioTrack, Codec, Error, Packet, PacketKind, Result, StreamInfo, Ticks, TrackInfo, TICKS_PER_SEC};

use super::track_name;

/// An index larger than this is not one of ours.
const MAX_INDEX: u64 = 512 << 20;

/// An open MP4 file. Only the index is in memory; the data of each packet is read when asked for.
pub struct Mp4Reader {
    file: File,
    info: StreamInfo,
    samples: Vec<Vec<Sample>>,
}

/// Where a packet is and when it is shown. Time zero is the first moment that players show, so what comes before a
/// cut has a negative time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    pub keyframe: bool,
    pub pts: Ticks,
    pub dts: Ticks,
    pub duration: Ticks,
}

impl Sample {
    pub fn end(&self) -> Ticks {
        self.pts + self.duration
    }
}

pub fn damaged() -> Error {
    Error::Other("the video file is damaged or is not an MP4".into())
}

impl Mp4Reader {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let moov = read_index(&mut file)?;
        let movie_scale = child(&moov, b"mvhd").and_then(|b| Field(b).time_header()).ok_or_else(damaged)?.0;
        let mut info = StreamInfo::default();
        let mut samples = Vec::new();
        for trak in children(&moov).filter(|b| b.0 == *b"trak").map(|b| b.1) {
            if let Some((track, list)) = read_track(trak, movie_scale) {
                info.tracks.push(track);
                samples.push(list);
            }
        }
        if info.video_track().is_none() {
            return Err(damaged());
        }
        Ok(Self { file, info, samples })
    }

    /// The tracks in the order of the file. Those of other kinds are left out.
    pub fn info(&self) -> &StreamInfo {
        &self.info
    }

    /// Packets of a track, in the order of the decoder.
    pub fn samples(&self, track: usize) -> &[Sample] {
        self.samples.get(track).map_or(&[], Vec::as_slice)
    }

    /// Length of the video.
    pub fn duration(&self) -> Ticks {
        let track = self.info.video_track().map_or(0, usize::from);
        self.samples(track).iter().map(Sample::end).max().unwrap_or(0)
    }

    /// Reads one packet, in the form in which the encoders deliver it.
    pub fn packet(&mut self, track: usize, index: usize) -> Result<Packet> {
        let s = *self.samples(track).get(index).ok_or_else(damaged)?;
        let mut data = vec![0; s.size as usize];
        self.file.seek(SeekFrom::Start(s.offset))?;
        self.file.read_exact(&mut data)?;
        let kind = match &self.info.tracks[track] {
            TrackInfo::Audio { .. } => PacketKind::Audio,
            TrackInfo::Video { codec, .. } => {
                if *codec != Codec::Av1 {
                    lengths_to_start_codes(&mut data).ok_or_else(damaged)?;
                }
                if s.keyframe {
                    PacketKind::Keyframe
                } else {
                    PacketKind::Delta
                }
            }
        };
        Ok(Packet { track: track as u8, kind, pts: s.pts, dts: s.dts, duration: s.duration, data: Arc::from(data) })
    }
}

/// Both are 4 bytes long, so the packet keeps its size.
fn lengths_to_start_codes(data: &mut [u8]) -> Option<()> {
    let mut at = 0;
    while at < data.len() {
        let len = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize;
        data[at..at + 4].copy_from_slice(&[0, 0, 0, 1]);
        at = at.checked_add(4 + len)?;
    }
    (at == data.len()).then_some(())
}

/// Finds `moov` without reading the data around it.
fn read_index(file: &mut File) -> Result<Vec<u8>> {
    let end = file.metadata()?.len();
    let mut at = 0;
    while at + 8 <= end {
        let mut head = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head[..8])?;
        let mut header = 8;
        let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        if size == 1 {
            file.read_exact(&mut head[8..])?;
            header = 16;
            size = Field(&head).u64(8).unwrap_or(0);
        } else if size == 0 {
            size = end - at;
        }
        if size < header || size > end - at {
            break;
        }
        if head[4..8] == *b"moov" {
            if size > MAX_INDEX {
                break;
            }
            let mut moov = vec![0; (size - header) as usize];
            file.read_exact(&mut moov)?;
            return Ok(moov);
        }
        at += size;
    }
    Err(damaged())
}

/// Boxes inside a box. Stops at the first one that does not fit.
pub fn children(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let size = Field(rest).u32(0)? as usize;
        let tag = rest.get(4..8)?.try_into().ok()?;
        let body = rest.get(8..size)?;
        rest = &rest[size..];
        Some((tag, body))
    })
}

pub fn child<'a>(data: &'a [u8], tag: &[u8; 4]) -> Option<&'a [u8]> {
    children(data).find(|b| b.0 == *tag).map(|b| b.1)
}

#[derive(Clone, Copy)]
pub struct Field<'a>(pub &'a [u8]);

impl Field<'_> {
    fn u16(self, at: usize) -> Option<u16> {
        Some(u16::from_be_bytes(self.0.get(at..at + 2)?.try_into().ok()?))
    }
    pub fn u32(self, at: usize) -> Option<u32> {
        Some(u32::from_be_bytes(self.0.get(at..at + 4)?.try_into().ok()?))
    }
    pub fn u64(self, at: usize) -> Option<u64> {
        Some(u64::from_be_bytes(self.0.get(at..at + 8)?.try_into().ok()?))
    }
    /// Units per second and duration, from `mvhd` or `mdhd`.
    fn time_header(self) -> Option<(u32, u64)> {
        let (scale, duration) =
            if self.0.first()? == &1 { (self.u32(20)?, self.u64(24)?) } else { (self.u32(12)?, self.u32(16)?.into()) };
        (scale > 0).then_some((scale, duration))
    }
    /// Entries of `size` bytes that follow a count at `at`.
    fn entries(self, at: usize, size: usize) -> Option<impl Iterator<Item = Self>> {
        let len = (self.u32(at)? as usize).checked_mul(size)?;
        let all = self.0.get(at + 4..)?.get(..len)?;
        Some(all.chunks_exact(size).map(Field))
    }
}

pub fn read_track(trak: &[u8], movie_scale: u32) -> Option<(TrackInfo, Vec<Sample>)> {
    let mdia = child(trak, b"mdia")?;
    let (scale, _) = Field(child(mdia, b"mdhd")?).time_header()?;
    let handler = child(mdia, b"hdlr")?;
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;
    let entry = children(child(stbl, b"stsd")?.get(8..)?).next()?;

    let mut samples = read_samples(stbl)?;
    let shift = child(trak, b"edts")
        .and_then(|b| child(b, b"elst"))
        .and_then(|b| first_shown(Field(b), scale, movie_scale))
        .unwrap_or(0);
    let ticks = |t: i64| (i128::from(t) * i128::from(TICKS_PER_SEC) / i128::from(scale)) as Ticks;
    for s in &mut samples {
        // Differences of rounded times, so that a packet ends exactly where the next one starts.
        let end = ticks(s.pts - shift + s.duration);
        s.pts = ticks(s.pts - shift);
        s.dts = ticks(s.dts - shift);
        s.duration = end - s.pts;
    }

    let info = match handler.get(8..12)? {
        b"vide" => {
            let fields = Field(entry.1);
            let config = entry.1.get(78..)?;
            let (codec, header) = match &entry.0 {
                b"avc1" | b"avc3" => (Codec::H264, avc_header(child(config, b"avcC")?)?),
                b"hvc1" | b"hev1" => (Codec::Hevc, hevc_header(child(config, b"hvcC")?)?),
                b"av01" => (Codec::Av1, child(config, b"av1C")?.get(4..)?.to_vec()),
                _ => return None,
            };
            let secs = samples.iter().map(|s| s.duration).sum::<Ticks>().max(1) as f64 / TICKS_PER_SEC as f64;
            TrackInfo::Video {
                codec,
                width: fields.u16(24)?.into(),
                height: fields.u16(26)?.into(),
                fps: (samples.len() as f64 / secs).round().max(1.0) as u32,
                header,
            }
        }
        b"soun" if entry.0 == *b"mp4a" => {
            let name = handler.get(24..)?;
            let is = |t: &AudioTrack| name.starts_with(track_name(*t).as_bytes());
            let known = [AudioTrack::Game, AudioTrack::Voice, AudioTrack::Music, AudioTrack::Microphone];
            TrackInfo::Audio {
                track: known.into_iter().find(is).unwrap_or(AudioTrack::Mix),
                sample_rate: scale,
                channels: Field(entry.1).u16(16)? as u8,
                header: aac_header(child(entry.1.get(28..)?, b"esds")?)?,
            }
        }
        _ => return None,
    };
    Some((info, samples))
}

/// Media time of time zero, from the edit list: a delay before the track, then where the track starts.
fn first_shown(elst: Field, scale: u32, movie_scale: u32) -> Option<i64> {
    let long = elst.0.first()? == &1;
    let mut delay = 0;
    for e in elst.entries(4, if long { 20 } else { 12 })? {
        let (duration, start) =
            if long { (e.u64(0)?, e.u64(8)? as i64) } else { (e.u32(0)?.into(), i64::from(e.u32(4)? as i32)) };
        if start >= 0 {
            return Some(start - delay);
        }
        delay += (u128::from(duration) * u128::from(scale) / u128::from(movie_scale)) as i64;
    }
    None
}

/// Joins the tables. Times are still in the units of the track.
fn read_samples(stbl: &[u8]) -> Option<Vec<Sample>> {
    let table = |tag: &[u8; 4]| child(stbl, tag).map(Field);
    let stsz = table(b"stsz")?;
    let count = stsz.u32(8)? as usize;
    let same_size = stsz.u32(4)?;
    if same_size == 0 && stsz.0.len() < 12 + 4 * count {
        return None;
    }
    // A table that promises more packets than bytes in the index is not real.
    if count > MAX_INDEX as usize / 4 {
        return None;
    }

    let mut durations = table(b"stts")?.entries(4, 8)?.flat_map(|e| {
        let (n, d) = (e.u32(0).unwrap_or(0), e.u32(4).unwrap_or(0));
        std::iter::repeat_n(d, n as usize)
    });
    let mut offsets = table(b"ctts").and_then(|t| t.entries(4, 8)).map(|entries| {
        entries.flat_map(|e| {
            let (n, o) = (e.u32(0).unwrap_or(0), e.u32(4).unwrap_or(0) as i32);
            std::iter::repeat_n(o, n as usize)
        })
    });
    let mut samples = Vec::with_capacity(count);
    let mut dts = 0;
    let all_keyframes = table(b"stss").is_none();
    for i in 0..count {
        let size = if same_size > 0 { same_size } else { stsz.u32(12 + 4 * i)? };
        let duration = i64::from(durations.next()?);
        let shift = offsets.as_mut().and_then(Iterator::next).unwrap_or(0);
        samples.push(Sample { offset: 0, size, keyframe: all_keyframes, pts: dts + i64::from(shift), dts, duration });
        dts += duration;
    }
    if let Some(stss) = table(b"stss") {
        for e in stss.entries(4, 4)? {
            samples.get_mut((e.u32(0)? as usize).checked_sub(1)?)?.keyframe = true;
        }
    }

    let chunks: Vec<u64> = match table(b"stco") {
        Some(t) => t.entries(4, 4)?.map(|e| e.u32(0).map(u64::from)).collect::<Option<_>>()?,
        None => table(b"co64")?.entries(4, 8)?.map(|e| e.u64(0)).collect::<Option<_>>()?,
    };
    let groups: Vec<(usize, usize)> = table(b"stsc")?
        .entries(4, 12)?
        .map(|e| Some((e.u32(0)? as usize, e.u32(4)? as usize)))
        .collect::<Option<_>>()?;
    let mut next = 0;
    for (g, (first, per_chunk)) in groups.iter().enumerate() {
        let last = groups.get(g + 1).map_or(chunks.len() + 1, |n| n.0);
        for chunk in *first..last {
            let mut at = *chunks.get(chunk.checked_sub(1)?)?;
            for s in samples.iter_mut().skip(next).take(*per_chunk) {
                s.offset = at;
                at += u64::from(s.size);
                next += 1;
            }
        }
    }
    (next == count).then_some(samples)
}

fn with_start_code(out: &mut Vec<u8>, unit: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(unit);
}

fn avc_header(b: &[u8]) -> Option<Vec<u8>> {
    if b.get(4)? & 3 != 3 {
        return None;
    }
    let mut out = Vec::new();
    let mut at = 5;
    for mask in [0x1F, 0xFF] {
        let count = b.get(at)? & mask;
        at += 1;
        for _ in 0..count {
            let len = usize::from(Field(b).u16(at)?);
            with_start_code(&mut out, b.get(at + 2..at + 2 + len)?);
            at += 2 + len;
        }
    }
    Some(out)
}

fn hevc_header(b: &[u8]) -> Option<Vec<u8>> {
    if b.get(21)? & 3 != 3 {
        return None;
    }
    let mut out = Vec::new();
    let mut at = 23;
    for _ in 0..*b.get(22)? {
        let count = Field(b).u16(at + 1)?;
        at += 3;
        for _ in 0..count {
            let len = usize::from(Field(b).u16(at)?);
            with_start_code(&mut out, b.get(at + 2..at + 2 + len)?);
            at += 2 + len;
        }
    }
    Some(out)
}

/// The AudioSpecificConfig, inside three descriptors.
fn aac_header(esds: &[u8]) -> Option<Vec<u8>> {
    /// Content of the descriptor at the start of `data`, if it has this tag.
    fn open(data: &[u8], tag: u8) -> Option<&[u8]> {
        let (first, mut rest) = data.split_first()?;
        if *first != tag {
            return None;
        }
        let mut len = 0;
        loop {
            let (b, after) = rest.split_first()?;
            rest = after;
            len = len << 7 | usize::from(b & 0x7F);
            if b & 0x80 == 0 {
                return rest.get(..len);
            }
        }
    }
    let stream = open(esds.get(4..)?, 3)?;
    let decoder = open(stream.get(3..)?, 4)?;
    open(decoder.get(13..)?, 5).map(<[u8]>::to_vec)
}
