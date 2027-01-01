//! The few pages seen in a browser: a shared clip, the form to report it, and a failed sign-in.
//! No scripts at all, and a policy that would block one anyway.

use std::convert::Infallible;

use axum::extract::rejection::FormRejection;
use axum::extract::{Form, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::rate::Who;
use crate::text::escape_html;
use crate::web::{Ip, Path};
use crate::{App, clips, copies, reports};

const STYLE: &str = "body{margin:0;background:#0b0d0c;color:#e9eeeb;font:16px/1.5 system-ui,sans-serif}\
main{max-width:1100px;margin:0 auto;padding:24px}\
video{width:100%;max-height:75vh;background:#000;border-radius:12px}\
h1{font-size:22px;margin:16px 0 4px;overflow-wrap:anywhere}p{margin:0;color:#9aa69f}\
a{color:#9aa69f}.report{margin-top:20px;font-size:14px}\
form{max-width:520px;margin-top:20px}label{display:block;padding:7px 0}\
textarea{box-sizing:border-box;width:100%;min-height:90px;margin:4px 0 14px;padding:10px;background:#16191e;\
color:inherit;border:1px solid #3d4654;border-radius:6px;font:inherit}\
button{padding:9px 18px;background:#3bd686;color:#09150f;border:0;border-radius:6px;font:inherit;font-weight:700;cursor:pointer}";

/// The language of these pages: the one the browser asks for first, Italian or English.
#[derive(Clone, Copy)]
pub struct Tongue {
    italian: bool,
}

impl Tongue {
    const ITALIAN: Self = Self { italian: true };

    fn say(self, italian: &'static str, english: &'static str) -> &'static str {
        if self.italian { italian } else { english }
    }
}

impl<S: Sync> FromRequestParts<S> for Tongue {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> std::result::Result<Self, Infallible> {
        let asked = parts.headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()).unwrap_or("it");
        Ok(Self { italian: asked.trim_start().to_ascii_lowercase().starts_with("it") })
    }
}

