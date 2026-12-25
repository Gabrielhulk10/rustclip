//! `clip-share.exe` as the window sees it: only the pipe, and files.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use clip_online::sharing::{Command, Event, State};
use clip_online::Visibility;
use clip_share::program::{self, Place};
use clip_shared::{PipeClient, Received, Server};
use common::{befriend, card, clip, folder, network, people, Person};
use iroh::RelayMap;
use tokio::task::JoinHandle;

struct Window {
    pipe: PipeClient<Command, Event>,
    events: Receiver<Option<Event>>,
}

impl Window {
    fn open(name: &str) -> Self {
        for _ in 0..100 {
            let (tx, events) = channel();
            if let Ok(pipe) = PipeClient::connect(name, move |e| drop(tx.send(e))) {
                return Self { pipe, events };
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the program does not answer");
    }

    fn send(&self, command: Command) {
        self.pipe.send(&command).unwrap();
    }

    fn wait<T>(&self, what: &str, pick: impl Fn(Event) -> Option<T>) -> T {
        loop {
            let event = self.events.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("no {what}"));
            let event = event.unwrap_or_else(|| panic!("closed before {what}"));
            if let Some(found) = pick(event) {
                return found;
            }
        }
    }

    fn state(&self, what: &str, good: impl Fn(&State) -> bool) -> State {
        self.wait(what, |e| if let Event::State(s) = e { Some(s).filter(&good) } else { None })
    }

    fn ready(&self) -> PathBuf {
        self.wait("ready", |e| if let Event::Ready { path, .. } = e { Some(path) } else { None })
    }

    fn done(&self, command: Command) {
        self.send(command.clone());
        self.wait("done", |e| match e {
            Event::Done(c) => (c == command).then_some(()),
            Event::Failed { command, reason } => panic!("{command:?}: {reason}"),
            _ => None,
        });
    }

    fn failed(&self) -> String {
        self.wait("failure", |e| if let Event::Failed { reason, .. } = e { Some(reason) } else { None })
    }
}

fn engine(p: &Person) -> String {
    format!("engine-{}", p.name)
}

/// Returns the name of its pipe. A new one each time: a pipe closes only with the process.
fn start(p: &Person, folder: &Path, relays: &RelayMap) -> (String, JoinHandle<clip_online::Result<()>>) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let pipe = format!("clip-share-{}-{}", p.name, NEXT.fetch_add(1, Ordering::Relaxed));
    let relays = relays.clone();
    let place = Place {
        folder: folder.to_owned(),
        pipe: pipe.clone(),
        engine: engine(p),
        network: Box::new(move || network(&relays)),
        idle: Duration::from_secs(1),
    };
    (pipe, tokio::spawn(program::run(p.online.clone(), place)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_window_shares_and_watches() {
    let (relays, _, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let [anna, bruno] = people().await;
    befriend(&anna, &bruno).await;
    let (af, bf) = (folder(), folder());
    let ((an, a_runs), (bn, b_runs)) = (start(&anna, &af, &relays), start(&bruno, &bf, &relays));
    let file = af.join("Vespera 1.mp4");
    let bytes = clip(6 << 20);
    std::fs::write(&file, &bytes).unwrap();

    let (af2, online) = (af.clone(), anna.online.clone());
    let (id, b) = tokio::task::spawn_blocking(move || {
        let (a, b) = (Window::open(&an), Window::open(&bn));
        assert!(!a.state("first state", |_| true).sharing, "sharing starts off");
        a.send(Command::SetSharing(true));
        a.state("reachable", |s| s.sharing && s.reachable);
        assert!(af2.join("on").exists());
        let id = card(&online, Visibility::Friends).id;
        a.done(Command::Share { clip: id.clone(), path: file });

        // Slow enough to stop it half way.
        a.send(Command::SetUploadLimit(1 << 20));
        a.state("limit", |s| s.upload_limit == 1 << 20);
        let received = |least: u64| {
            move |e| match e {
                Event::Progress { received, total, .. } if received >= least => Some((received, total)),
                _ => None,
            }
        };
        b.send(Command::Watch(id.clone()));
        let (before, total) = b.wait("progress", received(1 << 20));
        assert_eq!(total, bytes.len() as u64);
        a.state("sending", |s| s.sending == [id.clone()]);
        b.send(Command::Watch(id.clone()));
        assert_eq!(b.failed(), "already_downloading");
        b.send(Command::StopWatching(id.clone()));
        assert_eq!(b.failed(), "cancelled");
        a.state("nobody", |s| s.sending.is_empty());

        a.send(Command::SetUploadLimit(0));
        a.state("no limit", |s| s.upload_limit == 0);
        b.send(Command::Watch(id.clone()));
        assert!(b.wait("progress again", received(0)).0 >= before, "started over");
        let copy = b.ready();
        assert!(std::fs::read(&copy).unwrap() == bytes);
        let kept = bf.join("tenuta.mp4");
        b.done(Command::Save { clip: id.clone(), to: kept.clone() });
        assert!(std::fs::read(&kept).unwrap() == bytes);
        b.send(Command::Save { clip: id.clone(), to: kept });
        assert_eq!(b.failed(), "file", "never over another file");
        b.done(Command::ClearTemporary);
        assert!(!copy.exists());
        a.send(Command::Quit);
        (id, b)
    })
    .await
    .unwrap();
    a_runs.await.unwrap().unwrap();

    // After a restart the choices are still there, and the clip too.
    let (tx, heard) = channel();
    let engine = Server::start(&engine(&anna), move |r| drop(tx.send(r))).unwrap();
    let game = move |name: Option<&str>| {
        let status = clip_core::Status { game: name.map(str::to_owned), ..Default::default() };
        engine.broadcast(&clip_core::Event::Status(status));
    };
    let (an, a_runs) = start(&anna, &af, &relays);
    tokio::task::spawn_blocking(move || {
        let a = Window::open(&an);
        a.state("reachable again", |s| s.sharing && s.reachable && s.upload_limit == 0);
        while heard.recv_timeout(Duration::from_secs(20)).unwrap() != Received::Command(1, clip_core::Command::Listen) {
        }
        game(Some("Vespera"));
        a.state("paused", |s| s.paused);
        b.send(Command::Watch(id.clone()));
        assert_eq!(b.failed(), "owner_is_busy");
        game(None);
        a.state("not paused", |s| !s.paused);
        b.send(Command::Watch(id.clone()));
        b.ready();
        b.done(Command::ClearTemporary);
        a.done(Command::Unshare(id.clone()));
        b.send(Command::Watch(id));
        assert_eq!(b.failed(), "pc_is_off", "no longer offered");
        // With the window closed: this one goes on for the friends, that one has nothing to do.
        drop((a, b));
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(15), b_runs).await.expect("still running").unwrap().unwrap();
    assert!(!a_runs.is_finished());
    a_runs.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_of_the_session_closes_it() {
    let (relays, _, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let [anna] = people().await;
    let folder = folder();
    let (name, runs) = start(&anna, &folder, &relays);
    let online = anna.online.clone();
    tokio::task::spawn_blocking(move || {
        let window = Window::open(&name);
        window.state("first state", |_| true);
        online.sign_out().unwrap();
        window.wait("signed out", |e| (e == Event::SignedOut).then_some(()));
    })
    .await
    .unwrap();
    runs.await.unwrap().unwrap();

    // Started without a session, it says so and closes.
    let (name, runs) = start(&anna, &folder, &relays);
    tokio::task::spawn_blocking(move || {
        Window::open(&name).wait("signed out", |e| (e == Event::SignedOut).then_some(()))
    })
    .await
    .unwrap();
    runs.await.unwrap().unwrap();
}
