//! One thread that owns the state and decides. Everything else sends it messages, so no state is shared.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clip_core::{
    AudioCapture, AudioConfig, CaptureTarget, ClipSnapshot, ClipWriter, Command, EngineEvents, Error, Event, GameInfo,
    OpenTarget, PacketKind, ReplayStore, Result, SaveOrigin, Status, StreamInfo, Ticks, TrackInfo, VideoConfig,
    VideoPipeline, TICKS_PER_SEC,
};
use clip_lang::t;
use clip_shared::{paths, ExportJob, ExportSize, Library, NewClip, Settings};

use crate::export::Exporter;
use crate::hub::{Failure, Hub};
use crate::log;
use crate::update::Updater;

/// How long the replay can still be saved after the game closes.
const KEEP_AFTER_STOP: Duration = Duration::from_secs(180);
/// How long another game must stay in use before it is recorded instead. Its session empties the replay, and a player
/// who only looks at another game wants to find the replay of the first one.
const CHANGE_GAME_AFTER: Duration = Duration::from_secs(10);
/// Waits before trying again when recording cannot start.
const RETRY: [Duration; 4] =
    [Duration::from_secs(1), Duration::from_secs(3), Duration::from_secs(10), Duration::from_secs(30)];
/// A session this long worked, so the next failure starts from the shortest wait.
const HEALTHY: Duration = Duration::from_secs(60);
/// Sound arrives a little after its picture, so a save waits for the sound of the moment the key was pressed.
const AUDIO_DELAY: Duration = Duration::from_millis(250);
/// Frames can be lost every second for hours. The log must stay readable.
const LOG_DROPS_EVERY: Duration = Duration::from_secs(10);
/// After a session, how long to wait before giving its memory back: another one often starts at once.
const GIVE_BACK_AFTER: Duration = Duration::from_secs(5);
/// The same after a session starts, when what only the start needed is free again.
const SETTLED_AFTER: Duration = Duration::from_secs(10);
/// How long a deleted clip can be brought back.
const UNDO_DELETE: Duration = Duration::from_secs(600);

/// When to look for a new version of the app, and when to try again.
#[derive(Debug, Clone, Copy)]
pub struct UpdateTimes {
    /// After the start, or after the player turned updates on. The PC has better things to do right after it starts.
    pub first: Duration,
    pub every: Duration,
    /// When somebody is playing, or something would be lost.
    pub busy: Duration,
}

const UPDATE_TIMES: UpdateTimes = UpdateTimes {
    first: Duration::from_secs(120),
    every: Duration::from_secs(6 * 3600),
    busy: Duration::from_secs(60),
};

pub enum Message {
    Command(Command),
    Game(Option<GameInfo>),
    /// From the capture and audio modules, with the number of the session they were started for.
    Module(u64, Event),
    /// A clip finished, or did not.
    Saved(SaveOrigin, Result<NewClip>),
    /// Something worth a clip happened in the game. Saves the last `length` of the replay with this title.
    Highlight {
        label: String,
        length: Ticks,
    },
    /// Old automatic clips were deleted: how many.
    Cleaned(usize),
    /// A recording that a crash had interrupted is complete and in the library.
    Recovered(NewClip),
    Copied(PathBuf, std::result::Result<(), String>),
    FramesDropped,
    WriteFailed(Failure),
    /// Windows that opened need the current state.
    WindowConnected,
    /// A new version of the app was downloaded.
    UpdateReady,
}

type NewReplay = Box<dyn Fn(&Path) -> Result<Box<dyn ReplayStore>>>;
type NewWriter = Arc<WriterFn>;
type CopyFile = Arc<dyn Fn(&Path) -> Result<()> + Send + Sync>;
type WriterFn = dyn Fn(&Path, &StreamInfo, Ticks) -> Result<Box<dyn ClipWriter>> + Send + Sync;

/// The parts that record.
pub struct Modules {
    pub video: Box<dyn VideoPipeline>,
    pub audio: Box<dyn AudioCapture>,
    pub disk_replay: NewReplay,
    /// The last argument is the expected length, 0 when unknown.
    pub writer: NewWriter,
    /// Puts a file on the clipboard. Can wait, so it runs on its own thread.
    pub copy_file: CopyFile,
    pub exporter: Arc<dyn Exporter>,
    pub updater: Arc<dyn Updater>,
    /// What the video module says about itself, for the log.
    pub diagnostics: fn() -> String,
    /// The name used in `AutoClips::set_up_games`, for a game whose settings must change to have automatic clips.
    pub needs_setup: fn(&GameInfo) -> Option<&'static str>,
    /// Returns to Windows the memory that a session left unused.
    pub give_back: Box<dyn Fn()>,
}

/// What the engine asks of the rest of the PC.
pub trait Outside {
    /// To the window, the tray and the in-game notification.
    fn event(&mut self, event: &Event, settings: &Settings);
    /// The same news as `Event::ClipSaved`, with what the notification shows. `recording` is a long recording.
    fn clip_saved(&mut self, clip: &NewClip, recording: bool, settings: &Settings);
    /// Called at the start and whenever the settings change.
    fn apply(&mut self, settings: &Settings);
    fn open_window(&mut self, target: &OpenTarget) -> Result<()>;
    /// A window is open, or a clip is going online: both close with the engine.
    fn in_use(&self) -> bool;
}

