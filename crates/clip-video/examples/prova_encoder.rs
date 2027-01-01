//! Compares the settings of the graphics card's H.264 encoder: speed, quality and memory.
//!
//! It compresses a picture made by the program itself, captures nothing and writes only `prova-encoder.txt` next to
//! itself. It takes about a minute. By default it runs the settings worth comparing during a game, `--tutte` runs all. The messages are in Italian, for the person who runs it.

#[cfg(not(windows))]
fn main() {
    eprintln!("Questa prova funziona solo su Windows.");
}

#[cfg(windows)]
fn main() {
    windows_only::main();
}

#[cfg(windows)]
mod windows_only {
    use clip_core::{CaptureTarget, Codec, RateControl, VideoConfig};
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    const SECONDS: u32 = 4;
    /// High enough that the ceiling never acts.
    const NO_CEILING: u32 = 20_000;

    struct Trial {
        what: &'static str,
        size: (u32, u32),
        low_latency: bool,
        quality_over_speed: u32,
        level: u8,
        ceiling: u32,
        first: bool,
    }

    pub fn main() {
        let all = std::env::args().any(|a| a == "--tutte");
        let trials = if all { every_setting() } else { in_a_game() };
        let mut report = String::new();
        let mut say = |line: String| {
            println!("{line}");
            report += &line;
            report += "\r\n";
        };
        say("Prova dell'encoder: non registra nulla. Dura circa un minuto. Scheda: % di tutti/nostra.".into());
        for t in &trials {
            let config = VideoConfig {
                target: CaptureTarget::Monitor(None),
                height: None,
                fps: 60,
                codec: Codec::H264,
                rate: RateControl::Quality { level: t.level, max_millibits_per_pixel: t.ceiling },
                keyframe_secs: 2,
                show_cursor: false,
            };
            let mut memory = 0.0;
            let outcome = clip_video::encoder_trial(
                &config,
                t.size,
                t.low_latency,
                t.quality_over_speed,
                t.first,
                SECONDS,
                &mut || memory = private_mb(),
            );
            let (w, h) = t.size;
            say(match outcome {
                Ok(o) => format!(
                    "{w}x{h}, {}: {:.0} fotogrammi al secondo, {:.1} ms l'uno, {} insieme, {:.3} bit per pixel, QP {}, memoria \
                     {memory:.0} MB, precedenza {}{} ({}); scheda: {}",
                    t.what,
                    o.fps,
                    o.mean_encode_ms,
                    o.inside,
                    o.bits_per_pixel,
                    o.qp.map_or("non leggibile".into(), |(a, b, c)| format!("{a}/{b}/{c}")),
                    if t.first { o.priority } else { "no" },
                    if o.reordered { ", ORDINE CAMBIATO" } else { "" },
                    o.encoder,
                    o.card,
                ),
                Err(e) => format!("{w}x{h}, {}: errore: {e}", t.what),
            });
        }
        let path = std::env::current_exe().map(|p| p.with_file_name("prova-encoder.txt"));
        if let Err(e) = path.and_then(|p| std::fs::write(p, &report)) {
            println!("Non riesco a scrivere il risultato: {e}");
        }
    }

    /// To run while a game, and maybe another recorder, use the card. What slows the encoder comes and goes, so the
    /// settings take turns instead of running once each.
    fn in_a_game() -> Vec<Trial> {
        let trial = |what, low_latency, quality_over_speed| Trial {
            what,
            size: (2580, 1080),
            low_latency,
            quality_over_speed,
            level: 85,
            ceiling: NO_CEILING,
            first: true,
        };
        let round = || {
            [
                trial("come in Ciak", true, 50),
                trial("uno alla volta, veloce", true, 10),
                trial("insieme", false, 50),
                trial("insieme, veloce", false, 10),
            ]
        };
        (0..3).flat_map(|_| round()).collect()
    }

    fn every_setting() -> Vec<Trial> {
        let wide = (3440, 1440);
        let trial = |what, low_latency, quality_over_speed| Trial {
            what,
            size: wide,
            low_latency,
            quality_over_speed,
            level: 72,
            ceiling: NO_CEILING,
            first: false,
        };
        vec![
            trial("come oggi", true, 75),
            trial("piu' fotogrammi insieme", false, 75),
            trial("insieme, sforzo medio", false, 50),
            trial("insieme, veloce", false, 10),
            trial("uno alla volta, veloce", true, 10),
            Trial { size: (2580, 1080), ..trial("1080p, come oggi", true, 75) },
            Trial { size: (2580, 1080), ..trial("1080p, insieme, sforzo medio", false, 50) },
            Trial { first: true, ..trial("insieme, veloce, precedenza sul gioco", false, 10) },
            Trial { size: (2580, 1080), first: true, ..trial("1080p, insieme, sforzo medio, precedenza", false, 50) },
            Trial { level: 85, ..trial("qualita' 85, chiesto QP 20", false, 10) },
            Trial { level: 40, ..trial("qualita' 40, chiesto QP 35", false, 10) },
            Trial { ceiling: 60, ..trial("tetto basso, il QP deve salire", false, 10) },
        ]
    }

    fn private_mb() -> f64 {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS_EX>()).unwrap_or(0);
        // SAFETY: the structure is the extended form that Windows accepts here, and its size is given.
        let read =
            unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast::<PROCESS_MEMORY_COUNTERS>(), size) };
        if read.is_ok() {
            m.PrivateUsage as f64 / 1048576.0
        } else {
            0.0
        }
    }
}
