//! The light copy of a clip: sending one, and downloading a friend's to watch it.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use ureq::http::{Method, Request};
use ureq::SendBody;

use crate::http::{is_safe, offline, parse, part};
use crate::{Cache, Clip, Error, Online, Result};

/// Much more than the server accepts.
const MAX_COPY: u64 = 200 * 1024 * 1024;

/// Gets done and total bytes, many times a second. Returns false to stop.
pub type Progress<'a> = &'a mut (dyn FnMut(u64, u64) -> bool + Send);

/// Counts what is sent. The file is read in small pieces and never kept in memory.
struct Counted<'a, 'b> {
    file: io::Take<File>,
    sent: u64,
    total: u64,
    progress: &'a mut Progress<'b>,
    cancelled: &'a mut bool,
}

impl Read for Counted<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !(self.progress)(self.sent, self.total) {
            *self.cancelled = true;
            return Err(io::Error::other("cancelled"));
        }
        let n = self.file.read(buffer)?;
        self.sent += n as u64;
        Ok(n)
    }
}

/// Enough for a connection of 50 KB/s, and still an end if it dies.
fn patience(bytes: u64) -> Duration {
    Duration::from_secs(60 + bytes / 50_000)
}

impl Online {
    /// Puts a small MP4 online as the copy of `clip`, in place of the one before.
    pub fn send_copy(&self, clip: &str, file: &Path, mut progress: Progress) -> Result<Clip> {
        #[derive(Deserialize)]
        struct Reserved {
            upload_url: String,
            content_type: String,
        }
        let file = File::open(file)?;
        let bytes = file.metadata()?.len();
        let path = format!("/v1/clips/{}/copy", part(clip)?);
        let to: Reserved = self.send(Method::POST, &path, &serde_json::json!({ "bytes": bytes }))?;
        if !is_safe(&to.upload_url) {
            return Err(Error::Refused("bad_address".into()));
        }
        // Straight to the storage, and without the session: the link is the permission.
        let mut cancelled = false;
        let progress = &mut progress;
        let mut body = Counted { file: file.take(bytes), sent: 0, total: bytes, progress, cancelled: &mut cancelled };
        let request =
            Request::builder().method(Method::PUT).uri(&to.upload_url).header("content-type", &to.content_type);
        let answer = self.run(request, SendBody::from_reader(&mut body), bytes as usize, Some(patience(bytes)));
        if cancelled {
            return Err(Error::Cancelled);
        }
        let status = answer?.status();
        if !status.is_success() {
            return Err(Error::Offline(format!("storage: {status}")));
        }

        let mut tries = 0;
        loop {
            // The server copies and checks the file before it answers.
            match self.call::<()>(Method::POST, &format!("{path}/done"), None, Some(Duration::from_secs(180))) {
                Err(Error::Offline(_)) if tries < 3 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(tries * 2));
                }
                // The answer to an earlier try was lost, but the work was done.
                Err(Error::Refused(code)) if code == "not_found" && tries > 0 => return self.clip(clip),
                other => return parse(&other?),
            }
        }
    }

    /// The copy of a clip, downloaded now if it is not in `cache` already. `expired`: it
    /// is no longer online.
    pub fn watch(&self, clip: &str, cache: &Cache, progress: Progress) -> Result<PathBuf> {
        #[derive(Deserialize)]
        struct Link {
            url: String,
        }
        let unknown = || Error::Refused("not_found".into());
        let finished = cache.finished(clip).ok_or_else(unknown)?;
        let partial = cache.partial(clip).ok_or_else(unknown)?;
        if finished.is_file() {
            return Ok(finished);
        }
        let link: Link = self.get(&format!("/v1/clips/{}/watch", part(clip)?))?;
        if !is_safe(&link.url) {
            return Err(Error::Refused("bad_address".into()));
        }
        let request = self.agent.get(&link.url).config().timeout_global(Some(patience(MAX_COPY / 4))).build();
        let answer = request.call().map_err(offline)?;
        if !answer.status().is_success() {
            return Err(Error::Offline(format!("storage: {}", answer.status())));
        }
        let total = answer.body().content_length().filter(|n| *n <= MAX_COPY);
        let total = total.ok_or_else(|| Error::Offline("unexpected size".into()))?;
        if !cache.make_room(total, clip)? {
            return Err(Error::Refused("bigger_than_temporary_space".into()));
        }
        let done = receive(answer.into_body().into_reader(), &partial, total, progress);
        if done.is_err() {
            // Small enough to start again.
            let _ = std::fs::remove_file(&partial);
        }
        done?;
        std::fs::rename(partial, &finished)?;
        Ok(finished)
    }
}

fn receive(mut from: impl Read, to: &Path, total: u64, progress: Progress) -> Result<()> {
    let (mut file, mut have, mut piece) = (File::create(to)?, 0, vec![0; 64 * 1024]);
    loop {
        if !progress(have, total) {
            return Err(Error::Cancelled);
        }
        let n = from.read(&mut piece).map_err(|e| Error::Offline(e.to_string()))?;
        if n == 0 {
            break;
        }
        have += n as u64;
        if have > total {
            break;
        }
        file.write_all(&piece[..n])?;
    }
    if have == total {
        Ok(())
    } else {
        Err(Error::Offline("the download broke off".into()))
    }
}
