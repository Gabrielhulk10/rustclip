//! Originals from PC to PC, for players who turn it on: friends can then watch a clip also after
//! its copy online expired. This is what the window and `clip-share.exe` say to each other, over
//! `clip_shared::PipeServer`.
//!
//! The window opens [`PIPE`] as a client; if nobody answers it calls [`start`] and tries again.
//! It does so only for a signed-in player who turns sharing on or watches an original.
//! Before signing out, or in with another account, it sends [`Command::Quit`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Not the name of the engine's pipe.
pub const PIPE: &str = "clip-share";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    /// Remembered, also after a restart of the PC. Off the first time.
    SetSharing(bool),
    /// Bytes a second for all friends together, remembered. Zero: no limit.
    SetUploadLimit(u64),
    /// Bytes for the temporary copies, remembered.
    SetTemporarySpace(u64),
    /// Lets friends download the original of a clip that already has its card. The file stays
    /// where it is: moving, changing or deleting it ends this.
    Share {
        clip: String,
        path: PathBuf,
    },
    /// The original stays on this PC again. The card and the copy online are not touched.
    Unshare(String),
    /// Answered by `Progress` and then `Ready`. Goes on from where it stopped the last time.
    Watch(String),
    /// Ends in `Failed` with `cancelled`, for the `Watch` it stopped.
    StopWatching(String),
    /// Keeps a clip that was watched. Never replaces a file.
    Save {
        clip: String,
        to: PathBuf,
    },
    ClearTemporary,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    /// To every window that connects, and after each change.
    State(State),
    Progress {
        clip: String,
        received: u64,
        total: u64,
        /// Through a relay, so slower.
        indirect: bool,
    },
    /// A temporary copy to play. It may be deleted later, when room is needed.
    Ready { clip: String, path: PathBuf },
    /// `Share`, `Unshare`, `Save` or `ClearTemporary` worked.
    Done(Command),
    /// `reason` is [`crate::Error::code`].
    Failed { command: Command, reason: String },
    /// The session ended. The program closes: start it again after signing in.
    SignedOut,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct State {
    /// The player's choice.
    pub sharing: bool,
    /// Friends can find this PC now. While `sharing` is on and this is off, it keeps trying.
    pub reachable: bool,
    /// Uploads wait for the game to end.
    pub paused: bool,
    pub upload_limit: u64,
    pub temporary_space: u64,
    pub temporary_used: u64,
    /// Clips friends are downloading, repeated if there are several friends.
    pub sending: Vec<String>,
}

/// Starts `clip-share.exe`, without a console and after the game in line for the processor.
/// A second one closes by itself.
pub fn start(program: &Path) -> std::io::Result<()> {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    command.spawn().map(|_| ())
}
