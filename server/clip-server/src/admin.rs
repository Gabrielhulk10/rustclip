//! Moderation from the server's own command line. The everyday part is also in the app, for
//! the accounts in MODERATORS: see `moderation`. Closing accounts is possible only here.

use sqlx::PgPool;
use uuid::Uuid;

pub const HELP: &str = "admin reports                 open reports
admin show clip|comment|user ID
admin resolve REPORT_ID       close a report
admin remove-clip CLIP_ID
admin remove-comment COMMENT_ID
admin ban HANDLE              signs out, hides clips, stops new sign-ins
admin unban HANDLE";

/// Text from people, made safe for a terminal.
fn plain(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

pub async fn run(db: &PgPool, args: &[&str]) -> Result<String, String> {
    let id = |text: &str| Uuid::parse_str(text).map_err(|_| format!("{text} is not an id"));
    let e = |e: sqlx::Error| e.to_string();
    let changed = match args {
        ["reports"] => {
            let rows: Vec<(Uuid, String, Uuid, String, String, String)> = sqlx::query_as(
                "SELECT id, kind, target, reason, note, to_char(created_at, 'YYYY-MM-DD HH24:MI')
                 FROM reports WHERE resolved_at IS NULL
                 ORDER BY reason <> 'minor_safety', reason <> 'illegal', created_at LIMIT 200",
            )
            .fetch_all(db)
            .await
            .map_err(e)?;
            let lines = rows.iter().map(|(id, kind, target, reason, note, at)| {
                format!("{at}  {reason}  {kind} {target}\n    report {id}  {}\n", plain(note))
            });
            return Ok(if rows.is_empty() { "No open reports.".into() } else { lines.collect() });
        }
        ["show", kind, target] => {
            let sql = match *kind {
                "clip" => {
                    "SELECT u.handle || ': ' || c.title || ' [' || c.visibility || '] ' || c.game
                     FROM clips c JOIN users u ON u.id = c.owner WHERE c.id = $1"
                }
                "comment" => {
                    "SELECT u.handle || ': ' || m.body FROM comments m JOIN users u ON u.id = m.author WHERE m.id = $1"
                }
                "user" => "SELECT handle || ' (' || display_name || ') ' || bio FROM users WHERE id = $1",
                _ => return Err(HELP.into()),
            };
            let text: Option<String> = sqlx::query_scalar(sql).bind(id(target)?).fetch_optional(db).await.map_err(e)?;
            return text.map(|t| plain(&t)).ok_or_else(|| "Not found.".into());
        }
        ["resolve", report] => {
            sqlx::query("UPDATE reports SET resolved_at = now() WHERE id = $1").bind(id(report)?).execute(db).await
        }
        ["remove-clip", clip] => sqlx::query("DELETE FROM clips WHERE id = $1").bind(id(clip)?).execute(db).await,
        ["remove-comment", comment] => {
            sqlx::query("DELETE FROM comments WHERE id = $1").bind(id(comment)?).execute(db).await
        }
        ["ban", handle] => {
            let done =
                sqlx::query("UPDATE users SET banned_at = now() WHERE handle = $1").bind(handle).execute(db).await;
            sqlx::query("DELETE FROM sessions s USING users u WHERE u.id = s.user_id AND u.banned_at IS NOT NULL")
                .execute(db)
                .await
                .map_err(e)?;
            done
        }
        ["unban", handle] => {
            sqlx::query("UPDATE users SET banned_at = NULL WHERE handle = $1").bind(handle).execute(db).await
        }
        _ => return Err(HELP.into()),
    };
    match changed.map_err(e)?.rows_affected() {
        0 => Err("Not found.".into()),
        _ => Ok("Done.".into()),
    }
}
