//! The light copy of a clip, online for a few days so that friends can watch it with
//! its owner's PC off. The storage is a free plan: everything here keeps us below its
//! limits, because above them it stops for everybody.
//!
//! Upload: `start` reserves the space and returns a link valid for one file of the
//! declared size. The app sends the video straight to the storage, then calls `finish`.
//! The server moves the file to a name nobody has a link to write to, checks it there,
//! and only then shows it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::auth::session::Me;
use crate::clips::{self, Clip};
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::{Body, Path};
use crate::{App, jobs, mp4, storage};

/// Uploads one person can have in progress.
const MAX_PENDING: i64 = 3;
/// Watching again within this time does not count, and gets the same link.
const SAME_VIEW: Duration = Duration::from_secs(30 * 60);

/// One more of `kind` today for `who`, or `None` at `max`.
async fn count(tx: &mut Transaction<'_, Postgres>, who: &str, kind: &str, max: i64) -> Result<Option<i64>> {
    let n = sqlx::query_scalar(
        "INSERT INTO daily AS d (day, who, kind, n) SELECT current_date, $1, $2, 1 WHERE $3 > 0
         ON CONFLICT (day, who, kind) DO UPDATE SET n = d.n + 1 WHERE d.n < $3 RETURNING n",
    )
    .bind(who)
    .bind(kind)
    .bind(max)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(n)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    bytes: i64,
}

#[derive(Serialize)]
pub struct Upload {
    /// Send the file here with PUT, with exactly these two headers.
    upload_url: String,
    content_type: &'static str,
    content_length: i64,
}

pub async fn start(
    State(app): State<App>,
    Me(me): Me,
    Path(clip): Path<Uuid>,
    Body(Start { bytes }): Body<Start>,
) -> Result<Json<Upload>> {
    app.limiter.check(Who::User(me), rate::UPLOAD)?;
    if bytes < 1024 {
        return Err(Error::Bad("bad_size"));
    }
    if bytes > app.config.limits.copy_bytes {
        return Err(Error::Quota("copy_too_large"));
    }
    let key = match reserve(&app, me, clip, bytes).await? {
        Some(key) => key,
        // The oldest copies left the database: once their files are gone too there is room.
        None => {
            jobs::remove_files(&app).await?;
            reserve(&app, me, clip, bytes).await?.ok_or(Error::Quota("server_is_full"))?
        }
    };
    Ok(Json(Upload {
        upload_url: app.storage.upload_link(&key, bytes).into(),
        content_type: storage::VIDEO,
        content_length: bytes,
    }))
}

