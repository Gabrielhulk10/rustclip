//! The app's side of the social server. See API.md of the server for the calls.
//!
//! Every function waits for the network: call them from a thread, never from the
//! one that draws the window. `Online` can be shared between threads.

mod api;
mod cache;
mod copy;
mod http;
mod keep;
mod shared;
pub mod sharing;
mod sign_in;
pub mod upload;

pub use api::{
    Account, Blocked, Clip, Comment, Edit, Friend, NewClip, Owner, Page, Profile, Reason, Registered, Report, Reported,
    Target, Ticket, Visibility,
};
pub use cache::Cache;
pub use copy::Progress as Watching;
pub use http::Online;
pub use shared::{Shared, SharedClips};
pub use sign_in::{open_browser, Provider};

#[derive(Debug)]
pub enum Error {
    /// No answer: no internet, or the server is down.
    Offline(String),
    /// Never signed in, or the session ended.
    SignedOut,
    /// Deleting the account and changing sign-ins need a sign-in made in the last 10 minutes.
    LoginAgain,
    /// The caller stopped it, or nobody finished signing in within ten minutes.
    Cancelled,
    /// The server said no. The codes are in API.md, for example `pc_is_off`.
    Refused(String),
    /// The local file, or this computer.
    Local(std::io::Error),
}

/// Address of the server.
pub const SERVER: &str = "https://ciak-clip.onrender.com";

impl Error {
    /// A short name for the window: `offline`, `signed_out`, `login_again`, `cancelled`,
    /// `file` for a problem on this computer, or a code of the server.
    pub fn code(&self) -> &str {
        match self {
            Self::Offline(_) => "offline",
            Self::SignedOut => "signed_out",
            Self::LoginAgain => "login_again",
            Self::Cancelled => "cancelled",
            Self::Refused(code) => code,
            Self::Local(_) => "file",
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline(e) => write!(f, "no answer from the server: {e}"),
            Self::SignedOut => f.write_str("not signed in"),
            Self::LoginAgain => f.write_str("sign in again to do this"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Refused(code) => write!(f, "refused: {code}"),
            Self::Local(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl std::convert::From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Local(e)
    }
}
