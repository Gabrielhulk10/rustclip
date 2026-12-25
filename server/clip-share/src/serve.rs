//! The owner's side: being found, and sending clips to whoever has a good ticket.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use clip_online::{Error, Registered, Result};
use iroh::endpoint::{Connection, Incoming, SendStream};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::{ask, offline, Inner, PROTOCOL, REQUEST, SILENCE};

/// Calls being answered at the same time, good or bad.
const MAX_CALLS: usize = 16;
/// Downloads at the same time towards one PC.
const MAX_EACH: usize = 2;
const PIECE: usize = 64 * 1024;

/// First byte of the answer.
pub const YES: u8 = 1;
pub const NO: u8 = 0;
/// A good ticket, but sending is paused.
pub const LATER: u8 = 2;

/// Tells the server where this PC can be found.
pub async fn register(inner: &Arc<Inner>) -> Result<Registered> {
    let known = announce(inner).await;
    inner.reachable.store(known.is_ok(), Ordering::Relaxed);
    known
}

async fn announce(inner: &Arc<Inner>) -> Result<Registered> {
    timeout(Duration::from_secs(30), inner.endpoint.online()).await.map_err(|_| offline("no relay"))?;
    let address = inner.endpoint.addr().relay_urls().next().cloned().ok_or_else(|| offline("no relay"))?;
    let key = inner.key.clone();
    ask(&inner.online, move |o| o.register_pc(&key, address.as_str())).await
}

/// Keeps this PC known while sharing is on. Ends with the node.
pub async fn stay_known(inner: Weak<Inner>) {
    let mut known: Option<Registered> = None;
    let mut wait = Duration::from_secs(120);
    loop {
        tokio::time::sleep(wait).await;
        let Some(inner) = inner.upgrade() else { return };
        if inner.endpoint.is_closed() {
            return;
        }
        if !inner.sharing.load(Ordering::Relaxed) {
            known = None;
            continue;
        }
        if let Some(Registered { pass, .. }) = known.clone() {
            let key = inner.key.clone();
            match ask(&inner.online, move |o| o.still_on(&key, &pass)).await {
                Ok(()) => {
                    inner.reachable.store(true, Ordering::Relaxed);
                    continue;
                }
                Err(Error::Refused(_)) => {}
                Err(_) => {
                    inner.reachable.store(false, Ordering::Relaxed);
                    continue;
                }
            }
        }
        // First time, a new hour, or the server restarted and forgot.
        known = register(&inner).await.ok();
        wait = Duration::from_secs(known.as_ref().map_or(120, |k| k.again_in.clamp(30, 240)));
    }
}

/// Downloads in progress for each PC.
#[derive(Default)]
struct Busy(Mutex<HashMap<String, usize>>);

struct Place<'a>(&'a Busy, String);

impl Busy {
    fn enter(&self, key: &str) -> Option<Place<'_>> {
        let mut busy = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let count = busy.entry(key.to_owned()).or_default();
        if *count >= MAX_EACH {
            return None;
        }
        *count += 1;
        Some(Place(self, key.to_owned()))
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut busy = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = busy.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                busy.remove(&self.1);
            }
        }
    }
}

/// A download in the list the owner sees.
struct Shown<'a>(&'a Inner, String);

impl<'a> Shown<'a> {
    fn new(inner: &'a Inner, clip: String) -> Self {
        inner.sending.lock().unwrap_or_else(|e| e.into_inner()).push(clip.clone());
        Self(inner, clip)
    }
}

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        let mut all = self.0.sending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = all.iter().position(|c| *c == self.1) {
            all.swap_remove(i);
        }
    }
}

pub async fn accept(inner: Arc<Inner>) {
    let calls = Arc::new(Semaphore::new(MAX_CALLS));
    let busy = Arc::new(Busy::default());
    while let Some(incoming) = inner.endpoint.accept().await {
        let place = calls.clone().try_acquire_owned();
        let (Ok(place), true) = (place, inner.sharing.load(Ordering::Relaxed)) else {
            incoming.refuse();
            continue;
        };
        let (inner, busy) = (inner.clone(), busy.clone());
        tokio::spawn(async move {
            let _place = place;
            // Whatever goes wrong concerns this caller only.
            let _ = answer(&inner, &busy, incoming).await;
        });
    }
}

async fn answer(inner: &Inner, busy: &Busy, incoming: Incoming) -> Result<()> {
    let quick = Duration::from_secs(15);
    let connection = timeout(quick, incoming).await.map_err(offline)?.map_err(offline)?;
    if connection.alpn() != PROTOCOL {
        return Ok(());
    }
    send(inner, busy, &connection).await
}

async fn refuse(connection: &Connection, mut out: SendStream, answer: u8) -> Result<()> {
    out.write_all(&[answer]).await.map_err(offline)?;
    out.finish().map_err(offline)?;
    let _ = timeout(Duration::from_secs(15), connection.closed()).await;
    Ok(())
}

async fn send(inner: &Inner, busy: &Busy, connection: &Connection) -> Result<()> {
    let quick = Duration::from_secs(15);
    // The encrypted connection proves which PC this is: nobody can use a friend's ticket.
    let caller = URL_SAFE_NO_PAD.encode(connection.remote_id().as_bytes());
    let (mut out, mut from) = timeout(quick, connection.accept_bi()).await.map_err(offline)?.map_err(offline)?;
    let mut request = [0u8; REQUEST];
    timeout(quick, from.read_exact(&mut request)).await.map_err(offline)?.map_err(offline)?;
    let (ticket, position) = request.split_at(43);
    let position = u64::from_be_bytes(position.try_into().map_err(offline)?);

    let place = busy.enter(&caller);
    let clip = match (&place, std::str::from_utf8(ticket)) {
        (Some(_), Ok(ticket)) => {
            let ticket = ticket.to_owned();
            ask(&inner.online, move |o| o.redeem(&ticket, &caller)).await.ok()
        }
        _ => None,
    };
    // One and the same answer for every refusal.
    let Some((entry, clip)) = clip.and_then(|c| Some((inner.catalog.find(&c)?, c))).filter(|(e, _)| position < e.bytes)
    else {
        return refuse(connection, out, NO).await;
    };
    if inner.pace.is_paused() {
        return refuse(connection, out, LATER).await;
    }

    let _shown = Shown::new(inner, clip);
    let mut file = tokio::fs::File::open(&entry.path).await?;
    file.seek(std::io::SeekFrom::Start(position)).await?;
    out.write_all(&[YES]).await.map_err(offline)?;
    let (mut left, mut piece) = (entry.bytes - position, vec![0u8; PIECE]);
    while left > 0 {
        let n = file.read(&mut piece[..left.min(PIECE as u64) as usize]).await?;
        if n == 0 || !inner.sharing.load(Ordering::Relaxed) {
            break;
        }
        tokio::select! {
            () = inner.pace.wait(n) => {}
            // While paused, do not hold a place for somebody who left.
            _ = connection.closed() => return Ok(()),
        }
        timeout(SILENCE, out.write_all(&piece[..n])).await.map_err(offline)?.map_err(offline)?;
        left -= n as u64;
    }
    out.finish().map_err(offline)?;
    // Closing now would throw away what is still on its way.
    let _ = timeout(SILENCE, connection.closed()).await;
    Ok(())
}
