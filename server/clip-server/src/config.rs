//! Settings come from the environment. A secret can also come from a file, with
//! `NAME_FILE` instead of `NAME`, so that it never shows up in a process list.

use std::env;
use std::net::SocketAddr;

use url::Url;
use uuid::Uuid;

pub struct Config {
    pub listen: SocketAddr,
    /// Address people see, without a trailing slash.
    pub public_url: String,
    /// Proxies of the hosting service in front of this server. Each adds one entry to
    /// X-Forwarded-For, and anything before those can be invented. Zero: none.
    pub proxies: usize,
    pub discord: Option<DiscordApp>,
    pub storage: StorageConfig,
    pub limits: Limits,
    /// Accounts that see the reports in the app and take down what was reported.
    pub moderators: Vec<Uuid>,
    /// Development only: lets the server run without HTTPS on this computer.
    pub insecure: bool,
}

pub struct DiscordApp {
    pub client_id: String,
    pub client_secret: String,
}

/// A private bucket of a free plan without a payment card.
pub struct StorageConfig {
    pub endpoint: Url,
    pub bucket: String,
    pub region: String,
    pub key: String,
    pub secret: String,
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub user_clips: i64,
    /// Everybody together. With its picture a clip takes about 30 KB of the free database.
    pub total_clips: i64,
    pub copy_bytes: i64,
    pub copy_ms: i64,
    pub copy_days: i64,
    /// Copies online of one person, in bytes, and of everybody.
    pub user_bytes: i64,
    pub total_bytes: i64,
    /// In one day.
    pub user_uploads: i64,
    pub total_uploads: i64,
    pub user_views: i64,
    /// Everybody without an account.
    pub link_views: i64,
    pub total_views: i64,
}

const MB: i64 = 1_000_000;

impl Default for Limits {
    fn default() -> Self {
        Self {
            user_clips: 500,
            total_clips: 20_000,
            copy_bytes: 20 * MB,
            copy_ms: 3 * 60 * 1000,
            copy_days: 7,
            user_bytes: 300 * MB,
            // Backblaze gives 10 GB, and 1 GB of downloads a day: about 50 copies of the largest
            // size. An upload takes its space twice until it has been checked and cleaned up.
            total_bytes: 7000 * MB,
            user_uploads: 10,
            total_uploads: 80,
            user_views: 25,
            link_views: 25,
            total_views: 60,
        }
    }
}

pub fn read(name: &str) -> Result<Option<String>, String> {
    if let Ok(path) = env::var(format!("{name}_FILE")) {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{name}_FILE ({path}): {e}"))?;
        return Ok(Some(text.trim().to_owned()).filter(|t| !t.is_empty()));
    }
    Ok(env::var(name).ok().filter(|t| !t.is_empty()))
}

pub fn required(name: &str) -> Result<String, String> {
    read(name)?.ok_or_else(|| format!("{name} is missing"))
}

fn number(name: &str, default: i64) -> Result<i64, String> {
    match read(name)? {
        Some(text) => text.parse().ok().filter(|n| *n >= 0).ok_or_else(|| format!("{name} is not a number")),
        None => Ok(default),
    }
}

fn flag(name: &str) -> Result<bool, String> {
    Ok(read(name)?.as_deref() == Some("true"))
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let insecure = flag("INSECURE_DEV")?;
        let public_url = required("PUBLIC_URL")?.trim_end_matches('/').to_owned();
        if !insecure && !public_url.starts_with("https://") {
            return Err("PUBLIC_URL must start with https://".into());
        }
        let endpoint = Url::parse(&required("S3_ENDPOINT")?).map_err(|e| format!("S3_ENDPOINT: {e}"))?;
        if !insecure && endpoint.scheme() != "https" {
            return Err("S3_ENDPOINT must start with https://".into());
        }
        let discord = match read("DISCORD_CLIENT_ID")? {
            Some(client_id) => Some(DiscordApp { client_id, client_secret: required("DISCORD_CLIENT_SECRET")? }),
            None => None,
        };
        let moderators = read("MODERATORS")?
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| id.parse().map_err(|_| format!("MODERATORS: {id} is not the id of an account")))
            .collect::<Result<_, _>>()?;
        let d = Limits::default();
        Ok(Self {
            listen: read("LISTEN")?
                .unwrap_or_else(|| "127.0.0.1:8080".into())
                .parse()
                .map_err(|e| format!("LISTEN: {e}"))?,
            public_url,
            proxies: number("PROXIES", 0)? as usize,
            discord,
            storage: StorageConfig {
                endpoint,
                bucket: required("S3_BUCKET")?,
                region: read("S3_REGION")?.unwrap_or_else(|| "auto".into()),
                key: required("S3_ACCESS_KEY")?,
                secret: required("S3_SECRET_KEY")?,
            },
            limits: Limits {
                user_clips: number("MAX_USER_CLIPS", d.user_clips)?,
                total_clips: number("MAX_TOTAL_CLIPS", d.total_clips)?,
                copy_bytes: number("COPY_MB", d.copy_bytes / MB)?.saturating_mul(MB),
                copy_ms: number("COPY_SECONDS", d.copy_ms / 1000)?.saturating_mul(1000),
                copy_days: number("COPY_DAYS", d.copy_days)?,
                user_bytes: number("USER_MB", d.user_bytes / MB)?.saturating_mul(MB),
                total_bytes: number("TOTAL_MB", d.total_bytes / MB)?.saturating_mul(MB),
                user_uploads: number("USER_UPLOADS_A_DAY", d.user_uploads)?,
                total_uploads: number("TOTAL_UPLOADS_A_DAY", d.total_uploads)?,
                user_views: number("USER_VIEWS_A_DAY", d.user_views)?,
                link_views: number("LINK_VIEWS_A_DAY", d.link_views)?,
                total_views: number("TOTAL_VIEWS_A_DAY", d.total_views)?,
            },
            moderators,
            insecure,
        })
    }
}
