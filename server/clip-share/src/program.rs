//! The program around a [`Node`]: takes commands from the window, remembers the
//! player's choices, and closes when nobody needs it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clip_online::sharing::{Command, Event, State};
use clip_online::{Error, Online, Result};
use clip_shared::{PipeClient, PipeReceived, PipeServer};
use iroh::endpoint::Builder;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::{Node, Options};

/// How often the window hears about a change, and about a download.
const NEWS: Duration = Duration::from_millis(500);

pub struct Place {
    pub folder: PathBuf,
    pub pipe: String,
    pub network: Box<dyn Fn() -> Builder + Send + Sync>,
    /// Name of the engine's pipe.
    pub engine: String,
    /// How long it stays when nobody needs it.
    pub idle: Duration,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Choices {
    upload_limit: u64,
    temporary_space: u64,
}

impl Default for Choices {
    fn default() -> Self {
        Self { upload_limit: 2 << 20, temporary_space: 2 << 30 }
    }
}

impl Choices {
    /// A file that cannot be read counts as missing: these are only two numbers.
    fn load(folder: &Path) -> Self {
        std::fs::read(folder.join("choices.json"))
            .ok()
            .and_then(|t| serde_json::from_slice(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self, folder: &Path) -> Result<()> {
        let new = folder.join("choices.new");
        std::fs::write(&new, serde_json::to_vec(self).map_err(|e| Error::Local(e.into()))?)?;
        Ok(std::fs::rename(new, folder.join("choices.json"))?)
    }
}

/// Sharing is on while this file exists. The engine looks at it too, to know whether to start us.
fn remember_sharing(folder: &Path, on: bool) -> Result<()> {
    let file = folder.join("on");
    match if on { std::fs::write(file, b"") } else { std::fs::remove_file(file) } {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

type Pipe = PipeServer<Command, Event>;

enum Message {
    Window(PipeReceived<Command>),
    /// The engine is there, and whether a game is running.
    Engine {
        playing: bool,
    },
    EngineGone,
}

/// Listens to the engine for as long as we run, looking for it again when it goes.
fn follow_engine(name: String, tx: UnboundedSender<Message>) -> std::io::Result<()> {
    let follow = move || {
        while !tx.is_closed() {
            let (gone, wait) = std::sync::mpsc::channel();
            let news = tx.clone();
            let on_event = move |event| match event {
                Some(clip_core::Event::Status(s)) => {
                    let _ = news.send(Message::Engine { playing: s.game.is_some() });
                }
                Some(_) => {}
                None => drop(gone.send(())),
            };
            if let Ok(engine) = PipeClient::<clip_core::Command, clip_core::Event>::connect(&name, on_event) {
                // Without this the engine would take us for the window.
                if engine.send(&clip_core::Command::Listen).is_ok() {
                    let _ = wait.recv();
                }
                let _ = tx.send(Message::EngineGone);
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    };
    std::thread::Builder::new().name("engine".into()).stack_size(128 * 1024).spawn(follow).map(|_| ())
}

/// What the running commands need.
#[derive(Clone)]
struct Desk {
    node: Node,
    pipe: Arc<Pipe>,
    /// Downloads for the window, each with its way to stop.
    watching: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

/// Runs until `Quit`, until the session ends, or until nobody needs it.
pub async fn run(online: Arc<Online>, place: Place) -> Result<()> {
    std::fs::create_dir_all(&place.folder)?;
    let (tx, mut commands) = unbounded_channel();
    let windows = tx.clone();
    let pipe = match Pipe::start(&place.pipe, move |r| drop(windows.send(Message::Window(r)))) {
        Ok(pipe) => pipe,
        // Another one is running, and does the work.
        Err(clip_core::Error::Unsupported(_)) => return Ok(()),
        Err(e) => return Err(Error::Local(std::io::Error::other(e.to_string()))),
    };
    follow_engine(place.engine.clone(), tx)?;
    let pipe = Arc::new(pipe);
    let mut choices = Choices::load(&place.folder);

    let mut engine = None;
    let Some(node) = connect(&online, &place, &choices, &pipe, &mut commands, &mut engine).await? else {
        return Ok(());
    };
    node.set_upload_limit(choices.upload_limit);
    node.set_temporary_space(choices.temporary_space);
    node.set_paused(engine == Some(true));
    let desk = Desk { node: node.clone(), pipe: pipe.clone(), watching: Arc::default() };
    if place.folder.join("on").exists() {
        let node = node.clone();
        // Without an answer it goes on trying by itself.
        tokio::spawn(async move { drop(node.set_sharing(true).await) });
    }

    let mut told = None;
    let mut needed = Instant::now();
    loop {
        // With no window there is nobody to tell, so it can sleep longer.
        let wait = if pipe.has_clients() { NEWS } else { Duration::from_secs(5) };
        match tokio::time::timeout(wait, commands.recv()).await {
            Ok(None | Some(Message::Window(PipeReceived::Command(_, Command::Quit)))) => break,
            Ok(Some(Message::Engine { playing })) => {
                engine = Some(playing);
                node.set_paused(playing);
            }
            Ok(Some(Message::EngineGone)) => {
                engine = None;
                node.set_paused(false);
            }
            Ok(Some(Message::Window(PipeReceived::Command(_, command)))) => {
                let result = match &command {
                    Command::SetSharing(on) => {
                        let done = remember_sharing(&place.folder, *on);
                        let (desk, command, on) = (desk.clone(), command.clone(), *on);
                        tokio::spawn(async move {
                            match desk.node.set_sharing(on).await {
                                // The choice is made anyway, and `State` says whether friends can find us.
                                Ok(()) | Err(Error::Offline(_)) => {}
                                Err(e) => desk.failed(command, &e),
                            }
                        });
                        done
                    }
                    Command::SetUploadLimit(bytes) => {
                        choices.upload_limit = *bytes;
                        node.set_upload_limit(*bytes);
                        choices.save(&place.folder)
                    }
                    Command::SetTemporarySpace(bytes) => {
                        choices.temporary_space = *bytes;
                        node.set_temporary_space(*bytes);
                        choices.save(&place.folder)
                    }
                    Command::StopWatching(clip) => {
                        if let Some(stop) = desk.watching().get(clip) {
                            stop.store(true, Ordering::Relaxed);
                        }
                        Ok(())
                    }
                    _ => {
                        tokio::spawn(desk.clone().work(command.clone()));
                        Ok(())
                    }
                };
                if let Err(e) = result {
                    desk.failed(command, &e);
                }
            }
            // A new window knows nothing yet.
            Ok(Some(Message::Window(PipeReceived::Connected(_)))) => told = None,
            Ok(Some(Message::Window(PipeReceived::Disconnected(_)))) | Err(_) => {}
        }

        if !online.signed_in() {
            goodbye(&pipe).await;
            break;
        }
        // Without engine and window the player closed the app. The engine starts us again.
        if (node.is_sharing() && engine.is_some()) || pipe.has_clients() {
            needed = Instant::now();
        } else if needed.elapsed() > place.idle {
            break;
        }
        if pipe.has_clients() {
            let state = State {
                sharing: node.is_sharing(),
                reachable: node.is_reachable(),
                paused: node.is_paused(),
                upload_limit: choices.upload_limit,
                temporary_space: choices.temporary_space,
                temporary_used: node.temporary_bytes().unwrap_or(0),
                sending: node.sending(),
            };
            if told.as_ref() != Some(&state) {
                pipe.broadcast(&Event::State(state.clone()));
                told = Some(state);
            }
        }
    }
    node.stop().await;
    Ok(())
}

/// Tells the window before the pipe closes.
async fn goodbye(pipe: &Pipe) {
    pipe.broadcast(&Event::SignedOut);
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// Tries until the server answers. Meanwhile sharing can be turned on or off, and every
/// other command gets the reason why it cannot be done. `None`: time to close.
async fn connect(
    online: &Arc<Online>,
    place: &Place,
    choices: &Choices,
    pipe: &Pipe,
    commands: &mut UnboundedReceiver<Message>,
    // Whether a game is running, if the engine is there.
    engine: &mut Option<bool>,
) -> Result<Option<Node>> {
    let mut wait = Duration::from_secs(5);
    let mut needed = Instant::now();
    loop {
        let options = Options {
            folder: place.folder.clone(),
            cache: choices.temporary_space,
            upload_limit: choices.upload_limit,
        };
        let reason = match Node::start_with(online.clone(), options, (place.network)()).await {
            Ok(node) => return Ok(Some(node)),
            Err(Error::SignedOut) => {
                // The window that started us may still be connecting.
                tokio::time::sleep(Duration::from_secs(1)).await;
                goodbye(pipe).await;
                return Ok(None);
            }
            Err(e @ Error::Local(_)) => return Err(e),
            Err(e) => e,
        };
        let again = tokio::time::Instant::now() + wait;
        let tell = || {
            pipe.broadcast(&Event::State(State {
                sharing: place.folder.join("on").exists(),
                upload_limit: choices.upload_limit,
                temporary_space: choices.temporary_space,
                ..State::default()
            }));
        };
        tell();
        while let Ok(received) = tokio::time::timeout_at(again, commands.recv()).await {
            match received {
                None | Some(Message::Window(PipeReceived::Command(_, Command::Quit))) => return Ok(None),
                Some(Message::Window(PipeReceived::Command(_, Command::SetSharing(on)))) => {
                    remember_sharing(&place.folder, on)?;
                    tell();
                }
                Some(Message::Window(PipeReceived::Connected(_))) => tell(),
                Some(Message::Window(PipeReceived::Command(_, command))) => {
                    pipe.broadcast(&Event::Failed { command, reason: reason.code().to_owned() });
                }
                Some(Message::Engine { playing }) => *engine = Some(playing),
                Some(Message::EngineGone) => *engine = None,
                Some(Message::Window(PipeReceived::Disconnected(_))) => {}
            }
        }
        if (engine.is_some() && place.folder.join("on").exists()) || pipe.has_clients() {
            needed = Instant::now();
        } else if needed.elapsed() > place.idle {
            return Ok(None);
        }
        wait = (wait * 2).min(Duration::from_secs(120));
    }
}

impl Desk {
    fn watching(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.watching.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn failed(&self, command: Command, e: &Error) {
        self.pipe.broadcast(&Event::Failed { command, reason: e.code().to_owned() });
    }

    async fn work(self, command: Command) {
        match self.answer(&command).await {
            Ok(event) => self.pipe.broadcast(&event),
            Err(e) => self.failed(command, &e),
        }
    }

    async fn answer(&self, command: &Command) -> Result<Event> {
        match command {
            Command::Share { clip, path } => self.node.share(clip, path).await?,
            Command::Watch(clip) => {
                let path = self.watch(clip).await?;
                return Ok(Event::Ready { clip: clip.clone(), path });
            }
            Command::Unshare(clip) => self.node.unshare(clip).await?,
            Command::Save { clip, to } => self.node.save(clip, to).await?,
            Command::ClearTemporary => self.node.clear_temporary()?,
            // `run` does these itself.
            Command::SetSharing(_)
            | Command::SetUploadLimit(_)
            | Command::SetTemporarySpace(_)
            | Command::StopWatching(_)
            | Command::Quit => {}
        }
        Ok(Event::Done(command.clone()))
    }

    async fn watch(&self, clip: &str) -> Result<PathBuf> {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut watching = self.watching();
            if watching.contains_key(clip) {
                return Err(Error::Refused("already_downloading".into()));
            }
            watching.insert(clip.to_owned(), stop.clone());
        }
        let mut told: Option<Instant> = None;
        let progress = |p: crate::Progress| {
            // Too many events, and the pipe would drop the window.
            if p.received == p.total || told.is_none_or(|t| t.elapsed() >= NEWS) {
                told = Some(Instant::now());
                let (received, total, indirect) = (p.received, p.total, p.indirect);
                self.pipe.broadcast(&Event::Progress { clip: clip.to_owned(), received, total, indirect });
            }
            true
        };
        let stopped = async {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        // Dropping the download is safe: what arrived stays in the file.
        let result = tokio::select! {
            result = self.node.watch(clip, progress) => result,
            () = stopped => Err(Error::Cancelled),
        };
        self.watching().remove(clip);
        result
    }
}
