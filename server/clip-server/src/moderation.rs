//! The reports, for who runs the service. They are read in the app, with the usual
//! account: no second password, and no page that others can find. For everybody else these
//! addresses do not exist. Only what was reported can be seen or taken down from here.

use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::session::Me;
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::{Body, Path};
use crate::{App, clips, copies, jobs};

/// One of the accounts in MODERATORS.
pub struct Moderator(Uuid);

impl FromRequestParts<App> for Moderator {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let Me(me) = Me::from_request_parts(parts, app).await?;
        if app.config.moderators.contains(&me) { Ok(Self(me)) } else { Err(Error::NotFound) }
    }
}

/// Something reported, by one person or more.
#[derive(Serialize, sqlx::FromRow)]
pub struct Reported {
    kind: String,
    target: Uuid,
    /// `reason`, `note` and `created_at` of each report. Never who sent it.
    reports: Value,
    /// Who made it.
    handle: String,
    display_name: String,
    /// The comment, or what a person wrote about themselves.
    text: Option<String>,
    /// The clip, or the one under which the comment is.
    title: Option<String>,
    game: Option<String>,
    has_thumbnail: bool,
    /// There is a copy online to watch.
    online: bool,
}

/// What waits for a decision, the most serious first. What is gone, or hidden because its
/// owner was banned, is left out.
pub async fn open(app: &App) -> Result<Vec<Reported>> {
    Ok(sqlx::query_as(
        "SELECT o.kind, o.target, o.reports, u.handle, u.display_name,
                CASE o.kind WHEN 'comment' THEN m.body WHEN 'user' THEN u.bio END AS text,
                c.title, c.game, coalesce(c.thumbnail IS NOT NULL AND o.kind = 'clip', false) AS has_thumbnail,
                o.kind = 'clip' AND EXISTS (SELECT 1 FROM copies p
                    WHERE p.clip_id = c.id AND p.status = 'ready' AND p.expires_at > now()) AS online
         FROM (SELECT kind, target, min(created_at) AS first,
                      bool_or(reason = 'minor_safety') AS minor, bool_or(reason = 'illegal') AS illegal,
                      jsonb_agg(jsonb_build_object('reason', reason, 'note', note,
                          'created_at', extract(epoch FROM created_at)::bigint) ORDER BY created_at) AS reports
               FROM reports WHERE resolved_at IS NULL GROUP BY kind, target) o
         LEFT JOIN comments m ON o.kind = 'comment' AND m.id = o.target
         LEFT JOIN clips c ON c.id = CASE o.kind WHEN 'clip' THEN o.target ELSE m.clip_id END
         JOIN users u ON u.id = CASE o.kind WHEN 'clip' THEN c.owner WHEN 'comment' THEN m.author ELSE o.target END
         WHERE u.banned_at IS NULL
         ORDER BY o.minor DESC, o.illegal DESC, o.first LIMIT 50",
    )
    .fetch_all(&app.db)
    .await?)
}

pub async fn list(State(app): State<App>, _: Moderator) -> Result<Json<Vec<Reported>>> {
    Ok(Json(open(&app).await?))
}

/// Also a clip among friends, but only while a report about it is open.
async fn check(app: &App, clip: Uuid) -> Result<()> {
    sqlx::query("SELECT 1 FROM reports WHERE kind = 'clip' AND target = $1 AND resolved_at IS NULL LIMIT 1")
        .bind(clip)
        .fetch_one(&app.db)
        .await?;
    Ok(())
}

pub async fn thumbnail(State(app): State<App>, _: Moderator, Path(id): Path<Uuid>) -> Result<Response> {
    check(&app, id).await?;
    clips::jpeg(sqlx::query_scalar("SELECT thumbnail FROM clips WHERE id = $1").bind(id).fetch_one(&app.db).await?)
}

pub async fn watch(State(app): State<App>, Moderator(me): Moderator, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    check(&app, id).await?;
    Ok(Json(json!({ "url": copies::link_unchecked(&app, Who::User(me), id).await? })))
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Clip,
    Comment,
    User,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    kind: Kind,
    target: Uuid,
    /// False: nothing wrong, it stays.
    remove: bool,
}

/// Closes every report about one thing, and takes the thing down if asked.
pub async fn judge(State(app): State<App>, Moderator(me): Moderator, Body(d): Body<Decision>) -> Result<()> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    let (kind, delete) = match d.kind {
        Kind::Clip => ("clip", "DELETE FROM clips WHERE id = $1"),
        Kind::Comment => ("comment", "DELETE FROM comments WHERE id = $1"),
        // A person is not something to delete: see `admin ban`.
        Kind::User if d.remove => return Err(Error::Bad("bad_target")),
        Kind::User => ("user", ""),
    };
    let mut tx = app.db.begin().await?;
    let closed =
        sqlx::query("UPDATE reports SET resolved_at = now() WHERE kind = $1 AND target = $2 AND resolved_at IS NULL")
            .bind(kind)
            .bind(d.target)
            .execute(&mut *tx)
            .await?;
    if closed.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    if d.remove {
        sqlx::query(delete).bind(d.target).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    tracing::info!(kind, target = %d.target, removed = d.remove, "report closed");
    if d.remove {
        // Now, not at the next hourly cleaning: the links already given stop working too.
        tokio::spawn(async move {
            if let Err(e) = jobs::remove_files(&app).await {
                e.log();
            }
        });
    }
    Ok(())
}
