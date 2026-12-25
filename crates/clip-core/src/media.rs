use std::sync::Arc;

/// Time in units of 100 ns on the QueryPerformanceCounter clock. Audio and video use the same clock.
pub type Ticks = i64;
pub const TICKS_PER_SEC: Ticks = 10_000_000;

/// Index of a track in [`StreamInfo::tracks`].
pub type TrackId = u8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioTrack {
    Mix,
    Game,
    Voice,
    Music,
    Microphone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackInfo {
    Video {
        codec: Codec,
        width: u32,
        height: u32,
        fps: u32,
        /// Parameter sets in Annex B (H.264, HEVC) or the sequence header OBU (AV1).
        header: Vec<u8>,
    },
    /// Always AAC-LC: audio is compressed before it reaches the buffer.
    Audio {
        track: AudioTrack,
        sample_rate: u32,
        channels: u8,
        /// AudioSpecificConfig, needed by the MP4 writer.
        header: Vec<u8>,
    },
}

/// Describes every track of a session. When the size or codec changes, a new session starts, so one clip never
/// mixes two formats.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamInfo {
    pub tracks: Vec<TrackInfo>,
}

impl StreamInfo {
    pub fn video_track(&self) -> Option<TrackId> {
        self.tracks.iter().position(|t| matches!(t, TrackInfo::Video { .. })).and_then(|i| TrackId::try_from(i).ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    /// A video frame that can be decoded on its own. A clip starts here.
    Keyframe,
    Delta,
    Audio,
}

/// One compressed video frame or AAC frame. Cloning copies a pointer, not the data.
#[derive(Debug, Clone)]
pub struct Packet {
    pub track: TrackId,
    pub kind: PacketKind,
    pub pts: Ticks,
    /// Order for the decoder. Equal to `pts` when the encoder makes no B-frames.
    pub dts: Ticks,
    pub duration: Ticks,
    pub data: Arc<[u8]>,
}
