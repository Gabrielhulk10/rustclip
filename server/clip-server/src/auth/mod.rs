//! Sign-in with Discord or Steam. There are no passwords here.
//!
//! 1. The app invents a secret, listens on 127.0.0.1 and opens the browser on
//!    `/v1/login/{provider}` with the hash of that secret.
//! 2. The person signs in on the provider's own site, which sends the browser back here.
//! 3. The answer is checked with the provider, and the browser is sent to the app
//!    with a code that works once, for two minutes.
//! 4. The app trades code and secret for its session. A stolen code is useless
//!    without the secret, and a sign-in link sent to somebody else only talks to that
//!    person's own computer.

mod discord;
pub mod session;
mod steam;

use axum::Json;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::{Body, Ip, Path, Query};
use crate::{App, page, secret, text};

/// Fixed addresses. They are not settings, so that no mistake in the
/// configuration can send people to another site.
pub struct Providers {
    pub discord_authorize: String,
    pub discord_api: String,
    pub steam: String,
}

impl Default for Providers {
    fn default() -> Self {
        Self {
            discord_authorize: "https://discord.com/oauth2/authorize".into(),
            discord_api: "https://discord.com/api/v10".into(),
            steam: "https://steamcommunity.com/openid/login".into(),
        }
    }
}

/// Who the provider says this person is.
pub struct Identity {
    pub id: String,
    pub name: String,
    pub avatar_url: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Discord,
    Steam,
}

impl Provider {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "discord" => Ok(Self::Discord),
            "steam" => Ok(Self::Steam),
            _ => Err(Error::NotFound),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Steam => "steam",
        }
    }
}

const COOKIE: &str = "__Host-login";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    port: u16,
    challenge: String,
}

pub async fn start(
    State(app): State<App>,
    Ip(ip): Ip,
    Path(provider): Path<String>,
    Query(start): Query<Start>,
) -> Result<Response> {
    app.limiter.check(Who::Ip(ip), rate::LOGIN)?;
    let provider = Provider::parse(&provider)?;
    let challenge = secret::parse_challenge(&start.challenge).ok_or(Error::Bad("bad_challenge"))?;
    if start.port < 1024 {
        return Err(Error::Bad("bad_port"));
    }
    let (state, browser, pkce) = (secret::random()?, secret::random()?, secret::random()?);
    let callback = callback_url(&app, provider);
    let address = match provider {
        Provider::Discord => discord::login_url(&app, &callback, &state, &pkce)?,
        Provider::Steam => steam::login_url(&app, &format!("{callback}?state={state}"))?,
    };
    sqlx::query(
        "INSERT INTO login_attempts (state_hash, browser_hash, provider, pkce, challenge, port, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, now() + interval '10 minutes')",
    )
    .bind(secret::hash(&state))
    .bind(secret::hash(&browser))
    .bind(provider.name())
    .bind(&pkce)
    .bind(challenge)
    .bind(i32::from(start.port))
    .execute(&app.db)
    .await?;

    // Ties the attempt to this browser: nobody can finish it from another one.
    let cookie = format!("{COOKIE}={browser}; Path=/; Max-Age=600; Secure; HttpOnly; SameSite=Lax");
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to(address.as_str())).into_response())
}

fn callback_url(app: &App, provider: Provider) -> String {
    format!("{}/v1/login/{}/callback", app.config.public_url, provider.name())
}

fn login_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

/// The provider sends the browser here. People see this step, so errors are a page.
pub async fn callback(
    State(app): State<App>,
    Ip(ip): Ip,
    Path(provider): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    match finish(&app, ip, &provider, query.as_deref().unwrap_or(""), &headers).await {
        Ok(address) => {
            let mut response = Redirect::to(&address).into_response();
            let gone = format!("{COOKIE}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Lax");
            if let Ok(value) = HeaderValue::from_str(&gone) {
                response.headers_mut().insert(header::SET_COOKIE, value);
            }
            response
        }
        Err(e) => {
            e.log();
            page::login_failed(e.code().0)
        }
    }
}

