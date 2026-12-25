//! Helps two PCs meet, for people who chose to let friends download the originals from
//! their PC. The clip goes from one to the other, encrypted, and this server never sees it.
//!
//! 1. A PC that shares says it is on, with the address where it can be found.
//! 2. A friend asks for a ticket for one clip. It names the friend's PC too, by key.
//! 3. The friend's PC calls the owner's and shows the ticket.
//! 4. The owner's PC asks here whether it is good. The answer looks at friendships
//!    and blocks as they are at that moment.
//!
//! Who is on is kept in memory only: nothing is recorded about when people use their
//! PC, and the free database can sleep.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::session::Me;
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::{Body, Ip, Path};
use crate::{App, clips, secret};

/// A PC says it is still on every two minutes.
const GONE_AFTER: Duration = Duration::from_secs(5 * 60);
/// Then it must show its session again.
const REGISTER_AGAIN: Duration = Duration::from_secs(60 * 60);
const MAX_PCS: i64 = 10;
const MAX_BYTES: i64 = 20 << 30;

/// 32 bytes as 43 URL-safe characters: a PC's public key, or a SHA-256.
pub fn parse_key(text: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok().filter(|k| k.len() == 32).ok_or(Error::Bad("bad_key"))
}

struct Here {
    address: String,
    /// Hash of the secret that lets this PC say "still on" without a session.
    pass: [u8; 32],
    user: Uuid,
    seen: Instant,
    registered: Instant,
}

impl Here {
    fn on(&self) -> bool {
        self.seen.elapsed() < GONE_AFTER && self.registered.elapsed() < REGISTER_AGAIN
    }
}

#[derive(Default)]
pub struct Presence(Mutex<HashMap<Vec<u8>, Here>>);

impl Presence {
    fn all(&self) -> std::sync::MutexGuard<'_, HashMap<Vec<u8>, Here>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where the PC can be reached, if it is on.
    pub fn address(&self, key: &[u8]) -> Option<String> {
        self.all().get(key).filter(|h| h.on()).map(|h| h.address.clone())
    }

    pub fn sweep(&self) {
        self.all().retain(|_, h| h.on());
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Register {
    key: String,
    /// The relay where this PC waits for calls. Not its IP address.
    address: String,
}

pub async fn register(State(app): State<App>, Me(me): Me, Body(pc): Body<Register>) -> Result<Json<Value>> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    let key = parse_key(&pc.key)?;
    if !is_relay(&pc.address, app.config.insecure) {
        return Err(Error::Bad("bad_address"));
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE").bind(me).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO pcs (key, user_id) SELECT $1, $2
         WHERE (SELECT count(*) FROM pcs WHERE user_id = $2) < $3 ON CONFLICT DO NOTHING",
    )
    .bind(&key)
    .bind(me)
    .bind(MAX_PCS)
    .execute(&mut *tx)
    .await?;
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM pcs WHERE key = $1").bind(&key).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    match owner {
        None => return Err(Error::Conflict("too_many_pcs")),
        // The same PC with another account: it makes itself a new key.
        Some(owner) if owner != me => return Err(Error::Conflict("other_account")),
        Some(_) => {}
    }
    let pass = secret::random()?;
    let now = Instant::now();
    let here = Here { address: pc.address, pass: secret::hash(&pass), user: me, seen: now, registered: now };
    app.presence.all().insert(key, here);
    Ok(Json(json!({ "pass": pass, "again_in": 120 })))
}

/// Friends will connect there: only a plain HTTPS address of a relay.
fn is_relay(address: &str, insecure: bool) -> bool {
    let Ok(url) = url::Url::parse(address) else { return false };
    address.len() <= 200
        && (url.scheme() == "https" || (insecure && url.scheme() == "http"))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path() == "/"
        && (insecure || matches!(url.host(), Some(url::Host::Domain(d)) if d.contains('.')))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alive {
    key: String,
    pass: String,
}

/// "Still on". Does not touch the database. `not_found`: register again.
pub async fn alive(State(app): State<App>, Ip(ip): Ip, Body(pc): Body<Alive>) -> Result<()> {
    app.limiter.check(Who::Ip(ip), rate::ALIVE)?;
    let key = parse_key(&pc.key)?;
    let mut all = app.presence.all();
    let here = all.get_mut(&key).filter(|h| h.on() && secret::same(&h.pass, &secret::hash(&pc.pass)));
    here.ok_or(Error::NotFound)?.seen = Instant::now();
    Ok(())
}

/// Sharing was turned off: all this person's PCs disappear at once.
pub async fn leave(State(app): State<App>, Me(me): Me) -> Result<()> {
    app.presence.all().retain(|_, h| h.user != me);
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    /// The PC that holds the file. It must be registered.
    pc: String,
    sha256: String,
    bytes: i64,
}

/// Lets friends download the original of a clip from its owner's PC.
pub async fn offer(State(app): State<App>, Me(me): Me, Path(clip): Path<Uuid>, Body(offer): Body<Offer>) -> Result<()> {
    app.limiter.check(Who::User(me), rate::UPLOAD)?;
    let (pc, sha256) = (parse_key(&offer.pc)?, parse_key(&offer.sha256)?);
    if !(1..=MAX_BYTES).contains(&offer.bytes) {
        return Err(Error::Bad("bad_size"));
    }
    sqlx::query("SELECT 1 FROM pcs WHERE key = $1 AND user_id = $2")
        .bind(&pc)
        .bind(me)
        .fetch_optional(&app.db)
        .await?
        .ok_or(Error::Conflict("unknown_pc"))?;
    let mut tx = app.db.begin().await?;
    let done = sqlx::query("UPDATE clips SET pc = $3, sha256 = $4, bytes = $5 WHERE id = $1 AND owner = $2")
        .bind(clip)
        .bind(me)
        .bind(pc)
        .bind(sha256)
        .bind(offer.bytes)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e.as_database_error() {
            Some(d) if d.is_unique_violation() => Error::Conflict("already_shared"),
            _ => e.into(),
        })?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    clips::show_first(&mut tx, clip).await?;
    tx.commit().await?;
    Ok(())
}

