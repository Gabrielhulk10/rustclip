//! Encodes, decodes and plays for real. Needs Windows, not a particular GPU.
//!
//! In the test clip, at each full second there is a white square in the corner and a beep, both for a tenth of a
//! second. The tests look for them in the results, so they check the sync too.
#![cfg(windows)]

#[path = "../../clip-storage/examples/synthetic/mod.rs"]
mod synthetic;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use clip_core::{AudioTrack, Packet, TICKS_PER_SEC};
use clip_media::{clip_info, decoder_pictures, export, export_edit, peaks, Player, PlayerEvent, Thumbnails};
use clip_shared::{
    EditJob, ExportJob, ExportSize, Framing, Music, Piece, Shape, Text, TextMotion, TextStyle, TrackVolume, Transition,
    TransitionKind,
};
use clip_storage::{mp4_writer, Mp4Reader};

const SECOND: i64 = TICKS_PER_SEC;

const FOUR: [AudioTrack; 4] = [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone, AudioTrack::Voice];

struct Folder(PathBuf);

impl Folder {
    fn new(secs: i64) -> Self {
        Self::with_shifts(secs, &[0])
    }

    /// Moves the pictures by these milliseconds, over and over.
    fn with_shifts(secs: i64, shifts: &[i64]) -> Self {
        Self::make(secs, shifts, &[AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone], None)
    }

    /// With the voices of friends too. If they are `silent` their track has no beeps.
    fn with_voices(secs: i64, silent: bool) -> Self {
        Self::make(secs, &[0], &FOUR, silent.then_some(4))
    }

    fn make(secs: i64, shifts: &[i64], audio: &[AudioTrack], silent: Option<u8>) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("clip-media-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let info = synthetic::stream(audio);
        let mut w = mp4_writer(&dir.join("source.mp4"), &info).unwrap();
        let mut shifts = shifts.iter().cycle();
        // Half a second is between two beeps.
        let is_quiet = |p: &Packet| p.track > 0 && p.pts > SECOND / 2;
        let quiet = synthetic::Signal::new(0, audio.len()).find(is_quiet).unwrap().data;
        for mut p in synthetic::Signal::new(0, audio.len()).take_while(|p| p.pts < secs * SECOND) {
            if p.track == 0 {
                p.pts += shifts.next().unwrap() * SECOND / 1000;
                p.dts = p.pts;
            }
            if Some(p.track) == silent {
                p.data = quiet.clone();
            }
            w.write(&p).unwrap();
        }
        w.finish().unwrap();
        Self(dir)
    }

    fn source(&self) -> PathBuf {
        self.0.join("source.mp4")
    }

