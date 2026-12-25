use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::de::DeserializeOwned;
use serde::Serialize;
use ureq::http::{Method, Request, Response};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, Body, SendBody};

use crate::{keep, Error, Result};

const MAX_ANSWER: u64 = 4 * 1024 * 1024;
const MAX_PICTURE: u64 = 8 * 1024 * 1024;

pub struct Online {
    /// For example `https://clip.example`, without a trailing slash.
    pub(crate) server: String,
    pub(crate) agent: Agent,
    /// Name of the entry in Credential Manager.
    entry: String,
    token: Mutex<Option<String>>,
}

pub(crate) fn offline(e: ureq::Error) -> Error {
    Error::Offline(e.to_string())
}

/// Plain HTTP only towards this same computer, for development.
pub(crate) fn is_safe(url: &str) -> bool {
    let local = url.strip_prefix("http://127.0.0.1:").map(|rest| rest.split('/').next().unwrap_or(""));
    url.starts_with("https://") || local.is_some_and(|port| port.parse::<u16>().is_ok())
}

/// A name or id that goes in an address. Anything else could change which call is made.
pub(crate) fn part(text: &str) -> Result<&str> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if !text.is_empty() && text.len() <= 64 && text.bytes().all(plain) {
        Ok(text)
    } else {
        Err(Error::Refused("not_found".into()))
    }
}

impl Online {
    /// `app` names the entry in Credential Manager. Brings back the session of the last time.
    pub fn open(app: &str, server: &str) -> Result<Self> {
        let server = server.trim_end_matches('/').to_owned();
        if !is_safe(&server) {
            return Err(Error::Refused("server_must_use_https".into()));
        }
        let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
        let agent = Agent::config_builder()
            .tls_config(tls)
            // The session must never follow a redirect to another site.
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent(concat!("clip-online/", env!("CARGO_PKG_VERSION")))
            .build()
            .new_agent();
        // One entry for each server: a session is never sent to a different one.
        let entry = format!("{app} {server}");
        let token = keep::load(&entry)?.filter(|t| !t.is_empty());
        Ok(Self { server, agent, entry, token: Mutex::new(token) })
    }

    /// Whether there is a session. The server may still have ended it.
    pub fn signed_in(&self) -> bool {
        self.token().is_some()
    }

    fn token(&self) -> Option<String> {
        self.token.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn set_token(&self, token: String) -> Result<()> {
        keep::save(&self.entry, &token)?;
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
        Ok(())
    }

    /// Forgets the session, unless a newer one took its place meanwhile.
    pub(crate) fn drop_token(&self, old: &str) -> Result<()> {
        let mut token = self.token.lock().unwrap_or_else(|e| e.into_inner());
        if token.as_deref() == Some(old) {
            *token = None;
            // The window and `clip-share.exe` keep one entry: the other may have signed in again.
            if keep::load(&self.entry)?.as_deref() == Some(old) {
                keep::forget(&self.entry)?;
            }
        }
        Ok(())
    }

    /// The secret that identifies this PC for this account, made the first time. It is
    /// kept like the session, and signing out does not remove it.
    pub fn pc_secret(&self, account: &str) -> Result<[u8; 32]> {
        let entry = format!("{} pc {account}", self.entry);
        if let Some(secret) = keep::load(&entry)?.and_then(|t| URL_SAFE_NO_PAD.decode(t).ok()?.try_into().ok()) {
            return Ok(secret);
        }
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|e| Error::Local(std::io::Error::other(e.to_string())))?;
        keep::save(&entry, &URL_SAFE_NO_PAD.encode(secret))?;
        Ok(secret)
    }

    /// Ends the session here, and on the server if it can be reached.
    pub fn sign_out(&self) -> Result<()> {
        let Some(token) = self.token() else { return Ok(()) };
        let told = self.call::<()>(Method::POST, "/v1/logout", None, None);
        self.drop_token(&token)?;
        match told {
            Err(Error::SignedOut) => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// One call, with the session if there is one.
    pub(crate) fn call<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>> {
        let token = self.token();
        let mut request = Request::builder().method(method).uri(format!("{}{path}", self.server));
        if let Some(token) = &token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let bytes = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                serde_json::to_vec(body).map_err(|e| Error::Local(e.into()))?
            }
            None => Vec::new(),
        };
        let answer = self.run(request, SendBody::from_reader(&mut bytes.as_slice()), bytes.len(), timeout)?;
        let result = read(answer);
        if let (Err(Error::SignedOut), Some(token)) = (&result, &token) {
            self.drop_token(token)?;
        }
        result
    }

