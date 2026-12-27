//! Against a small server on this computer.

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD, Engine};
use clip_update::{sign, Description, Found, Updates};
use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};

const SETUP: &[u8] = b"a new installer";

struct Site {
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
    updates: Updates,
}

fn key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

impl Site {
    fn new(name: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let files = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (f, a) = (files.clone(), asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap().split(' ').nth(1).unwrap().to_owned();
                lines.find(|l| l.is_empty());
                a.lock().unwrap().push(path.clone());
                let (status, body) = match f.lock().unwrap().get(&path) {
                    Some(body) => ("200 OK", body.clone()),
                    None => ("404 Not Found", Vec::new()),
                };
                let head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body)).unwrap();
            }
        });
        let dir = std::env::temp_dir().join(format!("ciak-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let public = STANDARD.encode(key(1).verifying_key().as_bytes());
        Self { files, asked, updates: Updates { address, key: public, this_version: "0.1.9".into(), dir } }
    }

    fn put(&self, path: &str, body: &[u8]) {
        self.files.lock().unwrap().insert(path.into(), body.into());
    }

    fn publish(&self, version: &str, by: &SigningKey) {
        let sha256 = Sha256::digest(SETUP).iter().map(|b| format!("{b:02x}")).collect();
        let (file, bytes) = (format!("Setup-{version}.exe"), SETUP.len() as u64);
        self.put(&format!("/download/v{version}/{file}"), SETUP);
        let description = Description { version: version.into(), file, bytes, sha256 };
        self.put("/latest/download/update.txt", sign(&description, by).as_bytes());
    }

    fn setup(&self) -> PathBuf {
        self.updates.dir.join("setup.exe")
    }

    /// Whether the installer was started.
    fn installs(&self) -> bool {
        let started = Cell::new(false);
        let result = self.updates.install(|path| {
            assert_eq!(std::fs::read(path)?, SETUP);
            started.set(true);
            Ok(())
        });
        assert_eq!(result.is_ok(), started.get());
        started.get()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.updates.dir);
    }
}

#[test]
fn a_new_version_is_downloaded_once_and_installed() {
    let s = Site::new("new");
    assert_eq!(s.updates.check(), Ok(Found::Nothing), "nothing published yet");
    assert!(!s.installs());
    s.publish("0.1.10", &key(1));
    assert_eq!(s.updates.check(), Ok(Found::Ready));
    assert_eq!(s.updates.check(), Ok(Found::Ready));
    let downloads = s.asked.lock().unwrap().iter().filter(|p| p.ends_with(".exe")).count();
    assert_eq!(downloads, 1);
    assert!(s.installs());
}

#[test]
fn an_old_or_equal_version_is_left_alone() {
    let mut s = Site::new("old");
    for version in ["0.1.9", "0.1.8", "0.0.99"] {
        s.publish(version, &key(1));
        assert_eq!(s.updates.check(), Ok(Found::Nothing), "{version}");
    }
    // The version that waits was installed in the meantime, for example by hand.
    s.publish("0.2.0", &key(1));
    assert_eq!(s.updates.check(), Ok(Found::Ready));
    s.updates.this_version = "0.2.0".into();
    assert!(!s.installs());
    assert!(!s.updates.dir.exists());
}

#[test]
fn what_we_did_not_sign_never_runs() {
    let s = Site::new("forged");
    s.publish("0.2.0", &key(2));
    assert!(s.updates.check().is_err());
    assert!(!s.installs());

    s.publish("0.2.0", &key(1));
    for other in [&b"another program"[..], b"a new install", b"a new installer and more"] {
        s.put("/download/v0.2.0/Setup-0.2.0.exe", other);
        assert!(s.updates.check().is_err());
        assert!(!s.installs() && !s.setup().exists());
    }

    s.publish("0.2.0", &key(1));
    assert_eq!(s.updates.check(), Ok(Found::Ready));
    std::fs::write(s.setup(), "another program").unwrap();
    assert!(!s.installs(), "changed on this PC after the download");
}

#[test]
fn a_version_that_cannot_be_installed_is_given_up_until_the_next() {
    let s = Site::new("tries");
    s.publish("0.2.0", &key(1));
    for _ in 0..3 {
        assert_eq!(s.updates.check(), Ok(Found::Ready));
        assert!(s.installs());
    }
    assert_eq!(s.updates.check(), Ok(Found::Nothing));
    assert!(!s.installs());
    s.publish("0.2.1", &key(1));
    assert_eq!(s.updates.check(), Ok(Found::Ready));
    assert!(s.installs());
}

#[test]
fn without_a_key_nobody_is_asked() {
    let mut s = Site::new("no-key");
    s.updates.key = "\n".into();
    assert_eq!(s.updates.check(), Ok(Found::Nothing));
    assert!(s.asked.lock().unwrap().is_empty());
}