/// Where the engine keeps its files.
#[derive(Debug, Clone)]
pub struct Files {
    pub settings: PathBuf,
    pub library: PathBuf,
    pub replay: PathBuf,
    pub copies: PathBuf,
}

impl Default for Files {
    fn default() -> Self {
        Self {
            settings: paths::settings_file(),
            library: paths::library_file(),
            replay: paths::replay_dir(),
            copies: paths::copies_dir(),
        }
    }
}

/// Everything that needs a new session when it changes.
#[derive(Clone, PartialEq)]
struct Plan {
    video: VideoConfig,
    audio: AudioConfig,
    replay_secs: u32,
    on_disk: bool,
}

struct Session {
    plan: Plan,
    info: StreamInfo,
    game: String,
    since: Instant,
    /// Frames the capture did not deliver.
    dropped: u64,
    /// When the log last said so.
    logged: Option<Instant>,
}

/// A clip to save as soon as its sound has arrived.
struct Save {
    at: Instant,
    origin: SaveOrigin,
    length: Ticks,
    title: Option<String>,
}

struct Recording {
    /// Seconds since 1970.
    since: i64,
    /// The file being written. A recording goes on in a new one when the session changes.
    path: Option<PathBuf>,
}

pub struct Engine<O: Outside> {
    modules: Modules,
    outside: O,
    files: Files,
    settings: Settings,
    library: Library,
    hub: Hub,
    tx: Sender<Message>,
    game: Option<GameInfo>,
    /// Another game that is in use while `game` is still being recorded, and when to record it instead.
    next_game: Option<(GameInfo, Instant)>,
    change_game_after: Duration,
    session: Option<Session>,
    /// Format and game of the replay still in the hub, also after its session ended.
    saved_info: Option<(StreamInfo, String)>,
    recording: Option<Recording>,
    muted: bool,
    failures: usize,
    retry_at: Option<Instant>,
    forget_at: Option<Instant>,
    /// When to return the memory that a session, or a file being written, no longer uses.
    give_back_at: Option<Instant>,
    to_save: Vec<Save>,
    /// The last time used in a file name, and how many files have it.
    last_name: (String, u32),
    /// Clips being written. The process must not end before them.
    saving: Vec<JoinHandle<()>>,
    /// The clip on its way to the clipboard.
    copying: Option<PathBuf>,
    /// Games played since the start that need the player's consent for automatic clips: id and name.
    to_set_up: Vec<(&'static str, String)>,
    /// Deletes old automatic clips.
    cleaning: Option<JoinHandle<()>>,
    update_times: UpdateTimes,
    /// When to look for a new version, or to install the one that is ready. Never while updates are off.
    update_at: Option<Instant>,
    update_ready: bool,
    /// Number of the last session that was started.
    sessions: u64,
    /// Frames lost by the sessions that ended.
    dropped_before: u64,
    last_status: Status,
}

struct ModuleEvents(u64, Sender<Message>);
impl EngineEvents for ModuleEvents {
    fn emit(&self, event: Event) {
        let _ = self.1.send(Message::Module(self.0, event));
    }
}

impl<O: Outside> Engine<O> {
    pub fn new(modules: Modules, outside: O, files: Files, tx: Sender<Message>) -> Result<Self> {
        let settings = Settings::load(&files.settings);
        let library = Library::open(&files.library)?;
        let errors = tx.clone();
        let hub = Hub::start(move |e| {
            let _ = errors.send(Message::WriteFailed(e));
        })?;
        Ok(Self {
            modules,
            outside,
            files,
            settings,
            library,
            hub,
            tx,
            game: None,
            next_game: None,
            change_game_after: CHANGE_GAME_AFTER,
            session: None,
            saved_info: None,
            recording: None,
            muted: false,
            failures: 0,
            retry_at: None,
            forget_at: None,
            give_back_at: None,
            to_save: Vec::new(),
            last_name: Default::default(),
            saving: Vec::new(),
            copying: None,
            to_set_up: Vec::new(),
            cleaning: None,
            update_times: UPDATE_TIMES,
            update_at: None,
            update_ready: false,
            sessions: 0,
            dropped_before: 0,
            last_status: Status::default(),
        })
    }

    /// Another wait before a new game takes the place of the one being recorded. For the tests.
    pub fn change_game_after(mut self, wait: Duration) -> Self {
        self.change_game_after = wait;
        self
    }

    /// Other times for the updates. For the tests.
    pub fn update_times(mut self, times: UpdateTimes) -> Self {
        self.update_times = times;
        self
    }

