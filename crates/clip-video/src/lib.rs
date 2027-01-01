//! Screen capture and hardware encoding. Implements VideoPipeline.
//!
//! One thread does everything: it wakes at each frame time, takes the newest picture, converts it to NV12 on the
//! GPU and hands it to the encoder. It also wakes when the encoder has a packet ready. It never polls and frames
//! never reach system memory.
//!
//! Adapted from Rewind (<https://github.com/BioBuch/Rewind>), GPL-3.0-only.

// The logic that does not touch Windows is separate, so it is tested on any system.
#[cfg_attr(not(windows), allow(dead_code))]
mod bitstream;
#[cfg_attr(not(windows), allow(dead_code))]
mod geometry;
#[cfg_attr(not(windows), allow(dead_code))]
mod load;
#[cfg_attr(not(windows), allow(dead_code))]
mod need;
#[cfg_attr(not(windows), allow(dead_code))]
mod pacing;
#[cfg_attr(not(windows), allow(dead_code))]
mod quality;
#[cfg_attr(not(windows), allow(dead_code))]
mod queue;
mod slice_qp;
#[cfg_attr(not(windows), allow(dead_code))]
mod stats;
#[cfg(windows)]
mod win;

/// Screen capture with the GPU's own encoder.
///
/// `start` waits for the first encoded frame, because the track header comes from it. After `begin`, the engine
/// should call `request_keyframe`, since that first keyframe has already gone by.
///
/// The thread ends by itself after it reports `Event::DeviceLost`; call `stop` and then `start` to try again.
#[cfg(windows)]
pub fn pipeline() -> Box<dyn clip_core::VideoPipeline> {
    Box::new(win::GpuVideoPipeline::default())
}

/// Graphics card, encoder, way of capturing and frame counts of the last session, for the log file.
///
/// The counts are written each time `Event::FramesDropped` is sent and when the session ends.
#[cfg(windows)]
pub fn diagnostics() -> String {
    win::diagnostics()
}

/// For the programs that check the encoder and the clips.
#[doc(hidden)]
pub use slice_qp::QpReader;

/// For the program that compares the settings of the encoder. Not used while recording.
#[doc(hidden)]
#[cfg(windows)]
pub use win::{encoder_trial, Outcome};

/// For the program that measures memory, `misura-ram`. Not used while recording.
#[doc(hidden)]
#[cfg(windows)]
pub use win::{memory_steps, tune, Tuning};
