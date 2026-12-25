//! Clips from PC to PC. The social server says who may download what (see its `share`
//! module); the video goes directly between the two PCs, encrypted. If they cannot
//! reach each other, a public relay passes the encrypted data without being able to
//! read it.

mod catalog;
mod download;
pub mod mp4;
mod pace;
pub mod program;
mod serve;

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use clip_online::{Cache, Error, Online, Result};
use iroh::endpoint::{presets, Builder};
use iroh::{Endpoint, SecretKey};
use sha2::{Digest, Sha256};

/// Version of the conversation between two PCs.
const PROTOCOL: &[u8] = b"clip-share/1";
/// Size of a ticket and of the position to start from.
const REQUEST: usize = 43 + 8;
/// With nothing arriving for this long, the other side is gone.
const SILENCE: Duration = Duration::from_secs(30);

pub struct Options {
    /// For the list of shared files and the temporary copies.
    pub folder: PathBuf,
    /// Room for the temporary copies, in bytes.
    pub cache: u64,
    /// Bytes a second for all friends together. Zero: no limit.
    pub upload_limit: u64,
}

pub(crate) struct Inner {
    online: Arc<Online>,
    endpoint: Endpoint,
    key: String,
    catalog: catalog::Catalog,
    cache: Cache,
    pace: pace::Pace,
    sharing: AtomicBool,
    /// The server knows where to find this PC.
    reachable: AtomicBool,
    /// One entry for each download by a friend.
    sending: Mutex<Vec<String>>,
    /// Clips being downloaded.
    receiving: Mutex<HashSet<String>>,
}

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub received: u64,
    pub total: u64,
    /// The two PCs could not reach each other, and the data goes through a relay.
    pub indirect: bool,
}

/// This PC, as friends see it. Needs a signed-in `Online`.
#[derive(Clone)]
pub struct Node(Arc<Inner>);

/// `Online` waits for the network, so it runs on a thread of its own.
pub(crate) async fn ask<T: Send + 'static>(
    online: &Arc<Online>,
    call: impl FnOnce(&Online) -> Result<T> + Send + 'static,
) -> Result<T> {
    let online = online.clone();
    blocking(move || call(&online)).await
}

pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| Error::Local(io::Error::other(e)))?
}

pub(crate) fn offline(e: impl std::fmt::Display) -> Error {
    Error::Offline(e.to_string())
}

/// SHA-256 and size of a file.
fn fingerprint(path: &Path) -> io::Result<(String, u64)> {
    let mut hash = Sha256::new();
    let bytes = io::copy(&mut std::fs::File::open(path)?, &mut hash)?;
    Ok((URL_SAFE_NO_PAD.encode(hash.finalize()), bytes))
}

/// The free public relays. The addresses are not published anywhere: only our server
/// gives the relay's one, and only to friends with a ticket.
pub fn public_network() -> Builder {
    Endpoint::builder(presets::N0).clear_address_lookup()
}

impl Node {
    /// Sharing starts turned off.
    pub async fn start(online: Arc<Online>, options: Options) -> Result<Self> {
        Self::start_with(online, options, public_network()).await
    }

    /// `start` with other relays. For the tests.
    pub async fn start_with(online: Arc<Online>, options: Options, builder: Builder) -> Result<Self> {
        let secret = ask(&online, |o| o.pc_secret(&o.me()?.id)).await?;
        let secret = SecretKey::from_bytes(&secret);
        let key = URL_SAFE_NO_PAD.encode(secret.public().as_bytes());
        let endpoint = builder.secret_key(secret).alpns(vec![PROTOCOL.to_vec()]).bind().await.map_err(offline)?;
        let inner = Arc::new(Inner {
            online,
            endpoint,
            key,
            catalog: catalog::Catalog::open(options.folder.join("shared.json"))?,
            cache: Cache::open(options.folder.join("temporary"), options.cache)?,
            pace: pace::Pace::new(options.upload_limit),
            sharing: AtomicBool::new(false),
            reachable: AtomicBool::new(false),
            sending: Mutex::default(),
            receiving: Mutex::default(),
        });
        tokio::spawn(serve::accept(inner.clone()));
        tokio::spawn(serve::stay_known(Arc::downgrade(&inner)));
        Ok(Self(inner))
    }

