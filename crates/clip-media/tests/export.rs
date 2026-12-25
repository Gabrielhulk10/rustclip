//! Exports that only copy packets. They run on any system.

#[path = "../../clip-storage/examples/synthetic/mod.rs"]
mod synthetic;

use std::fs;
use std::path::PathBuf;

use clip_core::{AudioTrack, TICKS_PER_SEC};
use clip_media::{clip_info, export};
use clip_shared::{ExportJob, ExportSize};
use clip_storage::{mp4_writer, Mp4Reader};

const SECOND: i64 = TICKS_PER_SEC;

struct Folder(PathBuf);

impl Folder {
    /// With a clip of 10 seconds in it, and a keyframe every 2.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("clip-media-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let info = synthetic::stream(&[AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone]);
        let mut w = mp4_writer(&dir.join("source.mp4"), &info).unwrap();
        for p in synthetic::Signal::new(0, 3).take_while(|p| p.pts < 10 * SECOND) {
            w.write(&p).unwrap();
        }
        w.finish().unwrap();
        Self(dir)
    }

    fn job(&self, start_ms: u64, end_ms: Option<u64>, size: ExportSize) -> ExportJob {
        ExportJob {
            source: self.0.join("source.mp4"),
            start_ms,
            end_ms,
            size,
            volumes: Vec::new(),
            output: self.0.join("out.mp4"),
            copy: false,
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_cut_is_exact_and_copies_every_track() {
    let f = Folder::new("cut");
    let job = f.job(3500, Some(7250), ExportSize::Original);
    let mut seen = Vec::new();
    let bytes = export(&job, &mut |p| seen.push(p)).unwrap();
    assert_eq!(bytes, fs::metadata(&job.output).unwrap().len());
    assert!(seen.is_sorted() && seen.last().unwrap() > &90);

    let info = clip_info(&job.output).unwrap();
    assert_eq!(info.duration / 10_000, 3750);
    assert_eq!(info.audio, [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone]);

    let (mut a, mut b) = (Mp4Reader::open(&job.source).unwrap(), Mp4Reader::open(&job.output).unwrap());
    // From the keyframe at 2 seconds, which is 1.5 seconds before the cut.
    assert_eq!(b.samples(0)[0].pts, -3 * SECOND / 2);
    for track in 0..4 {
        for i in 0..b.samples(track).len() {
            let s = b.samples(track)[i];
            let same = a.samples(track).iter().position(|o| (o.pts - s.pts - 7 * SECOND / 2).abs() < SECOND / 90);
            let same = same.unwrap_or_else(|| panic!("track {track}, packet {i}"));
            assert_eq!(a.packet(track, same).unwrap().data, b.packet(track, i).unwrap().data);
        }
    }
}

#[test]
fn a_cut_can_be_cut_again() {
    let f = Folder::new("again");
    let first = f.job(3500, Some(9000), ExportSize::Original);
    export(&first, &mut |_| {}).unwrap();
    let second = ExportJob {
        source: first.output.clone(),
        output: f.0.join("second.mp4"),
        ..f.job(1000, Some(2000), ExportSize::Original)
    };
    export(&second, &mut |_| {}).unwrap();
    assert_eq!(clip_info(&second.output).unwrap().duration / 10_000, 1000);
    // The keyframe at 4 seconds of the first clip.
    assert_eq!(Mp4Reader::open(&second.output).unwrap().samples(0)[0].pts / 10_000, -500);
}

#[test]
fn a_clip_that_fits_is_copied_and_the_separate_tracks_go_first() {
    let f = Folder::new("fits");
    let source = fs::metadata(f.job(0, None, ExportSize::Original).source).unwrap().len();
    let job = f.job(0, None, ExportSize::MaxBytes(source + 100_000));
    assert!(export(&job, &mut |_| {}).unwrap() <= source + 100_000);
    assert_eq!(clip_info(&job.output).unwrap().audio.len(), 3);
    fs::remove_file(&job.output).unwrap();

    // Reads what the export needs without the separate tracks: just under the size with all of them.
    let all = export(&job, &mut |_| {}).unwrap();
    fs::remove_file(&job.output).unwrap();
    let job = f.job(0, None, ExportSize::MaxBytes(all - 5_000));
    let bytes = export(&job, &mut |_| {}).unwrap();
    assert!(bytes <= all - 5_000);
    assert_eq!(clip_info(&job.output).unwrap().audio, [AudioTrack::Mix]);
}

#[test]
fn wrong_jobs_are_refused_and_leave_nothing() {
    let f = Folder::new("wrong");
    for (start, end) in [(20_000, None), (5000, Some(5000)), (6000, Some(5000)), (u64::MAX, Some(u64::MAX))] {
        assert!(export(&f.job(start, end, ExportSize::Original), &mut |_| {}).is_err());
    }
    let job = f.job(0, None, ExportSize::MaxBytes(1000));
    assert!(export(&job, &mut |_| {}).is_err());
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 1);
    fs::write(&job.output, b"mine").unwrap();
    assert!(export(&f.job(0, None, ExportSize::Original), &mut |_| {}).is_err());
    assert_eq!(fs::read(&job.output).unwrap(), b"mine");
}