    /// Runs until `Command::Quit` or until every sender is gone.
    pub fn run(mut self, rx: &Receiver<Message>) {
        self.outside.apply(&self.settings);
        self.purge();
        self.recover();
        self.clean();
        self.update();
        self.plan_updates();
        loop {
            // Sleeps for as long as nothing happens, so an idle engine uses no CPU.
            let waits = [self.retry_at, self.forget_at, self.give_back_at, self.update_at];
            let next_game = self.next_game.as_ref().map(|(_, at)| *at);
            let next = waits.into_iter().flatten().chain(next_game).chain(self.to_save.iter().map(|s| s.at)).min();
            let message = match next {
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
            };
            match message {
                Ok(Message::Command(Command::Quit)) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => self.deadline(),
            }
            self.send_status(false);
        }
        self.recording_off();
        self.stop_session();
        self.modules.exporter.cancel();
        for save in self.saving.drain(..) {
            let _ = save.join();
        }
    }

    /// Completes the recordings left by a crash. On its own thread, because a long one takes time. Nothing waits for
    /// it, not even the end of the process: what is not done is found again at the next start.
    fn recover(&self) {
        let (dir, library, tx) = (self.settings.clips_dir.clone(), self.files.library.clone(), self.tx.clone());
        let started = std::thread::Builder::new().name("recover".into()).spawn(move || {
            for path in clip_storage::recover(&dir) {
                let clip = recovered_clip(path.clone());
                match clip.and_then(|c| Library::open(&library)?.add(&c).map(|_| c)) {
                    Ok(clip) => {
                        log::write(&format!("recovered: {}", path.display()));
                        let _ = tx.send(Message::Recovered(clip));
                    }
                    Err(e) => log::write(&format!("recovered {} but it is not in the library: {e}", path.display())),
                }
            }
        });
        if let Err(e) = started {
            log::write(&format!("recover: {e}"));
        }
    }

    fn deadline(&mut self) {
        let now = Instant::now();
        self.save_until(now);
        if self.next_game.as_ref().is_some_and(|(_, at)| *at <= now) {
            self.take_next_game();
        }
        if self.retry_at.is_some_and(|t| t <= now) {
            self.retry_at = None;
            self.update();
        }
        if self.forget_at.is_some_and(|t| t <= now) {
            self.forget_at = None;
            self.saved_info = None;
            self.hub.forget();
            self.give_back_at = Some(now);
        }
        if self.give_back_at.is_some_and(|t| t <= now) {
            self.give_back_at = None;
            (self.modules.give_back)();
        }
        if self.update_at.is_some_and(|t| t <= now) {
            self.update_app();
        }
    }

