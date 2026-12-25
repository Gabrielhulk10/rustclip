use std::path::PathBuf;

use crate::Ticks;

/// A Windows window handle, stored as a number so that this crate needs no Windows code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct WindowId(pub isize);

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GameInfo {
    pub window: WindowId,
    pub pid: u32,
    pub exe: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SaveOrigin {
    Hotkey,
    Interface,
    Auto,
}

/// Where the window opens. If it is already open, it moves there.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OpenTarget {
    #[default]
    Library,
    /// The editor, on this clip.
    Clip(PathBuf),
    Settings,
}

/// What the interface, the hotkeys and the tray can ask of the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Command {
    SaveReplay {
        origin: SaveOrigin,
    },
    SetReplay(bool),
    ToggleRecording,
    ToggleMicrophone,
    /// Marks this moment of the long recording that is running. The hotkey sends no label. A module that marks by itself
    /// says what happened, such as `Uccisione`, and then nothing is shown to the player, not even a failure.
    AddBookmark {
        label: Option<String>,
    },
    /// The settings file changed: read it again.
    ReloadConfig,
    GetStatus,
    /// Sent once after connecting by a program that is not the window and only wants the events.
    Listen,
    /// Puts the newest clip on the clipboard as a file, shrunk first if it is over the size limit in the settings.
    /// Works with the window closed. Answered by `ClipCopied` or `CopyFailed`.
    CopyLastClip,
    /// The same for a clip chosen in the window.
    CopyClip(PathBuf),
    OpenInterface(OpenTarget),
    Quit,
}

/// Small on purpose. The clip list is not here: the interface reads the library itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Status {
    pub replay_on: bool,
    /// Seconds since 1970, UTC, so that a window opened later shows the right time.
    pub recording_since: Option<i64>,
    pub microphone_muted: bool,
    pub game: Option<String>,
    pub buffered: Ticks,
    pub buffer_ram_bytes: usize,
    pub dropped_frames: u64,
}

/// Its own name because serde would read a plain `&'static str` as borrowed from the message.
type ModuleName = &'static str;

/// What the engine tells the interface and the notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Event {
    Status(Status),
    ClipSaved {
        path: PathBuf,
        origin: SaveOrigin,
    },
    SaveFailed {
        reason: String,
    },
    ClipCopied {
        path: PathBuf,
    },
    /// The clip is over the limit and is being shrunk. `ClipCopied` or `CopyFailed` follows.
    Copying,
    CopyFailed {
        reason: String,
    },
    /// It is already in the library, under the path the recording will have.
    BookmarkAdded {
        path: PathBuf,
        /// From the start of the recording.
        at: Ticks,
        label: Option<String>,
    },
    BookmarkFailed {
        reason: String,
    },
    /// The oldest automatic clips were deleted to stay under the space limit. The library changed.
    OldClipsDeleted {
        count: usize,
    },
    /// Automatic clips of this game need a change to its settings. The window asks the player and writes the answer in
    /// `Settings::auto_clips`: `set_up_games` for yes, `off_games` for no. Repeated to each window that opens until then.
    AutoClipsSetup {
        /// What goes in the settings.
        id: String,
        /// What to show.
        name: String,
    },
    /// The window is already open and should move here. Only the interface needs it.
    Show(OpenTarget),
    GameChanged(Option<GameInfo>),
    /// The captured window is gone, as when the game closes. Not a failure.
    SourceClosed,
    /// The size or format of the source changed: the engine starts a new session.
    FormatChanged,
    DeviceLost {
        /// `video`, `audio`, `storage` or `system`.
        #[cfg_attr(feature = "serde", serde(deserialize_with = "module_name"))]
        module: ModuleName,
        reason: String,
    },
    FramesDropped {
        total: u64,
    },
}

/// The names are fixed, so reading them back needs no allocation that lives forever.
#[cfg(feature = "serde")]
fn module_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<&'static str, D::Error> {
    let name = <String as serde::Deserialize>::deserialize(d)?;
    Ok(["video", "audio", "storage", "system"].into_iter().find(|n| *n == name).unwrap_or("other"))
}
