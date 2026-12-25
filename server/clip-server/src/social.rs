//! Profiles, friends and blocks. Whoever is blocked sees "not found", never "blocked".

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use uuid::Uuid;

use crate::App;
use crate::auth::session::Me;
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::Path;

/// Friends and pending requests one person can have.
const MAX_FRIENDS: i64 = 1000;

#[derive(Serialize, sqlx::FromRow)]
pub struct Profile {
    handle: String,
    display_name: String,
    bio: String,
    avatar_url: Option<String>,
    created_at: i64,
    /// `self`, `friends`, `requested` (by the viewer), `incoming` or `none`.
    relation: String,
}

pub async fn profile(State(app): State<App>, Me(me): Me, Path(handle): Path<String>) -> Result<Json<Profile>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT u.handle, u.display_name, u.bio, u.avatar_url,
                    extract(epoch FROM u.created_at)::bigint AS created_at,
                    CASE WHEN u.id = $2 THEN 'self'
                         WHEN f.accepted_at IS NOT NULL THEN 'friends'
                         WHEN f.requested_by = $2 THEN 'requested'
                         WHEN f.requested_by = u.id THEN 'incoming'
                         ELSE 'none' END AS relation
             FROM users u
             LEFT JOIN friendships f ON f.low = least(u.id, $2) AND f.high = greatest(u.id, $2)
             WHERE u.handle = $1 AND u.banned_at IS NULL AND NOT is_blocked(u.id, $2)",
        )
        .bind(handle)
        .bind(me)
        .fetch_one(&app.db)
        .await?,
    ))
}

/// The other person, if they exist and neither has blocked the other.
async fn other(app: &App, me: Uuid, handle: &str) -> Result<Uuid> {
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE handle = $1 AND banned_at IS NULL AND NOT is_blocked(id, $2)")
            .bind(handle)
            .bind(me)
            .fetch_one(&app.db)
            .await?;
    if id == me { Err(Error::Bad("yourself")) } else { Ok(id) }
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Friend {
    handle: String,
    display_name: String,
    avatar_url: Option<String>,
    relation: String,
    since: i64,
}

pub async fn friends(State(app): State<App>, Me(me): Me) -> Result<Json<Vec<Friend>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT u.handle, u.display_name, u.avatar_url,
                    CASE WHEN f.accepted_at IS NOT NULL THEN 'friends'
                         WHEN f.requested_by = $1 THEN 'requested' ELSE 'incoming' END AS relation,
                    extract(epoch FROM coalesce(f.accepted_at, f.created_at))::bigint AS since
             FROM friendships f
             JOIN users u ON u.id = CASE WHEN f.low = $1 THEN f.high ELSE f.low END
             WHERE (f.low = $1 OR f.high = $1) AND u.banned_at IS NULL
             ORDER BY u.display_name, u.handle LIMIT 2000",
        )
        .bind(me)
        .fetch_all(&app.db)
        .await?,
    ))
}

/// Sends a request, or accepts the one already received.
pub async fn befriend(
    State(app): State<App>,
    Me(me): Me,
    Path(handle): Path<String>,
) -> Result<Json<serde_json::Value>> {
    app.limiter.check(Who::User(me), rate::FRIEND)?;
    let other = other(&app, me, &handle).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM friendships WHERE low = $1 OR high = $1")
        .bind(me)
        .fetch_one(&app.db)
        .await?;
    if count >= MAX_FRIENDS {
        return Err(Error::Conflict("too_many_friends"));
    }
    let friends: bool = sqlx::query_scalar(
        "INSERT INTO friendships (low, high, requested_by) VALUES (least($1, $2), greatest($1, $2), $1)
         ON CONFLICT (low, high) DO UPDATE SET accepted_at = CASE
             WHEN friendships.accepted_at IS NULL AND friendships.requested_by <> $1 THEN now()
             ELSE friendships.accepted_at END
         RETURNING accepted_at IS NOT NULL",
    )
    .bind(me)
    .bind(other)
    .fetch_one(&app.db)
    .await?;
    Ok(Json(serde_json::json!({ "relation": if friends { "friends" } else { "requested" } })))
}

/// Ends a friendship, refuses a request or takes one back.
pub async fn unfriend(State(app): State<App>, Me(me): Me, Path(handle): Path<String>) -> Result<()> {
    sqlx::query(
        "DELETE FROM friendships f USING users u
         WHERE u.handle = $2 AND f.low = least(u.id, $1) AND f.high = greatest(u.id, $1)",
    )
    .bind(me)
    .bind(handle)
    .execute(&app.db)
    .await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Blocked {
    handle: String,
    display_name: String,
}

pub async fn blocks(State(app): State<App>, Me(me): Me) -> Result<Json<Vec<Blocked>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT u.handle, u.display_name FROM blocks b JOIN users u ON u.id = b.blocked
             WHERE b.blocker = $1 ORDER BY b.created_at DESC LIMIT 2000",
        )
        .bind(me)
        .fetch_all(&app.db)
        .await?,
    ))
}

/// Works also on somebody who has already blocked us.
pub async fn block(State(app): State<App>, Me(me): Me, Path(handle): Path<String>) -> Result<()> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    let other: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE handle = $1").bind(handle).fetch_one(&app.db).await?;
    if other == me {
        return Err(Error::Bad("yourself"));
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("INSERT INTO blocks (blocker, blocked) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(me)
        .bind(other)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM friendships WHERE low = least($1, $2) AND high = greatest($1, $2)")
        .bind(me)
        .bind(other)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn unblock(State(app): State<App>, Me(me): Me, Path(handle): Path<String>) -> Result<()> {
    sqlx::query("DELETE FROM blocks b USING users u WHERE b.blocker = $1 AND b.blocked = u.id AND u.handle = $2")
        .bind(me)
        .bind(handle)
        .execute(&app.db)
        .await?;
    Ok(())
}