    fn handle(&mut self, message: Message) {
        if matches!(message, Message::Saved(..)) {
            // The audio encoders of that file are gone.
            (self.modules.give_back)();
        }
        match message {
            Message::Command(c) => self.command(c),
            Message::Game(game) => self.game_in_use(game),
            // Said by a session that was replaced in the meantime.
            Message::Module(session, _) if session != self.sessions || self.session.is_none() => {}
            Message::Module(_, Event::SourceClosed) => {
                if self.next_game.is_some() {
                    self.take_next_game();
                } else if self.game.is_some() {
                    // The game watcher looks once a second and will say the same.
                    self.change_game(None);
                }
            }
            Message::Module(_, Event::FramesDropped { total }) => {
                if let Some(s) = &mut self.session {
                    s.dropped = total;
                    if s.logged.is_none_or(|t| t.elapsed() > LOG_DROPS_EVERY) {
                        s.logged = Some(Instant::now());
                        log::write(&format!("video: {}", (self.modules.diagnostics)()));
                    }
                }
                self.emit(&Event::FramesDropped { total: self.dropped() });
            }
            Message::Module(_, Event::FormatChanged) => {
                self.stop_session();
                self.update();
            }
            // The audio module opens its devices again by itself. Only a dead encoder needs a new session.
            Message::Module(_, Event::DeviceLost { module: "audio", reason })
                if !reason.starts_with("the AAC encoder stopped") =>
            {
                log::write(&format!("audio: {reason}"));
                self.emit(&Event::DeviceLost { module: "audio", reason });
            }
            Message::Module(_, Event::DeviceLost { module, reason }) => {
                let healthy = self.session.as_ref().is_some_and(|s| s.since.elapsed() > HEALTHY);
                self.stop_session();
                if healthy {
                    self.failures = 0;
                }
                self.failed(module, &reason);
            }
            Message::Module(_, event) => self.emit(&event),
            Message::Saved(_, Ok(clip)) => self.clip_saved(clip, false),
            // Only the window needs to know: a notification about an old recording would confuse.
            Message::Recovered(clip) => self.emit(&Event::ClipSaved { path: clip.path, origin: clip.origin }),
            Message::Saved(origin, Err(e)) => self.clip_failed(origin, &e),
            Message::Highlight { label, length } => {
                if self.recording.is_some() {
                    self.add_bookmark(Some(label.clone()));
                }
                // Without a replay now, waiting for the sound could save one that starts in the meantime.
                if self.settings.replay_on && self.saved_info.is_some() {
                    self.save_soon(SaveOrigin::Auto, length.min(self.replay_length()), Some(label));
                }
            }
            Message::Cleaned(count) => self.emit(&Event::OldClipsDeleted { count }),
            Message::Copied(path, result) => {
                self.copying = None;
                match result {
                    Ok(()) => self.emit(&Event::ClipCopied { path }),
                    Err(reason) => self.copy_failed(&reason),
                }
            }
            Message::FramesDropped => {
                self.hub.keyframe_requested();
                if self.session.is_some() {
                    self.modules.video.request_keyframe();
                }
                let total = self.dropped();
                log::write(&format!("frames dropped by the packet queue: {}", self.hub.dropped()));
                self.emit(&Event::FramesDropped { total });
            }
            Message::WriteFailed(Failure::Replay(e)) => log::write(&format!("replay: {e}")),
            Message::WriteFailed(Failure::Recording(e)) => {
                // Saves what is already in the file, then says why it stopped.
                self.recording_off();
                self.save_failed(&e);
                self.update();
            }
            Message::WindowConnected => {
                self.send_status(true);
                (0..self.to_set_up.len()).for_each(|i| self.ask_setup(i));
            }
            Message::UpdateReady => {
                self.update_ready = true;
                if self.settings.auto_update {
                    self.update_at = Some(Instant::now());
                }
            }
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::SaveReplay { origin } => {
                if !self.settings.replay_on {
                    self.emit(&Event::SaveFailed { reason: t("Il replay è spento").into() });
                } else if self.to_save.iter().all(|s| s.origin == SaveOrigin::Auto) {
                    // Otherwise it is a second press within the wait: the same clip.
                    self.save_soon(origin, self.replay_length(), None);
                }
            }
            Command::SetReplay(on) => {
                self.settings.replay_on = on;
                if let Err(e) = self.settings.save(&self.files.settings) {
                    log::write(&format!("settings: {e}"));
                }
                self.update();
            }
            Command::ToggleRecording => {
                let starting = self.recording.is_none();
                if starting {
                    // What the player sees now is what they want to record.
                    self.take_next_game();
                }
                if self.recording.is_some() {
                    self.recording_off();
                } else {
                    self.recording = Some(Recording { since: unix_now(), path: None });
                    self.retry_at = None;
                    if self.session.is_some() {
                        self.start_file();
                    }
                }
                self.update();
                if starting && self.session.is_none() {
                    // Say so instead of waiting in silence.
                    self.recording = None;
                    self.emit(&Event::SaveFailed { reason: t("Non c'è nessun gioco da registrare").into() });
                }
            }
            Command::ToggleMicrophone => {
                self.muted = !self.muted;
                self.modules.audio.set_microphone_muted(self.muted);
            }
            Command::AddBookmark { label } => self.add_bookmark(label),
            Command::ReloadConfig => {
                self.settings = Settings::load(&self.files.settings);
                self.outside.apply(&self.settings);
                self.failures = 0;
                self.retry_at = None;
                self.update();
                self.purge();
                self.plan_updates();
            }
            Command::GetStatus => self.send_status(true),
            Command::CopyLastClip => match self.library.latest() {
                Ok(Some(clip)) => self.copy(clip.path),
                Ok(None) => self.copy_failed(t("Non c'è ancora nessuna clip")),
                Err(e) => {
                    log::write(&format!("library: {e}"));
                    self.copy_failed(t("Non riesco a leggere la libreria"));
                }
            },
            Command::CopyClip(path) => self.copy(path),
            Command::OpenInterface(target) => {
                if let Err(e) = self.outside.open_window(&target) {
                    log::write(&format!("window: {e}"));
                }
            }
            // For who keeps the list of windows.
            Command::Listen => {}
            Command::Quit => unreachable!("handled by run"),
        }
    }

    // --- Game ---

    /// The game watcher says which game is in use. The one before can still be open.
    fn game_in_use(&mut self, game: Option<GameInfo>) {
        let same = |a: &GameInfo, b: &GameInfo| (a.window, a.pid) == (b.window, b.pid);
        match (&self.game, game) {
            (None, None) => {}
            (Some(now), Some(new)) if self.next_game.is_some() && same(now, &new) => {
                log::write(&format!("game: back to {}", new.name));
                self.next_game = None;
            }
            // The other game closed. If this one did too, the capture says so.
            (Some(_), None) if self.next_game.is_some() => self.next_game = None,
            // A new window of the same program takes the place of the old one.
            (Some(now), Some(new)) if self.session.is_some() && now.pid != new.pid => {
                log::write(&format!("game: {} too, recorded if it stays", new.name));
                self.next_game = Some((new, Instant::now() + self.change_game_after));
            }
            (_, game) => self.change_game(game),
        }
    }

    fn take_next_game(&mut self) {
        if let Some((game, _)) = self.next_game.take() {
            self.change_game(Some(game));
        }
    }

