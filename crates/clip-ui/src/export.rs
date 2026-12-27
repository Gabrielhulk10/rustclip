//! Runs `clip-export.exe` for the editor.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use clip_core::AudioTrack;
use clip_shared::{ExportJob, ExportProgress, ExportSize, TrackVolume};
use serde::Serialize;

use crate::preview::position;
use crate::{Taglio, Volumi};

/// Weight of the light file, against the original.
pub const LIGHT: f32 = 0.307;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Starts the job. `on_progress` runs on another thread; `None` means that the program ended.
pub fn start(
    program: &Path,
    job: &impl Serialize,
    output: &Path,
    on_progress: impl Fn(Option<ExportProgress>) + Send + 'static,
) -> std::io::Result<Child> {
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else { return Ok(child) };
    let sent = serde_json::to_string(job).map_err(std::io::Error::other).and_then(|line| writeln!(input, "{line}"));
    if let Err(e) = sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            // Lines this version does not know are skipped.
            if let Ok(progress) = serde_json::from_str(&line) {
                on_progress(Some(progress));
            }
        }
        on_progress(None);
    });
    Ok(child)
}

/// Volumes for the file, out of the controls of the editor. Empty when nothing changes, which keeps the original mix.
pub fn volumes(tracks: &[AudioTrack], v: &Volumi) -> Vec<TrackVolume> {
    let controls = [(AudioTrack::Game, v.gioco), (AudioTrack::Microphone, v.microfono), (AudioTrack::Voice, v.voci)];
    if controls.iter().all(|(_, v)| *v == 100) {
        return Vec::new();
    }
    let volume = |(kind, v): (_, i32)| {
        position(tracks, kind).map(|track| TrackVolume { track, percent: v.clamp(0, 200) as u8 })
    };
    controls.into_iter().filter_map(volume).collect()
}

/// The job for what the editor shows. `mb` is the size of the whole clip and `seconds` its length.
pub fn job(
    cut: &Taglio,
    tracks: &[AudioTrack],
    source: PathBuf,
    mb: f32,
    seconds: f32,
    limit_mb: u32,
    output: PathBuf,
) -> ExportJob {
    let ms = |s: f32| (f64::from(s.max(0.0)) * 1000.0).round() as u64;
    ExportJob {
        source,
        start_ms: ms(cut.inizio),
        end_ms: (cut.fine < seconds - 0.05).then(|| ms(cut.fine)),
        size: match cut.profilo {
            0 => ExportSize::MaxBytes(u64::from(limit_mb) * 1_000_000),
            1 => ExportSize::Original,
            // The share of the original that the editor shows as its size.
            _ => ExportSize::Kbps(((mb * 8.0 * 1048.576 / seconds.max(1.0)) * LIGHT).max(1000.0) as u32),
        },
        volumes: volumes(tracks, &cut.volumi),
        output,
        copy: cut.copia,
    }
}

/// `<dir>/<title>.mp4`, with a number when that name is taken.
pub fn free_name(dir: &Path, title: &str) -> PathBuf {
    let name = clip_shared::paths::safe_name(title);
    let first = dir.join(format!("{name}.mp4"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dir.join(format!("{name} ({n}).mp4"))).find(|p| !p.exists()).expect("a free number exists")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut() -> Taglio {
        Taglio { inizio: 5.0, fine: 42.0, profilo: 0, volumi: Volumi { gioco: 100, microfono: 100, voci: 100 }, ..Default::default() }
    }

    #[test]
    fn jobs_match_the_editor() {
        let tracks = [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone];
        let make = |c: Taglio| job(&c, &tracks, "a.mp4".into(), 38.4, 42.0, 20, "b.mp4".into());
        let whole = make(cut());
        assert_eq!((whole.start_ms, whole.end_ms, whole.size), (5000, None, ExportSize::MaxBytes(20_000_000)));
        assert!(whole.volumes.is_empty());
        let muted = make(Taglio { fine: 30.5, profilo: 1, volumi: Volumi { microfono: 0, ..cut().volumi }, ..cut() });
        assert_eq!((muted.end_ms, muted.size), (Some(30_500), ExportSize::Original));
        assert_eq!(muted.volumes, [TrackVolume { track: 1, percent: 100 }, TrackVolume { track: 2, percent: 0 }]);
        let tracks = [AudioTrack::Mix, AudioTrack::Game, AudioTrack::Microphone, AudioTrack::Voice];
        let quieter = volumes(&tracks, &Volumi { voci: 40, ..cut().volumi });
        assert_eq!(quieter[1..], [TrackVolume { track: 2, percent: 100 }, TrackVolume { track: 3, percent: 40 }]);
        assert!(volumes(&tracks, &cut().volumi).is_empty());
        let ExportSize::Kbps(kbps) = make(Taglio { profilo: 2, ..cut() }).size else { panic!("not a bitrate") };
        assert!((2300..2400).contains(&kbps), "{kbps}");
    }
}
