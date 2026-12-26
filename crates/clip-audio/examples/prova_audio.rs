//! Prova dell'audio su un PC Windows vero.
//!
//! Doppio clic: fa qualche domanda e registra. Da terminale: `prova_audio [secondi] [programma del gioco] [programma
//! per la voce]`, senza domande.
//!
//! Crea la cartella `prova-audio` accanto al programma, con un file .aac per traccia e `risultato.txt`.

#[cfg(not(windows))]
fn main() {
    eprintln!("Questo programma funziona solo su Windows.");
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = prova::run(&args);
    if let Err(e) = &result {
        println!("\nLa prova si è fermata: {e}");
    }
    if args.is_empty() {
        prova::ask("\nPremi Invio per chiudere.");
    }
    if result.is_err() {
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod prova {
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use clip_core::{
        AudioConfig, AudioTrack, EngineEvents, Event, Packet, PacketSink, Ticks, TrackInfo, TICKS_PER_SEC,
    };
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    type Failure = Box<dyn std::error::Error>;

    const TRACKS: [(AudioTrack, &str); 4] = [
        (AudioTrack::Mix, "1-tutto-insieme"),
        (AudioTrack::Game, "2-gioco"),
        (AudioTrack::Voice, "3-voce"),
        (AudioTrack::Microphone, "4-microfono"),
    ];

    /// Packets with the time at which they arrived.
    #[derive(Default)]
    struct Recorder {
        packets: Mutex<Vec<(Ticks, Packet)>>,
        events: Mutex<Vec<String>>,
    }

    impl PacketSink for Recorder {
        fn push(&self, packet: Packet) {
            self.packets.lock().unwrap().push((now(), packet));
        }
    }

    impl EngineEvents for Recorder {
        fn emit(&self, event: Event) {
            self.events.lock().unwrap().push(format!("{event:?}"));
        }
    }

    pub fn ask(question: &str) -> String {
        print!("{question} ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        answer.trim().to_owned()
    }

    pub fn run(args: &[String]) -> Result<(), Failure> {
        let folder = std::env::current_exe()?.with_file_name("prova-audio");
        std::fs::create_dir_all(&folder)?;
        let mut report = String::new();

        println!("Prova dell'audio. Tutto resta su questo PC, nella cartella:\n{}\n", folder.display());
        for m in clip_audio::microphones()? {
            writeln!(report, "microfono: {}", m.name)?;
        }
        print!("{report}");

        let (seconds, game, voice) = if args.is_empty() {
            println!("\nFai partire un gioco o un video, e se vuoi una chiamata su Discord.");
            (
                20,
                ask("Programma del gioco (per esempio chrome), oppure Invio:"),
                ask("Programma della voce (per esempio discord), oppure Invio:"),
            )
        } else {
            let text = |i: usize| args.get(i).cloned().unwrap_or_default();
            (args[0].parse()?, text(1), text(2))
        };
        let game_pid = clip_audio::program_pid(&game);
        if !game.is_empty() && game_pid.is_none() {
            writeln!(report, "gioco: {game} non è aperto, registro tutto il PC")?;
        }

        let (header, packets) = clip_audio::encoder_check()?;
        std::fs::write(folder.join("0-codificatore.aac"), adts(&header, packets.iter().map(|(_, d)| d.as_slice())))?;
        writeln!(report, "codificatore: intestazione {header:02x?}, {} pacchetti", packets.len())?;

        let config = AudioConfig {
            tracks: TRACKS.iter().map(|t| t.0).collect(),
            game_pid,
            voice_apps: Some(voice).filter(|v| !v.is_empty()).into_iter().collect(),
            music_apps: Vec::new(),
            microphone: None,
            voice_volume: 100,
            microphone_volume: 100,
            kbps_per_track: 160,
            compress: true,
        };
        let recorder = Arc::new(Recorder::default());
        let mut audio = clip_audio::capture();
        let started = now();
        let cpu = cpu_time();
        let tracks = audio.start(&config, 1, recorder.clone(), recorder.clone())?;
        println!("\nRegistro per {seconds} secondi. Parla nel microfono.");
        // The microphone is off for the third quarter, to check that nothing gets through.
        for quarter in 0..4 {
            audio.set_microphone_muted(quarter == 2);
            if quarter == 2 {
                println!("Microfono spento: continua a parlare, non si deve sentire.");
            } else if quarter == 3 {
                println!("Microfono acceso di nuovo.");
            }
            std::thread::sleep(Duration::from_millis(seconds * 250));
        }
        let memory = memory();
        let cpu = cpu_time() - cpu;
        audio.stop();
        let stopped = now();

        let packets = recorder.packets.lock().unwrap();
        for (i, (info, (_, name))) in tracks.iter().zip(TRACKS).enumerate() {
            let TrackInfo::Audio { header, .. } = info else {
                continue;
            };
            let mine: Vec<_> = packets.iter().filter(|(_, p)| p.track as usize == i + 1).collect();
            std::fs::write(folder.join(format!("{name}.aac")), adts(header, mine.iter().map(|(_, p)| &*p.data)))?;
            let (Some(first), Some(last)) = (mine.first(), mine.last()) else {
                writeln!(report, "{name}: NESSUN PACCHETTO")?;
                continue;
            };
            let bytes: usize = mine.iter().map(|(_, p)| p.data.len()).sum();
            let length = (last.1.pts - first.1.pts + last.1.duration) as f64 / TICKS_PER_SEC as f64;
            let holes = mine.windows(2).filter(|w| (w[1].1.pts - w[0].1.pts - w[0].1.duration).abs() > 2).count();
            // The last packets come out all together when the module stops.
            let delay = mine
                .iter()
                .filter(|(at, _)| *at < stopped - TICKS_PER_SEC / 2)
                .map(|(at, p)| ms(at - p.pts))
                .fold(0.0, f64::max);
            writeln!(
                report,
                "{name}: {length:.2} s, {} pacchetti, {:.0} kbps, buchi {holes}, inizio {:.0} ms, fine {:.0} ms, ritardo massimo {delay:.0} ms",
                mine.len(),
                bytes as f64 * 8.0 / 1000.0 / length,
                ms(first.1.pts - started),
                ms(stopped - last.1.pts),
            )?;
        }
        let seconds = seconds as f64;
        writeln!(
            report,
            "CPU: {:.3}% del PC ({:.0} ms in {seconds} s)\nmemoria privata: {:.1} MB, con {:.1} MB di pacchetti tenuti per la prova",
            ms(cpu) / 10.0 / seconds / std::thread::available_parallelism()?.get() as f64,
            ms(cpu),
            memory as f64 / 1e6,
            packets.iter().map(|(_, p)| p.data.len()).sum::<usize>() as f64 / 1e6,
        )?;
        for event in recorder.events.lock().unwrap().iter() {
            writeln!(report, "avviso: {event}")?;
        }
        std::fs::write(folder.join("risultato.txt"), &report)?;
        println!("\n{report}\nFatto. Ascolta i file .aac nella cartella prova-audio.");
        Ok(())
    }

    fn ms(ticks: Ticks) -> f64 {
        ticks as f64 / 10_000.0
    }

    fn now() -> Ticks {
        let (mut count, mut frequency) = (0, 1);
        unsafe {
            let _ = QueryPerformanceCounter(&mut count);
            let _ = QueryPerformanceFrequency(&mut frequency);
        }
        (count as i128 * TICKS_PER_SEC as i128 / frequency as i128) as Ticks
    }

    fn cpu_time() -> Ticks {
        let [mut created, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe {
            let _ = GetProcessTimes(GetCurrentProcess(), &mut created, &mut ended, &mut kernel, &mut user);
        }
        let ticks = |t: FILETIME| ((t.dwHighDateTime as i64) << 32) | t.dwLowDateTime as i64;
        ticks(kernel) + ticks(user)
    }

    /// Memory that only this process uses.
    fn memory() -> usize {
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of_val(&m) as u32;
        unsafe {
            let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut m, size);
        }
        m.PagefileUsage
    }

    /// Adds the small header that lets any player open bare AAC packets.
    fn adts<'a>(config: &[u8], packets: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
        let profile = (config[0] >> 3) - 1;
        let rate = ((config[0] & 7) << 1) | (config[1] >> 7);
        let channels = (config[1] >> 3) & 15;
        let mut out = Vec::new();
        for data in packets {
            let len = data.len() + 7;
            out.extend_from_slice(&[
                0xFF,
                0xF1,
                (profile << 6) | (rate << 2) | (channels >> 2),
                ((channels & 3) << 6) | (len >> 11) as u8,
                (len >> 3) as u8,
                ((len & 7) << 5) as u8 | 0x1F,
                0xFC,
            ]);
            out.extend_from_slice(data);
        }
        out
    }
}