    /// Turns sharing on or off. When on, waits until friends can find this PC. If that
    /// fails sharing stays on, and it tries again every two minutes.
    pub async fn set_sharing(&self, on: bool) -> Result<()> {
        self.0.sharing.store(on, Ordering::Relaxed);
        if on {
            serve::register(&self.0).await.map(|_| ())
        } else {
            self.0.reachable.store(false, Ordering::Relaxed);
            ask(&self.0.online, |o| o.leave()).await
        }
    }

    pub fn is_sharing(&self) -> bool {
        self.0.sharing.load(Ordering::Relaxed)
    }

    /// Whether friends can find this PC now.
    pub fn is_reachable(&self) -> bool {
        self.is_sharing() && self.0.reachable.load(Ordering::Relaxed)
    }

    /// Stops sending for a while, for example during a game. Downloads in progress
    /// wait and then go on.
    pub fn set_paused(&self, paused: bool) {
        self.0.pace.set_paused(paused);
    }

    pub fn is_paused(&self) -> bool {
        self.0.pace.is_paused()
    }

    pub fn set_upload_limit(&self, bytes_per_second: u64) {
        self.0.pace.set_limit(bytes_per_second);
    }

    /// The clips friends are downloading from this PC, repeated if there are several.
    pub fn sending(&self) -> Vec<String> {
        self.0.sending.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_temporary_space(&self, bytes: u64) {
        self.0.cache.set_max(bytes);
    }

    /// Space taken by the temporary copies.
    pub fn temporary_bytes(&self) -> Result<u64> {
        Ok(self.0.cache.used()?)
    }

    /// Deletes the temporary copies, except those open or being downloaded.
    pub fn clear_temporary(&self) -> Result<()> {
        let busy = self.0.receiving.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Ok(self.0.cache.clear(&busy)?)
    }

    /// Lets friends download the original of `clip`, which already has its card. The file
    /// stays where it is: moving, changing or deleting it ends this.
    pub async fn share(&self, clip: &str, path: &Path) -> Result<()> {
        let path = path.canonicalize()?;
        let (inner, clip) = (self.0.clone(), clip.to_owned());
        blocking(move || {
            mp4::check(&mut std::fs::File::open(&path)?)?.ok_or(Error::Refused("not_a_clip".into()))?;
            let entry = catalog::Entry::new(&path)?;
            let (sha256, bytes) = fingerprint(&path)?;
            inner.online.offer(&clip, &inner.key, &sha256, bytes)?;
            Ok(inner.catalog.add(&clip, entry)?)
        })
        .await
    }

    /// The original stays on this PC again. The card is not touched.
    pub async fn unshare(&self, clip: &str) -> Result<()> {
        let (inner, clip) = (self.0.clone(), clip.to_owned());
        blocking(move || {
            inner.catalog.remove(&clip)?;
            inner.online.withdraw(&clip)
        })
        .await
    }

    /// A temporary copy of a friend's clip, downloaded now if it is not here already.
    /// `progress` returns false to stop. What arrived is kept, and the next call goes
    /// on from there.
    pub async fn watch(&self, clip: &str, progress: impl FnMut(Progress) -> bool + Send) -> Result<PathBuf> {
        download::watch(&self.0, clip, progress).await
    }

    /// Keeps a clip that was already watched, as `to`. Never replaces a file.
    pub async fn save(&self, clip: &str, to: &Path) -> Result<()> {
        let from = self.0.cache.find(clip).ok_or(Error::Refused("not_downloaded".into()))?;
        let to = to.to_owned();
        blocking(move || {
            let mut new = std::fs::File::create_new(&to)?;
            let copied = std::fs::File::open(from).and_then(|mut f| io::copy(&mut f, &mut new));
            if copied.is_err() {
                let _ = std::fs::remove_file(&to);
            }
            copied.map(|_| ()).map_err(Error::Local)
        })
        .await
    }

    pub async fn stop(self) {
        self.0.sharing.store(false, Ordering::Relaxed);
        // Offline or signed out: the server forgets this PC by itself in five minutes.
        let _ = ask(&self.0.online, |o| o.leave()).await;
        self.0.endpoint.close().await;
    }
}
