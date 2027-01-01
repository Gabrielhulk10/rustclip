//! Background process: joins the modules, stays open while playing.
//!
//! - no argument: starts quietly, as with Windows. If it is already running, shows its window.
//! - `--open`: the same, and always shows the window. For the shortcuts.
//! - `--updated` and `--not-updated`: from the installer, after an automatic update that worked or did not. Starts, and
//!   leaves alone an engine that is already running. `--open` can follow.
//! - `--quit`: closes the engine that is running and waits for its end. For the installer.
//! - `--uninstall`: undoes what the app changed outside its own folders. For the installer.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    app::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The engine runs on Windows. The logic is tested with `cargo test`.");
}

#[cfg(windows)]
mod app {
    use std::os::windows::process::CommandExt;
    use std::process::Command as Process;
    use std::sync::mpsc::{channel, Sender};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use clip_core::{Command, Event, HotkeySource, OpenTarget, Result, SaveOrigin, Status, Ticks};
    use clip_engine::{log, Engine, ExportProgram, Files, Message, Modules, Outside, UpdateProgram, Updater, Windows};
    use clip_highlights::{Game, Options, Watch};
    use clip_shared::{paths, Client, NewClip, Received, Server, Settings, APP_NAME, AUDIO_KBPS};
    use clip_system::{Notice, SavedClip};

    /// A long recording may need some time to be closed.
    const QUIT_LIMIT: Duration = Duration::from_secs(30);

    /// What `--quit` answers to the installer. A crash gives other numbers.
    const STILL_RUNNING: i32 = 3;

    pub fn main() {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        let is = |a: &str| arguments.iter().any(|x| x == a);
        if is("--quit") {
            std::process::exit(if quit_running() { 0 } else { STILL_RUNNING });
        }
        log::open(&paths::data_dir().join("engine.log"));
        if is("--uninstall") {
            return uninstall();
        }
        clip_lang::choose(&Settings::load(&paths::settings_file()).language);
        log::write(&format!("start, version {}", env!("CARGO_PKG_VERSION")));
        clip_engine::keep_com();
        let (open, updated) = (is("--open"), is("--updated"));
        let by_installer = updated || is("--not-updated");
        // Started twice: show the window of the one that is running.
        if let Ok(running) = Client::connect(APP_NAME, |_| {}) {
            if open || !by_installer {
                let _ = running.send(&Command::OpenInterface(OpenTarget::Library));
            }
            return;
        }
        // Now there is nothing to lose yet. With a monitor as the source this is the only such moment.
        // Not after an update that failed, or the two would start each other again.
        let waiting = paths::update_description(&paths::update_dir()).exists();
        let allowed = waiting && !by_installer && Settings::load(&paths::settings_file()).auto_update;
        if allowed && updater().install(open) {
            return log::write("end, for an update");
        }
        if let Err(e) = run(open, updated) {
            log::write(&format!("could not start: {e}"));
        }
        log::write("end");
    }

    fn updater() -> UpdateProgram {
        UpdateProgram::new(std::env::current_exe().unwrap_or_default().with_file_name("clip-update.exe"))
    }

