use std::path::Path;
use std::sync::Arc;

use crate::{AudioTrack, Codec, Command, Event, GameInfo, Packet, Result, StreamInfo, Ticks, TrackInfo, WindowId};

/// Where capture and audio deliver compressed packets. Called from their real-time threads.
///
/// `push` must return at once: no disk access and no waiting on the interface.
pub trait PacketSink: Send + Sync {
    fn push(&self, packet: Packet);
}

/// Where modules report what happened. Must return at once, like [`PacketSink::push`].
pub trait EngineEvents: Send + Sync {
    fn emit(&self, event: Event);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    Window(WindowId),
    /// Device name such as `\\.\DISPLAY1`; `None` is the primary monitor.
    Monitor(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateControl {
    /// Constant quality with a ceiling, so a busy scene cannot outgrow the buffer.
    /// `level` goes from 0 to 100, higher is better (the Media Foundation scale).
    Quality {
        level: u8,
        /// The ceiling, in thousandths of a bit for each pixel. Only the capture knows the size of the picture, and an
        /// ultrawide one has a third more pixels than a 16:9 one of the same height.
        max_millibits_per_pixel: u32,
    },
    Constant {
        kbps: u32,
    },
}

impl RateControl {
    /// The most that comes out of the encoder at this size.
    pub fn max_kbps(self, (width, height): (u32, u32), fps: u32) -> u32 {
        match self {
            Self::Constant { kbps } => kbps,
            Self::Quality { max_millibits_per_pixel, .. } => {
                let pixels_per_sec = u64::from(width) * u64::from(height) * u64::from(fps);
                let kbps = pixels_per_sec * u64::from(max_millibits_per_pixel) / 1_000_000;
                u32::try_from(kbps).unwrap_or(u32::MAX).clamp(2_000, 120_000)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoConfig {
    pub target: CaptureTarget,
    /// `None` keeps the size of the source.
    pub height: Option<u32>,
    pub fps: u32,
    pub codec: Codec,
    pub rate: RateControl,
    pub keyframe_secs: u32,
    pub show_cursor: bool,
}

/// Capture and encoding together, because the frame must stay on one GPU device between the two.
pub trait VideoPipeline: Send {
    /// Starts the threads and returns the video track actually in use (the codec can differ from the request).
    fn start(
        &mut self,
        config: &VideoConfig,
        track: u8,
        sink: Arc<dyn PacketSink>,
        events: Arc<dyn EngineEvents>,
    ) -> Result<TrackInfo>;
    /// Asks for a keyframe soon, for example when a recording starts.
    fn request_keyframe(&self);
    /// Stops and joins every thread. No packet arrives after it returns.
    fn stop(&mut self);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioConfig {
    /// Tracks to record, in order. `Mix` first, so every player has a track it can play.
    pub tracks: Vec<AudioTrack>,
    /// Process of the game, for its own track.
    pub game_pid: Option<u32>,
    /// Chat programs, for the `Voice` track and for `Mix`.
    pub voice_apps: Vec<String>,
    /// How loud `voice_apps` are in `Mix`, from 0 to 100. 0 keeps them out of it.
    pub voice_volume: u8,
    pub music_apps: Vec<String>,
    /// `None` is the Windows default device.
    pub microphone: Option<String>,
    /// From 0 to 100. At 0 the microphone is not even opened.
    pub microphone_volume: u8,
    pub kbps_per_track: u32,
    /// False delivers uncompressed sound, for a replay on disk: the encoders take much more memory than all the rest of
    /// the audio. The clip writer compresses it then. See `TrackInfo::Audio`.
    pub compress: bool,
}

/// Captures and mixes audio, and compresses it to AAC if asked.
pub trait AudioCapture: Send {
    fn start(
        &mut self,
        config: &AudioConfig,
        first_track: u8,
        sink: Arc<dyn PacketSink>,
        events: Arc<dyn EngineEvents>,
    ) -> Result<Vec<TrackInfo>>;
    fn set_microphone_muted(&self, muted: bool);
    fn stop(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayLimits {
    pub duration: Ticks,
    /// Bytes of packets the store may keep in memory. The rest goes to disk or is dropped, oldest first.
    pub max_ram_bytes: usize,
}

/// Packets chosen for one clip. Read one at a time, so saving a long clip does not load it into memory.
pub trait ClipSnapshot: Send {
    /// Starts with a video keyframe. Packets keep the order in which they were pushed.
    fn next_packet(&mut self) -> Result<Option<Packet>>;
}

/// The last N seconds. One version keeps them in memory, the other on disk.
pub trait ReplayStore: Send {
    /// Drops everything and starts a session with this format.
    fn begin(&mut self, info: StreamInfo, limits: ReplayLimits);
    fn push(&mut self, packet: Packet) -> Result<()>;
    /// A stable view of the last `duration`. New packets keep arriving while it is read, and it stays readable after
    /// the store is gone: a clip can still be saving when the next session starts.
    fn snapshot(&self, duration: Ticks) -> Result<Box<dyn ClipSnapshot>>;
    fn ram_bytes(&self) -> usize;
}

/// Writes one file as packets arrive. Used for replays and for long recordings alike.
pub trait ClipWriter: Send {
    fn write(&mut self, packet: &Packet) -> Result<()>;
    /// Completes the file and gives it its final name. Dropping the writer without this removes the partial file.
    fn finish(self: Box<Self>) -> Result<()>;
    fn path(&self) -> &Path;
}

/// Tells the engine which game is being played. Never opens a game's memory.
///
/// Switching to another program is not a change: `None` means that the game's window is gone. A new game in front, or
/// a new window of the same game, is a change. The engine drops the replay when this changes.
pub trait GameWatcher: Send {
    fn start(&mut self, on_change: Box<dyn Fn(Option<GameInfo>) + Send>) -> Result<()>;
    fn stop(&mut self);
}

/// Turns global keys into commands.
pub trait HotkeySource: Send {
    /// Returns the bindings Windows refused, for example because another program holds them.
    fn bind(&mut self, bindings: &[(String, Command)], on_press: Box<dyn Fn(Command) + Send>) -> Result<Vec<String>>;
    fn unbind_all(&mut self);
}