    fn export(&self, start_ms: u64, end_ms: Option<u64>, size: ExportSize, volumes: &[(u8, u8)]) -> PathBuf {
        let output = self.0.join("out.mp4");
        let _ = fs::remove_file(&output);
        let volumes = volumes.iter().map(|(track, percent)| TrackVolume { track: *track, percent: *percent });
        let job = ExportJob {
            source: self.source(),
            start_ms,
            end_ms,
            size,
            volumes: volumes.collect(),
            output: output.clone(),
            copy: false,
        };
        let start = Instant::now();
        let bytes = export(&job, &mut |_| {}).unwrap();
        let info = clip_info(&output).unwrap();
        println!(
            "{size:?} {volumes:?}: {bytes} bytes, {info:?}, {} ms",
            start.elapsed().as_millis(),
            volumes = job.volumes
        );
        output
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn is_white(bgra: &[u8]) -> bool {
    bgra[..3].iter().all(|v| *v > 200)
}

/// Milliseconds where the square appears.
fn flashes(path: &Path) -> Vec<i64> {
    let mut t = Thumbnails::open(path, (160, 160)).unwrap();
    let frames = clip_info(path).unwrap().duration * 60 / SECOND;
    let mut found = Vec::new();
    let mut before = true;
    // Every third frame, on the odd ones to stay away from the edges.
    for i in (0..frames).step_by(3) {
        let at = i * SECOND / 60 + SECOND / 120;
        let white = is_white(&t.at(at, true).unwrap().unwrap().bgra);
        if white && !before {
            found.push(at / 10_000);
        }
        before = white;
    }
    found
}

/// Milliseconds where the beep of an audio track starts.
fn beeps(path: &Path, track: usize) -> Vec<i64> {
    let ms = clip_info(path).unwrap().duration / 10_000;
    let p = peaks(path, track, ms as usize / 5).unwrap();
    let loud: Vec<bool> = p.iter().map(|v| *v > 0.1).collect();
    (10..loud.len()).filter(|&i| loud[i] && !loud[i - 10..i].contains(&true)).map(|i| i as i64 * 5).collect()
}

fn assert_near(got: &[i64], expected: &[i64], tolerance: i64) {
    let ok = got.len() == expected.len() && got.iter().zip(expected).all(|(g, e)| (g - e).abs() <= tolerance);
    assert!(ok, "{got:?} instead of {expected:?}");
}

#[test]
fn thumbnails_show_the_right_moment() {
    let f = Folder::new(5);
    assert_near(&flashes(&f.source()), &[1000, 2000, 3000, 4000], 60);
    let mut t = Thumbnails::open(&f.source(), (160, 160)).unwrap();
    let frame = t.at(3 * SECOND + SECOND / 2, false).unwrap().unwrap();
    assert_eq!((frame.width, frame.height, frame.pts), (160, 88, 2 * SECOND));
    assert_eq!(frame.bgra.len(), 160 * 88 * 4);
    // The picture gets lighter towards the bottom: this one is not upside down.
    let grey = |row: usize| frame.bgra[(row * 160 + 150) * 4];
    assert!(grey(85) > grey(5) + 40, "{} {}", grey(5), grey(85));
}

#[test]
fn the_wave_shows_the_beeps() {
    let f = Folder::new(4);
    for track in 0..3 {
        assert_near(&beeps(&f.source(), track), &[1000, 2000, 3000], 30);
    }
}

#[test]
fn a_clip_shrinks_under_the_limit_and_stays_in_sync() {
    let f = Folder::new(10);
    let limit = 1_500_000;
    let out = f.export(1500, Some(9500), ExportSize::MaxBytes(limit), &[]);
    let size = fs::metadata(&out).unwrap().len();
    // Often far below: flat pictures like these do not need the whole budget.
    assert!(size <= limit, "{size}");
    let info = clip_info(&out).unwrap();
    assert!((info.duration / 10_000 - 8000).abs() < 40, "{}", info.duration);
    assert_eq!(info.audio, [AudioTrack::Mix]);
    let expected: Vec<i64> = (0..8).map(|s| 500 + s * 1000).collect();
    assert_near(&flashes(&out), &expected, 60);
    assert_near(&beeps(&out, 0), &expected, 30);
}

#[test]
fn a_fixed_rate_keeps_the_separate_tracks() {
    let f = Folder::new(5);
    let out = f.export(0, None, ExportSize::Kbps(2000), &[]);
    assert_eq!(clip_info(&out).unwrap().audio.len(), 3);
    assert_near(&flashes(&out), &[1000, 2000, 3000, 4000], 60);
    assert_near(&beeps(&out, 2), &[1000, 2000, 3000, 4000], 30);
}

/// Bursts and gaps, as in a real capture: pictures at 0, 37, 39, 43, 57 ms, and so on.
const UNEVEN: [i64; 5] = [0, 20, 6, -7, -10];

#[test]
fn uneven_pictures_are_all_exported() {
    let f = Folder::with_shifts(5, &UNEVEN);
    let times = |path: &Path| -> Vec<i64> {
        Mp4Reader::open(path).unwrap().samples(0).iter().map(|s| s.pts / 10_000).collect()
    };
    let out = f.export(0, None, ExportSize::Kbps(2000), &[]);
    assert_near(&times(&out), &times(&f.source()), 2);
    assert_near(&flashes(&out), &[1000, 2000, 3000, 4000], 60);
}

#[test]
fn uneven_pictures_play_to_the_end() {
    let f = Folder::with_shifts(3, &UNEVEN);
    let (send, events) = channel();
    let player = Player::open(&f.source(), (320, 320), Box::new(move |e| drop(send.send(e)))).unwrap();
    player.set_volumes(&[TrackVolume { track: 0, percent: 1 }]);
    player.play();
    let mut last = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(10)).expect("the player is silent") {
            PlayerEvent::Frame(f) => last = f.pts,
            PlayerEvent::Ended => break,
            PlayerEvent::Failed(e) => panic!("{e}"),
        }
    }
    assert!(last > 3 * SECOND - SECOND / 10, "{last}");
}

