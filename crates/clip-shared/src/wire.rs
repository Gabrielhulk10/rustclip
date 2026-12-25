//! Messages are JSON, one per line. The window sends commands, the engine sends events.

use clip_core::{Error, Result};
use serde::{de::DeserializeOwned, Serialize};

const MAX_LINE: usize = 1 << 20;

pub fn encode(message: &impl Serialize) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message).map_err(|e| Error::Other(e.to_string()))?;
    line.push(b'\n');
    Ok(line)
}

/// Collects bytes until a line is complete.
#[derive(Default)]
pub struct Lines(Vec<u8>);

impl Lines {
    pub fn feed(&mut self, bytes: &[u8]) -> Result<()> {
        if self.0.len() + bytes.len() > MAX_LINE {
            return Err(Error::Other("message too long".into()));
        }
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    /// The next message. Lines this version does not know are skipped, so engine and window can be updated apart.
    pub fn next<T: DeserializeOwned>(&mut self) -> Option<T> {
        while let Some(end) = self.0.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.0.drain(..=end).collect();
            if let Ok(message) = serde_json::from_slice(&line) {
                return Some(message);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clip_core::{Command, Event, GameInfo, OpenTarget, SaveOrigin, Status, WindowId};

    #[test]
    fn messages_survive_any_split() {
        let commands = [
            Command::SaveReplay { origin: SaveOrigin::Interface },
            Command::OpenInterface(OpenTarget::Clip(r"C:\Video\è.mp4".into())),
            Command::Quit,
        ];
        let mut bytes: Vec<u8> = commands.iter().flat_map(|c| encode(c).unwrap()).collect();
        bytes.splice(0..0, *b"{\"FromTheFuture\":1}\n");
        let mut lines = Lines::default();
        let mut got = Vec::new();
        for chunk in bytes.chunks(3) {
            lines.feed(chunk).unwrap();
            while let Some(c) = lines.next::<Command>() {
                got.push(c);
            }
        }
        assert_eq!(got, commands);
    }

    #[test]
    fn every_event_shape_comes_back() {
        let game = GameInfo { window: WindowId(-5), pid: 1, exe: "a.exe".into(), name: "A".into() };
        for event in [
            Event::Status(Status { game: Some("A".into()), recording_since: Some(7), ..Status::default() }),
            Event::GameChanged(Some(game)),
            Event::DeviceLost { module: "audio", reason: "x".into() },
            Event::Show(OpenTarget::Settings),
            Event::FormatChanged,
        ] {
            let mut lines = Lines::default();
            lines.feed(&encode(&event).unwrap()).unwrap();
            assert_eq!(lines.next::<Event>(), Some(event));
        }
    }

    #[test]
    fn endless_line_is_refused() {
        let mut lines = Lines::default();
        assert!(lines.feed(&vec![b'a'; MAX_LINE + 1]).is_err());
    }
}
