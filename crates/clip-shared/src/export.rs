//! What to do with a clip from the editor. The window or the engine starts `clip-export.exe` with one job on its
//! standard input, reads the progress from its output and ends the process to cancel. The memory for decoding and
//! encoding is therefore free again as soon as the job is over.
//!
//! Both sides write one JSON message per line.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportJob {
    pub source: PathBuf,
    /// The part to keep, in milliseconds. `None` goes to the end.
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub size: ExportSize,
    /// Volume of each separate track, 0 to 200; 0 mutes it. Tracks not listed stay at 100.
    /// Empty when the clip has only the mix, or to leave the sound alone.
    pub volumes: Vec<TrackVolume>,
    /// Final file. It must not exist; a partial file never has this name.
    pub output: PathBuf,
    /// Puts the finished file on the clipboard.
    pub copy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportSize {
    /// Same picture. Without re-encoding when the cut starts on a keyframe; otherwise only what is needed.
    Original,
    /// At most this many bytes. The best picture that fits, and a plain copy if the clip already fits.
    MaxBytes(u64),
    /// A smaller file at a fixed video rate.
    Kbps(u32),
}

/// Track by its position among the audio tracks of the file: 0 is the mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackVolume {
    pub track: u8,
    pub percent: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportProgress {
    Percent(u8),
    Done {
        path: PathBuf,
        bytes: u64,
        copied: bool,
    },
    /// A text for the player, in the language of the app.
    Failed {
        reason: String,
    },
}
