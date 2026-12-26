//! Compresses the sound of a clip while the clip is written.
//!
//! The replay on disk keeps sound uncompressed. Each AAC encoder of Windows takes almost 10 MB, one for each track that
//! can be heard, and the replay runs for hours while a clip takes a moment. So the encoders exist only while a file is
//! being written.

use std::collections::BTreeMap;
use std::path::Path;

use clip_core::{ClipWriter, Packet, PacketKind, Result, StreamInfo, Ticks, TrackId, TrackInfo};

use crate::compress::{Compressor, Encode};
use crate::mixer::BLOCK;

/// AudioSpecificConfig of AAC-LC, 48 kHz, stereo.
pub const AAC_HEADER: [u8; 2] = [0x11, 0x90];

const SILENCE: [u8; BLOCK * 4] = [0; BLOCK * 4];

/// One block of uncompressed sound, as it goes in a packet. A block of silence is empty.
pub fn pack(pcm: &[u8]) -> &[u8] {
    if pcm.iter().all(|&b| b == 0) {
        &[]
    } else {
        pcm
    }
}

/// The tracks whose sound is uncompressed: they have no header yet.
pub fn uncompressed(info: &StreamInfo) -> Vec<TrackId> {
    let raw = |t: &TrackInfo| matches!(t, TrackInfo::Audio { header, .. } if header.is_empty());
    (0..).zip(&info.tracks).filter(|(_, t)| raw(t)).map(|(id, _)| id).collect()
}

/// What the file will contain once its sound is compressed.
pub fn compressed(info: &StreamInfo) -> StreamInfo {
    let mut info = info.clone();
    for t in &mut info.tracks {
        if let TrackInfo::Audio { header, .. } = t {
            if header.is_empty() {
                *header = AAC_HEADER.to_vec();
            }
        }
    }
    info
}

/// Passes everything on to `file`, with the sound of `tracks` compressed.
pub struct CompressingWriter<E, N> {
    // Dropped in this order: the encoders need what `new_encoder` keeps alive.
    tracks: BTreeMap<TrackId, Compressor<E>>,
    new_encoder: N,
    file: Box<dyn ClipWriter>,
    /// Length of one block.
    block: Ticks,
}

impl<E: Encode, N: Fn() -> Result<E>> CompressingWriter<E, N> {
    pub fn new(file: Box<dyn ClipWriter>, tracks: &[TrackId], block: Ticks, new_encoder: N) -> Self {
        let tracks = tracks.iter().map(|&id| (id, Compressor::new(None))).collect();
        Self { tracks, new_encoder, file, block }
    }
}

/// The encoder calls back with packets and cannot be stopped, so the first error of the file is kept for later.
fn deliver<T>(
    file: &mut dyn ClipWriter,
    track: TrackId,
    duration: Ticks,
    work: impl FnOnce(&mut dyn FnMut(Ticks, &[u8])) -> Result<T>,
) -> Result<T> {
    let mut written = Ok(());
    let done = work(&mut |time, data| {
        if written.is_ok() {
            written = file.write(&Packet {
                track,
                kind: PacketKind::Audio,
                pts: time,
                dts: time,
                duration,
                data: data.into(),
            });
        }
    })?;
    written.map(|()| done)
}

impl<E: Encode + Send, N: Fn() -> Result<E> + Send> ClipWriter for CompressingWriter<E, N> {
    fn write(&mut self, packet: &Packet) -> Result<()> {
        let Some(track) = self.tracks.get_mut(&packet.track) else {
            return self.file.write(packet);
        };
        let pcm: &[u8] = if packet.data.is_empty() { &SILENCE } else { &packet.data };
        let new_encoder = &self.new_encoder;
        deliver(&mut *self.file, packet.track, self.block, |out| track.push(pcm, packet.pts, new_encoder, out))
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        for (id, track) in std::mem::take(&mut self.tracks) {
            // At worst the last moment of sound is missing. The file must be finished all the same: dropped, it would
            // be deleted, with the whole recording made before the disk filled up.
            let _ = deliver(&mut *self.file, id, self.block, |out| track.finish(out));
        }
        self.file.finish()
    }