    fn change_game(&mut self, game: Option<GameInfo>) {
        log::write(&format!("game: {}", game.as_ref().map_or("none", |g| &g.name)));
        self.next_game = None;
        self.game = game.clone();
        self.failures = 0;
        self.retry_at = None;
        self.update();
        self.emit(&Event::GameChanged(game.clone()));
        if let Some((id, game)) = game.and_then(|g| Some(((self.modules.needs_setup)(&g)?, g))) {
            if self.to_set_up.iter().all(|(known, _)| *known != id) {
                self.to_set_up.push((id, game.name));
                self.ask_setup(self.to_set_up.len() - 1);
            }
        }
    }

    // --- Session: capture, audio and replay running together ---

    fn plan(&self) -> Option<Plan> {
        if !self.settings.replay_on && self.recording.is_none() {
            return None;
        }
        let target: CaptureTarget = self.settings.target(self.game.as_ref())?;
        Some(Plan {
            video: self.settings.video_config(target),
            audio: self.settings.audio_config(self.game.as_ref()),
            replay_secs: self.settings.replay_secs,
            on_disk: self.settings.replay_on_disk,
        })
    }

    /// Makes what runs match the settings, the game and the recording.
    fn update(&mut self) {
        let plan = self.plan();
        if self.session.as_ref().map(|s| &s.plan) == plan.as_ref() {
            return;
        }
        self.stop_session();
        let Some(plan) = plan else {
            // The game closed: the next one must not be recorded by surprise.
            self.recording = None;
            self.retry_at = None;
            return;
        };
        if self.retry_at.is_some() {
            return;
        }
        if let Err((module, e)) = self.start_session(plan) {
            self.modules.audio.stop();
            self.modules.video.stop();
            self.failed(module, &e.to_string());
        }
    }

    fn failed(&mut self, module: &'static str, reason: &str) {
        let wait = RETRY[self.failures.min(RETRY.len() - 1)];
        log::write(&format!("{module} failed, next try in {} s: {reason}", wait.as_secs()));
        // One message for each run of failures.
        if self.failures == 0 {
            self.emit(&Event::DeviceLost { module, reason: reason.into() });
        }
        self.failures += 1;
        self.retry_at = Some(Instant::now() + wait);
    }

    fn start_session(&mut self, plan: Plan) -> std::result::Result<(), (&'static str, Error)> {
        self.sessions += 1;
        let events: Arc<dyn EngineEvents> = Arc::new(ModuleEvents(self.sessions, self.tx.clone()));
        let drops = self.tx.clone();
        let sink = self.hub.sink(move || drop(drops.send(Message::FramesDropped)));

        // The new replay uses the same folder.
        self.hub.forget();
        self.saved_info = None;
        self.forget_at = None;
        self.give_back_at = None;
        let store: Box<dyn ReplayStore> = if plan.on_disk {
            (self.modules.disk_replay)(&self.files.replay).map_err(|e| ("storage", e))?
        } else {
            Box::new(clip_core::RamReplay::new())
        };
        let video = self.modules.video.start(&plan.video, 0, sink.clone(), events.clone()).map_err(|e| ("video", e))?;
        let mut tracks = vec![video];
        match self.modules.audio.start(&plan.audio, 1, sink, events) {
            Ok(audio) => {
                tracks.extend(audio);
                self.modules.audio.set_microphone_muted(self.muted);
            }
            Err(e) => {
                // A clip without sound is better than none.
                self.modules.audio.stop();
                log::write(&format!("audio failed, recording without sound: {e}"));
                self.emit(&Event::DeviceLost { module: "audio", reason: e.to_string() });
            }
        }
        let picture = tracks.iter().find_map(|t| match t {
            TrackInfo::Video { width, height, .. } => Some((*width, *height)),
            TrackInfo::Audio { .. } => None,
        });
        let info = StreamInfo { tracks };
        log::write(&format!("session: {info:?}"));
        self.hub.begin(store, info.clone(), self.settings.replay_limits(picture.unwrap_or((1920, 1080))));
        // Packets before `begin` are gone, the first keyframe among them.
        self.modules.video.request_keyframe();

        let game = self.game.as_ref().map_or_else(|| t("Desktop").into(), |g| g.name.clone());
        self.saved_info = Some((info.clone(), game.clone()));
        self.session = Some(Session { plan, info, game, since: Instant::now(), dropped: 0, logged: None });
        self.give_back_at = Some(Instant::now() + SETTLED_AFTER);
        if self.recording.is_some() {
            self.start_file();
        }
        Ok(())
    }

    fn stop_session(&mut self) {
        if self.session.is_none() {
            return;
        }
        self.modules.video.stop();
        self.modules.audio.stop();
        log::write(&format!("session ended; video: {}", (self.modules.diagnostics)()));
        if self.recording.is_some() {
            // The recording goes on in a new file if a session follows.
            self.finish_file();
        }
        // Before the next session empties the replay.
        self.save_until(Instant::now() + AUDIO_DELAY);
        if let Some(s) = self.session.take().filter(|s| s.dropped > 0) {
            self.dropped_before += s.dropped;
            let seconds = s.since.elapsed().as_secs();
            log::write(&format!("frames lost by the capture: {} in {seconds} s", s.dropped));
        }
        self.forget_at = Some(Instant::now() + KEEP_AFTER_STOP);
        self.give_back_at = Some(Instant::now() + GIVE_BACK_AFTER);
    }

