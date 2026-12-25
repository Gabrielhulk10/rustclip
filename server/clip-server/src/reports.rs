use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::session::Me;
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::Body;
use crate::{App, clips, text};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Illegal,
    MinorSafety,
    Harassment,
    Copyright,
    Spam,
    Other,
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
    let reason = match report.reason {
        Reason::Illegal => "illegal",
        Reason::MinorSafety => "minor_safety",
        Reason::Harassment => "harassment",
        Reason::Copyright => "copyright",
        Reason::Spam => "spam",
        Reason::Other => "other",
    };
    sqlx::query(
        "INSERT INTO reports (id, reporter, kind, target, reason, note) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(me)
    .bind(kind)
    .bind(target)
    .bind(reason)
    .bind(note)
    .execute(&app.db)
    .await?;
    Ok(Json(serde_json::json!({ "received": true })))
}
