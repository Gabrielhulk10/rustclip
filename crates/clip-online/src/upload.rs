//! Sharing one clip, in a program of its own: `clip-upload.exe` gets one [`Job`], makes the
//! light copy with `clip-export.exe`, puts it online and ends. It goes on if the window is
//! closed, and while nobody shares nothing runs. During a game it stops and waits.
//!
//! Both sides write one JSON message per line, like `clip-export.exe`.

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clip_shared::{ExportJob, ExportProgress, ExportSize, PipeClient};
use serde::{Deserialize, Serialize};

use crate::{Error, NewClip, Online, Result, Shared, SharedClips, Visibility};

/// What the server accepts.
pub const MAX_BYTES: u64 = 20_000_000;
pub const MAX_MS: u64 = 3 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub source: PathBuf,
    /// The part to share, in milliseconds. `None` goes to the end. At most [`MAX_MS`].
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub card: Card,
    /// [`crate::Account::id`]. The clip is noted among its [`SharedClips`].
    pub account: String,
    /// Deleted at the end if it is in [`Place::folder`], unless the job was cancelled. JPEG up to 256 KB, 1280 pixels a side.
    pub picture: Option<PathBuf>,
    /// The player asked not to wait for the end of the game.
    pub during_game: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Card {
    New {
        title: String,
        game: String,
        visibility: Visibility,
        /// Of the part to share.
        duration_ms: u64,
        width: u32,
        height: u32,
    },
    /// "Condividi di nuovo": same link, likes and comments.
    Again { clip: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    /// For the end of the game.
    Waiting,
    /// Making the light copy.
    Preparing(u8),
    Uploading(u8),
    Done {
        clip: String,
        share_url: Option<String>,
    },
    /// [`Error::code`], or `export` if the copy could not be made.
    Failed {
        reason: String,
    },
}

/// A running upload. Dropping it does not stop it.
pub struct Upload {
    input: ChildStdin,
}

impl Upload {
    /// `Failed` with `cancelled` follows, unless it had already finished.
    pub fn cancel(&mut self) {
        let _ = self.input.write_all(b"cancel\n");
    }
}

/// `CREATE_NO_WINDOW`, and after the game in line for the processor.
fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    command
}

/// Starts `clip-upload.exe` for the clips of `server`. `on_progress` runs on another thread; `None` means that it ended.
pub fn start(
    program: &Path,
    server: &str,
    job: &Job,
    on_progress: impl Fn(Option<Progress>) + Send + 'static,
) -> io::Result<Upload> {
    start_with(Command::new(program).arg(server), job, on_progress)
}

fn start_with(
    command: &mut Command,
    job: &Job,
    on_progress: impl Fn(Option<Progress>) + Send + 'static,
) -> io::Result<Upload> {
    let mut child = quiet(command).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(io::Error::other("no pipes"));
    };
    writeln!(input, "{}", serde_json::to_string(job)?)?;
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(io::Result::ok) {
            // Lines this version does not know are skipped.
            if let Ok(progress) = serde_json::from_str(&line) {
                on_progress(Some(progress));
            }
        }
        let _ = child.wait();
        on_progress(None);
    });
    Ok(Upload { input })
}

/// Where the program works.
pub struct Place {
    pub exporter: PathBuf,
    /// For the light copy, until it is online.
    pub folder: PathBuf,
    /// The app's folder, with the [`SharedClips`].
    pub data: PathBuf,
    /// Name of the engine's pipe.
    pub engine: String,
}

struct Work<'a> {
    online: &'a Online,
    place: &'a Place,
    job: &'a Job,
    cancelled: &'a Arc<AtomicBool>,
    playing: Arc<AtomicBool>,
    tell: &'a (dyn Fn(Progress) + Sync),
}

/// Why a step ended early.
enum Stop {
    /// A game started: the step begins again after it.
    Game,
    Failed(Error),
}

impl<T: Into<Error>> std::convert::From<T> for Stop {
    fn from(e: T) -> Self {
        Self::Failed(e.into())
    }
}

/// Does the whole job. The caller reports the result.
pub fn run(
    online: &Online,
    place: &Place,
    job: &Job,
    cancelled: &Arc<AtomicBool>,
    tell: &(dyn Fn(Progress) + Sync),
) -> Result<Progress> {
    if !online.signed_in() {
        return Err(Error::SignedOut);
    }
    let playing = Arc::new(AtomicBool::new(false));
    // Alive to the end: it tells when a game starts.
    let _engine = follow_engine(&place.engine, playing.clone(), cancelled.clone(), job.during_game);
    std::fs::create_dir_all(&place.folder)?;
    let light = place.folder.join(format!("{}.mp4", std::process::id()));
    let work = Work { online, place, job, cancelled, playing, tell };
    let done = work.run(&light);
    let _ = std::fs::remove_file(&light);
    // Cancelled: the window may start it again.
    let again = matches!(done, Err(Error::Cancelled));
    if let Some(picture) = job.picture.as_ref().filter(|p| !again && p.parent() == Some(&place.folder)) {
        let _ = std::fs::remove_file(picture);
    }
    done
}

