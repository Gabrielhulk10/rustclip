//! A montage: several pieces of clips with transitions, texts, music and another shape.
//!
//! The pictures are put together with the processor, in memory. It costs a copy from the graphics card and back, but
//! the result is the same on every PC and can be tested on any system. Only the pieces that show at that moment are
//! open.

#[cfg_attr(not(windows), allow(dead_code))]
pub mod limiter;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod picture;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod render;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod sound;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod text;
#[cfg_attr(not(windows), allow(dead_code))]
mod timeline;

#[cfg(not(windows))]
use clip_core::Error;
use clip_core::{Packet, Result, Ticks, TrackInfo};
use clip_shared::{EditJob, ExportSize, Shape};

#[cfg(windows)]
pub use timeline::Placement;
pub use timeline::{ticks, Timeline};

use crate::export::{clip_info, export_cut, refuse_existing, ClipInfo, Voice};
use crate::plan::{best_kbps, Picture};

/// More would not make a better video, only a larger one.
const MAX_FPS: u32 = 60;

/// A job with what its clips say.
pub struct Montage<'a> {
    pub job: &'a EditJob,
    pub infos: Vec<ClipInfo>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub timeline: Timeline,
}

impl<'a> Montage<'a> {
    pub fn new(job: &'a EditJob) -> Result<Self> {
        let infos = job.pieces.iter().map(|p| clip_info(&p.source)).collect::<Result<Vec<_>>>()?;
        let durations: Vec<_> = infos.iter().map(|i| i.duration).collect();
        Ok(Self { job, timeline: Timeline::new(job, &durations)?, infos })
    }

    /// The best picture for this job.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn picture(&self) -> Picture {
        // `Timeline::new` refuses a job without pieces.
        let (width, height) = timeline::full_size(self.job.shape, self.sizes()[0]);
        let fps = self.infos.iter().map(|i| i.fps).max().unwrap_or(MAX_FPS);
        Picture { width, height, fps: fps.clamp(1, MAX_FPS) }
    }

    pub fn sizes(&self) -> Vec<(u32, u32)> {
        self.infos.iter().map(|i| (i.width, i.height)).collect()
    }

    /// True if only the sound changes, so that the pictures can be copied.
    fn keeps_the_picture(&self) -> bool {
        let job = self.job;
        job.pieces.len() == 1
            && job.shape == Shape::Original
            && job.texts.iter().all(|t| t.text.trim().is_empty())
            && job.fade_in_ms == 0
            && job.fade_out_ms == 0
    }

    #[cfg(windows)]
    pub fn sound(&self, hidden: Ticks, kbps: u32) -> Result<(TrackInfo, Vec<Packet>)> {
        crate::win::montage_sound(self, hidden, kbps)
    }

    #[cfg(not(windows))]
    pub fn sound(&self, _: Ticks, _: u32) -> Result<(TrackInfo, Vec<Packet>)> {
        Err(Error::Unsupported("encoding needs Windows".into()))
    }
}

/// Rate of the picture in the best quality, for a first piece of this size.
pub fn montage_kbps(shape: Shape, first: (u32, u32), fps: u32) -> u32 {
    let (width, height) = timeline::full_size(shape, first);
    best_kbps(Picture { width, height, fps: fps.clamp(1, MAX_FPS) })
}

/// Does the job and returns the size of the file. `progress` gets the percentage. Copying to the clipboard is left to
/// the caller.
pub fn export_edit(job: &EditJob, progress: &mut dyn FnMut(u8)) -> Result<u64> {
    refuse_existing(&job.output)?;
    let montage = Montage::new(job)?;
    if montage.keeps_the_picture() {
        let piece = &job.pieces[0];
        let voice = match &job.music {
            Some(_) => Voice::Montage(&montage),
            None => Voice::Volumes(crate::export::gains(&piece.volumes, montage.infos[0].audio.len())),
        };
        return export_cut(&piece.source, (piece.start_ms, piece.end_ms), job.size, &voice, &job.output, progress);
    }
    encode(&montage, job.size, progress)
}

#[cfg(not(windows))]
fn encode(_: &Montage, _: ExportSize, _: &mut dyn FnMut(u8)) -> Result<u64> {
    Err(Error::Unsupported("encoding needs Windows".into()))
}

#[cfg(windows)]
fn encode(montage: &Montage, size: ExportSize, progress: &mut dyn FnMut(u8)) -> Result<u64> {
    use std::sync::Arc;

    use clip_core::{Codec, StreamInfo};
    use clip_storage::{index_space, Mp4Reader};

    use crate::export::{lower, size_of_file, too_long, TempFile, AUDIO_KBPS, SMALL_AUDIO_KBPS, TRIES};
    use crate::mux::Mux;
    use crate::plan::{picture_any_way_up, video_kbps};

    let length = montage.timeline.length;
    let full = montage.picture();
    let make_sound = |kbps| -> Result<(TrackInfo, Arc<[Packet]>, u64)> {
        let (info, packets) = montage.sound(0, kbps)?;
        let Picture { width, height, fps } = full;
        let video = TrackInfo::Video { codec: Codec::H264, width, height, fps, header: Vec::new() };
        let index = index_space(&StreamInfo { tracks: vec![video, info.clone()] }, length);
        let bytes = packets.iter().map(|p| p.data.len() as u64).sum::<u64>() + index + 1024;
        Ok((info, packets.into(), bytes))
    };
    let (mut info, mut packets, mut other) = make_sound(AUDIO_KBPS)?;
    let best = best_kbps(full);
    let (limit, mut kbps) = match size {
        ExportSize::Original => (u64::MAX, best),
        ExportSize::Kbps(kbps) => (u64::MAX, kbps.min(best)),
        ExportSize::MaxBytes(limit) => {
            if other > limit / 8 {
                (info, packets, other) = make_sound(SMALL_AUDIO_KBPS)?;
            }
            (limit, video_kbps(limit, other, length).ok_or_else(too_long)?.min(best))
        }
    };
    for _ in 0..TRIES {
        let temp = TempFile::new();
        crate::win::encode_montage(montage, picture_any_way_up(full, kbps), kbps, &temp.0, &mut |at| {
            progress((at * 97 / length).clamp(0, 97) as u8);
        })?;
        let mut mux = Mux::new(length);
        let video = mux.add_clip(Mp4Reader::open(&temp.0)?);
        mux.add_new_video(video);
        mux.add_new_audio(info.clone(), packets.clone());
        let bytes = mux.bytes();
        if bytes <= limit {
            mux.write(&montage.job.output, &mut |_| {})?;
            return size_of_file(&montage.job.output);
        }
        kbps = lower(kbps, limit, other, bytes);
    }
    Err(too_long())
}
