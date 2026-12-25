//! A test signal without a camera, a GPU or a microphone: real H.264 and AAC, built here.
//!
//! A white bar crosses a grey picture once every 4 seconds. At each full second the picture has a white square and
//! the sound has a beep, both for a tenth of a second: if they do not match, audio and video are out of sync.

use clip_core::{AudioTrack, Codec, Packet, PacketKind, StreamInfo, Ticks, TrackInfo, TICKS_PER_SEC};

/// In blocks of 16x16 pixels.
const COLUMNS: usize = 40;
const ROWS: usize = 22;
pub const FPS: i64 = 60;
const KEYFRAME_EVERY: i64 = 2 * FPS;
const SAMPLE_RATE: i64 = 48_000;

const SILENCE: &[u8] = &[0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];
/// One AAC frame of a steady 937.5 Hz tone, which has a whole number of waves in a frame.
#[rustfmt::skip]
const BEEP: &[u8] = &[
    0x21, 0x15, 0x93, 0xDA, 0x22, 0x46, 0x8B, 0x12, 0x6F, 0xDF, 0x3F, 0x6F, 0xFE, 0x93, 0xFF, 0xE3,
    0xF8, 0xFA, 0xA4, 0x92, 0xE0, 0x03, 0x03, 0x03, 0x03, 0x33, 0x68, 0x9D, 0x73, 0x5D, 0x45, 0x7A,
    0x67, 0xC9, 0xF6, 0x9F, 0x16, 0x64, 0xDB, 0xDA, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12,
    0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x56, 0xED, 0xD7, 0xB1,
    0xB0, 0x93, 0x7E, 0xF9, 0xFB, 0x7F, 0xF4, 0x9F, 0xFF, 0x1F, 0xC7, 0xD5, 0x24, 0x97, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x03, 0x80,
];

pub fn stream(audio_tracks: &[AudioTrack]) -> StreamInfo {
    let mut tracks = vec![TrackInfo::Video {
        codec: Codec::H264,
        width: COLUMNS as u32 * 16,
        height: ROWS as u32 * 16,
        fps: FPS as u32,
        header: parameter_sets(),
    }];
    tracks.extend(audio_tracks.iter().map(|track| TrackInfo::Audio {
        track: *track,
        sample_rate: SAMPLE_RATE as u32,
        channels: 2,
        header: vec![0x11, 0x90],
    }));
    StreamInfo { tracks }
}

/// Packets in the order in which a real capture delivers them, starting at `zero`.
pub struct Signal {
    zero: Ticks,
    audio_tracks: u8,
    frame: i64,
    audio_frame: i64,
    audio_track: u8,
    /// Blocks changed in each frame: sets the bitrate.
    pub busy_blocks: usize,
}

impl Signal {
    pub fn new(zero: Ticks, audio_tracks: usize) -> Self {
        Self { zero, audio_tracks: audio_tracks as u8, frame: 0, audio_frame: 0, audio_track: 0, busy_blocks: 90 }
    }
}

impl Iterator for Signal {
    type Item = Packet;

    fn next(&mut self) -> Option<Packet> {
        let audio_at = self.audio_frame * 1024 * TICKS_PER_SEC / SAMPLE_RATE;
        let video_at = self.frame * TICKS_PER_SEC / FPS;
        if self.audio_tracks > 0 && audio_at < video_at {
            let track = self.audio_track;
            let beep = self.audio_frame * 1024 % SAMPLE_RATE < SAMPLE_RATE / 10;
            self.audio_track = (track + 1) % self.audio_tracks;
            self.audio_frame += i64::from(self.audio_track == 0);
            return Some(Packet {
                track: 1 + track,
                kind: PacketKind::Audio,
                pts: self.zero + audio_at,
                dts: self.zero + audio_at,
                duration: 1024 * TICKS_PER_SEC / SAMPLE_RATE,
                data: if beep { BEEP } else { SILENCE }.into(),
            });
        }
        let keyframe = self.frame % KEYFRAME_EVERY == 0;
        let packet = Packet {
            track: 0,
            kind: if keyframe { PacketKind::Keyframe } else { PacketKind::Delta },
            pts: self.zero + video_at,
            dts: self.zero + video_at,
            duration: TICKS_PER_SEC / FPS,
            data: picture(self.frame, self.busy_blocks).into(),
        };
        self.frame += 1;
        Some(packet)
    }
}