fn render(tongue: Tongue, status: StatusCode, media: &str, head: &str, body: &str) -> Response {
    let lang = tongue.say("it", "en");
    let html = format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\">{head}<style>{STYLE}</style></head>\
         <body><main>{body}</main></body></html>"
    );
    let policy = format!(
        "default-src 'none'; style-src 'unsafe-inline'; media-src 'self' {media}; img-src 'self' {media}; \
         base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    );
    let mut response = (status, Html(html)).into_response();
    if let Ok(policy) = HeaderValue::from_str(&policy) {
        response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    response
}

fn message(tongue: Tongue, status: StatusCode, title: &str, text: &str) -> Response {
    render(tongue, status, "", &format!("<title>{title}</title>"), &format!("<h1>{title}</h1><p>{text}</p>"))
}

pub fn login_failed(status: StatusCode) -> Response {
    message(Tongue::ITALIAN, status, "Accesso non riuscito", "Torna nell'app e riprova.")
}

/// Visitors have no account here, so only clips shared with a link can be found. Otherwise
/// the page that says why.
async fn find(app: &App, tongue: Tongue, id: Result<Path<Uuid>>) -> std::result::Result<clips::Row, Response> {
    let found = match id {
        Ok(Path(id)) => clips::find(app, None, id).await,
        Err(e) => Err(e),
    };
    found.map_err(|e| failed(tongue, e))
}

fn failed(tongue: Tongue, e: Error) -> Response {
    e.log();
    let (title, text) = match e {
        Error::NotFound => (
            tongue.say("Clip non trovata", "Clip not found"),
            tongue.say(
                "È stata rimossa oppure non è condivisa con un link.",
                "It was removed, or it is not shared with a link.",
            ),
        ),
        Error::TooMany => (
            tongue.say("Troppe richieste", "Too many requests"),
            tongue.say("Aspetta qualche minuto e riprova.", "Wait a few minutes and try again."),
        ),
        Error::Bad(_) => (
            tongue.say("Segnalazione non inviata", "Report not sent"),
            tongue.say(
                "Torna indietro, scegli un motivo e scrivi al massimo 500 caratteri.",
                "Go back, choose a reason and write at most 500 characters.",
            ),
        ),
        _ => (
            tongue.say("Qualcosa non va", "Something went wrong"),
            tongue.say("Riprova tra poco.", "Try again shortly."),
        ),
    };
    message(tongue, e.code().0, title, text)
}

pub async fn clip(State(app): State<App>, tongue: Tongue, id: Result<Path<Uuid>>) -> Response {
    let clip = match find(&app, tongue, id).await {
        Ok(clip) => clip,
        Err(page) => return page,
    };
    if clip.expires_at.is_none() {
        let text = tongue.say(
            "La copia online è scaduta. Chiedi a chi te l'ha mandata di condividerla di nuovo.",
            "The online copy has expired. Ask whoever sent it to you to share it again.",
        );
        return message(tongue, StatusCode::GONE, tongue.say("Clip scaduta", "Clip expired"), text);
    }
    let title = escape_html(&clip.title);
    let mut by = format!("{} (@{})", escape_html(&clip.display_name), clip.handle);
    if !clip.game.is_empty() {
        by = format!("{by} · {}", escape_html(&clip.game));
    }
    let base = escape_html(&format!("{}/c/{}", app.config.public_url, clip.id));
    let (w, h) = (clip.width, clip.height);
    let picture = clip.has_thumbnail;
    let mut head = format!(
        "<title>{title}</title><meta property=\"og:type\" content=\"video.other\">\
         <meta property=\"og:title\" content=\"{title}\"><meta property=\"og:description\" content=\"{by}\">\
         <meta property=\"og:url\" content=\"{base}\"><meta property=\"og:video\" content=\"{base}/video\">\
         <meta property=\"og:video:type\" content=\"video/mp4\"><meta property=\"og:video:width\" content=\"{w}\">\
         <meta property=\"og:video:height\" content=\"{h}\">"
    );
    let mut poster = String::new();
    if picture {
        head += &format!("<meta property=\"og:image\" content=\"{base}/thumbnail\">");
        poster = format!(" poster=\"{base}/thumbnail\"");
    }
    let body = format!(
        "<video controls playsinline preload=\"none\"{poster} src=\"{base}/video\"></video><h1>{title}</h1><p>{by}</p>\
         <p class=\"report\"><a href=\"/c/{}/report\" rel=\"nofollow\">{}</a></p>",
        clip.id,
        tongue.say("Segnala questa clip", "Report this clip")
    );
    render(tongue, StatusCode::OK, &app.storage.origin(), &head, &body)
}

/// For people without an account: in the app the same is next to every clip.
pub async fn report(State(app): State<App>, tongue: Tongue, id: Result<Path<Uuid>>) -> Response {
    let clip = match find(&app, tongue, id).await {
        Ok(clip) => clip,
        Err(page) => return page,
    };
    let heading = tongue.say("Segnala questa clip", "Report this clip");
    let reasons: String = [
        ("illegal", "Contenuto illegale", "Illegal content"),
        ("minor_safety", "Mette in pericolo un minore", "Puts a minor in danger"),
        ("harassment", "Insulti, minacce o molestie", "Insults, threats or harassment"),
        ("copyright", "Usa materiale di altri senza permesso", "Uses someone else's work without permission"),
        ("spam", "Spam o truffa", "Spam or scam"),
        ("other", "Altro", "Something else"),
    ]
    .iter()
    .map(|(value, italian, english)| {
        let text = tongue.say(italian, english);
        format!("<label><input type=\"radio\" name=\"reason\" value=\"{value}\" required> {text}</label>")
    })
    .collect();
    let body = format!(
        "<h1>{heading}</h1><p>{}</p><p>{}</p><form method=\"post\">{reasons}\
         <label for=\"note\">{}</label><textarea id=\"note\" name=\"note\" maxlength=\"500\"></textarea>\
         <button>{}</button></form>",
        escape_html(&clip.title),
        tongue.say(
            "La legge chi gestisce Ciak, che può guardare la clip e toglierla.",
            "It is read by whoever runs Ciak, who can watch the clip and take it down.",
        ),
        tongue.say("Vuoi aggiungere qualcosa? (facoltativo)", "Anything to add? (optional)"),
        tongue.say("Invia segnalazione", "Send report"),
    );
    render(tongue, StatusCode::OK, "", &format!("<title>{heading}</title>"), &body)
}

#[derive(Deserialize)]
pub struct Written {
    reason: reports::Reason,
    #[serde(default)]
    note: String,
}

pub async fn send_report(
    State(app): State<App>,
    Ip(ip): Ip,
    tongue: Tongue,
    id: Result<Path<Uuid>>,
    written: std::result::Result<Form<Written>, FormRejection>,
) -> Response {
    let sent = async {
        let Path(id) = id?;
        let Form(written) = written.map_err(|_| Error::Bad("bad_report"))?;
        reports::from_page(&app, Who::Ip(ip), id, written.reason, &written.note).await
    };
    match sent.await {
        Ok(()) => message(
            tongue,
            StatusCode::OK,
            tongue.say("Segnalazione inviata", "Report sent"),
            tongue.say("Grazie: la guarderemo appena possibile.", "Thank you: we will look at it as soon as possible."),
        ),
        Err(e) => failed(tongue, e),
    }
}

pub async fn video(State(app): State<App>, Ip(ip): Ip, id: Result<Path<Uuid>>) -> Response {
    let found = match id {
        Ok(Path(id)) => copies::link(&app, Who::Ip(ip), id).await,
        Err(e) => Err(e),
    };
    match found {
        Ok(url) => Redirect::temporary(&url).into_response(),
        Err(e) => e.into_response(),
    }
}

pub async fn thumbnail(State(app): State<App>, Path(id): Path<Uuid>) -> Result<Response> {
    clips::picture(&app, None, id).await
}
