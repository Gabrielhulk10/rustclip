//! Joins tracks from clips, or new ones, into a file, without touching what is inside.

use std::path::Path;
use std::sync::Arc;

use clip_core::{ClipWriter, Packet, Result, StreamInfo, Ticks, TrackInfo};
use clip_storage::{index_space, Mp4Reader, Mp4Writer};

pub struct Mux {
    clips: Vec<Mp4Reader>,
    tracks: Vec<Track>,
    hidden: Ticks,
    length: Ticks,
}

struct Track {
    info: TrackInfo,
    from: From,
    next: usize,
    end: usize,
    /// Taken away from every time.
    shift: Ticks,
}

enum From {
    Clip { clip: usize, track: usize },
    Memory(Arc<[Packet]>),
}

impl Mux {
    /// `length` of the finished clip.
    pub fn new(length: Ticks) -> Self {
        Self { clips: Vec::new(), tracks: Vec::new(), hidden: 0, length }
    }

    pub fn add_clip(&mut self, clip: Mp4Reader) -> usize {
        self.clips.push(clip);
        self.clips.len() - 1
    }

    /// Adds the video from `start` to `end`. The frames between the last keyframe and `start` are kept and hidden.
    pub fn add_video(&mut self, clip: usize, start: Ticks, end: Ticks) {
        let reader = &self.clips[clip];
        let Some(track) = reader.info().video_track().map(usize::from) else { return };
        let samples = reader.samples(track);
        let first = samples.iter().rposition(|s| s.keyframe && s.pts <= start).unwrap_or(0);
        let last = samples.iter().rposition(|s| s.pts < end).map_or(0, |i| i + 1);
        let Some(key) = samples.get(first) else { return };
        // Less than half a frame is only rounding.
        self.hidden = if start - key.pts > key.duration / 2 { start - key.pts } else { 0 };
        self.tracks.push(Track {
            info: reader.info().tracks[track].clone(),
            from: From::Clip { clip, track },
            next: first,
            end: last.max(first + 1),
            shift: start,
        });
    }

    /// Adds a video that was just encoded, whole. Its first image is time zero, wherever the encoder put it.
    pub fn add_new_video(&mut self, clip: usize) {
        let first = self.clips[clip].info().video_track().and_then(|t| {
            let samples = self.clips[clip].samples(t.into());
            samples.iter().map(|s| s.pts).min()
        });
        self.add_video(clip, first.unwrap_or(0), Ticks::MAX);
    }

    /// Adds an audio track. Call it after `add_video`: sound covers the hidden part too, so that a player that does
    /// not hide it stays in sync.
    pub fn add_audio(&mut self, clip: usize, track: usize, start: Ticks, end: Ticks) {
        let samples = self.clips[clip].samples(track);
        let from = start - self.hidden;
        let next = samples.partition_point(|s| s.end() <= from);
        self.tracks.push(Track {
            info: self.clips[clip].info().tracks[track].clone(),
            from: From::Clip { clip, track },
            next,
            end: samples.partition_point(|s| s.pts < end).max(next),
            shift: start,
        });
    }

    /// Adds packets whose time zero is the start of the clip.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn add_new_audio(&mut self, info: TrackInfo, packets: Arc<[Packet]>) {
        self.tracks.push(Track { info, next: 0, end: packets.len(), from: From::Memory(packets), shift: 0 });
    }

    /// What the new audio must cover before time zero.
    pub fn hidden(&self) -> Ticks {
        self.hidden
    }

    pub fn clip(&self, id: usize) -> &Mp4Reader {
        &self.clips[id]
    }

    pub fn info(&self) -> StreamInfo {
        StreamInfo { tracks: self.tracks.iter().map(|t| t.info.clone()).collect() }
    }

    fn total(&self) -> Ticks {
        self.length + self.hidden
    }

    /// Size of the file, at most.
    pub fn bytes(&self) -> u64 {
        let data = self.tracks.iter().map(|t| match &t.from {
            From::Clip { clip, track } => {
                let samples = &self.clips[*clip].samples(*track)[t.next..t.end];
                samples.iter().map(|s| u64::from(s.size)).sum::<u64>()
            }
            From::Memory(packets) => packets.iter().map(|p| p.data.len() as u64).sum(),
        });
        data.sum::<u64>() + index_space(&self.info(), self.total()) + 1024
    }

    /// Writes the file. `progress` gets the time reached.
    pub fn write(mut self, path: &Path, progress: &mut dyn FnMut(Ticks)) -> Result<()> {
        let mut writer = Mp4Writer::create(path, &self.info(), self.total())?;
        writer.hide_start(self.hidden);
        let mut writer: Box<dyn ClipWriter> = Box::new(writer);
        // The first image, because the writer ignores the sound before it. Then the earliest packet, so that players
        // read the file from start to end.
        let mut first = Some(0);
        while let Some(id) = first.take().or_else(|| self.earliest()) {
            let track = &self.tracks[id];
            let mut packet = match &track.from {
                From::Clip { clip, track: t } => self.clips[*clip].packet(*t, track.next)?,
                From::Memory(packets) => packets[track.next].clone(),
            };
            packet.track = id as u8;
            packet.pts -= track.shift;
            packet.dts -= track.shift;
            self.tracks[id].next += 1;
            writer.write(&packet)?;
            if id == 0 {
                progress(packet.dts + self.hidden);
            }
        }
        writer.finish()
    }

    fn earliest(&self) -> Option<usize> {
        (0..self.tracks.len()).filter_map(|i| Some((self.peek(i)?, i))).min().map(|(_, i)| i)
    }

    /// Time of the next packet of a track.
    fn peek(&self, id: usize) -> Option<Ticks> {
        let t = &self.tracks[id];
        if t.next >= t.end {
            return None;
        }
        Some(match &t.from {
            From::Clip { clip, track } => self.clips[*clip].samples(*track)[t.next].dts - t.shift,
            From::Memory(packets) => packets[t.next].dts,
        })
    }
}
