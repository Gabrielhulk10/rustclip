//! Tries every part of `clip-system` on a real PC, without recording anything.
//!
//! `prova`                  icon, menu, keys, games and notifications; "Esci" in the menu ends it
//! `prova avvio si|no`      turns "start with Windows" on or off for this program

#[cfg(not(windows))]
fn main() {
    println!("Solo per Windows.");
}

#[cfg(windows)]
fn main() -> clip_core::Result<()> {
    windows_only::main()
}

#[cfg(windows)]
mod windows_only {
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use clip_core::{Command, Result, SaveOrigin, Status, TICKS_PER_SEC};
    use clip_system::{default_keys, Notice, SavedClip, Thumbnail};
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    enum Happened {
        Command(Command),
        Game(Option<clip_core::GameInfo>),
    }

    pub fn main() -> Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().is_some_and(|a| a == "avvio") {
            if let Some(answer) = args.get(1) {
                clip_system::set_autostart(answer == "si")?;
            }
            println!("Avvio con Windows: {}", clip_system::autostart_enabled());
            return Ok(());
        }

        clip_lang::choose("");
        let (tx, rx) = mpsc::channel();
        let (keys_tx, tray_tx) = (tx.clone(), tx.clone());

        let save = Command::SaveReplay {
            origin: SaveOrigin::Hotkey,
        };
        let bindings = [
            (default_keys::SAVE_REPLAY, save),
            (default_keys::COPY_LAST_CLIP, Command::CopyLastClip),
            (default_keys::TOGGLE_RECORDING, Command::ToggleRecording),
            (default_keys::TOGGLE_MICROPHONE, Command::ToggleMicrophone),
        ]
        .map(|(key, command)| (key.to_owned(), command));
        let mut hotkeys = clip_system::hotkeys();
        let refused = hotkeys.bind(
            &bindings,
            Box::new(move |c| drop(keys_tx.send(Happened::Command(c)))),
        )?;
        println!("Tasti rifiutati da Windows: {refused:?}");

        let tray = clip_system::tray(Box::new(move |c| {
            drop(tray_tx.send(Happened::Command(c)));
        }))?;
        let mut status = Status {
            replay_on: true,
            ..Status::default()
        };
        tray.update(&status);

        let mut games = clip_system::game_watcher();
        games.start(Box::new(move |g| drop(tx.send(Happened::Game(g)))))?;

        // A real file, so that Alt+D followed by Ctrl+V can be tried.
        let clip = std::env::temp_dir().join("clip di prova.txt");
        std::fs::write(&clip, "Questa è la clip di prova.")?;

        println!("Pronto. Apri un gioco, prova i tasti e il menu vicino all'orologio.");
        println!("Alt+C salva, Alt+D copia, Alt+V registra, Alt+M microfono. Esci dal menu.");
        print_memory();
        loop {
            let happened = match rx.recv_timeout(Duration::from_secs(60)) {
                Ok(h) => h,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    print_memory();
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let command = match happened {
                Happened::Game(game) => {
                    println!("Gioco: {game:?}");
                    status.game = game.map(|g| g.name);
                    tray.update(&status);
                    continue;
                }
                Happened::Command(command) => command,
            };
            println!("Comando: {command:?}");
            match command {
                Command::SaveReplay { .. } => {
                    let notice = if status.replay_on {
                        Notice::ClipSaved {
                            clip: SavedClip {
                                path: clip.clone(),
                                game: status.game.clone(),
                                duration: 42 * TICKS_PER_SEC,
                                bytes: 38_400_000,
                                thumbnail: Some(picture()),
                            },
                            sound: true,
                        }
                    } else {
                        Notice::SaveFailed {
                            reason: "Il replay è spento".into(),
                        }
                    };
                    clip_system::notify(notice);
                }
                Command::CopyLastClip | Command::CopyClip(_) => {
                    clip_system::notify(Notice::Copying);
                    clip_system::notify(match clip_system::copy_file(&clip) {
                        Ok(()) => Notice::Copied,
                        Err(e) => Notice::CopyFailed {
                            reason: e.to_string(),
                        },
                    });
                }
                Command::ToggleRecording => {
                    clip_system::notify(match status.recording_since.take() {
                        Some(since) => Notice::RecordingSaved {
                            duration: (now() - since) * TICKS_PER_SEC,
                        },
                        None => {
                            status.recording_since = Some(now());
                            Notice::RecordingStarted
                        }
                    });
                }
                Command::ToggleMicrophone => {
                    status.microphone_muted = !status.microphone_muted;
                    clip_system::notify(Notice::Microphone {
                        muted: status.microphone_muted,
                    });
                }
                Command::SetReplay(on) => {
                    status.replay_on = on;
                    clip_system::notify(Notice::Replay { on });
                }
                Command::Quit => break,
                _ => {}
            }
            tray.update(&status);
        }
        games.stop();
        hotkeys.unbind_all();
        print_memory();
        Ok(())
    }

    /// Stands in for a frame of the clip.
    fn picture() -> Thumbnail {
        let (width, height) = (224u32, 126u32);
        let bgra: Vec<u8> = (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| [90, (y / 2) as u8 + 20, (x / 2) as u8, 255])
            })
            .collect();
        Thumbnail {
            width,
            height,
            bgra: bgra.into(),
        }
    }

    fn now() -> i64 {
        let since_1970 = SystemTime::now().duration_since(UNIX_EPOCH);
        since_1970.map_or(0, |d| d.as_secs() as i64)
    }

    fn print_memory() {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let to = (&raw mut m).cast::<PROCESS_MEMORY_COUNTERS>();
        if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), to, size) }.is_ok() {
            let mb = |bytes: usize| bytes as f64 / 1_048_576.0;
            println!(
                "Memoria: {:.1} MB privati, {:.1} MB in uso",
                mb(m.PrivateUsage),
                mb(m.WorkingSetSize)
            );
        }
    }
}