/// `None`: there was no room, and the oldest copies were removed to make it.
async fn reserve(app: &App, me: Uuid, clip: Uuid, bytes: i64) -> Result<Option<String>> {
    let limits = app.config.limits;
    let mut tx = app.db.begin().await?;
    // One at a time, so that parallel requests cannot pass the limits together.
    sqlx::query("SELECT pg_advisory_xact_lock(7302)").execute(&mut *tx).await?;
    sqlx::query("SELECT 1 FROM clips WHERE id = $1 AND owner = $2").bind(clip).bind(me).fetch_one(&mut *tx).await?;
    // An upload started before for this clip is given up.
    sqlx::query("DELETE FROM copies WHERE clip_id = $1 AND status = 'pending'").bind(clip).execute(&mut *tx).await?;
    let (mine, pending): (i64, i64) = sqlx::query_as(
        "SELECT coalesce(sum(p.bytes), 0)::bigint, count(*) FILTER (WHERE p.status <> 'ready')
         FROM copies p JOIN clips c ON c.id = p.clip_id WHERE c.owner = $1 AND c.id <> $2",
    )
    .bind(me)
    .bind(clip)
    .fetch_one(&mut *tx)
    .await?;
    if pending >= MAX_PENDING {
        return Err(Error::Conflict("too_many_uploads"));
    }
    if mine + bytes > limits.user_bytes {
        return Err(Error::Quota("your_space_is_full"));
    }
    // While it is checked an upload is there twice. Deleted files count until they are gone.
    let used: i64 = sqlx::query_scalar(
        "SELECT ((SELECT coalesce(sum(CASE status WHEN 'ready' THEN bytes ELSE 2 * bytes END), 0) FROM copies)
               + (SELECT coalesce(sum(bytes), 0) FROM deleted_files))::bigint",
    )
    .fetch_one(&mut *tx)
    .await?;
    let missing = used + 2 * bytes - limits.total_bytes;
    if missing > 0 {
        // Nothing is removed if it would not be enough, and nobody loses a clip of today.
        let removed = sqlx::query(
            "WITH old AS (
                 SELECT id, sum(bytes) OVER (ORDER BY created_at, id) - bytes AS before, sum(bytes) OVER () AS every
                 FROM copies WHERE status = 'ready' AND created_at < now() - interval '1 day'
             ) DELETE FROM copies WHERE id IN (SELECT id FROM old WHERE before < $1 AND every >= $1)",
        )
        .bind(missing)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if removed == 0 {
            tracing::warn!("the storage is full: an upload was refused");
            return Err(Error::Quota("server_is_full"));
        }
        tx.commit().await?;
        return Ok(None);
    }
    let today = count(&mut tx, &me.to_string(), "upload", limits.user_uploads).await?;
    today.ok_or(Error::Quota("too_many_uploads_today"))?;
    let today = count(&mut tx, "all", "upload", limits.total_uploads).await?;
    today.ok_or(Error::Quota("server_uploads_finished_today"))?;
    let key = format!("incoming/{}", Uuid::new_v4());
    sqlx::query("INSERT INTO copies (id, clip_id, upload_key, object_key, bytes) VALUES ($1, $2, $3, $4, $5)")
        .bind(Uuid::new_v4())
        .bind(clip)
        .bind(&key)
        // Not the public id: knowing a clip does not reveal where its file is.
        .bind(format!("clips/{}.mp4", Uuid::new_v4()))
        .bind(bytes)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e.as_database_error() {
            Some(d) if d.is_unique_violation() => Error::Conflict("upload_in_progress"),
            _ => e.into(),
        })?;
    tx.commit().await?;
    Ok(Some(key))
}

pub async fn finish(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<Json<Clip>> {
    app.limiter.check(Who::User(me), rate::UPLOAD)?;
    // On its own task: if the app disconnects, the work is still finished.
    let work = tokio::spawn({
        let app = app.clone();
        async move { publish(&app, me, id).await }
    });
    work.await.map_err(|e| Error::Internal(format!("publish: {e}")))??;
    Ok(Json(clips::present(&app, clips::find(&app, Some(me), id).await?)))
}

async fn publish(app: &App, me: Uuid, clip: Uuid) -> Result<()> {
    let claimed: Option<(Uuid, String, String, i64)> = sqlx::query_as(
        "UPDATE copies p SET status = 'checking' FROM clips c
         WHERE p.clip_id = $1 AND c.id = $1 AND c.owner = $2 AND p.status = 'pending'
         RETURNING p.id, p.upload_key, p.object_key, p.bytes",
    )
    .bind(clip)
    .bind(me)
    .fetch_optional(&app.db)
    .await?;
    let (id, upload, object, bytes) = claimed.ok_or(Error::NotFound)?;
    match check(app, &upload, &object, bytes).await {
        Ok(()) => {
            let mut tx = app.db.begin().await?;
            sqlx::query("DELETE FROM copies WHERE clip_id = $1 AND status = 'ready'")
                .bind(clip)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE copies SET status = 'ready', created_at = now(), expires_at = now() + $2 * interval '1 day'
                 WHERE id = $1",
            )
            .bind(id)
            .bind(app.config.limits.copy_days as f64)
            .execute(&mut *tx)
            .await?;
            clips::show_first(&mut tx, clip).await?;
            // The upload link may still work for a while: its file goes after it expires.
            sqlx::query(
                "INSERT INTO deleted_files VALUES ($1, $2, now() + interval '20 minutes') ON CONFLICT DO NOTHING",
            )
            .bind(&upload)
            .bind(bytes)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }
        Err(e @ Error::Bad(_)) => {
            sqlx::query("DELETE FROM copies WHERE id = $1").bind(id).execute(&app.db).await?;
            Err(e)
        }
        Err(e) => {
            // Nothing wrong with the file: the app can try again.
            sqlx::query("UPDATE copies SET status = 'pending' WHERE id = $1").bind(id).execute(&app.db).await?;
            Err(e)
        }
    }
}

