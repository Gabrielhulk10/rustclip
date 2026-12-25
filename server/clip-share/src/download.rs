//! The friend's side. The other PC is not trusted: size, content and type of the file
//! must be the ones on the card.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use clip_online::{Error, Result, Ticket};
use iroh::{EndpointAddr, PublicKey, RelayUrl};
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

use crate::{ask, blocking, fingerprint, mp4, offline, serve, Inner, Progress, PROTOCOL, SILENCE};

/// The owner may have started a game, which pauses sending: wait this long before giving up.
const PATIENCE: Duration = Duration::from_secs(60);

fn address(ticket: &Ticket) -> Option<EndpointAddr> {
    let key: [u8; 32] = URL_SAFE_NO_PAD.decode(&ticket.key).ok()?.try_into().ok()?;
    let relay: RelayUrl = ticket.address.parse().ok()?;
    Some(EndpointAddr::new(PublicKey::from_bytes(&key).ok()?).with_relay_url(relay))
}

/// Two downloads of the same clip would write in the same file.
struct Only<'a>(&'a Inner, &'a str);

impl<'a> Only<'a> {
    fn new(inner: &'a Inner, clip: &'a str) -> Result<Self> {
        let mut all = inner.receiving.lock().unwrap_or_else(|e| e.into_inner());
        if all.insert(clip.to_owned()) {
            Ok(Self(inner, clip))
        } else {
            Err(Error::Refused("already_downloading".into()))
        }
    }
}

impl Drop for Only<'_> {
    fn drop(&mut self) {
        self.0.receiving.lock().unwrap_or_else(|e| e.into_inner()).remove(self.1);
    }
}

pub async fn watch(
    inner: &Arc<Inner>,
    clip: &str,
    mut progress: impl FnMut(Progress) -> bool + Send,
) -> Result<PathBuf> {
    let unknown = || Error::Refused("not_found".into());
    let finished = inner.cache.finished(clip).ok_or_else(unknown)?;
    let partial = inner.cache.partial(clip).ok_or_else(unknown)?;
    if finished.is_file() {
        return Ok(finished);
    }

    let _only = Only::new(inner, clip)?;
    let (id, key) = (clip.to_owned(), inner.key.clone());
    let ticket = ask(&inner.online, move |o| o.ticket(&id, &key)).await?;
    let to = address(&ticket).ok_or_else(|| offline("bad address"))?;
    if !inner.cache.make_room(ticket.bytes, clip)? {
        return Err(Error::Refused("bigger_than_temporary_space".into()));
    }

    let mut file = tokio::fs::OpenOptions::new().create(true).append(true).open(&partial).await?;
    let mut have = file.metadata().await?.len();
    if have > ticket.bytes {
        file.set_len(0).await?;
        have = 0;
    }
    if have < ticket.bytes {
        let connection =
            timeout(SILENCE, inner.endpoint.connect(to, PROTOCOL)).await.map_err(offline)?.map_err(offline)?;
        let done = receive(&connection, &ticket, &mut file, have, &mut progress).await;
        connection.close(0u32.into(), b"");
        file.flush().await?;
        done?;
    }
    drop(file);

    let end = finished.clone();
    blocking(move || {
        let good = fingerprint(&partial)? == (ticket.sha256, ticket.bytes)
            && mp4::check(&mut std::fs::File::open(&partial)?)?.is_some();
        if !good {
            std::fs::remove_file(&partial)?;
            return Err(Error::Refused("not_the_clip".into()));
        }
        Ok(std::fs::rename(&partial, end)?)
    })
    .await?;
    Ok(finished)
}

fn busy() -> Error {
    Error::Refused("owner_is_busy".into())
}

async fn receive(
    connection: &iroh::endpoint::Connection,
    ticket: &Ticket,
    file: &mut tokio::fs::File,
    mut have: u64,
    progress: &mut (impl FnMut(Progress) -> bool + Send),
) -> Result<()> {
    let (mut out, mut from) = connection.open_bi().await.map_err(offline)?;
    let mut request = ticket.ticket.clone().into_bytes();
    request.extend(have.to_be_bytes());
    out.write_all(&request).await.map_err(offline)?;
    out.finish().map_err(offline)?;

    let mut answer = [serve::NO];
    timeout(SILENCE, from.read_exact(&mut answer)).await.map_err(offline)?.map_err(offline)?;
    match answer {
        [serve::YES] => {}
        [serve::LATER] => return Err(busy()),
        _ => return Err(Error::Refused("owner_refused".into())),
    }
    let now = |received| {
        let indirect = !connection.paths().iter().any(|p| p.is_selected() && p.is_ip());
        Progress { received, total: ticket.bytes, indirect }
    };
    while have < ticket.bytes {
        if !progress(now(have)) {
            return Err(Error::Cancelled);
        }
        let piece = timeout(PATIENCE, from.read_chunk(256 * 1024)).await.map_err(|_| busy())?.map_err(offline)?;
        let Some(piece) = piece else { return Err(offline("the other PC stopped")) };
        let left = ticket.bytes - have;
        if piece.len() as u64 > left {
            return Err(Error::Local(io::Error::other("more data than announced")));
        }
        file.write_all(&piece).await?;
        have += piece.len() as u64;
    }
    progress(now(have));
    Ok(())
}