    // --- Clips ---

    fn replay_length(&self) -> Ticks {
        Ticks::from(self.settings.replay_secs) * TICKS_PER_SEC
    }

    fn save_soon(&mut self, origin: SaveOrigin, length: Ticks, title: Option<String>) {
        // Without a session nothing more will arrive.
        let wait = if self.session.is_some() { AUDIO_DELAY } else { Duration::ZERO };
        self.to_save.push(Save { at: Instant::now() + wait, origin, length, title });
    }

    fn save_until(&mut self, time: Instant) {
        while let Some(i) = self.to_save.iter().position(|s| s.at <= time) {
            let save = self.to_save.remove(i);
            let origin = save.origin;
            if let Err(e) = self.save_replay(save) {
                self.clip_failed(origin, &e);
            }
        }
    }

    /// The player did not ask for an automatic clip, so nothing is shown when there is none.
    fn clip_failed(&mut self, origin: SaveOrigin, e: &Error) {
        if origin == SaveOrigin::Auto {
            log::write(&format!("automatic clip not saved: {e}"));
        } else {
            self.save_failed(e);
        }
    }

    /// Two files can start in the same second, before either is on the disk.
    fn new_path(&mut self, game: &str) -> PathBuf {
        let mut time = paths::local_timestamp();
        if self.last_name.0 == time {
            self.last_name.1 += 1;
            time = format!("{time}-{}", self.last_name.1);
        } else {
            self.last_name = (time.clone(), 1);
        }
        paths::new_clip_path(&self.settings.clips_dir, game, &time)
    }

    fn save_replay(&mut self, save: Save) -> Result<()> {
        let Save { origin, length, title, .. } = save;
        let (info, game) = self.saved_info.clone().ok_or(Error::NothingToSave)?;
        let snapshot = self.hub.snapshot(length)?;
        let path = self.new_path(&game);
        let (writer, library, tx) = (self.modules.writer.clone(), self.files.library.clone(), self.tx.clone());
        // On its own thread: a slow disk must not stop the hotkeys or a second save.
        let save = std::thread::Builder::new().name("save".into()).spawn(move || {
            let result = write_clip(snapshot, &*writer, &info, &path, length).and_then(|duration| {
                let clip = new_clip(path, game, duration, &info, origin);
                let library = Library::open(&library)?;
                let id = library.add(&clip)?;
                if let Some(title) = title {
                    library.rename(id, &title)?;
                }
                Ok(clip)
            });
            let _ = tx.send(Message::Saved(origin, result));
        })?;
        self.saving.retain(|s| !s.is_finished());
        self.saving.push(save);
        Ok(())
    }

    fn start_file(&mut self) {
        let Some(game) = self.session.as_ref().map(|s| s.game.clone()) else { return };
        let path = self.new_path(&game);
        let Some(s) = &self.session else { return };
        let writer = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .map_err(Error::from)
            .and_then(|()| (self.modules.writer)(&path, &s.info, 0));
        match writer {
            Ok(w) => {
                self.hub.record(w);
                if let Some(r) = &mut self.recording {
                    r.path = Some(path);
                }
                self.modules.video.request_keyframe();
            }
            Err(e) => {
                self.recording = None;
                self.save_failed(&e);
            }
        }
    }

    fn finish_file(&mut self) {
        let Some(s) = &self.session else { return };
        let (info, game) = (s.info.clone(), s.game.clone());
        if let Some(r) = &mut self.recording {
            r.path = None;
        }
        let finished = self.hub.finish_recording();
        (self.modules.give_back)();
        let result = finished.and_then(|r| {
            let clip = new_clip(r.path, game, r.duration, &info, SaveOrigin::Interface);
            let id = self.library.add(&clip)?;
            Ok((clip, id))
        });
        match result {
            Ok((clip, _)) => self.clip_saved(clip, true),
            Err(e) => self.save_failed(&e),
        }
    }

    /// Says that the game needs an answer from the player, unless there is one.
    fn ask_setup(&mut self, index: usize) {
        let (id, name) = &self.to_set_up[index];
        let auto = &self.settings.auto_clips;
        if auto.on && !auto.set_up_games.iter().chain(&auto.off_games).any(|g| g == id) {
            let event = Event::AutoClipsSetup { id: (*id).into(), name: name.clone() };
            self.emit(&event);
        }
    }

    fn add_bookmark(&mut self, label: Option<String>) {
        let path = self.recording.as_ref().and_then(|r| r.path.clone());
        let added = path.ok_or(t("Serve una registrazione in corso")).and_then(|path| {
            let at = self.hub.position().map_err(|_| t("La registrazione è appena iniziata"))?;
            self.library.add_bookmark(&path, to_duration(at), label.as_deref()).map_err(|e| {
                log::write(&format!("bookmark: {e}"));
                t("Non riesco a scrivere nella libreria")
            })?;
            Ok((path, at))
        });
        match added {
            Ok((path, at)) => self.emit(&Event::BookmarkAdded { path, at, label }),
            Err(reason) if label.is_none() => self.emit(&Event::BookmarkFailed { reason: reason.into() }),
            Err(_) => {}
        }
    }

