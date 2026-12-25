//! Discord, OAuth2 authorization code with PKCE. Only the `identify` permission:
//! no e-mail, no servers, no messages.

use serde::Deserialize;
use url::Url;

use super::Identity;
use crate::error::{Error, Result};
use crate::{App, secret, text};

pub fn login_url(app: &App, callback: &str, state: &str, pkce: &str) -> Result<Url> {
    let discord = app.config.discord.as_ref().ok_or(Error::NotFound)?;
    Url::parse_with_params(
        &app.providers.discord_authorize,
        [
            ("response_type", "code"),
            ("client_id", &discord.client_id),
            ("scope", "identify"),
            ("redirect_uri", callback),
            ("state", state),
            ("code_challenge", &secret::challenge(pkce)),
            ("code_challenge_method", "S256"),
        ],
    )
    .map_err(|e| Error::Internal(e.to_string()))
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}

#[derive(Deserialize)]
struct Account {
    id: String,
    username: String,
    global_name: Option<String>,
    avatar: Option<String>,
}

fn failed(e: reqwest::Error) -> Error {
    tracing::warn!("discord: {}", e.without_url());
    Error::Upstream("discord_unavailable")
}

pub async fn verify(app: &App, callback: &str, code: &str, pkce: &str) -> Result<Identity> {
    let discord = app.config.discord.as_ref().ok_or(Error::NotFound)?;
    let api = &app.providers.discord_api;
    let token: Token = app
        .http
        .post(format!("{api}/oauth2/token"))
        .basic_auth(&discord.client_id, Some(&discord.client_secret))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", callback),
            ("code_verifier", pkce),
        ])
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(failed)?
        .json()
        .await
        .map_err(failed)?;

    let account = app.http.get(format!("{api}/users/@me")).bearer_auth(&token.access_token).send().await;

    // We asked who this is and need nothing else: give the permission back at once.
    let revoked = app
        .http
        .post(format!("{api}/oauth2/token/revoke"))
        .basic_auth(&discord.client_id, Some(&discord.client_secret))
        .form(&[("token", token.access_token.as_str()), ("token_type_hint", "access_token")])
        .send()
        .await
        .and_then(|r| r.error_for_status());
    if let Err(e) = revoked {
        tracing::warn!("discord revoke: {}", e.without_url());
    }

    let account: Account = account.and_then(|r| r.error_for_status()).map_err(failed)?.json().await.map_err(failed)?;
    identity(account).ok_or(Error::Upstream("discord_unavailable"))
}

fn identity(account: Account) -> Option<Identity> {
    let id = account.id;
    if !(15..=20).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let avatar_url = account
        .avatar
        .filter(|a| a.len() <= 40 && a.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
        .filter(|a| !a.is_empty())
        .map(|a| format!("https://cdn.discordapp.com/avatars/{id}/{a}.png"));
    let name = text::display_name(account.global_name.as_deref().unwrap_or(&account.username));
    Some(Identity { id, name, avatar_url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_trusts_the_shape_of_the_answer() {
        let account = |id: &str, avatar: &str| Account {
            id: id.into(),
            username: "u".into(),
            global_name: None,
            avatar: Some(avatar.into()),
        };
        let good = identity(account("80351110224678912", "a_1269e74af4df7417b13759eae50c83dc")).unwrap();
        assert!(good.avatar_url.unwrap().ends_with("/80351110224678912/a_1269e74af4df7417b13759eae50c83dc.png"));
        assert!(identity(account("80351110224678912", "../../x")).unwrap().avatar_url.is_none());
        assert!(identity(account("1 OR 1=1", "a")).is_none());
    }
}