async fn check(app: &App, upload: &str, object: &str, bytes: i64) -> Result<()> {
    match app.storage.size(upload).await? {
        None => return Err(Error::Conflict("not_uploaded")),
        Some(size) if size != bytes => return Err(Error::Bad("wrong_size")),
        Some(_) => {}
    }
    app.storage.copy(upload, object).await?;
    // From here on only the copy counts: replacing the upload changes nothing.
    if app.storage.size(object).await? != Some(bytes) {
        return Err(Error::Bad("wrong_size"));
    }
    let info: mp4::Info = app.storage.inspect(object, bytes).await?.ok_or(Error::Bad("not_a_clip"))?;
    if info.duration_ms > app.config.limits.copy_ms { Err(Error::Bad("too_long")) } else { Ok(()) }
}

/// Links given in the last minutes, by viewer and copy. A browser asks for the same
/// video many times.
#[derive(Default)]
pub struct Views(Mutex<HashMap<(Who, Uuid), (Instant, String)>>);

impl Views {
    fn all(&self) -> std::sync::MutexGuard<'_, HashMap<(Who, Uuid), (Instant, String)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn sweep(&self) {
        self.all().retain(|_, (at, _)| at.elapsed() < SAME_VIEW);
    }
}

/// A link to the video, valid for an hour. Without an account `who` is an address, and
/// all of them share one daily allowance.
pub async fn link(app: &App, who: Who, clip: Uuid) -> Result<String> {
    let viewer = match who {
        Who::User(id) => Some(id),
        Who::Ip(_) => None,
    };
    clips::find(app, viewer, clip).await?;
    link_unchecked(app, who, clip).await
}

/// Like [`link`], for who was already found to be allowed to see the clip.
pub async fn link_unchecked(app: &App, who: Who, clip: Uuid) -> Result<String> {
    let (name, max) = match who {
        Who::User(id) => (id.to_string(), app.config.limits.user_views),
        Who::Ip(_) => ("link".to_owned(), app.config.limits.link_views),
    };
    let (copy, key): (Uuid, String) = sqlx::query_as(
        "SELECT id, object_key FROM copies WHERE clip_id = $1 AND status = 'ready' AND expires_at > now()",
    )
    .bind(clip)
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::Conflict("expired"))?;
    let known = (who.network(), copy);
    if let Some((at, url)) = app.views.all().get(&known)
        && at.elapsed() < SAME_VIEW
    {
        return Ok(url.clone());
    }
    let mut tx = app.db.begin().await?;
    count(&mut tx, &name, "view", max).await?.ok_or(Error::Quota("too_many_views_today"))?;
    let today = count(&mut tx, "all", "view", app.config.limits.total_views).await?;
    today.ok_or(Error::Quota("server_views_finished_today"))?;
    tx.commit().await?;
    let url: String = app.storage.watch_link(&key).into();
    app.views.all().insert(known, (Instant::now(), url.clone()));
    Ok(url)
}

pub async fn watch(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    Ok(Json(json!({ "url": link(&app, Who::User(me), id).await? })))
}