/// Without an engine nothing says that a game is running, and the upload goes on. When the engine closes, so does the
/// upload: "Esci" closes all of Ciak, and an installer has to replace this program too. Letting go of the client at the
/// end sets `cancelled` as well.
fn follow_engine(
    name: &str,
    playing: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    during_game: bool,
) -> Option<PipeClient<clip_core::Command, clip_core::Event>> {
    let (tx, first) = std::sync::mpsc::channel();
    let on_event = move |event| {
        let now = match event {
            Some(clip_core::Event::Status(s)) => s.game.is_some() && !during_game,
            None => {
                cancelled.store(true, Ordering::Relaxed);
                false
            }
            Some(_) => return,
        };
        playing.store(now, Ordering::Relaxed);
        let _ = tx.send(());
    };
    let engine = PipeClient::connect(name, on_event).ok()?;
    // Without this the engine would take us for the window.
    engine.send(&clip_core::Command::Listen).ok()?;
    let _ = first.recv_timeout(Duration::from_secs(5));
    Some(engine)
}

impl Work<'_> {
    fn run(&self, light: &Path) -> Result<Progress> {
        self.outside_games(|| {
            // A piece left by an interrupted try.
            let _ = std::fs::remove_file(light);
            self.make_copy(light)
        })?;
        self.outside_games(|| Ok(self.online.wake()?))?;
        let (clip, new) = match &self.job.card {
            Card::Again { clip } => (clip.clone(), false),
            Card::New { title, game, visibility, duration_ms, width, height } => {
                let card = NewClip {
                    title,
                    game,
                    visibility: *visibility,
                    duration_ms: *duration_ms,
                    width: *width,
                    height: *height,
                };
                (self.online.publish(&card)?.id, true)
            }
        };
        let sent = self.outside_games(|| self.send(&clip, light));
        if sent.is_err() && new {
            // If this fails too, the server removes the card within a day.
            let _ = self.online.delete_clip(&clip);
        }
        let sent = sent?;
        // A clip without its picture is better than no clip.
        if let Some(picture) = self.job.picture.as_ref().and_then(|p| std::fs::read(p).ok()) {
            let _ = self.online.set_picture(&clip, &picture);
        }
        if let Some(list) = SharedClips::open(&self.place.data, &self.job.account) {
            // It is online all the same: the window finds it again among the person's clips.
            let _ = list.put(&Shared::new(&self.job.source, &sent));
        }
        Ok(Progress::Done { clip, share_url: sent.share_url })
    }

    /// Runs a step while no game is on, from the beginning each time.
    fn outside_games<T>(&self, step: impl Fn() -> std::result::Result<T, Stop>) -> Result<T> {
        loop {
            if self.playing.load(Ordering::Relaxed) {
                (self.tell)(Progress::Waiting);
            }
            while self.playing.load(Ordering::Relaxed) {
                self.check()?;
                std::thread::sleep(Duration::from_millis(500));
            }
            self.check()?;
            match step() {
                Ok(done) => return Ok(done),
                Err(Stop::Game) => {}
                Err(Stop::Failed(e)) => return Err(e),
            }
        }
    }

    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    fn interrupted(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || self.playing.load(Ordering::Relaxed)
    }

    fn make_copy(&self, light: &Path) -> std::result::Result<(), Stop> {
        let job = ExportJob {
            source: self.job.source.clone(),
            start_ms: self.job.start_ms,
            end_ms: self.job.end_ms,
            size: ExportSize::MaxBytes(MAX_BYTES),
            volumes: Vec::new(),
            output: light.to_owned(),
            copy: false,
        };
        let mut command = Command::new(&self.place.exporter);
        let mut child =
            quiet(&mut command).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let result = self.follow_export(&mut child, &job);
        // Already ended, or no longer wanted.
        let _ = child.kill();
        let _ = child.wait();
        result
    }

    fn follow_export(&self, child: &mut Child, job: &ExportJob) -> std::result::Result<(), Stop> {
        let failed = || Stop::Failed(Error::Refused("export".into()));
        let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else { return Err(failed()) };
        writeln!(input, "{}", serde_json::to_string(job).map_err(io::Error::from)?)?;
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(io::Result::ok) {
                let _ = tx.send(line);
            }
        });
        loop {
            if self.interrupted() {
                self.check()?;
                return Err(Stop::Game);
            }
            use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
            match lines.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => match serde_json::from_str(&line) {
                    Ok(ExportProgress::Percent(p)) => (self.tell)(Progress::Preparing(p)),
                    Ok(ExportProgress::Done { .. }) => return Ok(()),
                    Ok(ExportProgress::Failed { .. }) => return Err(failed()),
                    Err(_) => {}
                },
                Err(Timeout) => {}
                Err(Disconnected) => return Err(failed()),
            }
        }
    }

    fn send(&self, clip: &str, light: &Path) -> std::result::Result<crate::Clip, Stop> {
        let mut last = None;
        let sent = self.online.send_copy(clip, light, &mut |sent, total| {
            let percent = (sent * 100 / total.max(1)) as u8;
            if last != Some(percent) {
                last = Some(percent);
                (self.tell)(Progress::Uploading(percent));
            }
            !self.interrupted()
        });
        match sent {
            Err(Error::Cancelled) if !self.cancelled.load(Ordering::Relaxed) => Err(Stop::Game),
            other => Ok(other?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_come_back() {
        let job = Job {
            source: "C:/Video/è.mp4".into(),
            start_ms: 5,
            end_ms: None,
            card: Card::Again { clip: "x".into() },
            account: "me".into(),
            picture: None,
            during_game: false,
        };
        assert_eq!(serde_json::from_str::<Job>(&serde_json::to_string(&job).unwrap()).unwrap(), job);
        let done = Progress::Done { clip: "x".into(), share_url: None };
        assert_eq!(serde_json::from_str::<Progress>(&serde_json::to_string(&done).unwrap()).unwrap(), done);
    }
}