/// The original is no longer offered. A copy online stays.
pub async fn withdraw(State(app): State<App>, Me(me): Me, Path(clip): Path<Uuid>) -> Result<()> {
    let done = sqlx::query("UPDATE clips SET pc = NULL, sha256 = NULL, bytes = NULL WHERE id = $1 AND owner = $2")
        .bind(clip)
        .bind(me)
        .execute(&app.db)
        .await?;
    if done.rows_affected() == 0 { Err(Error::NotFound) } else { Ok(()) }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    /// The PC that will download.
    key: String,
}

#[derive(Serialize)]
pub struct Ticket {
    ticket: String,
    key: String,
    address: String,
    /// The file must have exactly this size and content.
    bytes: i64,
    sha256: String,
}

pub async fn ticket(
    State(app): State<App>,
    Me(me): Me,
    Path(id): Path<Uuid>,
    Body(ask): Body<Ask>,
) -> Result<Json<Ticket>> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    let key = parse_key(&ask.key)?;
    let clip = clips::find(&app, Some(me), id).await?;
    let pc = clip.pc.ok_or(Error::Conflict("pc_is_off"))?;
    let address = app.presence.address(&pc).ok_or(Error::Conflict("pc_is_off"))?;
    let ticket = secret::random()?;
    let (sha256, bytes): (Vec<u8>, i64) = sqlx::query_as(
        "WITH new AS (INSERT INTO tickets (ticket_hash, clip_id, user_id, key, expires_at)
                      VALUES ($1, $2, $3, $4, now() + interval '10 minutes'))
         SELECT sha256, bytes FROM clips WHERE id = $2 AND pc IS NOT NULL",
    )
    .bind(secret::hash(&ticket))
    .bind(id)
    .bind(me)
    .bind(key)
    .fetch_one(&app.db)
    .await?;
    Ok(Json(Ticket {
        ticket,
        key: URL_SAFE_NO_PAD.encode(&pc),
        address,
        bytes,
        sha256: URL_SAFE_NO_PAD.encode(sha256),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Redeem {
    ticket: String,
    /// Key of the PC that is calling, as proved by the encrypted connection.
    key: String,
}

/// Asked by the owner's PC. The ticket stays good until it expires, so that a broken
/// download can continue.
pub async fn redeem(State(app): State<App>, Me(me): Me, Body(redeem): Body<Redeem>) -> Result<Json<Value>> {
    app.limiter.check(Who::User(me), rate::REDEEM)?;
    let clip: Uuid = sqlx::query_scalar(
        "SELECT c.id FROM tickets t JOIN clips c ON c.id = t.clip_id JOIN users u ON u.id = t.user_id
         WHERE t.ticket_hash = $1 AND t.key = $2 AND t.expires_at > now()
           AND c.owner = $3 AND u.banned_at IS NULL AND can_see(t.user_id, c)",
    )
    .bind(secret::hash(&redeem.ticket))
    .bind(parse_key(&redeem.key)?)
    .bind(me)
    .fetch_one(&app.db)
    .await?;
    Ok(Json(json!({ "clip": clip })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_relay_addresses() {
        assert!(is_relay("https://euc1-1.relay.example/", false));
        for bad in [
            "http://relay.example/",
            "https://127.0.0.1/",
            "https://localhost/",
            "https://192.168.1.1/",
            "https://relay.example/path",
            "https://user@relay.example/",
            "https://relay.example/?x",
            "file:///c:/",
            "",
        ] {
            assert!(!is_relay(bad, false), "{bad}");
        }
    }
}