    fn recording_off(&mut self) {
        if self.recording.is_some() {
            self.finish_file();
            self.recording = None;
        }
    }

    fn copy(&mut self, path: PathBuf) {
        match &self.copying {
            Some(p) if *p == path => return,
            Some(_) => return self.copy_failed(t("Sto ancora preparando un'altra clip")),
            None => {}
        }
        let Ok(file) = std::fs::metadata(&path) else {
            return self.copy_failed(t("Il file della clip non c'è più"));
        };
        let limit = u64::from(self.settings.discord_limit_mb) * 1_000_000;
        let shrink = (file.len() > limit).then(|| (self.modules.exporter.clone(), self.files.copies.clone()));
        if shrink.is_some() {
            self.emit(&Event::Copying);
        }
        self.copying = Some(path.clone());
        let (copy, tx) = (self.modules.copy_file.clone(), self.tx.clone());
        let started = std::thread::Builder::new().name("copy".into()).spawn(move || {
            let file = match shrink {
                Some((exporter, dir)) => small_copy(&*exporter, &dir, &path, limit),
                None => Ok(path.clone()),
            };
            let result = file.and_then(|f| {
                copy(&f).map_err(|e| {
                    log::write(&format!("copy: {e}"));
                    t("Windows non ha copiato la clip negli appunti").into()
                })
            });
            let _ = tx.send(Message::Copied(path, result));
        });
        match started {
            // Waited for at the end, so that a cancelled export leaves no half file.
            Ok(thread) => {
                self.saving.retain(|s| !s.is_finished());
                self.saving.push(thread);
            }
            Err(e) => {
                log::write(&format!("copy: {e}"));
                self.copying = None;
                self.copy_failed(t("Windows non ha copiato la clip negli appunti"));
            }
        }
    }

    fn copy_failed(&mut self, reason: &str) {
        self.emit(&Event::CopyFailed { reason: reason.into() });
    }

    fn save_failed(&mut self, e: &Error) {
        let game = self.game.as_ref().map_or("none", |g| &g.name);
        log::write(&format!("save failed: {e}; game: {game}"));
        let reason = match e {
            // The most useful thing to know when the key seems not to work.
            Error::NothingToSave if self.settings.target(self.game.as_ref()).is_none() => {
                t("Nessun gioco riconosciuto (Impostazioni > Sorgente)").into()
            }
            Error::NothingToSave => t("Non c'è ancora niente da salvare").into(),
            Error::Io(detail) => format!("{} ({detail})", t("Non riesco a scrivere il file")),
            // The details are in English, so only in the log.
            _ => t("Salvataggio non riuscito").into(),
        };
        self.emit(&Event::SaveFailed { reason });
    }

    fn purge(&self) {
        if let Err(e) = self.library.purge(UNDO_DELETE) {
            log::write(&format!("purge: {e}"));
        }
    }

    // --- New versions of the app ---

    fn plan_updates(&mut self) {
        if !self.settings.auto_update {
            self.update_at = None;
        } else if self.update_at.is_none() {
            self.update_at = Some(Instant::now() + self.update_times.first);
        }
    }

    /// Looks for a new version, or installs the one that is ready. The installer closes this program and starts the new
    /// one, so it must not take anything away from the player.
    fn update_app(&mut self) {
        let free = if self.update_ready { self.nothing_to_lose() } else { self.game.is_none() };
        if !free {
            self.update_at = Some(Instant::now() + self.update_times.busy);
            return;
        }
        self.update_at = Some(Instant::now() + self.update_times.every);
        let ready = std::mem::take(&mut self.update_ready);
        let (updater, tx) = (self.modules.updater.clone(), self.tx.clone());
        let started = std::thread::Builder::new().name("update".into()).spawn(move || {
            if ready {
                updater.install(false);
            } else if updater.check() {
                let _ = tx.send(Message::UpdateReady);
            }
        });
        if let Err(e) = started {
            log::write(&format!("update: {e}"));
        }
    }

    /// The replay can still be saved for a while after a game, so that time counts too.
    fn nothing_to_lose(&self) -> bool {
        self.game.is_none()
            && self.session.is_none()
            && self.saved_info.is_none()
            && self.recording.is_none()
            && self.to_save.is_empty()
            && self.saving.iter().all(JoinHandle::is_finished)
            && !self.outside.in_use()
    }

    // --- Status ---

    fn emit(&mut self, event: &Event) {
        self.outside.event(event, &self.settings);
    }

    fn clip_saved(&mut self, clip: NewClip, recording: bool) {
        self.outside.clip_saved(&clip, recording, &self.settings);
        self.emit(&Event::ClipSaved { path: clip.path, origin: clip.origin });
        self.clean();
    }

