//! Two PCs, the real social server and a relay, all on this computer.
//! `COMMAND="cd ../clip-share && cargo test" ../clip-server/test.sh`

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use clip_online::{Error, Online, Provider, Visibility};
use clip_share::{Node, Options};
use common::{ask, befriend, browser, card, clip, folder, network, people, Person};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMap, SecretKey};
use sha2::{Digest, Sha256};

async fn node(p: &Person, relays: &RelayMap) -> (Node, PathBuf) {
    let folder = folder();
    let options = Options { folder: folder.clone(), cache: 100 << 20, upload_limit: 0 };
    (Node::start_with(p.online.clone(), options, network(relays)).await.unwrap(), folder)
}

async fn share(p: &Person, node: &Node, folder: &Path, bytes: &[u8]) -> (String, PathBuf) {
    let path = folder.join("Vespera 1.mp4");
    std::fs::write(&path, bytes).unwrap();
    let id = ask(p, |o| card(o, Visibility::Friends)).await.id;
    node.share(&id, &path).await.unwrap();
    let find = id.clone();
    let shared = ask(p, move |o| o.clip(&find)).await.unwrap();
    assert!(shared.on_pc && shared.expires_at.is_none());
    (id, path)
}

fn refused<T>(result: Result<T, Error>) -> String {
    match result {
        Err(Error::Refused(code)) => code,
        Err(e) => format!("other: {e}"),
        Ok(_) => "accepted".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_friend_downloads_stops_and_goes_on() {
    let (relays, _, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let [anna, bruno, carla] = people().await;
    befriend(&anna, &bruno).await;
    let ((a, folder), (b, down), (c, _)) =
        (node(&anna, &relays).await, node(&bruno, &relays).await, node(&carla, &relays).await);
    a.set_sharing(true).await.unwrap();
    let bytes = clip(20 << 20);
    let (id, path) = share(&anna, &a, &folder, &bytes).await;

    // Stopped after a fifth: the rest starts from there.
    let stopped = b.watch(&id, |p| p.received < p.total / 5).await;
    assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
    let (mut first, mut direct) = (None, false);
    let copy = b
        .watch(&id, |p| {
            first.get_or_insert(p.received);
            direct |= !p.indirect;
            true
        })
        .await
        .unwrap();
    assert!(first.unwrap() >= 4 << 20, "{first:?}");
    assert!(std::fs::read(&copy).unwrap() == bytes);
    assert!(copy.starts_with(&down));

    assert!(direct, "the relay was used to the end");

    // Watched again: no download. Saved: never over another file.
    let again = b.watch(&id, |_| panic!("downloaded again")).await.unwrap();
    assert_eq!(again, copy);
    let kept = down.join("tenuta.mp4");
    b.save(&id, &kept).await.unwrap();
    assert!(b.save(&id, &kept).await.is_err());
    assert!(std::fs::read(&kept).unwrap() == bytes);

    assert_eq!(refused(c.watch(&id, |_| true).await), "not_found", "not a friend");

    // A changed file is not the clip that was shared.
    std::fs::remove_file(&copy).unwrap();
    std::fs::write(&path, b"my private diary").unwrap();
    assert_eq!(refused(b.watch(&id, |_| true).await), "owner_refused");
    a.set_sharing(false).await.unwrap();
    assert_eq!(refused(b.watch(&id, |_| true).await), "pc_is_off");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_decides_speed_and_pauses() {
    let (relays, _, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let [anna, bruno] = people().await;
    befriend(&anna, &bruno).await;
    let ((a, folder), (b, _)) = (node(&anna, &relays).await, node(&bruno, &relays).await);
    a.set_sharing(true).await.unwrap();
    let (id, _) = share(&anna, &a, &folder, &clip(4 << 20)).await;

    a.set_upload_limit(2 << 20);
    a.set_paused(true);
    assert_eq!(refused(b.watch(&id, |_| true).await), "owner_is_busy");
    a.set_paused(false);
    let start = Instant::now();
    let download = tokio::spawn({
        let (b, id) = (b.clone(), id.clone());
        async move { b.watch(&id, |_| true).await }
    });
    tokio::time::sleep(Duration::from_millis(700)).await;
    a.set_paused(true);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!download.is_finished() && a.sending() == [id.clone()]);
    assert_eq!(refused(b.watch(&id, |_| true).await), "already_downloading");
    a.set_paused(false);
    download.await.unwrap().unwrap();
    let took = start.elapsed().as_secs_f64();
    assert!((3.5..8.0).contains(&took), "{took}");
}

/// The window and `clip-share.exe` keep the session in the same place.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_session_does_not_erase_a_new_one() {
    let [anna] = people().await;
    tokio::task::spawn_blocking(move || {
        let open = || Online::open(&anna.app, &anna.server).unwrap();
        let window = open();
        assert!(window.signed_in());
        window.sign_in(Provider::Discord, "PC di prova", browser, &AtomicBool::new(false)).unwrap();
        anna.online.sign_out().unwrap();
        assert!(!anna.online.signed_in());
        open().me().unwrap();
        window.sign_out().unwrap();
        assert!(!open().signed_in());
    })
    .await
    .unwrap();
}

/// Speaks to a PC directly, as a changed app could.
async fn call(from: &Endpoint, to: EndpointAddr, request: &[u8]) -> Option<Vec<u8>> {
    let work = async {
        let connection = from.connect(to, b"clip-share/1").await.ok()?;
        let (mut out, mut answer) = connection.open_bi().await.ok()?;
        out.write_all(request).await.ok()?;
        out.finish().ok()?;
        answer.read_to_end(64 << 20).await.ok()
    };
    tokio::time::timeout(Duration::from_secs(25), work).await.ok()?
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_get_nothing() {
    let (relays, _, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let [anna, bruno] = people().await;
    befriend(&anna, &bruno).await;
    let (a, folder) = node(&anna, &relays).await;
    a.set_sharing(true).await.unwrap();
    let bytes = clip(100_000);
    let (id, _) = share(&anna, &a, &folder, &bytes).await;

    let mine = SecretKey::generate();
    let key = URL_SAFE_NO_PAD.encode(mine.public().as_bytes());
    let ticket = ask(&bruno, move |o| o.ticket(&id, &key)).await.unwrap();
    let to: [u8; 32] = URL_SAFE_NO_PAD.decode(&ticket.key).unwrap().try_into().unwrap();
    let to = EndpointAddr::new(PublicKey::from_bytes(&to).unwrap()).with_relay_url(ticket.address.parse().unwrap());
    let request = |ticket: &str, position: u64| [ticket.as_bytes(), &position.to_be_bytes()].concat();

    let thief = network(&relays).bind().await.unwrap();
    assert_eq!(call(&thief, to.clone(), &request(&ticket.ticket, 0)).await, Some(vec![0]), "stolen ticket");
    assert_eq!(call(&thief, to.clone(), &[0xff; 51]).await, Some(vec![0]), "noise");
    assert!(call(&thief, to.clone(), b"GET / HTTP/1.1\r\n\r\n").await.is_none_or(|a| a.is_empty()), "too short");

    let friend = network(&relays).secret_key(mine).bind().await.unwrap();
    assert_eq!(call(&friend, to.clone(), &request(&ticket.ticket, u64::MAX)).await, Some(vec![0]), "beyond the end");
    let good = call(&friend, to.clone(), &request(&ticket.ticket, 0)).await.unwrap();
    assert!(good[0] == 1 && good[1..] == bytes);
    a.set_sharing(false).await.unwrap();
    assert!(call(&friend, to, &request(&ticket.ticket, 0)).await.is_none(), "sharing is off");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dishonest_owner_cannot_deliver_something_else() {
    let (relays, relay_url, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let [bad, bruno] = people().await;
    befriend(&bad, &bruno).await;
    let (b, down) = node(&bruno, &relays).await;

    let secret = SecretKey::generate();
    let key = URL_SAFE_NO_PAD.encode(secret.public().as_bytes());
    let endpoint = network(&relays).secret_key(secret).alpns(vec![b"clip-share/1".to_vec()]).bind().await.unwrap();
    endpoint.online().await;
    {
        let (key, relay) = (key.clone(), relay_url.to_string());
        ask(&bad, move |o| o.register_pc(&key, &relay)).await.unwrap();
    }
    let promised = clip(50_000);
    let mut other = promised.clone();
    other[100] ^= 1;
    let program = [b"MZ".to_vec(), vec![0x90; 50_000]].concat();
    let longer = [promised.clone(), vec![0; 1 << 20]].concat();
    for (promise, sent, expected) in [
        (&promised, &other, "not_the_clip"),
        // The card itself tells the truth, but about a file that is not a clip.
        (&program, &program, "not_the_clip"),
        (&longer, &longer[..90_000].to_vec(), "other: no answer from the server: the other PC stopped"),
        (&other, &longer, "other: more data than announced"),
    ] {
        let (key, sha256, bytes) = (key.clone(), URL_SAFE_NO_PAD.encode(Sha256::digest(promise)), promise.len() as u64);
        let shared = ask(&bad, move |o| {
            let id = card(o, Visibility::Friends).id;
            o.offer(&id, &key, &sha256, bytes).map(|()| id)
        });
        let id = shared.await.unwrap();
        let (endpoint, sent) = (endpoint.clone(), sent.clone());
        tokio::spawn(async move {
            let connection = endpoint.accept().await.unwrap().await.unwrap();
            let (mut out, _from) = connection.accept_bi().await.unwrap();
            out.write_all(&[1]).await.unwrap();
            let _ = out.write_all(&sent).await;
            let _ = out.finish();
            connection.closed().await;
        });
        assert_eq!(refused(b.watch(&id, |_| true).await), expected);
        assert!(!down.join("temporary").join(format!("{id}.mp4")).exists());
    }
}