/// Query parameters, refusing repeated ones: two readers could pick different copies.
fn unique_params(query: &str) -> Result<Vec<(String, String)>> {
    let mut params: Vec<(String, String)> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if params.len() == 40 || params.iter().any(|p| p.0 == k) {
            return Err(Error::Bad("bad_query"));
        }
        params.push((k.into_owned(), v.into_owned()));
    }
    Ok(params)
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Result<&'a str> {
    params.iter().find(|p| p.0 == name).map(|p| p.1.as_str()).ok_or(Error::Bad("bad_query"))
}

async fn finish(app: &App, ip: std::net::IpAddr, provider: &str, query: &str, headers: &HeaderMap) -> Result<String> {
    app.limiter.check(Who::Ip(ip), rate::LOGIN)?;
    let provider = Provider::parse(provider)?;
    let params = unique_params(query)?;
    let state = param(&params, "state")?;
    let browser = login_cookie(headers).ok_or(Error::Bad("bad_state"))?;

    // Deleting while reading makes the attempt usable once, even by two requests together.
    let (pkce, challenge, port): (String, Vec<u8>, i32) = sqlx::query_as(
        "DELETE FROM login_attempts
         WHERE state_hash = $1 AND browser_hash = $2 AND provider = $3 AND expires_at > now()
         RETURNING pkce, challenge, port",
    )
    .bind(secret::hash(state))
    .bind(secret::hash(browser))
    .bind(provider.name())
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::Bad("bad_state"))?;

    let callback = callback_url(app, provider);
    let who = match provider {
        Provider::Discord => discord::verify(app, &callback, param(&params, "code")?, &pkce).await?,
        Provider::Steam => steam::verify(app, &format!("{callback}?state={state}"), &params).await?,
    };

    let code = secret::random()?;
    sqlx::query(
        "INSERT INTO login_codes (code_hash, provider, provider_id, name, avatar_url, challenge, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, now() + interval '2 minutes')",
    )
    .bind(secret::hash(&code))
    .bind(provider.name())
    .bind(&who.id)
    .bind(&who.name)
    .bind(&who.avatar_url)
    .bind(challenge)
    .execute(&app.db)
    .await?;
    Ok(format!("http://127.0.0.1:{port}/callback?code={code}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    code: String,
    verifier: String,
    #[serde(default)]
    device: String,
}

#[derive(sqlx::FromRow)]
struct Verified {
    provider: String,
    provider_id: String,
    name: String,
    avatar_url: Option<String>,
    challenge: Vec<u8>,
}

/// Uses up the code, right or wrong as the verifier may be.
async fn redeem(app: &App, exchange: &Exchange) -> Result<Verified> {
    let found: Option<Verified> = sqlx::query_as(
        "DELETE FROM login_codes WHERE code_hash = $1 AND expires_at > now()
         RETURNING provider, provider_id, name, avatar_url, challenge",
    )
    .bind(secret::hash(&exchange.code))
    .fetch_optional(&app.db)
    .await?;
    found.filter(|v| secret::same(&secret::hash(&exchange.verifier), &v.challenge)).ok_or(Error::Unauthorized)
}

#[derive(Serialize)]
pub struct SignedIn {
    token: String,
    /// True the first time: the app can propose choosing a name.
    new_account: bool,
}

pub async fn exchange(State(app): State<App>, Ip(ip): Ip, Body(body): Body<Exchange>) -> Result<Json<SignedIn>> {
    app.limiter.check(Who::Ip(ip), rate::LOGIN)?;
    let device = text::clean(&body.device, 0, 60, false, "bad_device")?;
    let who = redeem(&app, &body).await?;
    let (user, new_account) = find_or_create(&app, &who).await?;
    let token = session::create(&app, user, &device).await?;
    Ok(Json(SignedIn { token, new_account }))
}

async fn owner_of(app: &App, who: &Verified) -> Result<Option<(Uuid, bool)>> {
    Ok(sqlx::query_as(
        "SELECT u.id, u.banned_at IS NOT NULL FROM identities i JOIN users u ON u.id = i.user_id
         WHERE i.provider = $1 AND i.provider_id = $2",
    )
    .bind(&who.provider)
    .bind(&who.provider_id)
    .fetch_optional(&app.db)
    .await?)
}

async fn find_or_create(app: &App, who: &Verified) -> Result<(Uuid, bool)> {
    for _ in 0..3 {
        if let Some((user, banned)) = owner_of(app, who).await? {
            if banned {
                return Err(Error::Banned);
            }
            if who.avatar_url.is_some() {
                sqlx::query("UPDATE users SET avatar_url = $2 WHERE id = $1")
                    .bind(user)
                    .bind(&who.avatar_url)
                    .execute(&app.db)
                    .await?;
            }
            return Ok((user, false));
        }
        let user = Uuid::new_v4();
        let handle = format!("player_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let mut tx = app.db.begin().await?;
        sqlx::query("INSERT INTO users (id, handle, display_name, avatar_url) VALUES ($1, $2, $3, $4)")
            .bind(user)
            .bind(handle)
            .bind(&who.name)
            .bind(&who.avatar_url)
            .execute(&mut *tx)
            .await?;
        if add_identity(&mut tx, who, user).await? {
            tx.commit().await?;
            return Ok((user, true));
        }
        // The same person signed in twice at once: use the account just made.
        tx.rollback().await?;
    }
    Err(Error::Internal("account creation keeps colliding".into()))
}

async fn add_identity(db: &mut sqlx::PgConnection, who: &Verified, user: Uuid) -> Result<bool> {
    let done = sqlx::query(
        "INSERT INTO identities (provider, provider_id, user_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(&who.provider)
    .bind(&who.provider_id)
    .bind(user)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Adds the second provider to the account in use. Finishing with the session token,
/// not with a link, means nobody can be tricked into linking their Steam to a stranger.
pub async fn link(
    State(app): State<App>,
    session::Recent(me): session::Recent,
    Body(body): Body<Exchange>,
) -> Result<Json<serde_json::Value>> {
    app.limiter.check(Who::User(me), rate::LOGIN)?;
    let who = redeem(&app, &body).await?;
    if !add_identity(&mut *app.db.acquire().await?, &who, me).await? {
        return match owner_of(&app, &who).await? {
            Some((user, _)) if user == me => Ok(Json(serde_json::json!({ "linked": who.provider }))),
            _ => Err(Error::Conflict("already_linked")),
        };
    }
    Ok(Json(serde_json::json!({ "linked": who.provider })))
}

pub async fn unlink(
    State(app): State<App>,
    session::Recent(me): session::Recent,
    Path(provider): Path<String>,
) -> Result<Json<serde_json::Value>> {
    let provider = Provider::parse(&provider)?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE").bind(me).execute(&mut *tx).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identities WHERE user_id = $1").bind(me).fetch_one(&mut *tx).await?;
    if count < 2 {
        return Err(Error::Conflict("last_login"));
    }
    sqlx::query("DELETE FROM identities WHERE user_id = $1 AND provider = $2")
        .bind(me)
        .bind(provider.name())
        .execute(&mut *tx)
        .await?;
    if provider == Provider::Discord {
        sqlx::query("UPDATE users SET avatar_url = NULL WHERE id = $1").bind(me).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "unlinked": provider.name() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_parameters_are_refused() {
        assert!(unique_params("state=a&code=b").is_ok());
        assert!(unique_params("state=a&state=b").is_err());
        assert!(unique_params("state=a&st%61te=b").is_err());
    }

    #[test]
    fn finds_only_our_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "x__Host-login=no; __Host-login=yes".parse().unwrap());
        assert_eq!(login_cookie(&headers), Some("yes"));
        headers.insert(header::COOKIE, "__Host-loginx=no".parse().unwrap());
        assert_eq!(login_cookie(&headers), None);
    }
}
