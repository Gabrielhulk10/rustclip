//! Cleaning, once an hour. More often would keep the free database awake for nothing:
//! everything here is already ignored by the queries once it has expired.

use std::time::Duration;

use crate::{App, error::Result};

pub async fn run(app: App) {
    let mut tick = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        tick.tick().await;
        app.limiter.sweep();
        app.presence.sweep();
        app.views.sweep();
        if let Err(e) = clean(&app).await {
            e.log();
        }
    }
}

pub async fn clean(app: &App) -> Result<()> {
    for sql in [
        "DELETE FROM login_attempts WHERE expires_at < now()",
        "DELETE FROM login_codes WHERE expires_at < now()",
        "DELETE FROM sessions WHERE expires_at < now()",
        "DELETE FROM tickets WHERE expires_at < now()",
        "DELETE FROM copies WHERE status = 'ready' AND expires_at < now()",
        // Uploads never finished, or interrupted by a restart, and cards that never had a video.
        "DELETE FROM copies WHERE status <> 'ready' AND created_at < now() - interval '1 hour'",
        "DELETE FROM clips WHERE NOT shown AND created_at < now() - interval '1 day'",
        "DELETE FROM daily WHERE day < current_date - 1",
        // What was reported is gone: nothing is left to decide.
        "UPDATE reports r SET resolved_at = now() WHERE resolved_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM clips WHERE id = r.target)
           AND NOT EXISTS (SELECT 1 FROM comments WHERE id = r.target)
           AND NOT EXISTS (SELECT 1 FROM users WHERE id = r.target)",
        "DELETE FROM reports WHERE resolved_at < now() - interval '1 year'",
    ] {
        sqlx::query(sql).execute(&app.db).await?;
    }
    remove_files(app).await
}

/// Removes from the storage the files that nothing uses any more.
pub async fn remove_files(app: &App) -> Result<()> {
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT key FROM deleted_files WHERE not_before <= now() ORDER BY not_before LIMIT 500")
            .fetch_all(&app.db)
            .await?;
    for key in keys {
        app.storage.delete(&key).await?;
        sqlx::query("DELETE FROM deleted_files WHERE key = $1").bind(&key).execute(&app.db).await?;
    }
    Ok(())
}
