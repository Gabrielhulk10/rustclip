use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What a client is told. Internal causes go to the log and never to the client.
#[derive(Debug)]
pub enum Error {
    Bad(&'static str),
    Unauthorized,
    /// The action needs a sign-in made in the last few minutes.
    LoginAgain,
    Banned,
    NotFound,
    Conflict(&'static str),
    Quota(&'static str),
    TooMany,
    /// Discord, Steam or the object storage did not answer properly.
    Upstream(&'static str),
    Internal(String),
}

impl Error {
    pub fn code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Bad(code) => (StatusCode::BAD_REQUEST, code),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::LoginAgain => (StatusCode::FORBIDDEN, "login_again"),
            Self::Banned => (StatusCode::FORBIDDEN, "banned"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::Conflict(code) => (StatusCode::CONFLICT, code),
            Self::Quota(code) => (StatusCode::INSUFFICIENT_STORAGE, code),
            Self::TooMany => (StatusCode::TOO_MANY_REQUESTS, "too_many_requests"),
            Self::Upstream(code) => (StatusCode::BAD_GATEWAY, code),
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }

    pub fn log(&self) {
        if let Self::Internal(cause) = self {
            tracing::error!(cause, "internal error");
        } else if let Self::Upstream(code) = self {
            tracing::warn!(code, "upstream error");
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        self.log();
        let (status, code) = self.code();
        (status, Json(serde_json::json!({ "error": code }))).into_response()
    }
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::RowNotFound => Self::NotFound,
            e => Self::Internal(format!("database: {e}")),
        }
    }
}

impl From<JsonRejection> for Error {
    fn from(e: JsonRejection) -> Self {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE { Self::Bad("too_large") } else { Self::Bad("bad_json") }
    }
}

impl From<QueryRejection> for Error {
    fn from(_: QueryRejection) -> Self {
        Self::Bad("bad_query")
    }
}

impl From<PathRejection> for Error {
    fn from(_: PathRejection) -> Self {
        Self::NotFound
    }
}
