use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

pub async fn migrate(owner_url: &str) -> Result<(), String> {
    let pool = PgPoolOptions::new().max_connections(1).connect(owner_url).await.map_err(|e| e.to_string())?;
    let done = sqlx::migrate!().run(&pool).await.map_err(|e| e.to_string());
    pool.close().await;
    done
}

/// Across the internet the connection must be encrypted and the database must prove who it is.
pub fn is_protected(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| u.query_pairs().any(|(k, v)| k == "sslmode" && v == "verify-full"))
}

pub async fn connect(url: &str) -> Result<PgPool, String> {
    let pool = PgPoolOptions::new()
        .max_connections(8)
        // Lets the free database fall asleep when nobody is using it.
        .idle_timeout(Duration::from_secs(60))
        .acquire_timeout(Duration::from_secs(5))
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::raw_sql("SET statement_timeout = '10s'; SET idle_in_transaction_session_timeout = '30s'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .map_err(|e| e.to_string())?;
    // A bug in the server must not be able to change tables or read other databases.
    let powerful: bool = sqlx::query_scalar(
        "SELECT rolsuper OR rolcreaterole OR rolcreatedb OR has_schema_privilege('public', 'CREATE')
         FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&pool)
    .await
    .map_err(|e| e.to_string())?;
    if powerful {
        return Err("DATABASE_URL must use the limited role clip_app, not the owner of the database".into());
    }
    Ok(pool)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_file_for_neon_holds_every_migration() {
        let file = include_str!("../neon.sql");
        for m in sqlx::migrate!().iter() {
            let checksum: String = m.checksum.iter().map(|b| format!("{b:02x}")).collect();
            assert!(file.contains(m.sql.as_str()), "{} is missing", m.version);
            assert!(file.contains(&format!("({}, '{}', true, '\\x{checksum}'", m.version, m.description)));
        }
    }
}
