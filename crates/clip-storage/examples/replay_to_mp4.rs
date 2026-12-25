//! Tries the replay buffer and the MP4 writer without the rest of the app.
//!
//! ```text
//! cargo run --release -p clip-storage --example replay_to_mp4 -- [folder] [--seconds N] [--keep N] [--fast]
//! ```
//!
//! Plays a test signal at real speed (about 20 Mbps, five audio tracks) into the replay on disk and, at the same time,
//! into a long recording. Halfway and at the end it saves a clip while packets keep arriving, as a key press would.
//! Prints the memory in use. `--fast` does not wait for the clock.

mod synthetic;

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use clip_core::{AudioTrack, ClipWriter, ReplayLimits, ReplayStore, Result, TICKS_PER_SEC};
use clip_storage::{disk_replay, mp4_clip_writer, mp4_writer, save_clip};

fn main() -> Result<()> {
    let mut folder = PathBuf::from("replay-test");
    let (mut seconds, mut keep, mut fast) = (60, 30, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut number = || args.next().and_then(|v| v.parse().ok()).unwrap_or(30);
        match arg.as_str() {
            "--seconds" => seconds = number(),
            "--keep" => keep = number(),
            "--fast" => fast = true,
            _ => folder = arg.into(),
        }
    }

    let tracks = [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Voice, AudioTrack::Music, AudioTrack::Microphone];
    let info = synthetic::stream(&tracks);
    let limits = ReplayLimits { duration: keep * TICKS_PER_SEC, max_ram_bytes: 16 << 20 };
    let mut replay = disk_replay(&folder.join("temp"))?;
    replay.begin(info.clone(), limits);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut recording = mp4_writer(&folder.join(format!("{stamp}-recording.mp4")), &info)?;

    println!("{seconds} s of signal, replay of {keep} s, in {}", folder.display());
    // Any value: real packets use the clock of the PC.
    let zero = 123 * TICKS_PER_SEC;
    let start = Instant::now();
    let mut saves = Vec::new();
    let mut bytes = 0;
    let mut next_report = 0;
    let mut slowest_push = Duration::ZERO;
    for packet in synthetic::Signal::new(zero, tracks.len()) {
        let at = packet.pts - zero;
        if at >= seconds * TICKS_PER_SEC {
            break;
        }
        if fast {
            while replay.ram_bytes() > 8 << 20 {
                thread::sleep(Duration::from_millis(1));
            }
        } else {
            thread::sleep(Duration::from_nanos(at as u64 * 100).saturating_sub(start.elapsed()));
        }
        bytes += packet.data.len();
        if let Err(e) = recording.write(&packet) {
            println!("recording stopped: {e}");
            break;
        }
        let before = Instant::now();
        if let Err(e) = replay.push(packet) {
            println!("replay: {e}");
        }
        slowest_push = slowest_push.max(before.elapsed());

        if at >= next_report {
            next_report += (seconds / 10).max(1) * TICKS_PER_SEC;
            println!(
                "{:>5} s  written {:>6} MB  replay in memory {:>5} KB  {}",
                at / TICKS_PER_SEC,
                bytes >> 20,
                replay.ram_bytes() >> 10,
                memory()
            );
        }
        if saves.is_empty() && at >= seconds * TICKS_PER_SEC / 2 {
            saves.push(save(&*replay, &folder, &format!("{stamp}-clip-1"), &info, keep)?);
        }
    }
    saves.push(save(&*replay, &folder, &format!("{stamp}-clip-2"), &info, keep)?);
    for s in saves {
        match s.join().expect("saving thread") {
            Ok((path, took)) => println!("saved {} in {} ms", path.display(), took.as_millis()),
            Err(e) => println!("clip not saved: {e}"),
        }
    }
    let path = recording.path().to_owned();
    recording.finish()?;
    println!("saved {}", path.display());
    println!("slowest push: {} us", slowest_push.as_micros());
    println!("{}", memory());
    Ok(())
}

type Saving = thread::JoinHandle<Result<(PathBuf, Duration)>>;

fn save(
    replay: &dyn ReplayStore,
    folder: &std::path::Path,
    name: &str,
    info: &clip_core::StreamInfo,
    secs: i64,
) -> Result<Saving> {
    let start = Instant::now();
    let duration = secs * TICKS_PER_SEC;
    let snapshot = replay.snapshot(duration)?;
    let path = folder.join(format!("{name}.mp4"));
    let writer: Box<dyn ClipWriter> = mp4_clip_writer(&path, info, duration)?;
    Ok(thread::spawn(move || {
        save_clip(snapshot, writer)?;
        Ok((path, start.elapsed()))
    }))
}

#[cfg(windows)]
fn memory() -> String {
    #[repr(C)]
    struct Counters {
        size: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        /// Quotas, not used here.
        quotas: [usize; 4],
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, out: *mut Counters, size: u32) -> i32;
    }
    let size = std::mem::size_of::<Counters>() as u32;
    let mut c = Counters {
        size,
        page_faults: 0,
        peak_working_set: 0,
        working_set: 0,
        quotas: [0; 4],
        pagefile: 0,
        peak_pagefile: 0,
        private: 0,
    };
    // SAFETY: the structure matches PROCESS_MEMORY_COUNTERS_EX and lives until the call returns.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) } == 0 {
        return "memory unknown".into();
    }
    format!("private {:.1} MB, working set {:.1} MB", c.private as f64 / 1048576.0, c.working_set as f64 / 1048576.0)
}

#[cfg(not(windows))]
fn memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = |key| status.lines().find(|l| l.starts_with(key)).unwrap_or("");
    format!("{} {}", line("RssAnon"), line("VmHWM")).replace('\t', " ")
}
