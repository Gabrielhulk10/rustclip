//! `clip-upload` and watching the copy online, with a stand-in for `clip-export.exe`.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clip_online::upload::{run, Card, Job, Place, Progress};
use clip_online::{Cache, Error, Online, SharedClips, Visibility};
use clip_shared::Server;
use common::{ask, befriend, clip, folder, people};

/// Copies the source as it is, slowly, and writes how many times it was started.
fn exporter(folder: &Path) -> PathBuf {
    let program = folder.join("clip-export");
    let script = "#!/bin/sh
read job
field() { echo \"$job\" | sed \"s/.*\\\"$1\\\":\\\"\\([^\\\"]*\\)\\\".*/\\1/\"; }
echo x >> \"$(dirname \"$0\")/started\"
echo '{\"percent\":50}'
sleep 1
cp \"$(field source)\" \"$(field output)\"
echo '{\"done\":{\"path\":\"x\",\"bytes\":1,\"copied\":false}}'
";
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    program
}

fn place(folder: &Path) -> Place {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let engine = format!("copies-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    Place { exporter: exporter(folder), folder: folder.join("uploads"), data: folder.into(), engine }
}

fn job(source: PathBuf, card: Card) -> Job {
    let picture = std::env::var_os("TEST_PICTURE").map(PathBuf::from);
    Job { source, start_ms: 0, end_ms: None, card, account: "me".into(), picture, during_game: false }
}

fn new() -> Card {
    let (title, game) = ("Ace".into(), "Vespera".into());
    Card::New { title, game, visibility: Visibility::Link, duration_ms: 30_000, width: 1920, height: 1080 }
}

fn left(folder: &Path) -> usize {
    std::fs::read_dir(folder.join("uploads")).unwrap().count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_goes_online_and_a_friend_watches_it() {
    let [anna, bruno] = people().await;
    befriend(&anna, &bruno).await;
    let folder = folder();
    let source = folder.join("Vespera 1.mp4");
    let bytes = clip(3 << 20);
    std::fs::write(&source, &bytes).unwrap();

    let (place, cache) = (place(&folder), Cache::open(folder.join("temporary"), 100 << 20).unwrap());
    let from = folder.clone();
    let id = ask(&anna, move |o| {
        let seen = Mutex::new(Vec::new());
        let tell = |p| seen.lock().unwrap().push(p);
        let never = Arc::new(AtomicBool::new(false));
        let Progress::Done { clip, share_url } = run(o, &place, &job(source.clone(), new()), &never, &tell).unwrap()
        else {
            panic!("not done")
        };
        let noted = SharedClips::open(&from, "me").unwrap().all();
        assert!(noted.len() == 1 && noted[0].clip == clip && noted[0].path == source && noted[0].share_url == share_url);
        assert!(share_url.unwrap().ends_with(&format!("/c/{clip}")));
        let seen = seen.into_inner().unwrap();
        assert!(
            seen.contains(&Progress::Preparing(50)) && matches!(seen.last(), Some(Progress::Uploading(90..))),
            "{seen:?}"
        );
        assert_eq!(left(&from), 0);

        // Again: the same clip. A file that is not a clip changes nothing.
        let again = Card::Again { clip: clip.clone() };
        let done = run(o, &place, &job(source, again.clone()), &never, &|_| {}).unwrap();
        assert!(matches!(done, Progress::Done { clip: c, .. } if c == clip));
        let diary = from.join("diary.mp4");
        std::fs::write(&diary, "x".repeat(5000)).unwrap();
        for card in [again, new()] {
            let refused = run(o, &place, &job(diary.clone(), card), &never, &|_| {});
            assert!(matches!(&refused, Err(Error::Refused(code)) if code == "not_a_clip"), "{refused:?}");
        }
        assert_eq!(o.feed(None).unwrap().items.len(), 1, "a card without a video stayed");
        clip
    })
    .await;

    ask(&bruno, move |o| {
        let card = &o.feed(None).unwrap().items[0];
        assert!(card.id == id && card.expires_at.is_some() && card.has_thumbnail && !card.on_pc);
        let stopped = o.watch(&id, &cache, &mut |have, _| have < 1 << 20);
        assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
        assert_eq!(cache.used().unwrap(), 0);
        let copy = o.watch(&id, &cache, &mut |_, _| true).unwrap();
        assert!(std::fs::read(&copy).unwrap() == bytes);
        assert_eq!(o.watch(&id, &cache, &mut |_, _| panic!("downloaded again")).unwrap(), copy);
    })
    .await;
}

fn playing(server: &Server, game: Option<&str>) {
    let status = clip_core::Status { game: game.map(str::to_owned), ..Default::default() };
    server.broadcast(&clip_core::Event::Status(status));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_waits_for_the_end_of_the_game_and_can_be_cancelled() {
    let [anna] = people().await;
    let folder = folder();
    let source = folder.join("Vespera 1.mp4");
    std::fs::write(&source, clip(1 << 20)).unwrap();
    let (place, other) = (place(&folder), place(&folder));
    let started = {
        let folder = folder.clone();
        move || std::fs::read_to_string(folder.join("started")).unwrap_or_default().lines().count()
    };
    ask(&anna, move |o: &Online| {
        let (tx, heard) = channel();
        let engine = Server::start(&place.engine, move |r| drop(tx.send(r))).unwrap();
        let [never, stop, closed] = std::array::from_fn(|_| Arc::new(AtomicBool::new(false)));
        let (tx, seen) = channel();
        let tx = Mutex::new(tx);
        let tell = |p| drop(tx.lock().unwrap().send(p));
        let wait = |what: Progress| while seen.recv_timeout(Duration::from_secs(20)).unwrap() != what {};
        std::thread::scope(|threads| {
            let upload = threads.spawn(|| run(o, &place, &job(source.clone(), new()), &never, &tell));
            heard.recv_timeout(Duration::from_secs(5)).unwrap();
            playing(&engine, Some("Vespera"));
            wait(Progress::Waiting);
            std::thread::sleep(Duration::from_secs(2));
            assert_eq!(started(), 0, "it worked during the game");
            playing(&engine, None);
            wait(Progress::Preparing(50));
            // Another match begins half way.
            playing(&engine, Some("Vespera"));
            wait(Progress::Waiting);
            assert_eq!(left(&folder), 0);
            playing(&engine, None);
            assert!(matches!(upload.join().unwrap(), Ok(Progress::Done { .. })));
            assert_eq!(started(), 2);

            let upload = threads.spawn(|| run(o, &place, &job(source.clone(), new()), &stop, &tell));
            wait(Progress::Preparing(50));
            stop.store(true, Ordering::Relaxed);
            assert!(matches!(upload.join().unwrap(), Err(Error::Cancelled)));

            // Ciak closes: the upload does too. A bare socket, because the real server lives as long as its program.
            let socket = std::env::temp_dir().join(format!("{}.sock", other.engine));
            let ciak = UnixListener::bind(&socket).unwrap();
            let upload = threads.spawn(|| run(o, &other, &job(source.clone(), new()), &closed, &tell));
            let (window, _) = ciak.accept().unwrap();
            wait(Progress::Preparing(50));
            drop(window);
            assert!(matches!(upload.join().unwrap(), Err(Error::Cancelled)));
            std::fs::remove_file(socket).unwrap();
        });
        assert_eq!(left(&folder), 0);
        assert_eq!(o.feed(None).unwrap().items.len(), 1);
    })
    .await;
}
