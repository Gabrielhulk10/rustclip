//! The signed-in person's own account.

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::session::{Me, Recent};
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::Body;
use crate::{App, moderation, text};

#[derive(Serialize, sqlx::FromRow)]
pub struct Account {
    id: Uuid,
    handle: String,
    display_name: String,
    bio: String,
    avatar_url: Option<String>,
    logins: Vec<String>,
    clips: i64,
    #[sqlx(skip)]
    max_clips: i64,
    /// Sees the reports, and how many things wait for a decision.
    #[sqlx(skip)]
    moderator: bool,
    #[sqlx(skip)]
    open_reports: usize,
}

async fn load(app: &App, me: Uuid) -> Result<Account> {
    let mut account: Account = sqlx::query_as(
        "SELECT id, handle, display_name, bio, avatar_url,
                ARRAY(SELECT provider FROM identities WHERE user_id = users.id ORDER BY provider) AS logins,
                (SELECT count(*) FROM clips WHERE owner = users.id) AS clips
         FROM users WHERE id = $1",
    )
    .bind(me)
    .fetch_one(&app.db)
    .await?;
    account.max_clips = app.config.limits.user_clips;
    account.moderator = app.config.moderators.contains(&me);
    if account.moderator {
        account.open_reports = moderation::open(app).await?.len();
    }
    Ok(account)
}

pub async fn me(State(app): State<App>, Me(me): Me) -> Result<Json<Account>> {
    Ok(Json(load(&app, me).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    handle: Option<String>,
    display_name: Option<String>,
    bio: Option<String>,
}

pub async fn edit(State(app): State<App>, Me(me): Me, Body(edit): Body<Edit>) -> Result<Json<Account>> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    let handle = edit.handle.as_deref().map(text::handle).transpose()?;
    let name = edit.display_name.as_deref().map(|n| text::clean(n, 1, 32, false, "bad_name")).transpose()?;
    let bio = edit.bio.as_deref().map(|b| text::clean(b, 0, 200, true, "bad_bio")).transpose()?;
    sqlx::query(
        "UPDATE users SET handle = coalesce($2, handle), display_name = coalesce($3, display_name),
                bio = coalesce($4, bio) WHERE id = $1",
    )
    .bind(me)
    .bind(handle)
    .bind(name)
    .bind(bio)
    .execute(&app.db)
    .await
    .map_err(|e| match e.as_database_error() {
        Some(d) if d.is_unique_violation() => Error::Conflict("handle_taken"),
        _ => e.into(),
    })?;
    Ok(Json(load(&app, me).await?))
}

/// Removes everything: profile, sign-ins, friends, comments and clips.
pub async fn delete(State(app): State<App>, Recent(me): Recent) -> Result<()> {
    sqlx::query("DELETE FROM daily WHERE who = $1").bind(me.to_string()).execute(&app.db).await?;
    sqlx::query("DELETE FROM users WHERE id = $1").bind(me).execute(&app.db).await?;
    Ok(())
}

/// Everything the server knows about this person.
pub async fn export(State(app): State<App>, Me(me): Me) -> Result<Json<Value>> {
    app.limiter.check(Who::User(me), rate::REPORT)?;
    let mut all = serde_json::Map::new();
    for (name, sql) in [
        ("account", "SELECT to_jsonb(u) FROM users u WHERE id = $1"),
        ("logins", "SELECT to_jsonb(i) FROM identities i WHERE user_id = $1"),
        ("sessions", "SELECT to_jsonb(s) - 'token_hash' FROM sessions s WHERE user_id = $1"),
        ("friends", "SELECT to_jsonb(f) FROM friendships f WHERE low = $1 OR high = $1"),
        ("blocks", "SELECT to_jsonb(b) FROM blocks b WHERE blocker = $1"),
        ("pcs", "SELECT to_jsonb(p) FROM pcs p WHERE user_id = $1"),
        ("clips", "SELECT to_jsonb(c) - 'thumbnail' FROM clips c WHERE owner = $1"),
        ("likes", "SELECT to_jsonb(l) FROM likes l WHERE user_id = $1"),
        ("comments", "SELECT to_jsonb(c) FROM comments c WHERE author = $1"),
        ("reports", "SELECT to_jsonb(r) FROM reports r WHERE reporter = $1"),
    ] {
        let rows: Vec<Value> = sqlx::query_scalar(sql).bind(me).fetch_all(&app.db).await?;
        all.insert(name.into(), json!(rows));
    }
    Ok(Json(Value::Object(all)))
}
