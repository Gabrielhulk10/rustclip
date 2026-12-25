//! Shared types and the contracts between modules.
//!
//! Every other crate depends on this one and never on a sibling, so the modules can be built in parallel.
//! This crate has no dependencies and no Windows code: it builds and is tested on any system.

mod control;
mod error;
mod media;
mod replay;
mod traits;

pub use control::{Command, Event, GameInfo, OpenTarget, SaveOrigin, Status, WindowId};
pub use error::{Error, Result};
pub use media::{AudioTrack, Codec, Packet, PacketKind, StreamInfo, Ticks, TrackId, TrackInfo, TICKS_PER_SEC};
pub use replay::RamReplay;
pub use traits::{
    AudioCapture, AudioConfig, CaptureTarget, ClipSnapshot, ClipWriter, EngineEvents, GameWatcher, HotkeySource,
    PacketSink, RateControl, ReplayLimits, ReplayStore, VideoConfig, VideoPipeline,
};
