//! Automatic clips: notices kills, goals and wins, and asks for a clip of them.
//!
//! It only listens to what the games publish for other programs: Valve's Game State Integration, Riot's Live Client
//! Data API, the Rocket League Stats API, and the log files of Minecraft and Roblox. It never opens a game's process or
//! memory, and it never talks to anything outside this PC.
//!
//! One thread. It sleeps until a supported game starts, then looks one to four times a second.

mod burst;
mod places;
mod setup;
mod sources;
mod tail;
#[cfg(windows)]
mod win;

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clip_core::{GameInfo, Result, Ticks};

use burst::Burst;
pub use places::Places;
use sources::Source;

/// How long after the last event the clip is cut. Events closer than this end up in the same clip.
pub const AFTER: Duration = Duration::from_secs(8);
/// What the clip shows before the first event.
pub const BEFORE: Duration = Duration::from_secs(15);

/// "Save the last `length` of the replay now."
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Highlight {
    /// What happened, in the language of the app, to use as the title: `Tripla uccisione e vittoria`.
    pub label: String,
    pub length: Ticks,
}

/// The games that can be followed. `id` is what goes in [`Options::off_games`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Game {
    CounterStrike2,
    Dota2,
    LeagueOfLegends,
    RocketLeague,
    /// Java Edition only. Bedrock writes no log of the chat.
    Minecraft,
    /// Only experiences whose creator prints [`ROBLOX_MARK`].
    Roblox,
}

/// A Roblox experience asks for a clip by printing this from a `LocalScript`, followed by the title:
/// `print("[CiakClip] Doppia uccisione")`.
pub const ROBLOX_MARK: &str = "[CiakClip]";

impl Game {
    pub const ALL: [Game; 6] =
        [Game::CounterStrike2, Game::Dota2, Game::LeagueOfLegends, Game::RocketLeague, Game::Minecraft, Game::Roblox];

    pub fn id(self) -> &'static str {
        match self {
            Game::CounterStrike2 => "cs2",
            Game::Dota2 => "dota2",
            Game::LeagueOfLegends => "lol",
            Game::RocketLeague => "rocket_league",
            Game::Minecraft => "minecraft",
            Game::Roblox => "roblox",
        }
    }

    /// The game says nothing until one of its settings is changed. Ask the player, then add it to
    /// [`Options::set_up_games`]. The game reads the change the next time it starts.
    pub fn needs_setup(self) -> bool {
        matches!(self, Game::CounterStrike2 | Game::Dota2 | Game::RocketLeague)
    }

    pub fn of(info: &GameInfo) -> Option<Self> {
        let exe = info.exe.rsplit(['\\', '/']).next().unwrap_or_default().to_lowercase();
        match exe.as_str() {
            "cs2.exe" => Some(Game::CounterStrike2),
            "dota2.exe" => Some(Game::Dota2),
            "league of legends.exe" => Some(Game::LeagueOfLegends),
            "rocketleague.exe" => Some(Game::RocketLeague),
            "javaw.exe" | "java.exe" if info.name.starts_with("Minecraft") => Some(Game::Minecraft),
            "robloxplayerbeta.exe" | "robloxplayer.exe" => Some(Game::Roblox),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub on: bool,
    pub kills: bool,
    /// Kills close together that make a clip. 2 leaves out single kills.
    pub min_kills: u32,
    pub wins: bool,
    pub goals: bool,
    pub deaths: bool,
    /// Aces, steals, assists and epic saves in Rocket League, Minecraft advancements, Roblox experiences.
    pub special: bool,
    /// [`Game::id`] of the games to leave alone.
    pub off_games: Vec<String>,
    /// [`Game::id`] of the games whose settings the player agreed to change. The others that need it say nothing.
    /// Taking a game out of the list undoes the change.
    pub set_up_games: Vec<String>,
    /// Length of the replay: a clip cannot be longer.
    pub replay: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            on: true,
            kills: true,
            min_kills: 1,
            wins: true,
            goals: true,
            deaths: false,
            special: true,
            off_games: Vec::new(),
            set_up_games: Vec::new(),
            replay: Duration::from_secs(60),
        }
    }
}

impl Options {
    fn wants(&self, game: Game) -> bool {
        self.on && !self.off_games.iter().any(|g| g == game.id())
    }
}

type OnClip = Box<dyn Fn(Highlight) + Send>;
type Log = Box<dyn Fn(&str) + Send>;

enum Message {
    Options(Options),
    Game(Option<GameInfo>),
    Stop,
}

/// Follows the games until it is dropped.
pub struct Watch {
    tx: Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Also adds or removes the settings of [`Options::set_up_games`].
    pub fn set_options(&self, options: Options) {
        let _ = self.tx.send(Message::Options(options));
    }

