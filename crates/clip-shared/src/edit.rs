//! A richer edit: pieces of clips joined with transitions, another shape, texts and music. It goes to
//! `clip-export.exe` on one line of its standard input, like an [`ExportJob`](crate::ExportJob), and the answers are
//! the same [`ExportProgress`](crate::ExportProgress) messages.
//!
//! For a plain cut use `ExportJob`, which can copy the picture without encoding it again.
//!
//! Times "of the result" count from the start of the finished video, after the cuts and the transitions.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{ExportSize, TrackVolume};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditJob {
    /// In the order of the result. At least one.
    pub pieces: Vec<Piece>,
    #[serde(default)]
    pub shape: Shape,
    /// Later texts are drawn over earlier ones.
    #[serde(default)]
    pub texts: Vec<Text>,
    #[serde(default)]
    pub music: Option<Music>,
    /// From black and from silence, at the start of the result. 0 for none.
    #[serde(default)]
    pub fade_in_ms: u32,
    #[serde(default)]
    pub fade_out_ms: u32,
    /// `Original` is the best quality.
    pub size: ExportSize,
    /// Final file. It must not exist; a partial file never has this name.
    pub output: PathBuf,
    #[serde(default)]
    pub copy: bool,
}

/// A part of a clip. The same clip can be there more than once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Piece {
    pub source: PathBuf,
    pub start_ms: u64,
    /// `None` goes to the end.
    #[serde(default)]
    pub end_ms: Option<u64>,
    /// As in `ExportJob`.
    #[serde(default)]
    pub volumes: Vec<TrackVolume>,
    /// How it takes over from the piece before. Ignored for the first one.
    #[serde(default)]
    pub transition: Transition,
}

/// The two pieces overlap for this long, so the result is shorter by as much. It becomes shorter by itself if a piece
/// does not have the room.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    pub kind: TransitionKind,
    pub ms: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    #[default]
    Cut,
    /// One picture melts into the other.
    Fade,
    /// Through black.
    Black,
    /// Through white, like a flash.
    White,
    /// The new picture pushes the old one out to the left.
    SlideLeft,
    /// The same, upwards.
    SlideUp,
}

/// Shape of the result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// The one of the first piece.
    #[default]
    Original,
    /// 9:16, for TikTok, Shorts and Reels: 1080x1920.
    Vertical(Framing),
    /// 1:1.
    Square(Framing),
    /// 16:9, for clips of very wide screens.
    Wide(Framing),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Framing {
    /// 0 shows the whole picture, over a blurred copy of itself. 100 fills the shape and cuts the sides.
    pub zoom: u8,
    /// Part to show when the sides are cut: 0 is the left (or the top), 50 the middle, 100 the right (or the bottom).
    pub position: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Text {
    /// Can have several lines and emoji. Long lines go to the next one.
    pub text: String,
    /// Times of the result.
    pub start_ms: u64,
    /// `None` goes to the end.
    #[serde(default)]
    pub end_ms: Option<u64>,
    /// Middle of the text, in thousandths of the width and of the height of the result.
    pub x: u16,
    pub y: u16,
    /// Height of the letters, in thousandths of the shorter side of the result. 60 is a normal title.
    pub size: u16,
    /// Red, green, blue.
    pub color: [u8; 3],
    #[serde(default)]
    pub style: TextStyle,
    #[serde(default)]
    pub motion: TextMotion,
    /// Font family installed on the PC. Empty for the standard one.
    #[serde(default)]
    pub font: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextStyle {
    Plain,
    /// Black border (white around dark letters), readable over any picture.
    #[default]
    Outline,
    /// On a dark rounded box (light behind dark letters).
    Box,
}

/// How the text comes and goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextMotion {
    None,
    #[default]
    Fade,
    /// Rises into place.
    Rise,
}

/// A song the player already has. Any format Windows can open: MP3, M4A, WAV, FLAC, WMA.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Music {
    pub path: PathBuf,
    /// Where to start in the song.
    #[serde(default)]
    pub from_ms: u64,
    /// When it starts in the result, and when it stops. `None` goes to the end.
    #[serde(default)]
    pub start_ms: u64,
    #[serde(default)]
    pub end_ms: Option<u64>,
    /// 0 to 200.
    pub percent: u8,
    /// Starts the song again if it ends first.
    #[serde(default)]
    pub repeat: bool,
    #[serde(default)]
    pub fade_in_ms: u32,
    #[serde(default)]
    pub fade_out_ms: u32,
    /// Goes down by itself while the clip is loud, so that voices stay clear.
    #[serde(default)]
    pub duck: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_job_is_enough_and_a_full_one_survives() {
        let short = r#"{"pieces":[{"source":"a.mp4","start_ms":0}],"size":"original","output":"b.mp4"}"#;
        let mut job: EditJob = serde_json::from_str(short).unwrap();
        assert_eq!((job.shape, job.pieces[0].transition.kind), (Shape::Original, TransitionKind::Cut));
        // Not mistaken for a plain cut, and the other way round.
        assert!(serde_json::from_str::<crate::ExportJob>(short).is_err());
        job.shape = Shape::Vertical(Framing { zoom: 100, position: 50 });
        job.pieces[0].transition = Transition { kind: TransitionKind::SlideLeft, ms: 400 };
        let line = serde_json::to_string(&job).unwrap();
        assert_eq!(serde_json::from_str::<EditJob>(&line).unwrap(), job);
    }
}
