//! What the server knows, as plain data. New fields it may add later are ignored.

use serde::{Deserialize, Serialize};
use ureq::http::Method;

use crate::http::part;
use crate::{Online, Result};

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub id: String,
    pub handle: String,
    pub display_name: String,
    pub bio: String,
    pub avatar_url: Option<String>,
    /// `discord`, `steam` or both.
    pub logins: Vec<String>,
    pub clips: u64,
    pub max_clips: u64,
    /// Reads the reports. Missing on older servers.
    #[serde(default)]
    pub moderator: bool,
    /// How many things wait for this moderator's decision.
    #[serde(default)]
    pub open_reports: u32,
}

/// Only what is `Some` changes.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Edit<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bio: Option<&'a str>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Profile {
    pub handle: String,
    pub display_name: String,
    pub bio: String,
    pub avatar_url: Option<String>,
    pub created_at: i64,
    /// `self`, `friends`, `requested`, `incoming` or `none`.
    pub relation: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Friend {
    pub handle: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    /// `friends`, `requested` or `incoming`.
    pub relation: String,
    pub since: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Blocked {
    pub handle: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Only the owner: stops sharing, and keeps likes and comments.
    Private,
    Friends,
    /// Whoever has `share_url`, also without an account, and friends.
    Link,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Clip {
    pub id: String,
    pub title: String,
    pub game: String,
    pub visibility: Visibility,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub created_at: i64,
    pub owner: Owner,
    pub likes: u64,
    pub comments: u64,
    pub liked: bool,
    /// `thumbnail()` has a picture.
    pub has_thumbnail: bool,
    /// When the copy online goes, at the latest. `None`: it expired, and can be shared again.
    pub expires_at: Option<i64>,
    /// The original can be downloaded now from its owner's PC, with `clip-share.exe`.
    pub on_pc: bool,
    /// Opens in any browser. Only with `Visibility::Link`.
    pub share_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Owner {
    pub handle: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Comment {
    pub id: String,
    pub body: String,
    pub created_at: i64,
    pub handle: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub can_delete: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass it as `after` for the next page.
    pub next: Option<String>,
}

/// The card of a clip. Nobody sees it until it has a video.
#[derive(Debug, Clone, Serialize)]
pub struct NewClip<'a> {
    pub title: &'a str,
    pub game: &'a str,
    pub visibility: Visibility,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Registered {
    /// Lets `still_on` work without the session.
    pub pass: String,
    /// Seconds before calling `still_on`.
    pub again_in: u64,
}

/// Permission to download one clip from its owner's PC.
#[derive(Debug, Clone, Deserialize)]
pub struct Ticket {
    pub ticket: String,
    pub key: String,
    pub address: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Illegal,
    MinorSafety,
    Harassment,
    Copyright,
    Spam,
    Other,
}

/// Something that others reported, for a moderator.
#[derive(Debug, Clone, Deserialize)]
pub struct Reported {
    /// `clip`, `comment` or `user`.
    pub kind: String,
    pub target: String,
    pub reports: Vec<Report>,
    /// Who made it.
    pub handle: String,
    pub display_name: String,
    /// The comment, or what a person wrote about themselves.
    pub text: Option<String>,
    /// The clip, or the one under which the comment is.
    pub title: Option<String>,
    pub game: Option<String>,
    pub has_thumbnail: bool,
    pub online: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Report {
    /// A code: see [`Reason`]. Text, so that an older app can read new ones.
    pub reason: String,
    pub note: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target<'a> {
    Clip(&'a str),
    Comment(&'a str),
    User(&'a str),
}

fn paged(path: &str, separator: char, after: Option<&str>) -> Result<String> {
    Ok(match after {
        Some(after) => format!("{path}{separator}after={}", part(after)?),
        None => path.to_owned(),
    })
}

impl Online {
    pub fn me(&self) -> Result<Account> {
        self.get("/v1/me")
    }

    pub fn edit_me(&self, edit: &Edit) -> Result<Account> {
        self.send(Method::PATCH, "/v1/me", edit)
    }

    /// Deletes everything on the server, clips included. Local clips stay.
    pub fn delete_account(&self) -> Result<()> {
        self.act(Method::DELETE, "/v1/me")?;
        // The session went with the account: this clears it here.
        self.sign_out()
    }

    /// All the person's data, as JSON to save in a file.
    pub fn export(&self) -> Result<Vec<u8>> {
        self.call::<()>(Method::GET, "/v1/me/export", None, None)
    }

    pub fn sign_out_elsewhere(&self) -> Result<()> {
        self.act(Method::DELETE, "/v1/sessions")
    }

    pub fn profile(&self, handle: &str) -> Result<Profile> {
        self.get(&format!("/v1/users/{}", part(handle)?))
    }

    /// Friends, and requests in both directions.
    pub fn friends(&self) -> Result<Vec<Friend>> {
        self.get("/v1/friends")
    }

    /// Asks, or accepts what the other asked. True if they are now friends.
    pub fn befriend(&self, handle: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Answer {
            relation: String,
        }
        let path = format!("/v1/friends/{}", part(handle)?);
        let answer: Answer = self.send(Method::PUT, &path, &())?;
        Ok(answer.relation == "friends")
    }

    /// Removes a friend, refuses a request or takes one back.
    pub fn unfriend(&self, handle: &str) -> Result<()> {
        self.act(Method::DELETE, &format!("/v1/friends/{}", part(handle)?))
    }

    pub fn blocks(&self) -> Result<Vec<Blocked>> {
        self.get("/v1/blocks")
    }

    pub fn block(&self, handle: &str) -> Result<()> {
        self.act(Method::PUT, &format!("/v1/blocks/{}", part(handle)?))
    }

    pub fn unblock(&self, handle: &str) -> Result<()> {
        self.act(Method::DELETE, &format!("/v1/blocks/{}", part(handle)?))
    }

    /// Newest clips of friends and one's own.
    pub fn feed(&self, after: Option<&str>) -> Result<Page<Clip>> {
        self.get(&paged("/v1/feed", '?', after)?)
    }

    pub fn clips_of(&self, handle: &str, after: Option<&str>) -> Result<Page<Clip>> {
        self.get(&paged(&format!("/v1/users/{}/clips", part(handle)?), '?', after)?)
    }

    pub fn clip(&self, id: &str) -> Result<Clip> {
        self.get(&format!("/v1/clips/{}", part(id)?))
    }

    pub fn edit_clip(
        &self,
        id: &str,
        title: Option<&str>,
        game: Option<&str>,
        visibility: Option<Visibility>,
    ) -> Result<Clip> {
        #[derive(Serialize)]
        struct Body<'a> {
            title: Option<&'a str>,
            game: Option<&'a str>,
            visibility: Option<Visibility>,
        }
        self.send(Method::PATCH, &format!("/v1/clips/{}", part(id)?), &Body { title, game, visibility })
    }

    pub fn delete_clip(&self, id: &str) -> Result<()> {
        self.act(Method::DELETE, &format!("/v1/clips/{}", part(id)?))
    }

    pub fn publish(&self, clip: &NewClip) -> Result<Clip> {
        self.send(Method::POST, "/v1/clips", clip)
    }

    /// Friends may download the original from the PC with this key.
    pub fn offer(&self, clip: &str, pc: &str, sha256: &str, bytes: u64) -> Result<()> {
        let body = serde_json::json!({ "pc": pc, "sha256": sha256, "bytes": bytes });
        self.call(Method::PUT, &format!("/v1/clips/{}/pc", part(clip)?), Some(&body), None).map(|_| ())
    }

    /// The original stays on this PC again. The copy online, if any, is not touched.
    pub fn withdraw(&self, clip: &str) -> Result<()> {
        self.act(Method::DELETE, &format!("/v1/clips/{}/pc", part(clip)?))
    }

    /// The JPEG of a clip.
    pub fn thumbnail(&self, id: &str) -> Result<Vec<u8>> {
        self.call::<()>(Method::GET, &format!("/v1/clips/{}/thumbnail", part(id)?), None, None)
    }

    /// This PC is on and can be reached at the relay `address`.
    pub fn register_pc(&self, key: &str, address: &str) -> Result<Registered> {
        self.send(Method::PUT, "/v1/pc", &serde_json::json!({ "key": key, "address": address }))
    }

    /// `not_found` means: register again.
    pub fn still_on(&self, key: &str, pass: &str) -> Result<()> {
        let body = serde_json::json!({ "key": key, "pass": pass });
        self.call(Method::POST, "/v1/pc/alive", Some(&body), None).map(|_| ())
    }

    /// Sharing was turned off.
    pub fn leave(&self) -> Result<()> {
        self.act(Method::DELETE, "/v1/pc")
    }

    /// Asks to download a clip to the PC with this key.
    pub fn ticket(&self, clip: &str, key: &str) -> Result<Ticket> {
        let path = format!("/v1/clips/{}/ticket", part(clip)?);
        self.send(Method::POST, &path, &serde_json::json!({ "key": key }))
    }

    /// Checks the ticket shown by the PC with this key. Gives the id of the clip.
    pub fn redeem(&self, ticket: &str, key: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Answer {
            clip: String,
        }
        let body = serde_json::json!({ "ticket": ticket, "key": key });
        Ok(self.send::<_, Answer>(Method::POST, "/v1/tickets/redeem", &body)?.clip)
    }

    pub fn like(&self, id: &str, on: bool) -> Result<()> {
        self.act(if on { Method::PUT } else { Method::DELETE }, &format!("/v1/clips/{}/like", part(id)?))
    }

    /// Oldest first.
    pub fn comments(&self, clip: &str, after: Option<&str>) -> Result<Page<Comment>> {
        self.get(&paged(&format!("/v1/clips/{}/comments", part(clip)?), '?', after)?)
    }

    pub fn comment(&self, clip: &str, body: &str) -> Result<()> {
        #[derive(Serialize)]
        struct Body<'a> {
            body: &'a str,
        }
        self.call(Method::POST, &format!("/v1/clips/{}/comments", part(clip)?), Some(&Body { body }), None).map(|_| ())
    }

    pub fn delete_comment(&self, id: &str) -> Result<()> {
        self.act(Method::DELETE, &format!("/v1/comments/{}", part(id)?))
    }

    pub fn report(&self, target: Target, reason: Reason, note: &str) -> Result<()> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(flatten)]
            target: Target<'a>,
            reason: Reason,
            note: &'a str,
        }
        self.call(Method::POST, "/v1/reports", Some(&Body { target, reason, note }), None).map(|_| ())
    }
    /// What waits for a decision. `not_found` for who is not a moderator, like the next three.
    pub fn reports(&self) -> Result<Vec<Reported>> {
        self.get("/v1/moderation/reports")
    }

    /// Closes the reports about one thing, and takes it down if `remove`.
    pub fn judge(&self, kind: &str, target: &str, remove: bool) -> Result<()> {
        let body = serde_json::json!({ "kind": kind, "target": target, "remove": remove });
        self.call(Method::POST, "/v1/moderation/reports", Some(&body), None).map(|_| ())
    }

    /// The JPEG of a reported clip.
    pub fn reported_thumbnail(&self, clip: &str) -> Result<Vec<u8>> {
        self.call::<()>(Method::GET, &format!("/v1/moderation/clips/{}/thumbnail", part(clip)?), None, None)
    }

    /// Address of the video of a reported clip, for the browser. It lasts an hour.
    pub fn reported_video(&self, clip: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Link {
            url: String,
        }
        Ok(self.get::<Link>(&format!("/v1/moderation/clips/{}/watch", part(clip)?))?.url)
    }
}
