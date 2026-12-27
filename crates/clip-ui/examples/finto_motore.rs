//! A stand-in for the engine, to try the window with real files and the real pipe.
//!
//! `finto_motore <folder> <picture>...` fills `<folder>\Ciak\library.db` with one clip per picture, then answers the
//! window and prints what it receives. Without pictures it uses the library that is already there.
//! With `CHIEDI=1` it also asks for the permission for the automatic clips of Counter-Strike 2.
//! With `GIOCO=<name>` it says that this game is running, so uploads wait.
//! It ends after the number of seconds in `SECONDI` (60).
//! Start both programs with LOCALAPPDATA set to `<folder>`, so that the real settings and library stay out of it.

use std::path::Path;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use clip_core::{Command, Event, OpenTarget, SaveOrigin, Status};
use clip_shared::{paths, Library, NewClip, Received, Server, APP_NAME};

fn add(library: &Library, path: &Path, game: &str, seconds: u64) {
    let clip = NewClip {
        path: path.to_path_buf(),
        game: game.into(),
        duration: Duration::from_secs(seconds),
        width: 1920,
        height: 1080,
        fps: 60,
        origin: SaveOrigin::Hotkey,
    };
    library.add(&clip).expect("clip not added");
}

fn main() {
    let mut args = std::env::args().skip(1);
    let folder = args.next().expect("folder missing");
    assert!(paths::data_dir().starts_with(&folder), "set LOCALAPPDATA to {folder}");
    let library = Library::open(&paths::library_file()).expect("library");
    let mut pictures: Vec<_> = args.collect();
    let last = pictures.pop().unwrap_or_default();
    for (i, p) in pictures.iter().enumerate() {
        add(&library, Path::new(p), ["Vespera 9", "Silo Zero"][i % 2], 20 + 10 * i as u64);
    }
    let (tx, rx) = channel();
    let server = Server::start(APP_NAME, move |r| drop(tx.send(r))).expect("pipe");
    let mut status = Status { replay_on: true, game: std::env::var("GIOCO").ok(), ..Status::default() };
    let seconds = std::env::var("SECONDI").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    let end = Instant::now() + Duration::from_secs(seconds);
    println!("pronto");
    while let Ok(received) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        println!("{received:?}");
        let Received::Command(_, command) = received else { continue };
        match command {
            Command::Listen => server.broadcast(&Event::Status(status.clone())),
            Command::GetStatus => {
                server.broadcast(&Event::Status(status.clone()));
                if std::env::var_os("CHIEDI").is_some() {
                    server.broadcast(&Event::AutoClipsSetup { id: "cs2".into(), name: "Counter-Strike 2".into() });
                }
            }
            Command::SetReplay(on) => {
                status.replay_on = on;
                server.broadcast(&Event::Status(status.clone()));
            }
            Command::SaveReplay { origin } => {
                // The first save works, the next ones find the same file and fail.
                if library.clips().expect("clips").iter().any(|c| c.path == Path::new(&last)) {
                    server.broadcast(&Event::SaveFailed { reason: "disk full".into() });
                } else {
                    add(&library, Path::new(&last), "Deriva Nord", 60);
                    server.broadcast(&Event::ClipSaved { path: last.clone().into(), origin });
                }
            }
            Command::CopyClip(path) => {
                server.broadcast(&Event::Copying);
                server.broadcast(&Event::ClipCopied { path });
            }
            Command::ReloadConfig if !last.is_empty() => server.broadcast(&Event::Show(OpenTarget::Clip(last.clone().into()))),
            _ => {}
        }
    }
}
