//! Game detection, hotkeys, tray and notifications. Implements GameWatcher and HotkeySource.
//!
//! Everything runs on two threads of this crate, which sleep almost all the time: one for keys and
//! games, one for the tray and the notifications. A slow taskbar therefore never delays a hotkey.
//!
//! Callbacks run on those threads, so they must return at once.

mod keys;
mod rules;
mod text;

#[cfg(windows)]
mod autostart;
#[cfg(windows)]
mod canvas;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod games;
#[cfg(windows)]
mod hotkeys;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod notify;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod pump;
#[cfg(windows)]
mod tray;

use std::path::PathBuf;
use std::sync::Arc;

use clip_core::Ticks;

#[cfg(windows)]
pub use autostart::{autostart_enabled, forget_autostart, set_autostart};
#[cfg(windows)]
pub use clipboard::copy_file;
#[cfg(windows)]
pub use games::{game_watcher, set_game_lists};
#[cfg(windows)]
pub use hotkeys::hotkeys;
#[cfg(windows)]
pub use notify::notify;
#[cfg(windows)]
pub use tray::{tray, Tray};

/// Provisional: the only place where this crate names the app.
pub const APP_NAME: &str = "Ciak";

/// Provisional default keys, for the settings file.
pub mod default_keys {
    pub const SAVE_REPLAY: &str = "Alt+C";
    pub const COPY_LAST_CLIP: &str = "Alt+D";
    pub const TOGGLE_RECORDING: &str = "Alt+V";
    pub const TOGGLE_MICROPHONE: &str = "Alt+M";
    pub const ADD_BOOKMARK: &str = "Alt+B";
}

/// A small picture for the notification: opaque BGRA, rows from the top, no padding.
#[derive(Debug, Clone)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
}

#[derive(Debug, Clone)]
pub struct SavedClip {
    pub path: PathBuf,
    /// The file name is shown when there is no game.
    pub game: Option<String>,
    pub duration: Ticks,
    pub bytes: u64,
    /// The app's mark is drawn when it is missing.
    pub thumbnail: Option<Thumbnail>,
}

/// What to show over the game. A new notice replaces the one on screen.
#[derive(Debug, Clone)]
pub enum Notice {
    ClipSaved {
        clip: SavedClip,
        /// Plays a short sound.
        sound: bool,
    },
    SaveFailed {
        reason: String,
    },
    /// The clip is being shrunk before the copy.
    Copying,
    Copied,
    CopyFailed {
        reason: String,
    },
    RecordingStarted,
    RecordingSaved {
        duration: Ticks,
    },
    Replay {
        on: bool,
    },
    Microphone {
        muted: bool,
    },
    /// A moment of the recording was marked.
    Bookmark {
        at: Ticks,
    },
    BookmarkFailed {
        reason: String,
    },
    /// Automatic clips of this game need an answer in the window.
    AutoClipsSetup {
        game: String,
    },
    /// The app is a newer version than the last time.
    Updated {
        version: &'static str,
    },
}
