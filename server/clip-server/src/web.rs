//! Routes, shared extractors and the protections applied to every request.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, FromRequestParts, MatchedPath, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use tower::limit::GlobalConcurrencyLimitLayer;

use crate::error::{Error, Result};
use crate::{App, account, auth, clips, copies, moderation, page, reports, share, social};

#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(Error))]
pub struct Body<T>(pub T);

#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Query), rejection(Error))]
pub struct Query<T>(pub T);

#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Path), rejection(Error))]
pub struct Path<T>(pub T);

/// The address a request comes from.
pub struct Ip(pub IpAddr);

pub fn client_ip(headers: &HeaderMap, peer: IpAddr, proxies: usize) -> IpAddr {
    if proxies == 0 {
        return peer;
    }
    let entries: Vec<&str> =
        headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).collect();
    // Counted from the end: whatever a client invents comes first.
    entries.len().checked_sub(proxies).and_then(|i| entries[i].trim().parse().ok()).unwrap_or(peer)
}

impl FromRequestParts<App> for Ip {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .ok_or_else(|| Error::Internal("no peer address".into()))?;
        Ok(Self(client_ip(&parts.headers, peer.0.ip(), app.config.proxies)))
    }
}

async fn guard(State(app): State<App>, Ip(ip): Ip, request: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = request.method().clone();
    // The pattern, never the address itself: that can hold sign-in codes.
    let route = request.extensions().get::<MatchedPath>().map_or("-".to_owned(), |p| p.as_str().to_owned());
    let mut response = match app.limiter.any(ip) {
        Ok(()) => tokio::time::timeout(Duration::from_secs(180), next.run(request))
            .await
            .unwrap_or_else(|_| StatusCode::REQUEST_TIMEOUT.into_response()),
        Err(e) => e.into_response(),
    };
    tracing::info!(%method, route, status = response.status().as_u16(), ms = start.elapsed().as_millis() as u64);

    let headers = response.headers_mut();
    let mut default = |name: header::HeaderName, value: &'static str| {
        headers.entry(name).or_insert(HeaderValue::from_static(value));
    };
    default(header::STRICT_TRANSPORT_SECURITY, "max-age=31536000; includeSubDomains");
    default(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    default(header::X_FRAME_OPTIONS, "DENY");
    default(header::REFERRER_POLICY, "no-referrer");
    default(header::CONTENT_SECURITY_POLICY, "default-src 'none'; frame-ancestors 'none'");
    default(header::CACHE_CONTROL, "no-store");
    response
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/health", get(health))
        // Sign-in
        .route("/v1/login/{provider}", get(auth::start))
        .route("/v1/login/{provider}/callback", get(auth::callback))
        .route("/v1/auth/exchange", post(auth::exchange))
        .route("/v1/auth/link", post(auth::link))
        .route("/v1/auth/link/{provider}", delete(auth::unlink))
        .route("/v1/logout", post(auth::session::logout))
        .route("/v1/sessions", get(auth::session::list).delete(auth::session::end_others))
        .route("/v1/sessions/{id}", delete(auth::session::end))
        // Own account
        .route("/v1/me", get(account::me).patch(account::edit).delete(account::delete))
        .route("/v1/me/export", get(account::export))
        // People
        .route("/v1/users/{handle}", get(social::profile))
        .route("/v1/users/{handle}/clips", get(clips::of_user))
        .route("/v1/friends", get(social::friends))
        .route("/v1/friends/{handle}", put(social::befriend).delete(social::unfriend))
        .route("/v1/blocks", get(social::blocks))
        .route("/v1/blocks/{handle}", put(social::block).delete(social::unblock))
        // Clips
        .route("/v1/feed", get(clips::feed))
        .route("/v1/clips", post(clips::create))
        .route("/v1/clips/{id}", get(clips::show).patch(clips::edit).delete(clips::delete))
        .route(
            "/v1/clips/{id}/thumbnail",
            get(clips::show_thumbnail).put(clips::thumbnail).layer(DefaultBodyLimit::max(clips::MAX_THUMBNAIL)),
        )
        .route("/v1/clips/{id}/copy", post(copies::start))
        .route("/v1/clips/{id}/copy/done", post(copies::finish))
        .route("/v1/clips/{id}/watch", get(copies::watch))
        // Clips shared with a link, for browsers
        .route("/c/{id}", get(page::clip))
        .route("/c/{id}/video", get(page::video))
        .route("/c/{id}/thumbnail", get(page::thumbnail))
        .route("/c/{id}/report", get(page::report).post(page::send_report))
        // Originals from PC to PC
        .route("/v1/clips/{id}/pc", put(share::offer).delete(share::withdraw))
        .route("/v1/clips/{id}/ticket", post(share::ticket))
        .route("/v1/tickets/redeem", post(share::redeem))
        .route("/v1/pc", put(share::register).delete(share::leave))
        .route("/v1/pc/alive", post(share::alive))
        .route("/v1/clips/{id}/like", put(clips::like).delete(clips::unlike))
        .route("/v1/clips/{id}/comments", get(clips::comments).post(clips::comment))
        .route("/v1/comments/{id}", delete(clips::delete_comment))
        .route("/v1/reports", post(reports::create))
        // Only for the accounts in MODERATORS
        .route("/v1/moderation/reports", get(moderation::list).post(moderation::judge))
        .route("/v1/moderation/clips/{id}/thumbnail", get(moderation::thumbnail))
        .route("/v1/moderation/clips/{id}/watch", get(moderation::watch))
        .fallback(|| async { Error::NotFound })
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .layer(GlobalConcurrencyLimitLayer::new(1024))
        .with_state(app)
}

async fn health(State(app): State<App>, headers: HeaderMap) -> Result<&'static str> {
    // How many, never which: this is what PROXIES is measured with.
    let forwarded = headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok());
    let entries = forwarded.flat_map(|v| v.split(',')).count();
    if entries > 0 {
        tracing::info!(entries, "x-forwarded-for");
    }
    sqlx::query("SELECT 1").execute(&app.db).await?;
    Ok("ok")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forged_address_is_not_believed() {
        let peer: IpAddr = "10.0.0.2".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "1.2.3.4, 203.0.113.9".parse().unwrap());
        assert_eq!(client_ip(&headers, peer, 0), peer);
        assert_eq!(client_ip(&headers, peer, 1), "203.0.113.9".parse::<IpAddr>().unwrap());
        assert_eq!(client_ip(&headers, peer, 2), "1.2.3.4".parse::<IpAddr>().unwrap());
        assert_eq!(client_ip(&headers, peer, 3), peer);
        headers.insert("x-forwarded-for", "nonsense".parse().unwrap());
        assert_eq!(client_ip(&headers, peer, 1), peer);
    }
}