    /// True when no engine is running any more, however it ended.
    fn quit_running() -> bool {
        let Ok(running) = Client::connect(APP_NAME, |_| {}) else { return true };
        let program = running.server();
        // On its own thread: an engine that hangs may never read it. The connection stays open until this program ends.
        std::thread::spawn(move || {
            let _ = running.send(&Command::Quit);
            std::thread::sleep(QUIT_LIMIT * 2);
        });
        match program {
            Some(program) => program.ended(QUIT_LIMIT),
            // Windows does not say which program it is: see whether it goes on answering.
            None => {
                let end = Instant::now() + QUIT_LIMIT;
                while Client::connect(APP_NAME, |_| {}).is_ok() {
                    if Instant::now() > end {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                true
            }
        }
    }

    fn uninstall() {
        log::write("uninstall");
        for problem in clip_highlights::undo_setup(&clip_highlights::Places::of_this_pc()) {
            log::write(&problem);
        }
        if let Err(e) = clip_system::forget_autostart() {
            log::write(&format!("autostart: {e}"));
        }
    }

    fn run(open: bool, updated: bool) -> Result<()> {
        let (tx, rx) = channel();
        let commands = tx.clone();
        let windows = Windows::default();
        let list = windows.clone();
        let server = Server::start(APP_NAME, move |r| {
            list.follow(&r);
            let _ = match r {
                Received::Connected(_) => commands.send(Message::WindowConnected),
                Received::Command(_, c) => commands.send(Message::Command(c)),
                Received::Disconnected(_) => Ok(()),
            };
        })?;

        let commands = tx.clone();
        let tray = clip_system::tray(Box::new(move |c| {
            let _ = commands.send(Message::Command(c));
        }))
        .inspect_err(|e| log::write(&format!("tray: {e}")))
        .ok();

        let games = tx.clone();
        let mut watcher = clip_system::game_watcher();
        watcher.start(Box::new(move |game| {
            let _ = games.send(Message::Game(game));
        }))?;

        start_sharing();
        let modules = Modules {
            video: clip_video::pipeline(),
            audio: clip_audio::capture(),
            disk_replay: Box::new(clip_storage::disk_replay),
            writer: Arc::new(|path, info, length| {
                clip_audio::clip_writer(info, AUDIO_KBPS, |info| clip_storage::mp4_clip_writer(path, info, length))
            }),
            copy_file: Arc::new(clip_system::copy_file),
            exporter: Arc::new(ExportProgram::new(std::env::current_exe()?.with_file_name("clip-export.exe"))),
            updater: Arc::new(updater()),
            diagnostics: || format!("{}; audio: {}", clip_video::diagnostics(), clip_audio::diagnostics()),
            give_back: Box::new(clip_engine::give_back),
            needs_setup: |game| Game::of(game).filter(|g| g.needs_setup()).map(Game::id),
        };
        let events = tx.clone();
        let highlights = clip_highlights::watch(
            Box::new(move |h| drop(events.send(Message::Highlight { label: h.label, length: h.length }))),
            Box::new(log::write),
        )
        .inspect_err(|e| log::write(&format!("automatic clips: {e}")))
        .ok();
        let pc = Pc {
            server,
            windows,
            tray,
            hotkeys: clip_system::hotkeys(),
            highlights,
            tx: tx.clone(),
            status: None,
            asked: Vec::new(),
        };
        let engine = Engine::new(modules, pc, Files::default(), tx.clone())?;
        if open {
            let _ = tx.send(Message::Command(Command::OpenInterface(OpenTarget::Library)));
        }
        drop(tx);
        if updated && Settings::load(&paths::settings_file()).notify {
            clip_system::notify(Notice::Updated { version: env!("CARGO_PKG_VERSION") });
        }
        engine.run(&rx);
        watcher.stop();
        Ok(())
    }

    /// Lets friends download shared clips. It connects to the engine and ends after it.
    fn start_sharing() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        if !paths::sharing_switch().exists() {
            return;
        }
        let started = std::env::current_exe().and_then(|exe| {
            Process::new(exe.with_file_name("clip-share.exe"))
                .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
                .spawn()
        });
        if let Err(e) = started {
            log::write(&format!("sharing: {e}"));
        }
    }

    fn changed(old: &Status, new: &Status) -> Option<Notice> {
        if old.recording_since.is_none() && new.recording_since.is_some() {
            Some(Notice::RecordingStarted)
        } else if old.replay_on != new.replay_on {
            Some(Notice::Replay { on: new.replay_on })
        } else if old.microphone_muted != new.microphone_muted {
            Some(Notice::Microphone { muted: new.microphone_muted })
        } else {
            None
        }
    }

    struct Pc {
        server: Server,
        windows: Windows,
        tray: Option<clip_system::Tray>,
        hotkeys: Box<dyn HotkeySource>,
        highlights: Option<Watch>,
        tx: Sender<Message>,
        /// To tell what changed. The first one says only how things are.
        status: Option<Status>,
        /// Games that the notification about automatic clips already named.
        asked: Vec<String>,
    }

    impl Outside for Pc {
        fn event(&mut self, event: &Event, settings: &Settings) {
            self.server.broadcast(event);
            if let (Event::GameChanged(game), Some(highlights)) = (event, &self.highlights) {
                highlights.set_game(game.clone());
            }
            let notice = match event {
                Event::Status(s) => {
                    if let Some(tray) = &self.tray {
                        tray.update(s);
                    }
                    self.status.replace(s.clone()).and_then(|old| changed(&old, s))
                }
                Event::SaveFailed { reason } => Some(Notice::SaveFailed { reason: reason.clone() }),
                Event::ClipCopied { .. } => Some(Notice::Copied),
                Event::Copying => Some(Notice::Copying),
                Event::CopyFailed { reason } => Some(Notice::CopyFailed { reason: reason.clone() }),
                Event::BookmarkAdded { at, label: None, .. } => Some(Notice::Bookmark { at: *at }),
                Event::BookmarkFailed { reason } => Some(Notice::BookmarkFailed { reason: reason.clone() }),
                Event::AutoClipsSetup { id, name } if !self.asked.contains(id) => {
                    self.asked.push(id.clone());
                    Some(Notice::AutoClipsSetup { game: name.clone() })
                }
                _ => None,
            };
            if let Some(notice) = notice.filter(|_| settings.notify) {
                clip_system::notify(notice);
            }
        }

        fn clip_saved(&mut self, clip: &NewClip, recording: bool, settings: &Settings) {
            if !settings.notify {
                return;
            }
            let duration = Ticks::try_from(clip.duration.as_nanos() / 100).unwrap_or(0);
            clip_system::notify(if recording {
                Notice::RecordingSaved { duration }
            } else {
                Notice::ClipSaved {
                    clip: SavedClip {
                        path: clip.path.clone(),
                        game: Some(clip.game.clone()),
                        duration,
                        bytes: std::fs::metadata(&clip.path).map_or(0, |m| m.len()),
                        thumbnail: None,
                    },
                    // In the middle of a fight, and it would end up in the next clip.
                    sound: settings.sound && clip.origin != SaveOrigin::Auto,
                }
            });
        }

        fn apply(&mut self, settings: &Settings) {
            clip_lang::choose(&settings.language);
            if let (Some(tray), Some(status)) = (&self.tray, &self.status) {
                tray.update(status);
            }
            self.hotkeys.unbind_all();
            let tx = self.tx.clone();
            let on_press = Box::new(move |c| drop(tx.send(Message::Command(c))));
            match self.hotkeys.bind(&settings.bindings(), on_press) {
                Ok(refused) if refused.is_empty() => {}
                Ok(refused) => log::write(&format!("hotkeys taken by another program: {}", refused.join(", "))),
                Err(e) => log::write(&format!("hotkeys: {e}")),
            }
            if let Some(highlights) = &self.highlights {
                let auto = settings.auto_clips.clone();
                highlights.set_options(Options {
                    on: auto.on,
                    kills: auto.kills,
                    min_kills: auto.min_kills,
                    wins: auto.wins,
                    goals: auto.goals,
                    deaths: auto.deaths,
                    special: auto.special,
                    off_games: auto.off_games,
                    set_up_games: auto.set_up_games,
                    replay: Duration::from_secs(settings.replay_secs.into()),
                });
            }
            if let Err(e) = clip_system::set_autostart(settings.start_with_windows) {
                log::write(&format!("autostart: {e}"));
            }
        }

        fn in_use(&self) -> bool {
            self.windows.connected()
        }

        fn open_window(&mut self, target: &OpenTarget) -> Result<()> {
            if self.windows.any() {
                self.server.broadcast(&Event::Show(target.clone()));
                return Ok(());
            }
            let exe = std::env::current_exe()?.with_file_name("clip-ui.exe");
            let mut window = Process::new(exe);
            window.arg("--open");
            match target {
                OpenTarget::Library => window.arg("library"),
                OpenTarget::Settings => window.arg("settings"),
                OpenTarget::Clip(path) => window.arg("clip").arg(path),
            };
            window.spawn()?;
            Ok(())
        }
    }
}