#[test]
fn a_slow_window_still_gets_the_last_picture() {
    let f = Folder::new(2);
    let (send, events) = channel();
    let event = move |e| {
        if matches!(e, PlayerEvent::Frame(_)) {
            std::thread::sleep(Duration::from_millis(350));
        }
        drop(send.send(e));
    };
    let player = Player::open(&f.source(), (320, 320), Box::new(event)).unwrap();
    player.set_volumes(&[TrackVolume { track: 0, percent: 1 }]);
    player.play();
    let mut last = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(10)).expect("the player is silent") {
            PlayerEvent::Frame(f) => last = f.pts,
            PlayerEvent::Ended => break,
            PlayerEvent::Failed(e) => panic!("{e}"),
        }
    }
    assert!((2 * SECOND - SECOND / 30..2 * SECOND).contains(&last), "{last}");
}

#[test]
fn volumes_change_the_mix_and_not_the_picture() {
    let f = Folder::new(6);
    let loudest = |path: &Path| peaks(path, 0, 1).unwrap()[0];
    let one = loudest(&f.source());

    let out = f.export(2500, None, ExportSize::Original, &[(2, 0)]);
    let info = clip_info(&out).unwrap();
    // A muted microphone must not stay in the file as a separate track.
    assert_eq!(info.audio, [AudioTrack::Mix]);
    assert_eq!((info.width, info.height), (640, 352));
    assert!((loudest(&out) - one).abs() < 0.05, "{} {one}", loudest(&out));
    assert_near(&beeps(&out, 0), &[500, 1500, 2500], 30);
    assert_near(&flashes(&out), &[500, 1500, 2500], 60);

    let both = loudest(&f.export(0, None, ExportSize::Original, &[(1, 50), (2, 200)]));
    assert!((both / one - 2.5).abs() < 0.2, "{both} {one}");
}

#[test]
fn the_voices_of_friends_stay_when_another_volume_changes() {
    let loudest = |path: &Path| peaks(path, 0, 1).unwrap()[0];
    let f = Folder::with_voices(4, false);
    let one = loudest(&f.source());
    let times = |path: &Path, expected: f32| {
        let loud = loudest(path) / one;
        assert!((loud - expected).abs() < 0.2, "{loud} instead of {expected}");
    };
    // Left alone, all four are copied.
    let out = f.export(0, None, ExportSize::Original, &[]);
    assert_eq!(clip_info(&out).unwrap().audio, FOUR);
    // Without the microphone: the game and the voices.
    times(&f.export(0, None, ExportSize::Original, &[(2, 0)]), 2.0);
    // Without the voices, or with only them.
    times(&f.export(0, None, ExportSize::Original, &[(3, 0)]), 2.0);
    times(&f.export(0, None, ExportSize::Original, &[(1, 0), (2, 0), (3, 200)]), 2.0);

    let mut job = montage(&f, TransitionKind::Cut);
    job.pieces.truncate(1);
    job.pieces[0].volumes = vec![TrackVolume { track: 2, percent: 0 }];
    job.fade_in_ms = 100;
    run_edit(&job);
    times(&job.output, 2.0);
}

#[test]
fn a_silent_track_of_voices_changes_nothing() {
    let f = Folder::with_voices(4, true);
    let loudest = |path: &Path, track| peaks(path, track, 1).unwrap()[0];
    assert!(loudest(&f.source(), 3) < 0.01);
    let out = f.export(0, None, ExportSize::Original, &[(2, 0)]);
    assert!((loudest(&out, 0) - loudest(&f.source(), 0)).abs() < 0.05);
    assert_near(&beeps(&out, 0), &[1000, 2000, 3000], 30);
}

