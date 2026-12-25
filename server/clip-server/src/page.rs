//! The few pages seen in a browser: a shared clip, and a failed sign-in.
//! No scripts at all, and a policy that would block one anyway.

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::rate::Who;
use crate::text::escape_html;
use crate::web::{Ip, Path};
use crate::{App, clips, copies};

const STYLE: &str = "body{margin:0;background:#0b0d0c;color:#e9eeeb;font:16px/1.5 system-ui,sans-serif}\
main{max-width:1100px;margin:0 auto;padding:24px}\
video{width:100%;max-height:75vh;background:#000;border-radius:12px}\
h1{font-size:22px;margin:16px 0 4px;overflow-wrap:anywhere}p{margin:0;color:#9aa69f}";

fn render(status: StatusCode, media: &str, head: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"it\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\">{head}<style>{STYLE}</style></head>\
         <body><main>{body}</main></body></html>"
    );
    let policy = format!(
        "default-src 'none'; style-src 'unsafe-inline'; media-src 'self' {media}; img-src 'self' {media}; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    let mut response = (status, Html(html)).into_response();
    if let Ok(policy) = HeaderValue::from_str(&policy) {
        response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    response
}

fn message(status: StatusCode, title: &str, text: &str) -> Response {
    render(status, "", &format!("<title>{title}</title>"), &format!("<h1>{title}</h1><p>{text}</p>"))
}

pub fn login_failed(status: StatusCode) -> Response {
    message(status, "Accesso non riuscito", "Torna nell'app e riprova.")
}

/// Visitors have no account here, so only clips shared with a link can be found.
pub async fn clip(State(app): State<App>, id: Result<Path<Uuid>>) -> Response {
    let found = match id {
        Ok(Path(id)) => clips::find(&app, None, id).await,
        Err(e) => Err(e),
    };
    let clip = match found {
        Ok(clip) => clip,
        Err(Error::NotFound) => {
            return message(
                StatusCode::NOT_FOUND,
                "Clip non trovata",
                "È stata rimossa oppure non è condivisa con un link.",
            );
        }
        Err(e) => {
            e.log();
            return message(e.code().0, "Qualcosa non va", "Riprova tra poco.");
        }
    };
    if clip.expires_at.is_none() {
        let text = "La copia online è scaduta. Chiedi a chi te l'ha mandata di condividerla di nuovo.";
        return message(StatusCode::GONE, "Clip scaduta", text);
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
        "<video controls playsinline preload=\"none\"{poster} src=\"{base}/video\"></video><h1>{title}</h1><p>{by}</p>"
    );
    render(StatusCode::OK, &app.storage.origin(), &head, &body)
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
