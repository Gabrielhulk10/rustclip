//! Roblox writes what an experience prints in its log. It does not write kills or wins, because every experience has
//! its own rules: only those whose creator prints our mark can ask for a clip.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use clip_lang::t;

use super::{Moment, Source};
use crate::places::entries;
use crate::tail::{newest, Tail};
use crate::{Places, ROBLOX_MARK};

/// An experience must not fill the disk.
const GAP: Duration = Duration::from_secs(20);
const MAX_TITLE: usize = 60;

pub struct Roblox {
    logs: PathBuf,
    tail: Option<Tail>,
    last: Option<Instant>,
}

impl Roblox {
    pub fn new(places: &Places) -> Self {
        Self { logs: places.local.join("Roblox/logs"), tail: None, last: None }
    }
}

/// `2026-12-25T12:00:00.000Z,12.3,1a2b,6 [FLog::CreatorOutput] [CiakClip] Doppia uccisione`
fn title(line: &str) -> Option<String> {
    let title = line.split_once("[FLog::CreatorOutput] ")?.1.strip_prefix(ROBLOX_MARK)?;
    let title: String = title.trim().chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect();
    Some(if title.is_empty() { t("Momento").into() } else { title })
}

impl Source for Roblox {
    fn poll(&mut self, out: &mut Vec<Moment>) {
        if self.tail.is_none() {
            let player = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().contains("Player"));
            self.tail = newest(entries(&self.logs).filter(player)).and_then(|p| Tail::open(p).ok());
        }
        let Some(tail) = &mut self.tail else { return };
        tail.lines(|line| {
            if let Some(title) = title(line).filter(|_| self.last.is_none_or(|t| t.elapsed() > GAP)) {
                self.last = Some(Instant::now());
                out.push(Moment::Special(title));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_marked_lines() {
        let line = |s: &str| title(&format!("2026-12-25T12:00:00.000Z,12.3,1a2b,6 {s}"));
        assert_eq!(line("[FLog::CreatorOutput] [CiakClip] Doppia uccisione").as_deref(), Some("Doppia uccisione"));
        assert_eq!(line("[FLog::CreatorOutput] [CiakClip]").as_deref(), Some("Momento"));
        assert_eq!(line("[FLog::CreatorOutput] Tizio: [CiakClip] scherzo"), None);
        assert_eq!(line("[FLog::Output] [CiakClip] x"), None);
    }
}
