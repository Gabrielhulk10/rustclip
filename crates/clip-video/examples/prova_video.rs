//! Records the screen for a few seconds and measures it, to try clip-video on a real PC.
//!
//! Writes `prova-video.mp4` and `prova-video.txt` next to the program. Run it with `--aiuto` for the options.
//! The messages are in Italian, for the person who runs it.

#[cfg(not(windows))]
fn main() {
    eprintln!("Questa prova funziona solo su Windows.");
}

#[cfg(windows)]
fn main() {
    let code = windows_only::main();
    if std::env::args().len() == 1 {
        // Started with a double click: keep the window open.
        println!("\nPremi Invio per chiudere.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    std::process::exit(code);
}

#[cfg(windows)]
mod windows_only {
    use std::path::{Path, PathBuf};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};

    use clip_core::{
        CaptureTarget, Codec, EngineEvents, Event, Packet, PacketKind, PacketSink, RateControl, TrackInfo, VideoConfig,
        WindowId, TICKS_PER_SEC,
    };
    use windows::core::HSTRING;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    const HELP: &str = "\
prova_video [opzioni]
  --secondi N      durata (10)
  --fps N          fotogrammi al secondo (60)
  --altezza N      altezza del video (quella dello schermo)
  --codec NOME     h264, hevc o av1 (h264)
  --qualita N      da 0 a 100 (72)
  --max-bit N      tetto, in millesimi di bit per pixel (240, circa 30 Mbps a 1080p60)
  --cbr N          bitrate costante in kbps, al posto della qualita'
  --finestra       registra la finestra in primo piano dopo 5 secondi, invece dello schermo
  --senza-cursore  non registra il cursore";

    struct Options {
        seconds: u64,
        window: bool,
        config: VideoConfig,
    }

    fn options() -> Result<Options, String> {
        let mut o = Options {
            seconds: 10,
            window: false,
            config: VideoConfig {
                target: CaptureTarget::Monitor(None),
                height: None,
                fps: 60,
                codec: Codec::H264,
                rate: RateControl::Quality { level: 72, max_millibits_per_pixel: 240 },
                keyframe_secs: 2,
                show_cursor: true,
            },
        };
        let mut args = std::env::args().skip(1);
        while let Some(name) = args.next() {
            let mut number = || -> Result<u32, String> {
                args.next()
                    .and_then(|v| v.parse().ok())
                    .filter(|n| *n > 0)
                    .ok_or(format!("manca un numero dopo {name}"))
            };
            match name.as_str() {
                "--secondi" => o.seconds = u64::from(number()?),
                "--fps" => o.config.fps = number()?,
                "--altezza" => o.config.height = Some(number()?),
                "--qualita" => {
                    let n = number()?.min(100) as u8;
                    if let RateControl::Quality { level, .. } = &mut o.config.rate {
                        *level = n;
                    }
                }
                "--max-bit" => {
                    let n = number()?;
                    if let RateControl::Quality { max_millibits_per_pixel, .. } = &mut o.config.rate {
                        *max_millibits_per_pixel = n;
                    }
                }
                "--cbr" => o.config.rate = RateControl::Constant { kbps: number()? },
                "--codec" => {
                    o.config.codec = match args.next().as_deref() {
                        Some("h264") => Codec::H264,
                        Some("hevc") => Codec::Hevc,
                        Some("av1") => Codec::Av1,
                        _ => return Err("codec non valido: h264, hevc o av1".into()),
                    }
                }
                "--finestra" => o.window = true,
                "--senza-cursore" => o.config.show_cursor = false,
                _ => return Err(HELP.into()),
            }
        }
        Ok(o)
    }

    struct Forward(Mutex<mpsc::Sender<Packet>>);

    impl PacketSink for Forward {
        fn push(&self, packet: Packet) {
            if let Ok(s) = self.0.lock() {
                let _ = s.send(packet);
            }
        }
    }

    #[derive(Default)]
    struct Events(Mutex<Vec<String>>);

    impl EngineEvents for Events {
        fn emit(&self, event: Event) {
            println!("  evento: {event:?}");
            if let Ok(mut list) = self.0.lock() {
                list.push(format!("{event:?}"));
            }
        }
    }

    pub fn main() -> i32 {
        let folder = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
        let report = options().and_then(|o| record(o, folder.join("prova-video.mp4")));
        let (text, code) = match report {
            Ok(text) => (text, 0),
            Err(e) => (format!("Non riuscito: {e}"), 1),
        };
        println!("\n{text}");
        let _ = std::fs::write(folder.join("prova-video.txt"), &text);
        code
    }

    fn record(mut o: Options, path: PathBuf) -> Result<String, String> {
        if o.window {
            println!("Porta in primo piano la finestra da registrare: parto tra 5 secondi.");
            std::thread::sleep(Duration::from_secs(5));
            // SAFETY: no arguments.
            let window = unsafe { GetForegroundWindow() };
            o.config.target = CaptureTarget::Window(WindowId(window.0 as isize));
        }

        let (tx, rx) = mpsc::channel();
        let events = Arc::new(Events::default());
        let mut pipeline = clip_video::pipeline();
        let clicked = Instant::now();
        let info = pipeline
            .start(&o.config, 0, Arc::new(Forward(Mutex::new(tx))), events.clone())
            .map_err(|e| e.to_string())?;
        let startup = clicked.elapsed();
        // Same steps as the engine: what came before is thrown away, and a new keyframe starts the file.
        while rx.try_recv().is_ok() {}
        pipeline.request_keyframe();

        println!("Registro per {} secondi...", o.seconds);
        let mut file = Mp4::create(&path, &info).map_err(|e| format!("file MP4: {e}"))?;
        let mut stats = Stats::default();
        let (begin, cpu) = (Instant::now(), cpu_time());
        let end = begin + Duration::from_secs(o.seconds);
        let mut memory = Memory::default();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let Ok(p) = rx.recv_timeout(left.min(Duration::from_millis(500))) else {
                continue;
            };
            if stats.frames == 0 && p.kind != PacketKind::Keyframe {
                continue;
            }
            stats.add(&p);
            file.write(&p).map_err(|e| format!("file MP4: {e}"))?;
            memory = memory.max(Memory::now());
        }
        let elapsed = begin.elapsed();
        let cpu = cpu_time().saturating_sub(cpu);
        pipeline.stop();
        if rx.try_iter().count() > 5 {
            println!("  (alcuni pacchetti finali non sono nel file: e' normale)");
        }
        file.finish().map_err(|e| format!("file MP4: {e}"))?;
        let after = Memory::now();

        let TrackInfo::Video { codec, width, height, fps, header } = &info else {
            return Err("la traccia non e' video".into());
        };
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let events = events.0.lock().map(|e| e.join("\n  ")).unwrap_or_default();
        let mb = |bytes: usize| bytes as f64 / 1e6;
        Ok(format!(
            "Richiesto: {:?}\n\
             Usati: {}\n\
             Video: {codec:?} {width}x{height} a {fps} fps, intestazione di {} byte\n\
             Avvio: {} ms\n\
             Fotogrammi: {} in {:.1} s ({:.2} fps), keyframe: {}, intervallo massimo {:.1} ms\n\
             Bitrate medio: {:.1} Mbps\n\
             CPU: {:.2}% del PC\n\
             Memoria mentre registra (compresa la scrittura del file di prova): {:.1} MB privati, {:.1} MB working set\n\
             Memoria dopo lo stop: {:.1} MB privati, {:.1} MB working set\n\
             Eventi:\n  {}\n\
             File: {}",
            o.config,
            clip_video::diagnostics(),
            header.len(),
            startup.as_millis(),
            stats.frames,
            stats.seconds(),
            stats.fps(),
            stats.keyframes,
            stats.max_gap as f64 / 1e4,
            stats.bytes as f64 * 8.0 / 1e6 / stats.seconds().max(0.001),
            cpu.as_secs_f64() / elapsed.as_secs_f64() / cores as f64 * 100.0,
            mb(memory.private),
            mb(memory.working_set),
            mb(after.private),
            mb(after.working_set),
            if events.is_empty() { "nessuno" } else { &events },
            path.display(),
        ))
    }

    #[derive(Default)]
    struct Stats {
        frames: u64,
        keyframes: u64,
        bytes: u64,
        first: i64,
        last: i64,
        max_gap: i64,
        duration: i64,
    }

    impl Stats {
        fn add(&mut self, p: &Packet) {
            if self.frames == 0 {
                self.first = p.pts;
            } else {
                self.max_gap = self.max_gap.max(p.pts - self.last);
            }
            self.last = p.pts;
            self.duration = p.duration;
            self.frames += 1;
            self.keyframes += u64::from(p.kind == PacketKind::Keyframe);
            self.bytes += p.data.len() as u64;
        }

        fn seconds(&self) -> f64 {
            (self.last - self.first + self.duration) as f64 / TICKS_PER_SEC as f64
        }

        fn fps(&self) -> f64 {
            self.frames as f64 / self.seconds().max(0.001)
        }
    }

    #[derive(Default, Clone, Copy)]
    struct Memory {
        private: usize,
        working_set: usize,
    }

    impl Memory {
        fn now() -> Self {
            let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            // SAFETY: the size says that the larger structure is there.
            let _ = unsafe {
                GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), size)
            };
            Self { private: c.PrivateUsage, working_set: c.WorkingSetSize }
        }

        fn max(self, other: Self) -> Self {
            Self { private: self.private.max(other.private), working_set: self.working_set.max(other.working_set) }
        }
    }

    /// Processor time used by this program on all cores.
    fn cpu_time() -> Duration {
        let mut t = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut t;
        // SAFETY: writes to local variables.
        let _ = unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) };
        let ticks = |f: &FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    /// Puts the packets in an MP4 with Windows' own writer. Only for this test: the app uses clip-storage.
    struct Mp4 {
        writer: IMFSinkWriter,
        stream: u32,
        origin: Option<i64>,
    }

    impl Mp4 {
        fn create(path: &Path, info: &TrackInfo) -> windows::core::Result<Self> {
            let TrackInfo::Video { codec, width, height, fps, header } = info else {
                return Err(MF_E_INVALIDMEDIATYPE.into());
            };
            let subtype = match codec {
                Codec::H264 => MFVideoFormat_H264,
                Codec::Hevc => MFVideoFormat_HEVC,
                Codec::Av1 => MFVideoFormat_AV1,
            };
            // SAFETY: plain calls on new objects.
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
                MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(*width) << 32 | u64::from(*height))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, u64::from(*fps) << 32 | 1)?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                if *codec != Codec::Av1 {
                    t.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, header)?;
                }
                let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, None)?;
                let stream = writer.AddStream(&t)?;
                // The same type on both sides means: do not encode again.
                writer.SetInputMediaType(stream, &t, None)?;
                writer.BeginWriting()?;
                Ok(Self { writer, stream, origin: None })
            }
        }

        fn write(&mut self, p: &Packet) -> windows::core::Result<()> {
            let origin = *self.origin.get_or_insert(p.pts);
            // SAFETY: the buffer has room for the bytes copied while it is locked.
            unsafe {
                let buffer = MFCreateMemoryBuffer(p.data.len() as u32)?;
                let mut start = std::ptr::null_mut();
                buffer.Lock(&mut start, None, None)?;
                std::ptr::copy_nonoverlapping(p.data.as_ptr(), start, p.data.len());
                buffer.Unlock()?;
                buffer.SetCurrentLength(p.data.len() as u32)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime(p.pts - origin)?;
                sample.SetSampleDuration(p.duration)?;
                if p.kind == PacketKind::Keyframe {
                    sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
                }
                self.writer.WriteSample(self.stream, &sample)
            }
        }

        fn finish(self) -> windows::core::Result<()> {
            // SAFETY: plain call on a live object.
            unsafe { self.writer.Finalize() }
        }
    }
}