#[test]
fn the_player_plays_pauses_and_seeks() {
    let f = Folder::new(6);
    let (send, events) = channel();
    let started = Instant::now();
    let player = Player::open(
        &f.source(),
        (320, 320),
        Box::new(move |e| {
            let _ = send.send((started.elapsed(), e));
        }),
    );
    let player = player.unwrap();
    let next = || events.recv_timeout(Duration::from_secs(10)).expect("the player is silent");
    let frame = || match next() {
        (at, PlayerEvent::Frame(f)) => (at, f),
        (_, PlayerEvent::Ended) => panic!("ended"),
        (_, PlayerEvent::Failed(e)) => panic!("{e}"),
    };
    assert_eq!(frame().1.pts, 0);
    println!("first picture after {} ms", started.elapsed().as_millis());

    // Almost silent: the tests may run while somebody is at the PC.
    player.set_volumes(&[TrackVolume { track: 0, percent: 1 }]);
    player.seek(3 * SECOND + SECOND / 20);
    let (_, f3) = frame();
    assert_eq!(f3.pts, 3 * SECOND + SECOND / 20);
    assert!(is_white(&f3.bgra));

    player.set_end(Some(5 * SECOND));
    player.play();
    frame();
    let (first, begin) = frame();
    let (mut last, mut end, mut count) = (first, begin.pts, 1);
    loop {
        match next() {
            (at, PlayerEvent::Frame(f)) => {
                assert!(f.pts > end);
                (last, end, count) = (at, f.pts, count + 1);
            }
            (_, PlayerEvent::Ended) => break,
            (_, PlayerEvent::Failed(e)) => panic!("{e}"),
        }
    }
    let real = (last - first).as_millis() as i64;
    let shown = (end - begin.pts) / 10_000;
    println!("{count} pictures, {shown} ms of clip in {real} ms");
    assert!((real - shown).abs() < 100, "{real} {shown}");
    assert!(end > 5 * SECOND - SECOND / 10);

    player.play();
    assert_eq!(frame().1.pts, 0, "starts over");
    player.pause();
    std::thread::sleep(Duration::from_millis(300));
    events.try_iter().for_each(drop);
    std::thread::sleep(Duration::from_millis(200));
    assert!(events.try_recv().is_err(), "goes on while paused");
}

/// Seconds 0 to 2 of the test clip, then 2.5 to 4.5, with half a second in common: 3.5 seconds, and what happens in the
/// second piece is one second earlier.
fn montage(f: &Folder, kind: TransitionKind) -> EditJob {
    let piece = |start_ms, end_ms| Piece {
        source: f.source(),
        start_ms,
        end_ms: Some(end_ms),
        volumes: Vec::new(),
        transition: Transition { kind, ms: 500 },
    };
    let output = f.0.join("montage.mp4");
    let _ = fs::remove_file(&output);
    EditJob {
        pieces: vec![piece(0, 2000), piece(2500, 4500)],
        shape: Shape::Original,
        texts: Vec::new(),
        music: None,
        fade_in_ms: 0,
        fade_out_ms: 0,
        size: ExportSize::Original,
        output,
        copy: false,
    }
}

fn run_edit(job: &EditJob) -> clip_media::ClipInfo {
    let start = Instant::now();
    let mut last = 0;
    let bytes = export_edit(job, &mut |p| last = p).unwrap();
    assert_eq!(bytes, fs::metadata(&job.output).unwrap().len());
    assert!(last >= 90, "{last}");
    let info = clip_info(&job.output).unwrap();
    println!("montage {:?} {:?}: {bytes} bytes, {info:?}, {} ms", job.shape, job.size, start.elapsed().as_millis());
    info
}

