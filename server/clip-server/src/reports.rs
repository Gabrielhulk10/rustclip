use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::session::Me;
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::Body;
use crate::{App, clips, text};

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Illegal,
    MinorSafety,
    Harassment,
    Copyright,
    Spam,
    Other,
}

impl Reason {
    fn name(self) -> &'static str {
        match self {
            Self::Illegal => "illegal",
            Self::MinorSafety => "minor_safety",
            Self::Harassment => "harassment",
            Self::Copyright => "copyright",
            Self::Spam => "spam",
            Self::Other => "other",
        }
    }
}

/// Exactly one of the three targets.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    clip: Option<Uuid>,
    comment: Option<Uuid>,
    user: Option<String>,
    reason: Reason,
    #[serde(default)]
    note: String,
}

pub async fn create(State(app): State<App>, Me(me): Me, Body(report): Body<Report>) -> Result<Json<serde_json::Value>> {
    app.limiter.check(Who::User(me), rate::REPORT)?;
    let note = text::clean(&report.note, 0, 500, true, "bad_note")?;
    // Only what the reporter can see: reports must not reveal whether something exists.
    let (kind, target): (_, Uuid) = match (report.clip, report.comment, report.user) {
        (Some(clip), None, None) => ("clip", clips::find(&app, Some(me), clip).await?.id),
        (None, Some(comment), None) => (
            "comment",
            sqlx::query_scalar(
                "SELECT m.id FROM comments m JOIN clips c ON c.id = m.clip_id WHERE m.id = $1 AND can_see($2, c)",
            )
            .bind(comment)
            .bind(me)
            .fetch_one(&app.db)
            .await?,
        ),
        (None, None, Some(handle)) => (
            "user",
            sqlx::query_scalar("SELECT id FROM users WHERE handle = $1").bind(handle).fetch_one(&app.db).await?,
        ),
        _ => return Err(Error::Bad("bad_target")),
    };
    // Once closed it can be opened again: a clip may have changed since.
    sqlx::query(
        "INSERT INTO reports (id, reporter, kind, target, reason, note) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (reporter, kind, target) DO UPDATE
         SET reason = excluded.reason, note = excluded.note, created_at = now(), resolved_at = NULL
         WHERE reports.resolved_at IS NOT NULL",
    )
    .bind(Uuid::new_v4())
    .bind(me)
    .bind(kind)
    .bind(target)
    .bind(report.reason.name())
    .bind(note)
    .execute(&app.db)
    .await?;
    Ok(Json(serde_json::json!({ "received": true })))
}

/// From the page of a clip shared with a link, by somebody without an account. A few for
/// each clip are enough to look at it, and more would only fill the database.
pub async fn from_page(app: &App, who: Who, clip: Uuid, reason: Reason, note: &str) -> Result<()> {
    app.limiter.check(who, rate::REPORT)?;
    // Browsers send line breaks as two characters.
    let note = text::clean(&note.replace("\r\n", "\n"), 0, 500, true, "bad_note")?;
    let clip = clips::find(app, None, clip).await?.id;
    sqlx::query(
        "INSERT INTO reports (id, kind, target, reason, note) SELECT $1, 'clip', $2, $3, $4
         WHERE (SELECT count(*) FROM reports
                WHERE reporter IS NULL AND kind = 'clip' AND target = $2 AND resolved_at IS NULL) < 5",
    )
    .bind(Uuid::new_v4())
    .bind(clip)
    .bind(reason.name())
    .bind(note)
    .execute(&app.db)
    .await?;
    Ok(())
}
