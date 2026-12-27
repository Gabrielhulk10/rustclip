//! Writes MP4 files from a test signal and from real encoders, and checks them with ffmpeg.
//! The tests that need ffmpeg do nothing if it is not installed.

#[path = "../examples/synthetic/mod.rs"]
mod synthetic;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use clip_core::{
    AudioTrack, ClipWriter, Codec, Error, Packet, PacketKind, StreamInfo, Ticks, TrackInfo, TICKS_PER_SEC,
};
use clip_storage::{mp4_clip_writer, mp4_writer, recover, Mp4Reader, Mp4Writer};
use synthetic::Signal;

const ZERO: Ticks = 77 * TICKS_PER_SEC;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let id = std::process::id();
        let dir = std::env::temp_dir().join(format!("clip-mp4-{name}-{id}-{n}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(program: &str, args: &[&str]) -> String {
    let out = Command::new(program).args(args).output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && errors.is_empty(), "{program}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

fn has_ffmpeg() -> bool {
    let found = |p| Command::new(p).arg("-version").output().is_ok();
    let ok = found("ffmpeg") && found("ffprobe");
    if !ok {
        eprintln!("skipped: ffmpeg is not installed");
    }
    ok
}

fn seconds(packets: Signal, secs: i64) -> impl Iterator<Item = Packet> {
    packets.take_while(move |p| p.pts - ZERO < secs * TICKS_PER_SEC)
}

fn write(writer: &mut Box<dyn ClipWriter>, packets: impl IntoIterator<Item = Packet>) {
    for p in packets {
        writer.write(&p).unwrap();
    }
}

fn str(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Boxes at the top of the file: name and position.
fn boxes(data: &[u8]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        out.push((String::from_utf8(data[at + 4..at + 8].to_vec()).unwrap(), at));
        assert!(size >= 8);
        at += size;
    }
    assert_eq!(at, data.len());
    out
}

fn names(data: &[u8]) -> Vec<String> {
    boxes(data).into_iter().map(|b| b.0).collect()
}

/// Start of each beep, in seconds. The end of the file, `end`, is not one.
fn beep_starts(path: &Path, end: f64) -> Vec<f64> {
    let out = Command::new("ffmpeg")
        .args(["-i", str(path), "-map", "0:a:0", "-af"])
        .args(["silencedetect=n=-30dB:d=0.3", "-f", "null", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter_map(|l| l.split("silence_end: ").nth(1))
        .filter_map(|l| l.split(' ').next()?.parse().ok())
        .filter(|t| *t < end - 0.05)
        .collect()
}

#[test]
fn index_goes_first_in_a_clip_and_last_in_a_recording() {
    let dir = TempDir::new("index");
    let info = synthetic::stream(&[AudioTrack::Mix]);
    let layout = |name: &str, expected| {
        let path = dir.file(name);
        let mut w = mp4_clip_writer(&path, &info, expected).unwrap();
        write(&mut w, seconds(Signal::new(ZERO, 1), 4));
        assert_eq!(w.path(), path);
        w.finish().unwrap();
        names(&fs::read(path).unwrap())
    };
    assert_eq!(layout("clip.mp4", 4 * TICKS_PER_SEC), ["ftyp", "moov", "free", "free", "mdat"]);
    assert_eq!(layout("recording.mp4", 0), ["ftyp", "free", "mdat", "moov"]);
}

#[test]
fn an_index_that_outgrows_its_space_goes_last() {
    let dir = TempDir::new("outgrown");
    let info = synthetic::stream(&[]);
    let path = dir.file("a.mp4");
    let mut w = mp4_clip_writer(&path, &info, 1).unwrap();
    // Uneven times: every frame needs its own entry.
    let packets = seconds(Signal::new(ZERO, 0), 40).enumerate().map(|(i, mut p)| {
        p.dts += (i as i64 % 5) * 1000;
        p.pts = p.dts;
        p
    });
    write(&mut w, packets);
    w.finish().unwrap();
    assert_eq!(names(&fs::read(&path).unwrap()), ["ftyp", "free", "free", "mdat", "moov"]);
    if has_ffmpeg() {
        run("ffmpeg", &["-v", "warning", "-i", str(&path), "-f", "null", "-"]);
    }
}

#[test]
fn partial_files_are_removed_and_existing_files_are_kept() {
    let dir = TempDir::new("partial");
    let info = synthetic::stream(&[AudioTrack::Mix]);
    let path = dir.file("a.mp4");
    let count = || fs::read_dir(&dir.0).unwrap().count();

    let mut w = mp4_writer(&path, &info).unwrap();
    write(&mut w, seconds(Signal::new(ZERO, 1), 1));
    assert!(!path.exists());
    assert_eq!(count(), 1);
    drop(w);
    assert_eq!(count(), 0);

    let mut w = mp4_writer(&path, &info).unwrap();
    // No keyframe: nothing that can be decoded.
    write(&mut w, seconds(Signal::new(ZERO, 1), 1).skip(1));
    assert_eq!(w.finish(), Err(Error::NothingToSave));
    assert_eq!(count(), 0);

    fs::write(&path, b"someone else's file").unwrap();
    assert!(mp4_writer(&path, &info).is_err());
    fs::remove_file(&path).unwrap();

    // The name is taken while the clip is being written: both files survive.
    let mut w = mp4_writer(&path, &info).unwrap();
    write(&mut w, seconds(Signal::new(ZERO, 1), 1));
    fs::write(&path, b"someone else's file").unwrap();
    assert!(w.finish().is_err());
    assert_eq!(fs::read(&path).unwrap(), b"someone else's file");
    assert_eq!(names(&fs::read(dir.file("a.mp4.part")).unwrap()).last().unwrap(), "moov");
}

#[test]
fn wrong_input_is_an_error() {
    let dir = TempDir::new("wrong");
    let path = dir.file("a.mp4");
    let audio_only = StreamInfo { tracks: synthetic::stream(&[AudioTrack::Mix]).tracks.split_off(1) };
    assert!(mp4_writer(&path, &audio_only).is_err());
    let mut w = mp4_writer(&path, &synthetic::stream(&[])).unwrap();
    let mut packet = Signal::new(ZERO, 0).next().unwrap();
    packet.track = 9;
    assert!(w.write(&packet).is_err());
}

#[test]
fn sound_stays_in_sync_through_holes_and_early_audio() {
    if !has_ffmpeg() {
        return;
    }
    let dir = TempDir::new("sync");
    let info = synthetic::stream(&[AudioTrack::Mix, AudioTrack::Game]);
    let beeps = |name: &str, skip_video: usize, keep: &dyn Fn(f64, &Packet) -> bool| {
        let path = dir.file(name);
        let mut w = mp4_writer(&path, &info).unwrap();
        let packets = seconds(Signal::new(ZERO, 2), 8)
            .skip(skip_video)
            .filter(|p| keep((p.pts - ZERO) as f64 / TICKS_PER_SEC as f64, p));
        write(&mut w, packets);
        w.finish().unwrap();
        run("ffmpeg", &["-v", "warning", "-i", str(&path), "-map", "0", "-f", "null", "-"]);
        let end = run("ffprobe", &["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(&path)]);
        beep_starts(&path, end.trim().parse().unwrap())
    };
    let check = |got: Vec<f64>, expected: &[f64]| {
        assert_eq!(got.len(), expected.len(), "{got:?}");
        for (g, e) in got.iter().zip(expected) {
            // The beeps of the signal start with an AAC frame, and the file can start one before the first picture.
            assert!((g - e).abs() < 0.043, "{got:?}");
        }
    };
    let audio = |p: &Packet| p.kind == PacketKind::Audio;
    let all = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    check(beeps("whole.mp4", 0, &|_, _| true), &all);
    // A microphone that disappears for a while.
    let hole = |t: f64, p: &Packet| !audio(p) || !(2.5..4.7).contains(&t);
    check(beeps("hole.mp4", 0, &hole), &[1.0, 2.0, 5.0, 6.0, 7.0]);
    // Sound that starts late, and ends early.
    let late = |t: f64, p: &Packet| !audio(p) || (1.7..6.5).contains(&t);
    check(beeps("late.mp4", 0, &late), &[2.0, 3.0, 4.0, 5.0, 6.0]);
    // Audio that starts long before the first keyframe, which here is at 2 seconds.
    let early = beeps("early.mp4", 30, &|_, _| true);
    check(early, &[1.0, 2.0, 3.0, 4.0, 5.0]);
}

#[test]
fn a_lost_group_of_frames_does_not_shift_the_rest() {
    if !has_ffmpeg() {
        return;
    }
    let dir = TempDir::new("lost");
    let path = dir.file("a.mp4");
    let mut w = mp4_writer(&path, &synthetic::stream(&[AudioTrack::Mix])).unwrap();
    let kept =
        seconds(Signal::new(ZERO, 1), 8).filter(|p| !(2 * TICKS_PER_SEC..4 * TICKS_PER_SEC).contains(&(p.pts - ZERO)));
    write(&mut w, kept);
    w.finish().unwrap();
    let times = run(
        "ffprobe",
        &["-v", "warning", "-select_streams", "v", "-show_entries", "packet=pts", "-of", "csv=p=0", str(&path)],
    );
    let times: Vec<i64> = times.lines().filter_map(|l| l.trim_end_matches(',').parse().ok()).collect();
    let expected: Vec<i64> = (0..120).chain(240..480).map(|f| f * 1500).collect();
    assert_eq!(times, expected);
}

/// Encodes with ffmpeg, takes the packets apart as an encoder on the PC would deliver them, writes them again and
/// checks that every frame decodes to the same picture at the same time.
fn round_trip(codec: Codec, encoder: &[&str], raw_format: &str, delimiters: &[&[u8]]) {
    if !has_ffmpeg() {
        return;
    }
    let dir = TempDir::new(raw_format);
    let (source, raw, out) = (dir.file("source.mp4"), dir.file("raw"), dir.file("out.mp4"));
    let input = ["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=322x182:r=60:d=2"];
    let args = [&input[..], &["-pix_fmt", "yuv420p"], encoder, &[str(&source)]].concat();
    let encoded = Command::new("ffmpeg").args(&args).output().unwrap();
    assert!(encoded.status.success(), "{}", String::from_utf8_lossy(&encoded.stderr));
    run("ffmpeg", &["-v", "error", "-i", str(&source), "-c", "copy", "-f", raw_format, str(&raw)]);

    let raw = fs::read(&raw).unwrap();
    // ffmpeg may put header units before the first delimiter.
    let mut starts = vec![0];
    starts.extend((8..raw.len()).filter(|i| delimiters.iter().any(|d| raw[*i..].starts_with(d))));
    starts.push(raw.len());
    let listing = run(
        "ffprobe",
        &["-v", "error", "-show_entries", "packet=pts_time,dts_time,flags", "-of", "csv=p=0", str(&source)],
    );
    let lines: Vec<&str> = listing.lines().collect();
    assert_eq!(starts.len() - 1, lines.len(), "one delimiter for each frame");

    let ticks = |s: &str| (s.parse::<f64>().unwrap() * TICKS_PER_SEC as f64).round() as i64;
    let packets = lines.iter().zip(starts.windows(2)).map(|(line, range)| {
        let fields: Vec<&str> = line.split(',').collect();
        Packet {
            track: 0,
            kind: if fields[2].starts_with('K') { PacketKind::Keyframe } else { PacketKind::Delta },
            pts: ZERO + ticks(fields[0]),
            dts: ZERO + ticks(fields[1]),
            duration: TICKS_PER_SEC / 60,
            data: raw[range[0]..range[1]].into(),
        }
    });
    let info = StreamInfo {
        tracks: vec![TrackInfo::Video {
            codec,
            width: 322,
            height: 182,
            fps: 60,
            // Taken from the first keyframe.
            header: Vec::new(),
        }],
    };
    let mut w = mp4_writer(&out, &info).unwrap();
    write(&mut w, packets);
    w.finish().unwrap();

    let decoded = |path: &Path| {
        let list = run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-i",
                str(path),
                "-fps_mode",
                "passthrough",
                "-enc_time_base",
                "1:90000",
                "-f",
                "framemd5",
                "-",
            ],
        );
        let frames: Vec<(i64, String)> = list
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let f: Vec<&str> = l.split(',').map(str::trim).collect();
                (f[2].parse().unwrap(), f[5].to_owned())
            })
            .collect();
        assert_eq!(frames.len(), 120);
        frames
    };
    let (a, b) = (decoded(&source), decoded(&out));
    for (i, (a, b)) in a.iter().zip(&b).enumerate() {
        assert_eq!(a.1, b.1, "picture {i}");
        assert!((a.0 - b.0).abs() <= 1, "time of picture {i}: {} {}", a.0, b.0);
    }
    let field = |path: &Path| {
        run(
            "ffprobe",
            &[
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,codec_tag_string,profile,level,pix_fmt,width,height,has_b_frames",
                "-of",
                "csv=p=0",
                str(path),
            ],
        )
    };
    assert_eq!(field(&source), field(&out));
}

#[test]
fn h264_with_reordered_frames() {
    let x264 = ["-c:v", "libx264", "-bf", "3", "-g", "30", "-x264-params", "aud=1"];
    round_trip(Codec::H264, &x264, "h264", &[&[0, 0, 0, 1, 9]]);
}

#[test]
fn h264_as_hardware_encoders_make_it() {
    let x264 = ["-c:v", "libx264", "-bf", "0", "-g", "120", "-profile:v", "main", "-x264-params", "aud=1"];
    round_trip(Codec::H264, &x264, "h264", &[&[0, 0, 0, 1, 9]]);
}

#[test]
fn hevc() {
    let x265 = ["-c:v", "libx265", "-tag:v", "hvc1", "-x265-params", "aud=1:bframes=0:log-level=none"];
    round_trip(Codec::Hevc, &x265, "hevc", &[&[0, 0, 0, 1, 0x46]]);
}

#[test]
fn hevc_10_bit() {
    let x265 = [
        "-c:v",
        "libx265",
        "-tag:v",
        "hvc1",
        "-pix_fmt",
        "yuv420p10le",
        "-x265-params",
        "aud=1:bframes=3:log-level=none",
    ];
    round_trip(Codec::Hevc, &x265, "hevc", &[&[0, 0, 0, 1, 0x46]]);
}

#[test]
fn av1() {
    let svt = ["-c:v", "libsvtav1", "-preset", "10", "-svtav1-params", "pred-struct=1"];
    round_trip(Codec::Av1, &svt, "obu", &[&[0x12, 0, 0x0A], &[0x12, 0, 0x32]]);
}

#[test]
fn what_was_written_reads_back_the_same() {
    let dir = TempDir::new("read");
    let path = dir.file("a.mp4");
    let info = synthetic::stream(&[AudioTrack::Mix, AudioTrack::Microphone]);
    let sent: Vec<Packet> = seconds(Signal::new(ZERO, 2), 5).collect();
    let mut w = mp4_writer(&path, &info).unwrap();
    write(&mut w, sent.clone());
    w.finish().unwrap();

    let mut r = Mp4Reader::open(&path).unwrap();
    assert_eq!(*r.info(), info);
    assert_eq!(r.duration(), 5 * TICKS_PER_SEC);
    for track in 0..3 {
        let sent: Vec<&Packet> = sent.iter().filter(|p| usize::from(p.track) == track).collect();
        assert_eq!(r.samples(track).len(), sent.len());
        for (i, s) in sent.iter().enumerate() {
            let got = r.packet(track, i).unwrap();
            assert_eq!((got.kind, &got.data), (s.kind, &s.data));
            assert!((got.pts + ZERO - s.pts).abs() < 1000, "track {track}, packet {i}");
        }
    }
}

#[test]
fn a_damaged_file_is_an_error_and_not_a_panic() {
    let dir = TempDir::new("damaged");
    let path = dir.file("a.mp4");
    let mut w = mp4_writer(&path, &synthetic::stream(&[AudioTrack::Mix])).unwrap();
    write(&mut w, seconds(Signal::new(ZERO, 1), 1));
    w.finish().unwrap();
    let good = fs::read(&path).unwrap();
    let index = boxes(&good).last().unwrap().1;
    // The index alone, with every byte broken in turn.
    for at in 0..good.len() - index {
        let mut bad = good[index..].to_vec();
        bad[at] ^= 0xFF;
        fs::write(&path, &bad).unwrap();
        if let Ok(mut r) = Mp4Reader::open(&path) {
            for track in 0..r.info().tracks.len() {
                let _ = r.packet(track, 0);
            }
        }
    }
    fs::write(&path, &good[..index]).unwrap();
    assert!(Mp4Reader::open(&path).is_err());
}

#[test]
fn a_hidden_start_is_skipped_by_players() {
    let dir = TempDir::new("hidden");
    let path = dir.file("a.mp4");
    let mut w = Mp4Writer::create(&path, &synthetic::stream(&[AudioTrack::Mix]), 0).unwrap();
    w.hide_start(3 * TICKS_PER_SEC / 2);
    let mut w: Box<dyn ClipWriter> = Box::new(w);
    write(&mut w, seconds(Signal::new(ZERO, 1), 5));
    w.finish().unwrap();
    let r = Mp4Reader::open(&path).unwrap();
    assert_eq!(r.samples(0)[0].pts, -3 * TICKS_PER_SEC / 2);
    assert_eq!(r.duration(), 7 * TICKS_PER_SEC / 2);
    if has_ffmpeg() {
        let got = beep_starts(&path, 3.5);
        assert!(got.len() == 3 && (got[0] - 0.5).abs() < 0.03, "{got:?}");
        let list = run("ffmpeg", &["-v", "error", "-i", str(&path), "-map", "0:v", "-f", "framemd5", "-"]);
        assert_eq!(list.lines().filter(|l| !l.starts_with('#')).count(), 210);
    }
}

/// Everything a reader can tell about a file, except where the data is.
fn content(path: &Path) -> (StreamInfo, Vec<Vec<Packet>>) {
    let mut r = Mp4Reader::open(path).unwrap();
    let tracks = (0..r.info().tracks.len()).map(|t| {
        let count = r.samples(t).len();
        (0..count).map(|i| r.packet(t, i).unwrap()).collect()
    });
    let tracks = tracks.collect();
    (r.info().clone(), tracks)
}

/// A capture that is not regular: uneven times, a hole in the video and one in a microphone.
fn uneven(secs: i64) -> impl Iterator<Item = Packet> {
    let mut frame = 0;
    seconds(Signal::new(ZERO, 2), secs).filter_map(move |mut p| {
        let at = p.pts - ZERO;
        if p.track == 0 {
            frame += 1;
            p.pts += [0, 20, 6, -7, -10][(frame - 1) % 5] * TICKS_PER_SEC / 1000;
            p.dts = p.pts;
            // Longer than two fragments.
            return (!(6 * TICKS_PER_SEC..16 * TICKS_PER_SEC).contains(&at)).then_some(p);
        }
        (p.track != 2 || !(3 * TICKS_PER_SEC..20 * TICKS_PER_SEC).contains(&at)).then_some(p)
    })
}

#[test]
fn a_recording_is_the_same_file_as_a_clip() {
    let dir = TempDir::new("same");
    let info = synthetic::stream(&[AudioTrack::Mix, AudioTrack::Microphone]);
    let save = |name: &str, expected| {
        let path = dir.file(name);
        let mut w = mp4_clip_writer(&path, &info, expected).unwrap();
        write(&mut w, uneven(25));
        w.finish().unwrap();
        path
    };
    let (clip, recording) = (save("clip.mp4", 30 * TICKS_PER_SEC), save("recording.mp4", 0));
    let (a, b) = (content(&clip), content(&recording));
    assert_eq!(a.0, b.0);
    for (a, b) in a.1.iter().zip(&b.1) {
        let all =
            |p: &[Packet]| p.iter().map(|p| (p.kind, p.pts, p.dts, p.duration, p.data.clone())).collect::<Vec<_>>();
        assert!(all(a) == all(b), "{} and {} packets", a.len(), b.len());
    }
    assert_eq!(names(&fs::read(&recording).unwrap()), ["ftyp", "free", "mdat", "moov"]);
    if has_ffmpeg() {
        // One track at a time: ffmpeg can mix the tracks in another order, because the data is placed differently.
        for track in ["0:0", "0:1", "0:2"] {
            let args =
                |p| ["-v", "warning", "-i", str(p), "-map", track, "-fps_mode", "passthrough", "-f", "framemd5", "-"];
            assert!(run("ffmpeg", &args(&clip)) == run("ffmpeg", &args(&recording)), "track {track}");
        }
    }
}

/// Stops a recording as a crash would, after `secs`, and gives its folder, the partial file and what was sent.
fn crash(name: &str, secs: i64, busy_blocks: usize) -> (TempDir, PathBuf, Vec<Packet>) {
    let dir = TempDir::new(name);
    let path = dir.file("Game").join("Game 1.mp4");
    let mut signal = Signal::new(ZERO, 2);
    signal.busy_blocks = busy_blocks;
    let sent: Vec<Packet> = seconds(signal, secs).collect();
    let mut w = mp4_writer(&path, &synthetic::stream(&[AudioTrack::Mix, AudioTrack::Microphone])).unwrap();
    write(&mut w, sent.clone());
    let part = path.with_extension("mp4.part");
    leave_partial(w, &part, (secs as usize - 1) / 2);
    (dir, part, sent)
}

/// How many fragments are all there. The size of the data is the last thing written, after the index: a copy made
/// meanwhile can have one without the other.
fn complete_fragments(data: &[u8]) -> usize {
    let (mut at, mut complete) = (0, 0);
    while let Some(head) = data.get(at..at + 8) {
        let size = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        if size < 8 || at + size > data.len() {
            break;
        }
        complete += usize::from(&head[4..] == b"mdat");
        at += size;
    }
    complete
}

/// Leaves the partial file as a crash would, with at least this many complete fragments.
fn leave_partial(w: Box<dyn ClipWriter>, part: &Path, fragments: usize) {
    // The index of each two seconds is written after the disk has confirmed them, which can take a while.
    let start = Instant::now();
    let left = loop {
        let data = fs::read(part).unwrap();
        if complete_fragments(&data) >= fragments {
            break data;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "the disk confirms nothing");
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(w);
    fs::write(part, left).unwrap();
}

#[test]
fn a_recording_survives_a_crash() {
    let (dir, part, sent) = crash("crash", 11, 90);
    let whole = fs::read(&part).unwrap();
    if has_ffmpeg() {
        // Even without being recovered.
        run("ffmpeg", &["-v", "error", "-i", str(&part), "-map", "0", "-f", "null", "-"]);
    }
    let saved = recover(&dir.0);
    assert_eq!(saved, [part.with_extension("")]);
    assert!(!part.exists());
    assert_eq!(names(&fs::read(&saved[0]).unwrap()), ["ftyp", "free", "mdat", "moov"]);
    let (info, tracks) = content(&saved[0]);
    assert_eq!(info, synthetic::stream(&[AudioTrack::Mix, AudioTrack::Microphone]));
    for (track, got) in tracks.iter().enumerate() {
        let sent: Vec<&Packet> = sent.iter().filter(|p| usize::from(p.track) == track).collect();
        let end = got.last().unwrap().pts;
        assert!((95..=101).contains(&(end * 10 / TICKS_PER_SEC)), "track {track} ends at {end}");
        for (g, s) in got.iter().zip(&sent) {
            assert_eq!((g.kind, &g.data), (s.kind, &s.data));
            assert!((g.pts + ZERO - s.pts).abs() < 1000);
        }
    }
    if has_ffmpeg() {
        run("ffmpeg", &["-v", "warning", "-i", str(&saved[0]), "-map", "0", "-f", "null", "-"]);
    }
    assert!(recover(&dir.0).is_empty(), "nothing left to do");

    // The computer can stop at any moment, also during the recovery, and the name can be taken meanwhile.
    let sealed = fs::read(&saved[0]).unwrap();
    let mut found = 0;
    for step in 0..60 {
        let mut data = whole[..whole.len() * step / 60].to_vec();
        if step % 2 == 1 {
            // What the disk did not confirm is often full of zeros.
            let len = data.len();
            data[len - len / 100..].fill(0);
        }
        if step == 59 {
            // The new index is there, but the file does not say it yet.
            data = sealed.clone();
            data[..48].copy_from_slice(&whole[..48]);
        }
        fs::write(&part, data).unwrap();
        for path in recover(&dir.0) {
            assert_eq!(path.file_name().unwrap(), "Game 1 (2).mp4");
            let (_, tracks) = content(&path);
            assert!(tracks[0].len() % 120 == 0 && tracks[0].len() >= found, "{}", tracks[0].len());
            found = tracks[0].len();
            fs::remove_file(path).unwrap();
        }
    }
    assert_eq!(found, 600);
}

#[test]
fn recovery_leaves_other_files_alone() {
    let dir = TempDir::new("others");
    let mut clip = mp4_clip_writer(&dir.file("clip.mp4"), &synthetic::stream(&[]), 4 * TICKS_PER_SEC).unwrap();
    write(&mut clip, seconds(Signal::new(ZERO, 0), 4));
    let others = [("a.mp4.part", &b"not a video"[..]), ("b.mp4", b"x"), ("c.part", b"y"), ("d.mp4.part", b"")];
    for (name, data) in others {
        fs::write(dir.file(name), data).unwrap();
    }
    // Windows also tells which recordings are still being written.
    let mut running = mp4_writer(&dir.file("running.mp4"), &synthetic::stream(&[])).unwrap();
    if cfg!(windows) {
        write(&mut running, seconds(Signal::new(ZERO, 0), 5));
    } else {
        drop(running);
    }
    assert!(recover(&dir.0).is_empty());
    for (name, data) in others {
        assert_eq!(fs::read(dir.file(name)).unwrap(), data);
    }
    clip.finish().unwrap();
    assert!(recover(&dir.file("missing")).is_empty());
}

#[test]
fn a_damaged_recording_is_not_a_panic() {
    let (dir, part, _) = crash("broken", 5, 0);
    let good = fs::read(&part).unwrap();
    let start = first_data(&good);
    for at in (0..start).step_by(3) {
        let mut bad = good.clone();
        bad[at] ^= 0xFF;
        fs::write(&part, &bad).unwrap();
        for path in recover(&dir.0) {
            let _ = Mp4Reader::open(&path);
            fs::remove_file(path).unwrap();
        }
    }
}

/// Where the data of the first fragment starts.
fn first_data(data: &[u8]) -> usize {
    data.windows(4).position(|w| w == b"mdat").unwrap()
}

/// A capture whose audio packets never start together with a picture: `shifts` are parts of an AAC frame, by track.
fn shifted(shifts: [f64; 2], secs: i64) -> Vec<Packet> {
    let frame = (1024 * TICKS_PER_SEC / 48_000) as f64;
    let packets = seconds(Signal::new(ZERO, 2), secs).map(|mut p| {
        if p.track > 0 {
            p.pts += (frame * shifts[usize::from(p.track) - 1]) as Ticks;
            p.dts = p.pts;
        }
        p
    });
    packets.collect()
}

#[test]
fn sound_and_picture_keep_their_distance() {
    let info = synthetic::stream(&[AudioTrack::Mix, AudioTrack::Microphone]);
    let shifts = [[0.0, 0.0], [0.25, 0.25], [0.5, 0.75], [0.75, 0.5], [-0.25, 0.0], [-0.75, 0.1], [30.4, 95.6]];
    for (number, shift) in shifts.into_iter().enumerate() {
        let sent = shifted(shift, 7);
        let clip = 7 * TICKS_PER_SEC;
        for (name, expected) in
            [("clip", clip), ("cut", clip), ("recording", 0), ("cut recording", 0), ("recovered", 0)]
        {
            let dir = TempDir::new("distance");
            let path = dir.file("a.mp4");
            let mut w = Mp4Writer::create(&path, &info, expected).unwrap();
            let cut = if name.starts_with("cut") { 3 * TICKS_PER_SEC / 2 } else { 0 };
            w.hide_start(cut);
            let mut w: Box<dyn ClipWriter> = Box::new(w);
            write(&mut w, sent.clone());
            if name == "recovered" {
                leave_partial(w, &path.with_extension("mp4.part"), 2);
                assert_eq!(recover(&dir.0), std::slice::from_ref(&path));
            } else {
                w.finish().unwrap();
            }

            let (_, tracks) = content(&path);
            // The second picture: the first may be on the screen a moment longer.
            let zero = tracks[0][1].pts - TICKS_PER_SEC / 60;
            // Up to one AAC frame. A cut is exact.
            let latest = if cut > 0 { 1000 } else { 1024 * TICKS_PER_SEC / 48_000 };
            assert!((-1000..=latest).contains(&(zero + cut)), "{name} {number}: {zero}");
            for (id, track) in tracks.iter().enumerate() {
                // The pictures, or where the beeps start.
                let marks = |packets: Vec<&Packet>| -> Vec<Ticks> {
                    let pairs = packets.windows(2);
                    pairs
                        .filter(|w| id == 0 || (w[0].data.len() < 20 && w[1].data.len() > 20))
                        .map(|w| w[1].pts)
                        .collect()
                };
                let sent = marks(sent.iter().filter(|p| usize::from(p.track) == id).collect());
                let got: Vec<Ticks> = marks(track.iter().collect()).iter().map(|t| t - zero + ZERO).collect();
                assert!(got.len() >= 3, "{name} {number}, track {id}: {got:?}");
                for g in got.iter().filter(|g| **g >= sent[0] - 1000) {
                    let error = sent.iter().map(|s| (g - s).abs()).min().unwrap();
                    // A tenth of a millisecond.
                    assert!(error < 1000, "{name} {number}, track {id}: {} us", error / 10);
                }
            }
            if has_ffmpeg() {
                // Another program reads the same times.
                for (id, track) in tracks.iter().enumerate() {
                    let args = ["-v", "error", "-show_entries", "packet=pts_time", "-of", "csv=p=0", "-select_streams"];
                    let list = run("ffprobe", &[&args[..], &[&id.to_string(), str(&path)]].concat());
                    let last: f64 = list.lines().last().unwrap().trim_end_matches(',').parse().unwrap();
                    let ours = track.last().unwrap().pts as f64 / TICKS_PER_SEC as f64;
                    assert!((last - ours).abs() < 0.0002, "{name} {number}, track {id}: {last} {ours}");
                }
                run("ffmpeg", &["-v", "warning", "-i", str(&path), "-map", "0", "-f", "null", "-"]);
            }
        }
    }
}