#[test]
fn two_pieces_become_one_and_stay_in_sync() {
    let f = Folder::new(5);
    let job = montage(&f, TransitionKind::Fade);
    let info = run_edit(&job);
    assert_eq!((info.width, info.height, info.audio.as_slice()), (640, 352, &[AudioTrack::Mix][..]));
    assert!((info.duration / 10_000 - 3500).abs() < 40, "{}", info.duration);
    assert_near(&flashes(&job.output), &[1000, 2000, 3000], 60);
    assert_near(&beeps(&job.output, 0), &[1000, 2000, 3000], 30);
}

#[test]
fn a_vertical_montage_with_a_text_fits_in_a_limit() {
    let f = Folder::new(5);
    let text = Text {
        text: "\u{2588}\u{2588}\u{2588}".into(),
        start_ms: 1200,
        end_ms: Some(1800),
        x: 500,
        y: 150,
        size: 150,
        color: [255; 3],
        style: TextStyle::Plain,
        motion: TextMotion::None,
        font: String::new(),
    };
    let job = EditJob {
        shape: Shape::Vertical(Framing { zoom: 0, position: 50 }),
        texts: vec![text],
        fade_in_ms: 300,
        size: ExportSize::MaxBytes(1_000_000),
        ..montage(&f, TransitionKind::Cut)
    };
    let info = run_edit(&job);
    assert!(fs::metadata(&job.output).unwrap().len() <= 1_000_000);
    assert_eq!(info.width * 16 / 9, info.height);
    assert!((info.duration / 10_000 - 4000).abs() < 40, "{}", info.duration);

    // Brightness of a point, in thousandths of the sides.
    let mut t = Thumbnails::open(&job.output, (640, 640)).unwrap();
    let mut light = |ms: i64, x: u32, y: u32| {
        let p = t.at(ms * SECOND / 1000, true).unwrap().unwrap();
        p.bgra[((y * p.height / 1000 * p.width + x * p.width / 1000) * 4) as usize]
    };
    assert!(light(0, 500, 500) < 25, "it starts from black");
    assert!(light(1500, 500, 150) > 220 && light(1100, 500, 150) < 180, "the text");
    // The white square of the clip, in the corner of the picture in the middle.
    assert!(light(1050, 10, 370) > 200 && light(1500, 10, 370) < 200, "the picture");
}

#[test]
fn music_alone_does_not_touch_the_picture() {
    let f = Folder::new(5);
    // Any file with sound can be the music: here the clip itself. Its beeps come a quarter of a second after those of
    // the clip, never together: their waves would be exactly opposite, and the sum would be silence.
    let music = Music {
        path: f.source(),
        from_ms: 250,
        start_ms: 0,
        end_ms: None,
        percent: 100,
        repeat: false,
        fade_in_ms: 0,
        fade_out_ms: 0,
        duck: false,
    };
    let mut job = EditJob { music: Some(music), ..montage(&f, TransitionKind::Cut) };
    job.pieces.truncate(1);
    job.pieces[0].start_ms = 1500;
    job.pieces[0].end_ms = Some(4500);
    run_edit(&job);
    assert_near(&beeps(&job.output, 0), &[500, 750, 1500, 1750, 2500, 2750], 30);
    // The same packets of the source, from the keyframe before the cut.
    let (mut a, mut b) = (Mp4Reader::open(&f.source()).unwrap(), Mp4Reader::open(&job.output).unwrap());
    assert_eq!(a.packet(0, 100).unwrap().data, b.packet(0, 100).unwrap().data);
}

#[test]
fn a_montage_plays_like_its_export() {
    let f = Folder::new(5);
    let (send, events) = channel();
    let job = EditJob {
        shape: Shape::Vertical(Framing { zoom: 100, position: 0 }),
        pieces: montage(&f, TransitionKind::SlideLeft)
            .pieces
            .into_iter()
            .map(|p| Piece { volumes: vec![TrackVolume { track: 0, percent: 1 }], ..p })
            .collect(),
        ..montage(&f, TransitionKind::Cut)
    };
    let player = Player::open_edit(&job, (320, 320), Box::new(move |e| drop(send.send(e)))).unwrap();
    let next = || events.recv_timeout(Duration::from_secs(10)).expect("the player is silent");
    let PlayerEvent::Frame(first) = next() else { panic!("no picture") };
    assert_eq!((first.width, first.height, first.pts), (180, 320, 0));
    player.seek(3 * SECOND + SECOND / 20);
    let PlayerEvent::Frame(third) = next() else { panic!("no picture") };
    assert!(is_white(&third.bgra));
    player.play();
    let mut last = 0;
    loop {
        match next() {
            PlayerEvent::Frame(f) => last = f.pts,
            PlayerEvent::Ended => break,
            PlayerEvent::Failed(e) => panic!("{e}"),
        }
    }
    assert!(last > 3 * SECOND + SECOND * 4 / 10, "{last}");
}

