use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::header;
use axum::http::request::Parts;
use serde::Serialize;
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::web::Path;
use crate::{App, secret};

/// Ends after 30 days without use, and after 180 days in any case.
pub async fn create(app: &App, user: Uuid, device: &str) -> Result<String> {
    let token = secret::random()?;
    sqlx::query(
        "INSERT INTO sessions (id, token_hash, user_id, device, expires_at)
         VALUES ($1, $2, $3, $4, now() + interval '30 days')",
    )
    .bind(Uuid::new_v4())
    .bind(secret::hash(&token))
    .bind(user)
    .bind(device)
    .execute(&app.db)
    .await?;
    Ok(token)
}

#[derive(sqlx::FromRow)]
struct Found {
    id: Uuid,
    user_id: Uuid,
    recent: bool,
    stale: bool,
}

async fn find(parts: &Parts, app: &App) -> Result<Found> {
    let token = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "))
        .ok_or(Error::Unauthorized)?;
    let found: Found = sqlx::query_as(
        "SELECT s.id, s.user_id,
                s.created_at > now() - interval '10 minutes' AS recent,
                s.last_seen_at < now() - interval '1 hour' AS stale
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1 AND s.expires_at > now() AND u.banned_at IS NULL",
    )
    .bind(secret::hash(token))
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::Unauthorized)?;
    if found.stale {
        sqlx::query(
            "UPDATE sessions SET last_seen_at = now(),
                    expires_at = least(now() + interval '30 days', created_at + interval '180 days')
             WHERE id = $1",
        )
        .bind(found.id)
        .execute(&app.db)
        .await?;
    }
    Ok(found)
}

/// The signed-in person, or a refusal.
pub struct Me(pub Uuid);

/// Signed in during the last 10 minutes. Asked before anything that could lock the
/// owner out, so that a stolen session is not enough to steal the account.
pub struct Recent(pub Uuid);

pub struct Session {
    id: Uuid,
    user: Uuid,
}

impl FromRequestParts<App> for Me {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        Ok(Self(find(parts, app).await?.user_id))
    }
}

impl FromRequestParts<App> for Recent {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let found = find(parts, app).await?;
        if found.recent { Ok(Self(found.user_id)) } else { Err(Error::LoginAgain) }
    }
}

impl FromRequestParts<App> for Session {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let found = find(parts, app).await?;
        Ok(Self { id: found.id, user: found.user_id })
    }
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Device {
    id: Uuid,
    device: String,
    created_at: i64,
    last_seen_at: i64,
    current: bool,
}

pub async fn list(State(app): State<App>, session: Session) -> Result<Json<Vec<Device>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT id, device, extract(epoch FROM created_at)::bigint AS created_at,
                    extract(epoch FROM last_seen_at)::bigint AS last_seen_at, id = $2 AS current
             FROM sessions WHERE user_id = $1 AND expires_at > now() ORDER BY last_seen_at DESC LIMIT 200",
        )
        .bind(session.user)
        .bind(session.id)
        .fetch_all(&app.db)
        .await?,
    ))
}

pub async fn logout(State(app): State<App>, session: Session) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE id = $1").bind(session.id).execute(&app.db).await?;
    Ok(())
}

pub async fn end(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<()> {
    let done =
        sqlx::query("DELETE FROM sessions WHERE id = $1 AND user_id = $2").bind(id).bind(me).execute(&app.db).await?;
    if done.rows_affected() == 0 { Err(Error::NotFound) } else { Ok(()) }
}

/// "Sign out everywhere else".
pub async fn end_others(State(app): State<App>, session: Session) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND id <> $2")
        .bind(session.user)
        .bind(session.id)
        .execute(&app.db)
        .await?;
    Ok(())
}