/// Brightness of a block at a given frame.
fn luma(frame: i64, column: usize, row: usize) -> u8 {
    let bar = (frame / 6) as usize % COLUMNS;
    let square = column < 6 && row < 6;
    if column == bar || (square && frame % FPS < FPS / 10) {
        235
    } else {
        60 + (row * 4) as u8
    }
}

/// Uncompressed blocks for what changes, "same as before" for the rest.
fn picture(frame: i64, busy: usize) -> Vec<u8> {
    let in_group = frame % KEYFRAME_EVERY;
    let keyframe = in_group == 0;
    let mut b = Bits::default();
    b.ue(0);
    b.ue(if keyframe { 7 } else { 5 });
    b.ue(0);
    b.bits(in_group as u32 % 256, 8);
    if keyframe {
        b.ue((frame / KEYFRAME_EVERY % 2) as u32);
        b.bits(0, 2);
    } else {
        b.bits(0, 3);
    }
    b.ue(0);
    b.ue(1);

    let mut skipped = 0;
    let busy_from = frame as usize * busy;
    for i in 0..COLUMNS * ROWS {
        let (column, row) = (i % COLUMNS, i / COLUMNS);
        let now = luma(frame, column, row);
        let refreshed = (i + COLUMNS * ROWS - busy_from % (COLUMNS * ROWS)) % (COLUMNS * ROWS) < busy;
        if !keyframe && !refreshed && now == luma(frame - 1, column, row) {
            skipped += 1;
            continue;
        }
        if keyframe {
            b.ue(25);
        } else {
            b.ue(skipped);
            b.ue(30);
            skipped = 0;
        }
        b.align();
        b.0.extend([now; 256]);
        b.0.extend([128; 128]);
        b.1 = 0;
    }
    if skipped > 0 {
        b.ue(skipped);
    }
    let mut out = Vec::new();
    nal(&mut out, if keyframe { 0x65 } else { 0x41 }, b);
    out
}

fn parameter_sets() -> Vec<u8> {
    let mut sps = Bits(vec![66, 0xC0, 51], 0);
    sps.ue(0);
    sps.ue(4);
    sps.ue(2);
    sps.ue(1);
    sps.bits(0, 1);
    sps.ue(COLUMNS as u32 - 1);
    sps.ue(ROWS as u32 - 1);
    sps.bits(0b1100, 4);
    let mut pps = Bits::default();
    pps.ue(0);
    pps.ue(0);
    pps.bits(0, 2);
    for _ in 0..3 {
        pps.ue(0);
    }
    pps.bits(0, 3);
    for _ in 0..3 {
        pps.ue(0);
    }
    pps.bits(0b100, 3);
    let mut out = Vec::new();
    nal(&mut out, 0x67, sps);
    nal(&mut out, 0x68, pps);
    out
}

/// Bytes, and how many bits of the last one are used (0 means all).
#[derive(Default)]
struct Bits(Vec<u8>, u32);

impl Bits {
    fn bits(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            if self.1 == 0 {
                self.0.push(0);
            }
            if let Some(last) = self.0.last_mut() {
                *last |= ((value >> i & 1) as u8) << (7 - self.1);
            }
            self.1 = (self.1 + 1) % 8;
        }
    }
    fn ue(&mut self, value: u32) {
        let len = 32 - (value + 1).leading_zeros();
        self.bits(0, len - 1);
        self.bits(value + 1, len);
    }
    fn align(&mut self) {
        self.1 = 0;
    }
}

fn nal(out: &mut Vec<u8>, header: u8, mut payload: Bits) {
    payload.bits(1, 1);
    out.extend_from_slice(&[0, 0, 0, 1, header]);
    let mut zeros = 0;
    for byte in payload.0 {
        if zeros == 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
}