    /// Replaces the picture of a clip with a JPEG up to 256 KB, 1280 pixels a side.
    pub fn set_picture(&self, clip: &str, jpeg: &[u8]) -> Result<()> {
        let token = self.token().ok_or(Error::SignedOut)?;
        let request = Request::builder()
            .method(Method::PUT)
            .uri(format!("{}/v1/clips/{}/thumbnail", self.server, part(clip)?))
            .header("authorization", format!("Bearer {token}"));
        let mut body = jpeg;
        read(self.run(request, SendBody::from_reader(&mut body), jpeg.len(), None)?).map(|_| ())
    }

    pub(crate) fn run(
        &self,
        request: ureq::http::request::Builder,
        body: SendBody<'_>,
        length: usize,
        timeout: Option<Duration>,
    ) -> Result<Response<Body>> {
        let request = request.header("content-length", length).body(body).map_err(|e| offline(e.into()))?;
        let request = self.agent.configure_request(request).timeout_global(timeout.or(Some(Duration::from_secs(30))));
        self.agent.run(request.build()).map_err(offline)
    }

    /// The free server sleeps when nobody uses it, and takes about a minute to wake up.
    pub fn wake(&self) -> Result<()> {
        self.call::<()>(Method::GET, "/health", None, Some(Duration::from_secs(120))).map(|_| ())
    }

    pub(crate) fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        parse(&self.call::<()>(Method::GET, path, None, None)?)
    }

    pub(crate) fn send<B: Serialize, T: DeserializeOwned>(&self, method: Method, path: &str, body: &B) -> Result<T> {
        parse(&self.call(method, path, Some(body), None)?)
    }

    pub(crate) fn act(&self, method: Method, path: &str) -> Result<()> {
        self.call::<()>(method, path, None, None).map(|_| ())
    }

    /// The bytes of an avatar. The session is not sent.
    pub fn picture(&self, url: &str) -> Result<Vec<u8>> {
        if !is_safe(url) {
            return Err(Error::Refused("bad_address".into()));
        }
        let answer = self.agent.get(url).call().map_err(offline)?;
        if !answer.status().is_success() {
            return Err(Error::Refused("not_found".into()));
        }
        body(answer, MAX_PICTURE)
    }
}

pub(crate) fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|e| Error::Offline(format!("unexpected answer: {e}")))
}

fn body(answer: Response<Body>, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut reader = answer.into_body().into_reader().take(max + 1);
    reader.read_to_end(&mut bytes).map_err(|e| Error::Offline(e.to_string()))?;
    if bytes.len() as u64 > max {
        Err(Error::Offline("answer too long".into()))
    } else {
        Ok(bytes)
    }
}

/// Turns an answer of our server into its content or an error.
pub(crate) fn read(answer: Response<Body>) -> Result<Vec<u8>> {
    #[derive(serde::Deserialize)]
    struct Refusal {
        error: String,
    }
    let status = answer.status();
    let bytes = body(answer, MAX_ANSWER)?;
    if status.is_success() {
        return Ok(bytes);
    }
    let code = serde_json::from_slice::<Refusal>(&bytes).map(|r| r.error);
    Err(match (status.as_u16(), code) {
        (401, _) => Error::SignedOut,
        (_, Ok(code)) if code == "login_again" => Error::LoginAgain,
        (_, Ok(code)) if !status.is_server_error() || status == 507 => Error::Refused(code),
        (_, Ok(code)) => Error::Offline(code),
        _ => Error::Offline(format!("status {status}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_this_computer() {
        for good in ["https://clip.example", "http://127.0.0.1:8080", "http://127.0.0.1:8080/x"] {
            assert!(is_safe(good), "{good}");
        }
        for bad in [
            "http://clip.example",
            "http://127.0.0.1:80@evil.example",
            "http://127.0.0.1.evil.example",
            "file:///c:/x",
            "",
        ] {
            assert!(!is_safe(bad), "{bad}");
        }
        assert!(Online::open("test", "http://clip.example").is_err());
    }

    #[test]
    fn names_cannot_change_the_address() {
        assert!(part("player_01").is_ok());
        for bad in ["", "..", "a/b", "a?b", "a%2fb", "a b", "à"] {
            assert!(part(bad).is_err(), "{bad}");
        }
    }
}
