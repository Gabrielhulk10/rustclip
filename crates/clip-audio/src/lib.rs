//! Audio capture, mixing and AAC. Implements AudioCapture.
//!
//! One thread does everything: it reads the Windows devices, places each piece of sound on a common timeline, mixes
//! the tracks and compresses them if asked. For a replay on disk it delivers them uncompressed, and `clip_writer`
//! compresses them when a file is written.
//!
//! - `Mix` is all the sound of the PC (default output device) plus the microphone.
//!   The Windows volume and mute of that output are undone when the game track shows that they reached the sound.
//!   The chat programs in it follow `voice_volume`, whatever output they play on.
//! - `Game` is only the process tree of `game_pid`. Without a pid it is all the sound of the PC.
//! - `Voice` and `Music` are the process trees of the listed programs.
//! - `Microphone` is the microphone alone.
//!
//! Every track always produces packets, silent when there is nothing to hear, and all tracks have the same times.
//!
//! When a device disappears, the default one takes its place, until the chosen microphone is back. If nothing
//! can be opened, `Event::DeviceLost` is sent once and the track stays silent while this module keeps trying. The engine
//! must not restart the session for it.

// Outside Windows only the tests use these modules.
#![cfg_attr(not(windows), allow(dead_code))]

mod compress;
mod drift;
mod matching;
mod mixer;
mod processes;
mod speakers;
mod timeline;
mod voices;
mod volume;
mod writer;

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use crate::windows::{
    capture, clip_writer, compress_live, diagnostics, encoder_check, memory_steps, microphones, program_pid, Microphone,
};