    fn path(&self) -> &Path {
        self.file.path()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use clip_core::{AudioTrack, Codec, Error};

    use super::*;

    type Written = Arc<Mutex<Vec<(TrackId, Ticks, Vec<u8>)>>>;

    /// Keeps the packets. Fails after some of them, like a full disk, when the number is given.
    struct Memory(Written, Option<usize>, Arc<Mutex<bool>>);
    impl ClipWriter for Memory {
        fn write(&mut self, p: &Packet) -> Result<()> {
            let mut written = self.0.lock().unwrap();
            if self.1.is_some_and(|max| written.len() >= max) {
                return Err(Error::Io("disk full".into()));
            }
            written.push((p.track, p.pts, p.data.to_vec()));
            Ok(())
        }
        fn finish(self: Box<Self>) -> Result<()> {
            *self.2.lock().unwrap() = true;
            Ok(())
        }
        fn path(&self) -> &Path {
            Path::new("clip.mp4")
        }
    }

    /// Gives back the first byte of each block, one block late.
    struct Fake(Option<(Ticks, u8)>);
    impl Encode for Fake {
        fn encode(&mut self, pcm: &[u8], time: Ticks, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()> {
            assert_eq!(pcm.len(), BLOCK * 4);
            if let Some((time, value)) = self.0.replace((time, pcm[0])) {
                packet(time, &[value]);
            }
            Ok(())
        }
        fn finish(mut self, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()> {
            if let Some((time, value)) = self.0.take() {
                packet(time, &[value]);
            }
            Ok(())
        }
    }

    fn packet(track: TrackId, time: Ticks, data: &[u8]) -> Packet {
        let kind = if track == 0 { PacketKind::Keyframe } else { PacketKind::Audio };
        Packet { track, kind, pts: time, dts: time, duration: 1, data: data.into() }
    }

    fn sound(value: u8) -> Vec<u8> {
        pack(&[value; BLOCK * 4]).to_vec()
    }

    #[test]
    fn only_the_uncompressed_tracks_are_compressed_and_nothing_is_lost() {
        let (written, finished) = (Written::default(), Arc::default());
        let file = Memory(written.clone(), None, Arc::clone(&finished));
        let mut w = Box::new(CompressingWriter::new(Box::new(file), &[1, 2], 1, || Ok(Fake(None))));
        assert_eq!(w.path(), Path::new("clip.mp4"));
        for time in 0..3 {
            w.write(&packet(0, time, &[100])).unwrap();
            w.write(&packet(1, time, &sound(10 + time as u8))).unwrap();
            // Silent, then heard.
            w.write(&packet(2, time, &sound(if time == 2 { 20 } else { 0 }))).unwrap();
            w.write(&packet(3, time, &[33])).unwrap();
        }
        w.finish().unwrap();
        assert!(*finished.lock().unwrap());
        let of = |track| -> Vec<(Ticks, Vec<u8>)> {
            let all = written.lock().unwrap();
            all.iter().filter(|p| p.0 == track).map(|p| (p.1, p.2.clone())).collect()
        };
        let one = |values: [u8; 3]| -> Vec<(Ticks, Vec<u8>)> { (0..).zip(values.map(|v| vec![v])).collect() };
        assert_eq!(of(0), one([100; 3]));
        assert_eq!(of(1), one([10, 11, 12]));
        let quiet = of(2);
        assert_eq!(quiet.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 1, 2]);
        assert!(quiet[0].1.len() > 1, "silence needs no encoder");
        assert_eq!(quiet[2].1, [20]);
        assert_eq!(of(3), one([33; 3]));
    }

    #[test]
    fn a_full_disk_is_reported() {
        let file = Memory(Written::default(), Some(1), Arc::default());
        let mut w = CompressingWriter::new(Box::new(file), &[1], 1, || Ok(Fake(None)));
        w.write(&packet(1, 0, &sound(1))).unwrap();
        w.write(&packet(1, 1, &sound(1))).unwrap();
        assert_eq!(w.write(&packet(1, 2, &sound(1))), Err(Error::Io("disk full".into())));
    }

    #[test]
    fn what_was_written_is_kept_when_the_disk_fills_up() {
        let finished = Arc::default();
        let file = Memory(Written::default(), Some(1), Arc::clone(&finished));
        let mut w = Box::new(CompressingWriter::new(Box::new(file), &[1], 1, || Ok(Fake(None))));
        let results: Vec<_> = (0..3).map(|time| w.write(&packet(1, time, &sound(1)))).collect();
        assert!(results[2].is_err());
        let _ = w.finish();
        assert!(*finished.lock().unwrap(), "the file was thrown away");
    }

    #[test]
    fn a_missing_encoder_is_reported() {
        let file = Memory(Written::default(), None, Arc::default());
        let missing = || Err::<Fake, _>(Error::Unsupported("no AAC encoder".into()));
        let mut w = CompressingWriter::new(Box::new(file), &[1], 1, missing);
        w.write(&packet(1, 0, &sound(0))).unwrap();
        assert!(w.write(&packet(1, 1, &sound(1))).is_err());
    }

    #[test]
    fn the_file_describes_compressed_sound() {
        let audio = |header: &[u8]| TrackInfo::Audio {
            track: AudioTrack::Mix,
            sample_rate: 48_000,
            channels: 2,
            header: header.to_vec(),
        };
        let video = TrackInfo::Video { codec: Codec::H264, width: 2, height: 2, fps: 60, header: vec![] };
        let info = StreamInfo { tracks: vec![video.clone(), audio(&[]), audio(&[1])] };
        assert_eq!(uncompressed(&info), [1]);
        assert_eq!(compressed(&info).tracks, [video, audio(&AAC_HEADER), audio(&[1])]);
        assert!(uncompressed(&compressed(&info)).is_empty());
    }
}
