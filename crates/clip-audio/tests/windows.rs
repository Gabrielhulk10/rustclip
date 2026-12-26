//! Compresses real sound with the encoder of Windows. Opens no device.
#![cfg(windows)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use clip_core::{AudioTrack, ClipWriter, Packet, PacketKind, Result, StreamInfo, Ticks, TrackInfo, TICKS_PER_SEC};

const BLOCK: usize = 1024;

type Written = Arc<Mutex<Vec<(u8, Ticks, Vec<u8>)>>>;

struct Memory(Written);
impl ClipWriter for Memory {
    fn write(&mut self, p: &Packet) -> Result<()> {
        self.0.lock().unwrap().push((p.track, p.pts, p.data.to_vec()));
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<()> {
        Ok(())
    }
    fn path(&self) -> &Path {
        Path::new("clip.mp4")
    }
}

/// A tone that slides up, as 16-bit stereo.
fn sound(block: usize) -> Vec<u8> {
    (block * BLOCK..(block + 1) * BLOCK)
        .map(|i| ((i as f64 * (0.02 + i as f64 * 1e-9)).sin() * 9000.0) as i16)
        .flat_map(|s| [s, s / 2])
        .flat_map(i16::to_le_bytes)
        .collect()
}

fn time(block: usize) -> Ticks {
    (block * BLOCK) as Ticks * TICKS_PER_SEC / 48_000
}

/// The file made from a replay with uncompressed sound has the very packets that an encoder running all the time
/// would have given.
#[test]
fn sound_compressed_on_saving_is_the_same_as_sound_compressed_live() {
    const BLOCKS: usize = 60 * 48_000 / BLOCK;
    const TRACKS: u8 = 3;
    let live = clip_audio::compress_live(160, (0..BLOCKS).map(|b| (time(b), sound(b)))).unwrap();
    assert_eq!(live.len(), BLOCKS);

    let track = TrackInfo::Audio { track: AudioTrack::Mix, sample_rate: 48_000, channels: 2, header: Vec::new() };
    let info = StreamInfo { tracks: vec![track; TRACKS.into()] };
    let written = Written::default();
    let keep = written.clone();
    let mut file = clip_audio::clip_writer(&info, 160, |info| {
        assert!(info.tracks.iter().all(|t| matches!(t, TrackInfo::Audio { header, .. } if header == &[0x11, 0x90])));
        Ok(Box::new(Memory(keep)))
    })
    .unwrap();
    let packets: Vec<Packet> = (0..BLOCKS)
        .flat_map(|b| {
            let data: Arc<[u8]> = sound(b).into();
            let (pts, duration) = (time(b), time(1));
            (0..TRACKS).map(move |track| Packet {
                track,
                kind: PacketKind::Audio,
                pts,
                dts: pts,
                duration,
                data: data.clone(),
            })
        })
        .collect();
    let begin = Instant::now();
    // Made on one thread and written on another, like a long recording.
    std::thread::spawn(move || {
        packets.iter().for_each(|p| file.write(p).unwrap());
        file.finish().unwrap();
    })
    .join()
    .unwrap();
    println!("60 s of sound, {TRACKS} tracks: compressed in {:.2} s", begin.elapsed().as_secs_f64());

    let written = written.lock().unwrap();
    for track in 0..TRACKS {
        let of_track: Vec<_> = written.iter().filter(|p| p.0 == track).map(|p| (p.1, p.2.clone())).collect();
        assert!(of_track == live, "track {track} is different");
    }
}