    pub fn set_game(&self, game: Option<GameInfo>) {
        let _ = self.tx.send(Message::Game(game));
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Undoes every change to the settings of the games, before the app is removed. Returns the problems, for the log.
pub fn undo_setup(places: &Places) -> Vec<String> {
    setup::apply(places, |_| false, None)
}

/// Does nothing until [`Watch::set_options`]. Both callbacks run on this crate's thread. `log` gets lines in English
/// for the log file.
pub fn watch(on_clip: OnClip, log: Log) -> Result<Watch> {
    watch_in(Places::of_this_pc(), on_clip, log)
}

/// The same with other folders, for tests.
pub fn watch_in(places: Places, on_clip: OnClip, log: Log) -> Result<Watch> {
    let (tx, rx) = channel();
    let worker = Worker { places, on_clip, log, options: None, game: None, source: None, burst: None };
    let thread = std::thread::Builder::new().name("highlights".into()).spawn(move || worker.run(&rx))?;
    Ok(Watch { tx, thread: Some(thread) })
}

struct Worker {
    places: Places,
    on_clip: OnClip,
    log: Log,
    options: Option<Options>,
    game: Option<GameInfo>,
    source: Option<(Game, Box<dyn Source>)>,
    burst: Option<Burst>,
}

impl Worker {
    fn run(mut self, rx: &Receiver<Message>) {
        let mut next = Instant::now();
        loop {
            let message = match &self.source {
                Some((_, source)) => {
                    let message = rx.recv_timeout(next.saturating_duration_since(Instant::now()));
                    if matches!(message, Err(RecvTimeoutError::Timeout)) {
                        next = Instant::now() + source.every();
                    }
                    message
                }
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match message {
                Ok(Message::Options(options)) => self.apply(options),
                Ok(Message::Game(game)) => self.change_game(game),
                Err(RecvTimeoutError::Timeout) => self.look(),
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn apply(&mut self, options: Options) {
        if self.options.as_ref() == Some(&options) {
            return;
        }
        self.options = Some(options);
        self.set_up_games();
        self.choose_source();
    }

    fn change_game(&mut self, game: Option<GameInfo>) {
        // The same game in a new window goes on as before.
        if self.source.is_some() && game.as_ref().map(|g| g.pid) == self.game.as_ref().map(|g| g.pid) {
            self.game = game;
            return;
        }
        // A win is often the last thing before the game closes.
        self.look();
        self.finish_burst();
        let was = self.source.take().map(|s| s.0);
        self.game = game;
        if was == Some(Game::RocketLeague) {
            // It writes its settings again when it closes.
            self.set_up_games();
        }
        self.choose_source();
    }

    fn set_up_games(&self) {
        let Some(options) = &self.options else { return };
        let running = self.game.as_ref().and_then(Game::of);
        for problem in setup::apply(
            &self.places,
            |g| options.wants(g) && options.set_up_games.iter().any(|s| s == g.id()),
            running,
        ) {
            (self.log)(&problem);
        }
    }

    fn choose_source(&mut self) {
        let wanted =
            self.game.as_ref().and_then(Game::of).filter(|g| self.options.as_ref().is_some_and(|o| o.wants(*g)));
        if self.source.as_ref().map(|s| s.0) == wanted {
            return;
        }
        self.source = None;
        self.burst = None;
        if let Some(game) = wanted {
            match sources::open(game, &self.places) {
                Ok(source) => {
                    (self.log)(&format!("automatic clips: following {}", game.id()));
                    self.source = Some((game, source));
                }
                Err(e) => (self.log)(&format!("automatic clips: cannot follow {}: {e}", game.id())),
            }
        }
    }

    fn look(&mut self) {
        let (Some((_, source)), Some(options)) = (&mut self.source, &self.options) else { return };
        let mut moments = Vec::new();
        source.poll(&mut moments);
        let now = Instant::now();
        for moment in moments.into_iter().filter(|m| m.wanted(options)) {
            self.burst.get_or_insert_with(|| Burst::new(now)).add(moment, now);
        }
        if self.burst.as_ref().is_some_and(|b| b.is_over(now, options.replay)) {
            self.finish_burst();
        }
    }

    fn finish_burst(&mut self) {
        let (Some(burst), Some(options)) = (self.burst.take(), &self.options) else { return };
        if let Some(highlight) = burst.finish(Instant::now(), options) {
            (self.log)(&format!("automatic clip: {}", highlight.label));
            (self.on_clip)(highlight);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(exe: &str, name: &str) -> GameInfo {
        GameInfo { window: clip_core::WindowId(1), pid: 1, exe: exe.into(), name: name.into() }
    }

    #[test]
    fn games_are_known_by_their_program() {
        assert_eq!(Game::of(&info("cs2.exe", "Counter-Strike 2")), Some(Game::CounterStrike2));
        assert_eq!(Game::of(&info("C:\\Riot\\League of Legends.exe", "x")), Some(Game::LeagueOfLegends));
        assert_eq!(Game::of(&info("javaw.exe", "Minecraft")), Some(Game::Minecraft));
        assert_eq!(Game::of(&info("javaw.exe", "Contabilità")), None);
        assert_eq!(Game::of(&info("Minecraft.Windows.exe", "Minecraft")), None);
    }
}
