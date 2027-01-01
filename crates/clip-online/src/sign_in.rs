//! Sign-in in the person's own browser, where they are often signed in to Discord or
//! Steam already. The app never sees a password. The steps are explained in the
//! server's `auth` module.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use clip_lang::t;
use ureq::http::Method;

use crate::http::part;
use crate::{Error, Online, Result};

const PATIENCE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Discord,
    Steam,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Steam => "steam",
        }
    }
}

#[derive(Serialize)]
struct Exchange<'a> {
    code: &'a str,
    verifier: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<&'a str>,
}

#[derive(Deserialize)]
struct SignedIn {
    token: String,
    new_account: bool,
}

impl Online {
    /// Opens the browser and waits until the person comes back, `stop` is set, or ten
    /// minutes pass. True for a new account: propose choosing a name.
    ///
    /// `open` is normally [`open_browser`].
    pub fn sign_in(
        &self,
        provider: Provider,
        device: &str,
        open: impl FnOnce(&str) -> std::io::Result<()>,
        stop: &AtomicBool,
    ) -> Result<bool> {
        let device: String = device.chars().filter(|c| !c.is_control()).take(60).collect();
        let answer: SignedIn = self.through_browser(provider, open, stop, |code, verifier| {
            self.send(Method::POST, "/v1/auth/exchange", &Exchange { code, verifier, device: Some(&device) })
        })?;
        self.set_token(answer.token)?;
        Ok(answer.new_account)
    }

    /// Adds the other provider to the account in use.
    pub fn link(
        &self,
        provider: Provider,
        open: impl FnOnce(&str) -> std::io::Result<()>,
        stop: &AtomicBool,
    ) -> Result<()> {
        self.through_browser(provider, open, stop, |code, verifier| {
            let body = Exchange { code, verifier, device: None };
            self.call(Method::POST, "/v1/auth/link", Some(&body), None).map(|_| ())
        })
    }

    pub fn unlink(&self, provider: Provider) -> Result<()> {
        self.act(Method::DELETE, &format!("/v1/auth/link/{}", provider.name()))
    }

    fn through_browser<T>(
        &self,
        provider: Provider,
        open: impl FnOnce(&str) -> std::io::Result<()>,
        stop: &AtomicBool,
        mut redeem: impl FnMut(&str, &str) -> Result<T>,
    ) -> Result<T> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|e| Error::Local(std::io::Error::other(e.to_string())))?;
        let verifier = URL_SAFE_NO_PAD.encode(random);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

        // Only this computer can reach it, and only until the sign-in ends.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        open(&format!("{}/v1/login/{}?port={port}&challenge={challenge}", self.server, provider.name()))?;

        let start = Instant::now();
        while start.elapsed() < PATIENCE && !stop.load(Ordering::Relaxed) {
            let Ok((mut browser, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let Some(code) = read_code(&mut browser, port) else {
                respond(&mut browser, "404 Not Found", t("Pagina non trovata"), "");
                continue;
            };
            match redeem(&code, &verifier) {
                Ok(done) => {
                    respond(&mut browser, "200 OK", t("Fatto"), t("Puoi chiudere questa pagina e tornare all'app."));
                    return Ok(done);
                }
                // A page open in the browser could send invented codes here: they are
                // worth nothing without the verifier, and must not end the real sign-in.
                Err(Error::SignedOut) => {
                    respond(&mut browser, "400 Bad Request", t("Accesso non riuscito"), t("Torna nell'app e riprova."));
                }
                Err(e) => {
                    respond(&mut browser, "400 Bad Request", t("Accesso non riuscito"), t("Torna nell'app e riprova."));
                    return Err(e);
                }
            }
        }
        Err(Error::Cancelled)
    }
}

/// The code in `GET /callback?code=...`, if the request is really for us.
fn read_code(browser: &mut TcpStream, port: u16) -> Option<String> {
    browser.set_nonblocking(false).ok()?;
    browser.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    browser.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let (mut request, mut chunk) = (Vec::new(), [0u8; 2048]);
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = browser.read(&mut chunk).ok()?;
        request.extend_from_slice(&chunk[..n]);
        if n == 0 || request.len() > 32 * 1024 || Instant::now() > deadline {
            return None;
        }
    }
    parse_request(&String::from_utf8_lossy(&request), port)
}

fn parse_request(request: &str, port: u16) -> Option<String> {
    let mut lines = request.split("\r\n");
    let code = lines.next()?.strip_prefix("GET /callback?code=")?.strip_suffix(" HTTP/1.1")?;
    // Another name for this computer means a site is pretending to be local.
    let host = lines.find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("host")))?.1.trim();
    (host == format!("127.0.0.1:{port}") && code.len() == 43 && part(code).is_ok()).then(|| code.to_owned())
}

fn respond(browser: &mut TcpStream, status: &str, title: &str, text: &str) {
    let html = format!(
        "<!doctype html><html lang=\"it\"><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{background:#0b0d0c;color:#e9eeeb;font:18px system-ui;text-align:center;padding-top:20vh}}</style>\
         <h1>{title}</h1><p>{text}</p></html>"
    );
    // If the browser has gone away there is nobody left to tell.
    let _ = write!(
        browser,
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\
         cache-control: no-store\r\nreferrer-policy: no-referrer\r\nx-content-type-options: nosniff\r\n\
         content-security-policy: default-src 'none'; style-src 'unsafe-inline'\r\n\r\n{html}",
        html.len()
    );
}

/// Opens the person's usual browser.
#[cfg(windows)]
pub fn open_browser(url: &str) -> std::io::Result<()> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // ShellExecute also starts programs: give it nothing but web addresses.
    if !crate::http::is_safe(url) {
        return Err(std::io::Error::other("not a web address"));
    }
    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    // SAFETY: both strings end with zero and outlive the call.
    let done = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(url.as_ptr()), None, None, SW_SHOWNORMAL) };
    // Values up to 32 are errors.
    if done.0 as usize > 32 {
        Ok(())
    } else {
        Err(std::io::Error::other("the browser did not open"))
    }
}

#[cfg(not(windows))]
pub fn open_browser(_: &str) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_its_own_callback() {
        let code = "a".repeat(43);
        let ask =
            |line: &str, host: &str| parse_request(&format!("{line}\r\nAccept: */*\r\nHost: {host}\r\n\r\n"), 5000);
        let good = format!("GET /callback?code={code} HTTP/1.1");
        assert_eq!(ask(&good, "127.0.0.1:5000"), Some(code.clone()));
        assert_eq!(ask(&good, "evil.example:5000"), None);
        assert_eq!(ask(&good, "127.0.0.1:5001"), None);
        assert_eq!(ask("GET /favicon.ico HTTP/1.1", "127.0.0.1:5000"), None);
        assert_eq!(ask("GET /callback?code=short HTTP/1.1", "127.0.0.1:5000"), None);
        assert_eq!(ask(&format!("POST /callback?code={code} HTTP/1.1"), "127.0.0.1:5000"), None);
    }
}
