//! What the engine and the window share: settings, clip library and the pipe between them.

mod edit;
mod export;
mod library;
pub mod paths;
mod pipe;
mod settings;
mod wire;

pub use edit::{EditJob, Framing, Music, Piece, Shape, Text, TextMotion, TextStyle, Transition, TransitionKind};
pub use export::{ExportJob, ExportProgress, ExportSize, TrackVolume};
pub use library::{Bookmark, Clip, Library, NewClip};
pub use pipe::{Client, ClientId, PipeClient, PipeReceived, PipeServer, Received, Server, ServerProcess};
pub use settings::{AutoClips, Hotkeys, Quality, Settings, Source, AUDIO_KBPS};

/// Provisional name, used for folders and the pipe. Change it only here.
pub const APP_NAME: &str = "Ciak";
