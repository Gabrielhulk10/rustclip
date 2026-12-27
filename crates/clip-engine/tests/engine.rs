//! The whole engine with fake capture, audio and files.

#[path = "../../clip-storage/examples/synthetic/mod.rs"]
mod synthetic;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clip_core::*;
use clip_engine::{Engine, Exporter, Files, Message, Modules, Outside, UpdateTimes, Updater};
use clip_shared::{ExportJob, Library, NewClip, Settings, Source};

const FRAME: Ticks = TICKS_PER_SEC / 60;

/// Sends a frame every millisecond, with a keyframe every 30 or when asked.
#[derive(Default)]
struct FakeVideo {
    fail: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    clock: Arc<AtomicI64>,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl VideoPipeline for FakeVideo {
    fn start(
        &mut self,
        c: &VideoConfig,
        track: u8,
        sink: Arc<dyn PacketSink>,
        _: Arc<dyn EngineEvents>,
    ) -> Result<TrackInfo> {
        assert!(self.running.is_none(), "started twice");
        if self.fail.load(Ordering::SeqCst) {
            return Err(Error::DeviceLost("no gpu".into()));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (s, key, clock) = (stop.clone(), self.keyframe.clone(), self.clock.clone());
        let thread = std::thread::spawn(move || {
            let mut n = 0;
            while !s.load(Ordering::SeqCst) {
                let pts = clock.fetch_add(FRAME, Ordering::SeqCst);
                let kind = if n % 30 == 0 || key.swap(false, Ordering::SeqCst) {
                    PacketKind::Keyframe
                } else {
                    PacketKind::Delta
                };
                sink.push(Packet { track, kind, pts, dts: pts, duration: FRAME, data: vec![0; 100].into() });
                n += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        self.running = Some((stop, thread));
        Ok(TrackInfo::Video { codec: Codec::H264, width: 1920, height: 1080, fps: c.fps, header: vec![] })
    }
    fn request_keyframe(&self) {
        self.keyframe.store(true, Ordering::SeqCst);
    }
    fn stop(&mut self) {
        if let Some((stop, t)) = self.running.take() {
            stop.store(true, Ordering::SeqCst);
            t.join().unwrap();
        }
    }
}

struct NoAudio;
impl AudioCapture for NoAudio {
    fn start(
        &mut self,
        _: &AudioConfig,
        _: u8,
        _: Arc<dyn PacketSink>,
        _: Arc<dyn EngineEvents>,
    ) -> Result<Vec<TrackInfo>> {
        Err(Error::Unsupported("no sound card".into()))
    }
    fn set_microphone_muted(&self, _: bool) {}
    fn stop(&mut self) {}
}

/// Writes one line for each frame.
/// Stops after some frames, like a full disk, when the number is given.
struct TextWriter(PathBuf, String, Option<usize>);
impl ClipWriter for TextWriter {
    fn write(&mut self, p: &Packet) -> Result<()> {
        if self.2.is_some_and(|max| self.1.len() >= max) {
            return Err(Error::Io("disk full".into()));
        }
        self.1.push_str(if p.kind == PacketKind::Keyframe { "K" } else { "." });
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<()> {
        Ok(std::fs::write(&self.0, self.1)?)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

/// Writes a small file, or waits to be cancelled.
#[derive(Default)]
struct FakeExporter {
    runs: AtomicI64,
    hang: AtomicBool,
    cancelled: AtomicBool,
}
impl Exporter for FakeExporter {
    fn run(&self, job: &ExportJob) -> std::result::Result<(), String> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        while self.hang.load(Ordering::SeqCst) {
            if self.cancelled.load(Ordering::SeqCst) {
                return Err("cancelled".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::write(&job.output, vec![0; 900_000]).map_err(|e| e.to_string())
    }
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

/// Always finds a new version. Installing it changes nothing.
#[derive(Default)]
struct FakeUpdater {
    checks: AtomicI64,
    installs: AtomicI64,
}
impl Updater for FakeUpdater {
    fn check(&self) -> bool {
        self.checks.fetch_add(1, Ordering::SeqCst);
        true
    }
    fn install(&self, _: bool) -> bool {
        self.installs.fetch_add(1, Ordering::SeqCst);
        true
    }
}
impl FakeUpdater {
    fn counts(&self) -> (i64, i64) {
        (self.checks.load(Ordering::SeqCst), self.installs.load(Ordering::SeqCst))
    }

    /// Waits for them: a busy PC takes its time to start the engine.
    fn reaches(&self, counts: (i64, i64)) {
        let end = Instant::now() + Duration::from_secs(10);
        while self.counts() != counts && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Nothing more follows.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(self.counts(), counts);
    }
}

/// The second one says whether a window is open.
struct FakeOutside(Sender<Event>, Arc<AtomicBool>);
impl Outside for FakeOutside {
    fn event(&mut self, e: &Event, _: &Settings) {
        let _ = self.0.send(e.clone());
    }
    fn clip_saved(&mut self, _: &NewClip, _: bool, _: &Settings) {}
    fn apply(&mut self, _: &Settings) {}
    fn open_window(&mut self, _: &OpenTarget) -> Result<()> {
        Ok(())
    }
    fn window_is_open(&self) -> bool {
        self.1.load(Ordering::SeqCst)
    }
}

struct Bench {
    dir: PathBuf,
    files: Files,
    tx: Sender<Message>,
    events: Receiver<Event>,
    copied: Arc<Mutex<Vec<PathBuf>>>,
    exporter: Arc<FakeExporter>,
    updater: Arc<FakeUpdater>,
    window: Arc<AtomicBool>,
    video_fails: Arc<AtomicBool>,
    given_back: Arc<AtomicI64>,
    disk_full_after: Arc<Mutex<Option<usize>>>,
    thread: Option<JoinHandle<()>>,
}

impl Bench {
    fn new(name: &str, change: impl FnOnce(&mut Settings)) -> Self {
        Self::changing_game_after(Duration::from_secs(60), name, change)
    }

    fn changing_game_after(wait: Duration, name: &str, change: impl FnOnce(&mut Settings)) -> Self {
        let dir = std::env::temp_dir().join(format!("ciak-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = Files {
            settings: dir.join("s.toml"),
            library: dir.join("l.db"),
            replay: dir.join("replay"),
            copies: dir.join("copies"),
        };
        let mut settings = Settings { clips_dir: dir.join("clips"), replay_on_disk: false, ..Settings::default() };
        change(&mut settings);
        settings.save(&files.settings).unwrap();
        let video = FakeVideo::default();
        let video_fails = video.fail.clone();
        let copied = Arc::new(Mutex::new(Vec::new()));
        let exporter = Arc::new(FakeExporter::default());
        let e = exporter.clone();
        let updater = Arc::new(FakeUpdater::default());
        let window = Arc::new(AtomicBool::new(false));
        let (u, w) = (updater.clone(), window.clone());
        let (tx, rx) = channel();
        let (etx, events) = channel();
        let disk_full_after = Arc::new(Mutex::new(None));
        let full = disk_full_after.clone();
        let given_back = Arc::new(AtomicI64::new(0));
        let (f, t, c, g) = (files.clone(), tx.clone(), copied.clone(), given_back.clone());
        let thread = std::thread::spawn(move || {
            let modules = Modules {
                video: Box::new(video),
                audio: Box::new(NoAudio),
                disk_replay: Box::new(clip_storage::disk_replay),
                copy_file: Arc::new(move |p| {
                    c.lock().unwrap().push(p.to_owned());
                    Ok(())
                }),
                exporter: e,
                updater: u,
                diagnostics: String::new,
                give_back: Box::new(move || {
                    g.fetch_add(1, Ordering::SeqCst);
                }),
                needs_setup: |g| (g.window == WindowId(7)).then_some("seven"),
                writer: Arc::new(move |p, _, _| {
                    Ok(Box::new(TextWriter(p.to_owned(), String::new(), *full.lock().unwrap())))
                }),
            };
            let engine = Engine::new(modules, FakeOutside(etx, w), f, t).unwrap();
            let (first, busy) = (Duration::from_millis(300), Duration::from_millis(20));
            let times = UpdateTimes { first, every: Duration::from_secs(3600), busy };
            engine.change_game_after(wait).update_times(times).run(&rx);
        });
        Self {
            dir,
            files,
            tx,
            events,
            copied,
            exporter,
            updater,
            window,
            video_fails,
            given_back,
            disk_full_after,
            thread: Some(thread),
        }
    }

    fn send(&self, c: Command) {
        self.tx.send(Message::Command(c)).unwrap();
    }

    fn game(&self, id: Option<isize>) {
        let g = id.map(|w| GameInfo { window: WindowId(w), pid: 1, exe: "g.exe".into(), name: format!("Game {w}") });
        self.tx.send(Message::Game(g)).unwrap();
    }

    /// Like `game`, but each one is a program of its own, as two games open together are.
    fn program(&self, id: isize) {
        let (window, name) = (WindowId(id), format!("Game {id}"));
        self.tx.send(Message::Game(Some(GameInfo { window, pid: id as u32, exe: "g.exe".into(), name }))).unwrap();
    }

    /// Saves a clip and gives its folder and its frames.
    fn clip(&self) -> (String, usize) {
        self.send(SAVE);
        let path = self.saved();
        let game = path.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        (game, std::fs::read_to_string(&path).unwrap().len())
    }

    fn wait<T>(&self, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let e = self.events.recv_timeout(end.saturating_duration_since(Instant::now())).expect("event in time");
            if let Some(t) = pick(&e) {
                return t;
            }
        }
    }

    fn saved(&self) -> PathBuf {
        self.wait(|e| match e {
            Event::ClipSaved { path, .. } => Some(path.clone()),
            Event::SaveFailed { reason } => panic!("{reason}"),
            _ => None,
        })
    }

    /// Waits until the replay holds this many frames, however slow the PC is.
    fn fill(&self, frames: i64) {
        while self.buffered() < frames * FRAME {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn buffered(&self) -> Ticks {
        self.send(Command::GetStatus);
        self.wait(|e| if let Event::Status(s) = e { Some(s.buffered) } else { None })
    }

    fn save_failed(&self) -> String {
        self.wait(|e| match e {
            Event::SaveFailed { reason } => Some(reason.clone()),
            Event::ClipSaved { .. } => panic!("saved"),
            _ => None,
        })
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Command(Command::Quit));
        if let Some(t) = self.thread.take() {
            if t.join().is_err() && !std::thread::panicking() {
                panic!("engine panicked");
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const SAVE: Command = Command::SaveReplay { origin: SaveOrigin::Hotkey };

fn settle() {
    std::thread::sleep(Duration::from_millis(150));
}

#[test]
fn a_key_press_saves_a_clip_and_a_second_key_copies_it() {
    let b = Bench::new("save", |_| {});
    b.game(Some(1));
    b.fill(100);
    b.send(SAVE);
    let path = b.saved();
    assert!(path.starts_with(b.dir.join("clips").join("Game 1")));
    assert!(std::fs::read_to_string(&path).unwrap().starts_with('K'));
    let clip = Library::open(&b.files.library).unwrap().latest().unwrap().unwrap();
    assert_eq!((clip.path.as_path(), clip.height, clip.game.as_str()), (path.as_path(), 1080, "Game 1"));
    assert!(clip.duration > Duration::from_millis(100));
    b.send(Command::CopyLastClip);
    b.wait(|e| matches!(e, Event::ClipCopied { .. }).then_some(()));
    assert_eq!(*b.copied.lock().unwrap(), vec![path]);
}

#[test]
fn nothing_is_recorded_without_a_game() {
    let b = Bench::new("idle", |_| {});
    b.send(SAVE);
    assert!(b.save_failed().contains("Nessun gioco riconosciuto"));
    b.send(Command::ToggleRecording);
    assert!(b.save_failed().contains("nessun gioco"));
    b.send(Command::CopyLastClip);
    b.wait(|e| matches!(e, Event::CopyFailed { .. }).then_some(()));
}

#[test]
fn unused_memory_goes_back_to_windows_when_things_are_quiet() {
    let b = Bench::new("memory", |_| {});
    let times = || b.given_back.load(Ordering::SeqCst);
    b.game(Some(1));
    b.fill(10);
    b.game(None);
    b.game(Some(2));
    b.fill(10);
    std::thread::sleep(Duration::from_millis(5500));
    assert_eq!(times(), 0, "a game has just started");
    std::thread::sleep(Duration::from_millis(5000));
    assert_eq!(times(), 1, "what the start needed");
    b.send(SAVE);
    b.saved();
    assert_eq!(times(), 2, "the encoders of the clip");
    b.game(None);
    std::thread::sleep(Duration::from_millis(5500));
    assert_eq!(times(), 3, "the session");
    // The last game can still be saved.
    b.send(SAVE);
    b.saved();
}

#[test]
fn a_highlight_saves_a_short_clip_with_its_title() {
    let b = Bench::new("auto", |_| {});
    let highlight = |label: &str| Message::Highlight { label: label.into(), length: TICKS_PER_SEC };
    // Nothing to save, and the player is not told.
    b.tx.send(highlight("Vittoria")).unwrap();
    b.game(Some(1));
    b.fill(300);
    // Together with the key: two clips, with two names.
    b.tx.send(highlight("Uccisione")).unwrap();
    b.send(SAVE);
    let paths = [b.saved(), b.saved()];
    assert_ne!(paths[0], paths[1]);
    let mut clips = Library::open(&b.files.library).unwrap().clips().unwrap();
    clips.sort_by_key(|c| c.duration);
    assert_eq!((clips[0].title.as_str(), clips[0].origin), ("Uccisione", SaveOrigin::Auto));
    assert!(clips[0].duration < Duration::from_secs(2), "{:?}", clips[0].duration);
    assert_eq!(clips[1].origin, SaveOrigin::Hotkey);
    assert!(clips[1].duration > Duration::from_secs(4));
}

#[test]
fn a_game_that_needs_setup_is_asked_about_until_there_is_an_answer() {
    let b = Bench::new("setup", |_| {});
    // `None` when the engine is done with a game or a window and did not ask.
    let ask = || {
        b.wait(|e| match e {
            Event::AutoClipsSetup { id, name } => Some(Some((id.clone(), name.clone()))),
            Event::CopyFailed { .. } => Some(None),
            _ => None,
        })
    };
    let seven = Some(("seven".to_string(), "Game 7".to_string()));
    b.game(Some(1));
    b.send(Command::CopyLastClip);
    assert_eq!(ask(), None);
    b.game(Some(7));
    assert_eq!(ask(), seven);
    // Played again: once is enough. A window that opens still has to know.
    b.game(None);
    b.game(Some(7));
    b.send(Command::CopyLastClip);
    assert_eq!(ask(), None);
    b.tx.send(Message::WindowConnected).unwrap();
    assert_eq!(ask(), seven);

    let mut settings = Settings::load(&b.files.settings);
    settings.auto_clips.off_games.push("seven".into());
    settings.save(&b.files.settings).unwrap();
    b.send(Command::ReloadConfig);
    b.tx.send(Message::WindowConnected).unwrap();
    b.send(Command::CopyLastClip);
    assert_eq!(ask(), None);
}

/// An automatic clip of 0.7 GB, saved long ago.
fn old_auto_clip(b: &Bench, name: &str) -> PathBuf {
    let path = b.dir.join(name);
    std::fs::File::create(&path).unwrap().set_len(700 << 20).unwrap();
    let clip = NewClip {
        path: path.clone(),
        game: "Game 1".into(),
        duration: Duration::from_secs(30),
        width: 1920,
        height: 1080,
        fps: 60,
        origin: SaveOrigin::Auto,
    };
    let id = Library::open(&b.files.library).unwrap().add(&clip).unwrap();
    let db = rusqlite::Connection::open(&b.files.library).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute("UPDATE clips SET created = ?2 WHERE id = ?1", [id, 1_000_000 + id]).unwrap();
    path
}

#[test]
fn old_automatic_clips_make_room_after_a_save() {
    let b = Bench::new("clean", |s| s.max_storage_gb = 1);
    b.game(Some(1));
    b.fill(100);
    let (first, second) = (old_auto_clip(&b, "a.mp4"), old_auto_clip(&b, "b.mp4"));
    // A new limit waits for the next clip.
    b.send(Command::ReloadConfig);
    settle();
    assert!(first.exists());
    b.send(SAVE);
    let saved = b.saved();
    assert_eq!(b.wait(|e| if let Event::OldClipsDeleted { count } = e { Some(*count) } else { None }), 1);
    assert_eq!((first.exists(), second.exists(), saved.exists()), (false, true, true));
}

#[test]
fn old_automatic_clips_stay_when_the_player_wants() {
    let b = Bench::new("keep", |s| {
        s.max_storage_gb = 1;
        s.auto_clips.delete_old = false;
    });
    b.game(Some(1));
    b.fill(100);
    let clips = [old_auto_clip(&b, "a.mp4"), old_auto_clip(&b, "b.mp4")];
    b.send(SAVE);
    b.saved();
    settle();
    assert!(clips.iter().all(|c| c.exists()));
}

#[test]
fn a_monitor_needs_no_game() {
    let b = Bench::new("monitor", |s| s.source = Source::Monitor);
    b.fill(100);
    b.send(SAVE);
    assert!(b.saved().starts_with(b.dir.join("clips").join("Desktop")));
}

#[test]
fn the_replay_can_be_saved_after_the_game_closed() {
    let b = Bench::new("closed", |_| {});
    b.game(Some(1));
    b.fill(100);
    b.game(None);
    b.send(SAVE);
    assert!(b.saved().starts_with(b.dir.join("clips").join("Game 1")));
}

#[test]
fn a_look_at_another_game_keeps_the_replay() {
    let b = Bench::new("look", |_| {});
    b.program(1);
    b.fill(300);
    b.program(2);
    settle();
    // Meanwhile it is still the replay of the first one.
    let (game, frames) = b.clip();
    assert!(game == "Game 1" && frames >= 300, "{game} {frames}");
    b.program(1);
    settle();
    let (game, frames) = b.clip();
    assert!(game == "Game 1" && frames >= 300, "{game} {frames}");
    // The other one can also be closed instead.
    b.program(2);
    b.game(None);
    settle();
    let (game, frames) = b.clip();
    assert!(game == "Game 1" && frames >= 300, "{game} {frames}");
}

#[test]
fn another_game_is_recorded_if_it_stays() {
    let b = Bench::changing_game_after(Duration::from_millis(300), "stay", |_| {});
    b.program(1);
    b.fill(100);
    b.program(2);
    b.wait(|e| matches!(e, Event::GameChanged(Some(g)) if g.name == "Game 2").then_some(()));
    b.fill(100);
    assert_eq!(b.clip().0, "Game 2");
}

#[test]
fn another_game_is_recorded_at_once_if_the_first_closed_or_the_player_asks() {
    let changed = |b: &Bench| b.wait(|e| matches!(e, Event::GameChanged(Some(g)) if g.name == "Game 2").then_some(()));
    let b = Bench::new("closed-first", |_| {});
    b.program(1);
    b.fill(10);
    b.program(2);
    b.tx.send(Message::Module(1, Event::SourceClosed)).unwrap();
    changed(&b);
    b.fill(10);
    assert_eq!(b.clip().0, "Game 2");

    let b = Bench::new("asked", |_| {});
    b.program(1);
    b.fill(10);
    b.program(2);
    b.send(Command::ToggleRecording);
    changed(&b);
    settle();
    b.send(Command::ToggleRecording);
    assert!(b.saved().starts_with(b.dir.join("clips").join("Game 2")));
}

#[test]
fn a_long_recording_ends_with_the_game() {
    let b = Bench::new("record", |s| s.replay_on = false);
    b.game(Some(1));
    b.send(Command::ToggleRecording);
    b.wait(|e| matches!(e, Event::Status(s) if s.recording_since.is_some()).then_some(()));
    settle();
    b.game(None);
    let path = b.saved();
    assert!(std::fs::read_to_string(path).unwrap().starts_with('K'));
    b.wait(|e| matches!(e, Event::Status(s) if s.recording_since.is_none()).then_some(()));
    // A new game is not recorded by surprise.
    b.game(Some(2));
    settle();
    b.send(SAVE);
    b.save_failed();
}

#[test]
fn a_bookmark_is_kept_with_its_recording() {
    let b = Bench::new("mark", |_| {});
    let failed =
        |b: &Bench| b.wait(|e| if let Event::BookmarkFailed { reason } = e { Some(reason.clone()) } else { None });
    b.send(Command::AddBookmark { label: None });
    assert!(failed(&b).contains("registrazione"));
    b.game(Some(1));
    b.fill(1);
    b.send(Command::ToggleRecording);
    let mut marks = Vec::new();
    while marks.len() < 2 {
        // Refused until the first frame of the recording.
        b.fill(60 * (marks.len() as i64 + 1));
        let label = (marks.len() == 1).then(|| "Uccisione".to_owned());
        b.send(Command::AddBookmark { label });
        marks.extend(b.wait(|e| match e {
            Event::BookmarkAdded { path, at, label } => Some(Some((path.clone(), *at, label.clone()))),
            Event::BookmarkFailed { .. } => Some(None),
            _ => None,
        }));
    }
    // Already there while the recording runs, so a crash does not lose them.
    let library = Library::open(&b.files.library).unwrap();
    assert_eq!(library.bookmarks(&marks[0].0).unwrap().len(), 2);
    b.send(Command::ToggleRecording);
    let path = b.saved();
    let clip = library.latest().unwrap().unwrap();
    let saved = library.bookmarks(&path).unwrap();
    assert_eq!((clip.path, clip.bookmarks), (path.clone(), 2));
    for (mark, (p, at, label)) in saved.iter().zip(&marks) {
        assert_eq!((p, &mark.label), (&path, label));
        assert_eq!(mark.at.as_millis() as i64, at / 10_000);
        assert!(mark.at <= clip.duration);
    }
    assert!(saved[0].at < saved[1].at);
}

#[test]
fn a_full_disk_ends_the_recording_and_keeps_what_fits() {
    let b = Bench::new("full", |_| {});
    *b.disk_full_after.lock().unwrap() = Some(20);
    b.game(Some(1));
    b.send(Command::ToggleRecording);
    assert_eq!(std::fs::read_to_string(b.saved()).unwrap().len(), 20);
    assert!(b.save_failed().contains("disk full"));
    b.wait(|e| matches!(e, Event::Status(s) if s.recording_since.is_none()).then_some(()));
}

#[test]
fn the_replay_on_disk_survives_a_new_game_while_saving() {
    let b = Bench::new("disk", |s| s.replay_on_disk = true);
    for game in 1..=3 {
        b.game(Some(game));
        b.fill(100);
        b.send(SAVE);
        b.game(Some(game + 1));
        let clip = b.saved();
        assert!(clip.to_string_lossy().contains(&format!("Game {game}")), "{clip:?}");
        assert!(std::fs::read_to_string(clip).unwrap().len() > 50);
    }
}

#[test]
fn quitting_keeps_a_running_recording() {
    let b = Bench::new("quit", |_| {});
    b.game(Some(1));
    b.send(Command::ToggleRecording);
    b.fill(100);
    b.send(Command::Quit);
    assert!(b.saved().exists());
}

#[test]
fn a_lost_microphone_keeps_the_replay() {
    let b = Bench::new("mic", |_| {});
    b.game(Some(1));
    b.fill(400);
    b.tx.send(Message::Module(1, Event::DeviceLost { module: "audio", reason: "unplugged".into() })).unwrap();
    b.send(SAVE);
    // A new session would have emptied the replay: only the frames of the wait would be here.
    let frames = std::fs::read_to_string(b.saved()).unwrap().len();
    assert!(frames >= 400, "{frames}");
}

#[test]
fn a_recording_left_by_a_crash_enters_the_library() {
    let b = Bench::new("crash", |s| {
        let dir = s.clips_dir.join("Game 1");
        std::fs::create_dir_all(&dir).unwrap();
        let library = Library::open(&s.clips_dir.with_file_name("l.db")).unwrap();
        library.add_bookmark(&dir.join("a.mp4"), Duration::from_secs(2), None).unwrap();
        let mut writer = clip_storage::mp4_writer(&dir.join("a.mp4"), &synthetic::stream(&[])).unwrap();
        for p in synthetic::Signal::new(0, 0).take_while(|p| p.pts < 5 * TICKS_PER_SEC) {
            writer.write(&p).unwrap();
        }
        writer.finish().unwrap();
        std::fs::rename(dir.join("a.mp4"), dir.join("a.mp4.part")).unwrap();
    });
    let path = b.saved();
    assert_eq!(path, b.dir.join("clips").join("Game 1").join("a.mp4"));
    let clip = Library::open(&b.files.library).unwrap().latest().unwrap().unwrap();
    assert_eq!((clip.path, clip.game.as_str(), clip.duration.as_secs()), (path, "Game 1", 5));
    assert_eq!(clip.bookmarks, 1);
}

#[test]
fn a_clip_over_the_limit_is_shrunk_once() {
    let b = Bench::new("shrink", |s| s.discord_limit_mb = 1);
    let clip = b.dir.join("big.mp4");
    std::fs::write(&clip, vec![0; 1_000_001]).unwrap();
    for _ in 0..2 {
        b.send(Command::CopyClip(clip.clone()));
        b.wait(|e| matches!(e, Event::Copying).then_some(()));
        let copied = b.wait(|e| match e {
            Event::ClipCopied { path } => Some(path.clone()),
            Event::CopyFailed { reason } => panic!("{reason}"),
            _ => None,
        });
        assert_eq!(copied, clip, "the window knows the clip by this path");
    }
    assert_eq!(*b.copied.lock().unwrap(), vec![b.dir.join("copies").join("big.mp4"); 2]);
    assert_eq!(b.exporter.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn quitting_stops_an_export() {
    let mut b = Bench::new("cancel", |s| s.discord_limit_mb = 1);
    b.exporter.hang.store(true, Ordering::SeqCst);
    let clip = b.dir.join("big.mp4");
    std::fs::write(&clip, vec![0; 1_000_001]).unwrap();
    b.send(Command::CopyClip(clip));
    b.wait(|e| matches!(e, Event::Copying).then_some(()));
    b.send(Command::Quit);
    b.thread.take().unwrap().join().unwrap();
    assert!(!b.dir.join("copies").exists());
}

#[test]
fn dropped_frames_add_up_over_sessions() {
    let b = Bench::new("drops", |_| {});
    let total = |b: &Bench| b.wait(|e| if let Event::FramesDropped { total } = e { Some(*total) } else { None });
    b.game(Some(1));
    settle();
    b.tx.send(Message::Module(1, Event::FramesDropped { total: 5 })).unwrap();
    assert_eq!(total(&b), 5);
    b.game(Some(2));
    settle();
    // Late news from the first session does not count.
    b.tx.send(Message::Module(1, Event::FramesDropped { total: 50 })).unwrap();
    b.tx.send(Message::Module(2, Event::FramesDropped { total: 3 })).unwrap();
    assert_eq!(total(&b), 8);
}

#[test]
fn a_closed_window_is_not_a_failure() {
    let b = Bench::new("gone", |_| {});
    b.game(Some(1));
    b.fill(100);
    b.tx.send(Message::Module(1, Event::SourceClosed)).unwrap();
    b.wait(|e| match e {
        Event::GameChanged(None) => Some(()),
        Event::DeviceLost { module: "video", .. } => panic!("a failure"),
        _ => None,
    });
    b.send(SAVE);
    assert!(b.saved().starts_with(b.dir.join("clips").join("Game 1")));
}

#[test]
fn quitting_right_after_the_key_still_saves() {
    let mut b = Bench::new("quitsave", |_| {});
    b.game(Some(1));
    b.fill(100);
    b.send(SAVE);
    b.send(Command::Quit);
    b.thread.take().unwrap().join().unwrap();
    assert!(Library::open(&b.files.library).unwrap().latest().unwrap().unwrap().path.exists());
}

#[test]
fn a_lost_gpu_is_tried_again() {
    let b = Bench::new("retry", |_| {});
    b.video_fails.store(true, Ordering::SeqCst);
    b.game(Some(1));
    b.wait(|e| matches!(e, Event::DeviceLost { module: "video", .. }).then_some(()));
    b.video_fails.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1300));
    b.fill(100);
    b.send(SAVE);
    b.saved();
}

#[test]
fn a_new_version_is_installed_when_nobody_plays() {
    let b = Bench::new("update", |_| {});
    b.updater.reaches((1, 1));
}

#[test]
fn an_update_waits_for_the_game_and_its_replay() {
    let b = Bench::new("update-game", |_| {});
    b.game(Some(1));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(b.updater.counts(), (0, 0), "the download would slow the game down");
    // Said by a check that began before the game.
    b.tx.send(Message::UpdateReady).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // The replay of the game that closed can still be saved.
    b.game(None);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(b.updater.counts(), (0, 0));
}

#[test]
fn an_update_waits_for_the_window() {
    let b = Bench::new("update-window", |_| {});
    b.window.store(true, Ordering::SeqCst);
    b.updater.reaches((1, 0));
    b.window.store(false, Ordering::SeqCst);
    b.updater.reaches((1, 1));
}

#[test]
fn updates_can_be_turned_off_and_on() {
    let b = Bench::new("update-off", |s| s.auto_update = false);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(b.updater.counts(), (0, 0));
    let mut settings = Settings::load(&b.files.settings);
    settings.auto_update = true;
    settings.save(&b.files.settings).unwrap();
    b.send(Command::ReloadConfig);
    b.updater.reaches((1, 1));
}
