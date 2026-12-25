//! People signed in to the test server, a relay and clips.
#![allow(dead_code)] // Each test file uses a part.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use clip_online::{Clip, Edit, NewClip, Online, Provider, Visibility};
use iroh::endpoint::{presets, Builder, RelayMode};
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, RelayMap};

/// What a browser does, for somebody already signed in to Discord.
pub fn browser(url: &str) -> std::io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let url = url.to_owned();
    std::thread::spawn(move || {
        let agent = ureq::Agent::config_builder().max_redirects(0).http_status_as_error(false).build().new_agent();
        // Many people from one address would meet the server's limits.
        let from = format!("10.0.0.{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let (mut next, mut cookie) = (url, String::new());
        for _ in 0..4 {
            let answer = agent.get(&next).header("cookie", &cookie).header("x-forwarded-for", &from).call().unwrap();
            if let Some(set) = answer.headers().get("set-cookie") {
                cookie = set.to_str().unwrap().split(';').next().unwrap().to_owned();
            }
            match answer.headers().get("location") {
                Some(to) => next = to.to_str().unwrap().to_owned(),
                None => assert_eq!(answer.status(), 200),
            }
        }
    });
    Ok(())
}

pub struct Person {
    pub name: String,
    /// Name of the entry where the session is kept.
    pub app: String,
    pub server: String,
    pub online: Arc<Online>,
}

pub fn person() -> Person {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let server = std::env::var("TEST_SERVER").expect("TEST_SERVER is missing: see the first lines of this file");
    // On Windows the entry outlives the test, and process numbers come back.
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let app = format!("clip-share test {n} {now}");
    let online = Online::open(&app, &server).unwrap();
    assert!(!online.signed_in());
    assert!(online.sign_in(Provider::Discord, "PC di prova", browser, &AtomicBool::new(false)).unwrap());
    let name = format!("p{n}_{}", online.me().unwrap().id[..8].to_owned());
    online.edit_me(&Edit { handle: Some(&name), ..Default::default() }).unwrap();
    Person { name, app, server, online: Arc::new(online) }
}

impl Drop for Person {
    fn drop(&mut self) {
        let online = self.online.clone();
        let _ = std::thread::spawn(move || online.sign_out()).join();
    }
}

pub async fn people<const N: usize>() -> [Person; N] {
    tokio::task::spawn_blocking(|| std::array::from_fn(|_| person())).await.unwrap()
}

/// Calls of `Online` wait for the network, so not on the threads of the runtime.
pub async fn ask<T: Send + 'static>(p: &Person, f: impl FnOnce(&Online) -> T + Send + 'static) -> T {
    let online = p.online.clone();
    tokio::task::spawn_blocking(move || f(&online)).await.unwrap()
}

pub async fn befriend(a: &Person, b: &Person) {
    let (an, bn) = (a.name.clone(), b.name.clone());
    assert!(!ask(a, move |o| o.befriend(&bn)).await.unwrap());
    assert!(ask(b, move |o| o.befriend(&an)).await.unwrap());
}

pub fn network(relays: &RelayMap) -> Builder {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(relays.clone()))
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
}

pub fn folder() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!("clip-share-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let folder = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// A file with the structure of our clips and `size` bytes of noise as video.
pub fn clip(size: usize) -> Vec<u8> {
    fn part(kind: &[u8; 4], body: &[&[u8]]) -> Vec<u8> {
        let body = body.concat();
        [&((body.len() + 8) as u32).to_be_bytes()[..], kind, &body].concat()
    }
    let one = [0, 0, 0, 0, 0, 0, 0, 1];
    let mvhd = [&[0; 12][..], &1000u32.to_be_bytes(), &30_000u32.to_be_bytes()].concat();
    let tkhd = [&[0; 76][..], &(1920u32 << 16).to_be_bytes(), &(1080u32 << 16).to_be_bytes()].concat();
    let dinf = part(b"dinf", &[&part(b"dref", &[&one, &part(b"url ", &[&[0, 0, 0, 1]])])]);
    let stbl = part(b"stbl", &[&part(b"stsd", &[&one, &part(b"avc1", &[&[0; 78]])])]);
    let mdia = part(b"mdia", &[&part(b"hdlr", &[&[0; 8], b"vide", &[0; 12]]), &part(b"minf", &[&dinf, &stbl])]);
    let moov = part(b"moov", &[&part(b"mvhd", &[&mvhd]), &part(b"trak", &[&part(b"tkhd", &[&tkhd]), &mdia])]);
    let mut noise = vec![0u8; size];
    let mut x = 1u64;
    for b in &mut noise {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *b = (x >> 33) as u8;
    }
    [part(b"ftyp", &[b"isom\0\0\x02\0"]), part(b"mdat", &[&noise]), moov].concat()
}

/// A card for the clip of `clip`, still without a video.
pub fn card(online: &Online, visibility: Visibility) -> Clip {
    let card = NewClip { title: "Ace", game: "Vespera", visibility, duration_ms: 30_000, width: 1920, height: 1080 };
    online.publish(&card).unwrap()
}