    /// Deletes the oldest automatic clips when the space is over. On its own thread, because it looks at every file.
    /// Not done when the settings change: a limit typed by mistake can still be corrected.
    fn clean(&mut self) {
        let Some(limit) = self.settings.storage_limit() else { return };
        if self.cleaning.as_ref().is_some_and(|c| !c.is_finished()) {
            return; // The next clip does it.
        }
        let (library, tx) = (self.files.library.clone(), self.tx.clone());
        let started = std::thread::Builder::new().name("clean".into()).spawn(move || {
            match Library::open(&library).and_then(|l| l.delete_old_auto_clips(limit)) {
                Ok(0) => {}
                Ok(count) => {
                    log::write(&format!("deleted {count} old automatic clips, over the space limit"));
                    let _ = tx.send(Message::Cleaned(count));
                }
                Err(e) => log::write(&format!("old automatic clips: {e}")),
            }
        });
        match started {
            Ok(thread) => self.cleaning = Some(thread),
            Err(e) => log::write(&format!("old automatic clips: {e}")),
        }
    }

    /// Since the engine started.
    fn dropped(&self) -> u64 {
        self.hub.dropped() + self.dropped_before + self.session.as_ref().map_or(0, |s| s.dropped)
    }

    fn status(&self) -> Status {
        Status {
            replay_on: self.settings.replay_on,
            recording_since: self.recording.as_ref().map(|r| r.since),
            microphone_muted: self.muted,
            game: self.game.as_ref().map(|g| g.name.clone()),
            buffered: self.hub.buffered(),
            buffer_ram_bytes: self.hub.ram_bytes(),
            dropped_frames: self.dropped(),
        }
    }

    /// Sends the status when something the player can see changed. The buffer numbers move all the time, so they go
    /// out only with another change or when asked for.
    fn send_status(&mut self, always: bool) {
        let status = self.status();
        let visible = |s: &Status| (s.replay_on, s.recording_since, s.microphone_muted, s.game.clone());
        if always || visible(&status) != visible(&self.last_status) {
            self.last_status = status.clone();
            self.emit(&Event::Status(status));
        }
    }
}

fn to_duration(t: Ticks) -> Duration {
    Duration::from_nanos(u64::try_from(t).unwrap_or(0) * 100)
}

fn unix_now() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// A copy of the clip that fits in `limit` bytes. The last one is kept, because the clipboard only has its path and
/// because the same clip is often copied twice.
fn small_copy(exporter: &dyn Exporter, dir: &Path, clip: &Path, limit: u64) -> std::result::Result<PathBuf, String> {
    let output = dir.join(clip.file_name().unwrap_or_default());
    let changed = |p: &Path| std::fs::metadata(p).and_then(|m| Ok((m.modified()?, m.len()))).ok();
    // Between half the limit and the limit: a smaller one was made for a lower limit.
    let usable =
        |(made, bytes): (_, u64)| bytes <= limit && bytes > limit / 2 && Some(made) >= changed(clip).map(|c| c.0);
    if changed(&output).is_some_and(usable) {
        return Ok(output);
    }
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| {
        log::write(&format!("copies: {e}"));
        t("Non riesco a scrivere il file").to_owned()
    })?;
    let job = ExportJob {
        source: clip.to_owned(),
        start_ms: 0,
        end_ms: None,
        size: ExportSize::MaxBytes(limit),
        volumes: Vec::new(),
        output: output.clone(),
        copy: false,
    };
    if let Err(reason) = exporter.run(&job) {
        // What it had written so far.
        let _ = std::fs::remove_dir_all(dir);
        return Err(reason);
    }
    Ok(output)
}

fn write_clip(
    mut snapshot: Box<dyn ClipSnapshot>,
    writer: &WriterFn,
    info: &StreamInfo,
    path: &Path,
    length: Ticks,
) -> Result<Ticks> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Clips start on a keyframe, so they can be a little longer than asked.
    let mut writer = writer(path, info, length + 5 * TICKS_PER_SEC)?;
    let (mut first, mut end) = (None, 0);
    while let Some(p) = snapshot.next_packet()? {
        if p.kind != PacketKind::Audio {
            first = first.or(Some(p.pts));
            end = end.max(p.pts + p.duration);
        }
        writer.write(&p)?;
    }
    let first = first.ok_or(Error::NothingToSave)?;
    writer.finish()?;
    Ok(end - first)
}

/// The folder has the name of the game.
fn recovered_clip(path: PathBuf) -> Result<NewClip> {
    let reader = clip_storage::Mp4Reader::open(&path)?;
    let game = path.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy().into_owned();
    let duration = reader.duration();
    Ok(new_clip(path, game, duration, reader.info(), SaveOrigin::Interface))
}

fn new_clip(path: PathBuf, game: String, duration: Ticks, info: &StreamInfo, origin: SaveOrigin) -> NewClip {
    let (width, height, fps) = info
        .tracks
        .iter()
        .find_map(|t| match t {
            TrackInfo::Video { width, height, fps, .. } => Some((*width, *height, *fps)),
            TrackInfo::Audio { .. } => None,
        })
        .unwrap_or_default();
    NewClip { path, game, duration: to_duration(duration), width, height, fps, origin }
}