/// Waits until the player has closed everything because of the pause.
fn wait_for_rest(player: &Player) {
    let start = Instant::now();
    while !player.is_resting() {
        assert!(start.elapsed() < Duration::from_secs(10), "it does not rest");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn after_a_long_pause_the_player_goes_on_from_there() {
    let f = Folder::new(6);
    let (send, events) = channel();
    let player = Player::open(&f.source(), (320, 320), Box::new(move |e| drop(send.send(e)))).unwrap();
    let next = || events.recv_timeout(Duration::from_secs(10)).expect("the player is silent");
    let frame = || match next() {
        PlayerEvent::Frame(f) => f,
        PlayerEvent::Ended => panic!("ended"),
        PlayerEvent::Failed(e) => panic!("{e}"),
    };
    assert_eq!(frame().pts, 0);
    player.set_volumes(&[TrackVolume { track: 0, percent: 1 }]);
    let at = 3 * SECOND + SECOND / 20;
    player.seek(at);
    let before = frame();
    player.rest_after(Duration::from_millis(100));
    wait_for_rest(&player);
    // None of these needs the clip.
    player.pause();
    player.set_volumes(&[TrackVolume { track: 0, percent: 2 }]);
    player.set_end(Some(4 * SECOND));
    std::thread::sleep(Duration::from_millis(200));
    assert!(player.is_resting());
    assert!(events.try_recv().is_err(), "a rest is not something to show");

    player.play();
    let after = frame();
    assert_eq!((after.pts, after.bgra == before.bgra), (at, true));
    assert!(!player.is_resting());
    let mut last = after.pts;
    loop {
        match next() {
            PlayerEvent::Frame(f) => last = f.pts,
            PlayerEvent::Ended => break,
            PlayerEvent::Failed(e) => panic!("{e}"),
        }
    }
    assert!((4 * SECOND - SECOND / 10..4 * SECOND).contains(&last), "the end was forgotten: {last}");

    // At the end, a rest changes nothing: it starts over.
    wait_for_rest(&player);
    player.play();
    assert_eq!(frame().pts, 0);
    player.pause();
    wait_for_rest(&player);
    events.try_iter().for_each(drop);
    player.seek(SECOND + SECOND / 20);
    let one = frame();
    assert_eq!(one.pts, SECOND + SECOND / 20);
    assert!(is_white(&one.bgra));
    std::thread::sleep(Duration::from_millis(50));
    assert!(events.try_recv().is_err(), "a seek does not start the playback");
}

#[test]
fn the_pictures_follow_the_size_of_the_window() {
    let f = Folder::new(4);
    let job = montage(&f, TransitionKind::Cut);
    for edit in [false, true] {
        let (send, events) = channel();
        let event = Box::new(move |e| drop(send.send(e)));
        let small = (320, 180);
        let player = if edit { Player::open_edit(&job, small, event) } else { Player::open(&f.source(), small, event) };
        let player = player.unwrap();
        let frame = || match events.recv_timeout(Duration::from_secs(10)).expect("the player is silent") {
            PlayerEvent::Frame(f) => f,
            PlayerEvent::Ended => panic!("ended"),
            PlayerEvent::Failed(e) => panic!("{e}"),
        };
        player.set_volumes(&[TrackVolume { track: 0, percent: 1 }]);
        assert!(frame().height <= 180);
        let at = SECOND + SECOND / 20;
        player.seek(at);
        assert!(frame().height <= 180);
        // In a pause: the same moment, larger.
        player.set_size((640, 352));
        let large = frame();
        assert_eq!((large.width, large.height, large.pts), (640, 352, at));
        assert_eq!(large.bgra.len(), 640 * 352 * 4);
        assert!(is_white(&large.bgra));
        // The same size again is nothing new.
        player.set_size((640, 352));
        std::thread::sleep(Duration::from_millis(200));
        assert!(events.try_recv().is_err());
        // During a rest too, and it stays paused.
        player.rest_after(Duration::ZERO);
        wait_for_rest(&player);
        player.rest_after(Duration::from_secs(30));
        player.set_size(small);
        let back = frame();
        assert_eq!((back.height <= 180, back.pts), (true, at));
        // While playing it goes on, without going back.
        if !edit {
            player.play();
            let mut last = frame().pts;
            player.set_size((640, 352));
            let start = Instant::now();
            loop {
                let f = frame();
                assert!(f.pts > last, "{} after {last}", f.pts);
                last = f.pts;
                if f.height == 352 {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(2), "it stays small");
            }
        }
    }
}

#[test]
fn a_clip_deleted_during_the_rest_is_an_error() {
    let f = Folder::new(2);
    let (send, events) = channel();
    let player = Player::open(&f.source(), (320, 320), Box::new(move |e| drop(send.send(e)))).unwrap();
    let next = || events.recv_timeout(Duration::from_secs(10)).expect("the player is silent");
    assert!(matches!(next(), PlayerEvent::Frame(_)));
    player.rest_after(Duration::ZERO);
    wait_for_rest(&player);
    fs::remove_file(f.source()).unwrap();
    player.play();
    assert!(matches!(next(), PlayerEvent::Failed(_)));
}

#[test]
fn a_montage_rests_too() {
    let f = Folder::new(5);
    let (send, events) = channel();
    let mut job = montage(&f, TransitionKind::Cut);
    // Almost silent, as above.
    job.pieces.iter_mut().for_each(|p| p.volumes = vec![TrackVolume { track: 0, percent: 1 }]);
    let player = Player::open_edit(&job, (320, 320), Box::new(move |e| drop(send.send(e)))).unwrap();
    let frame = || match events.recv_timeout(Duration::from_secs(10)).expect("the player is silent") {
        PlayerEvent::Frame(f) => f,
        PlayerEvent::Ended => panic!("ended"),
        PlayerEvent::Failed(e) => panic!("{e}"),
    };
    assert_eq!(frame().pts, 0);
    let at = 3 * SECOND + SECOND / 20;
    player.seek(at);
    let before = frame();
    player.rest_after(Duration::from_millis(100));
    wait_for_rest(&player);
    player.seek(at);
    let after = frame();
    assert_eq!((after.pts, after.bgra == before.bgra), (at, true));
    wait_for_rest(&player);
    player.play();
    assert_eq!(frame().pts, at);
    assert!(frame().pts > at);
}

/// The numbers are for whoever reads the log. What must hold is that low latency would lose nothing.
#[test]
fn low_latency_gives_the_same_pictures() {
    let f = Folder::new(4);
    // Made by the encoder of Windows, which may store the pictures in another order.
    let exported = f.export(0, None, ExportSize::Kbps(2000), &[]);
    // Pictures of a test pattern stored in another order. Our own clips never are.
    let reordered = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reordered.mp4");
    for path in [f.source(), exported, reordered] {
        let [normal, fast] = [false, true].map(|low| decoder_pictures(&path, usize::MAX, low, |_| ()).unwrap());
        for p in [&normal, &fast] {
            let (rooms, used, first) = (&p.rooms, p.used, p.before_first);
            println!("GPU {}, room for {rooms:?}, {used} used, first after {first} packets", p.on_gpu);
        }
        assert_eq!((normal.out_of_order, fast.out_of_order), (0, 0), "{}", path.display());
        assert!(normal.same_as(&fast), "{normal:?}\n{fast:?}");
        assert_eq!((normal.jumps.len(), normal.left, fast.left), (8, 0, 0));
    }
}
