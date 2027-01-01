//! Decides when a block of audio is complete, and mixes the sources of each track.

use clip_core::{AudioTrack, Ticks, TICKS_PER_SEC};

use crate::timeline::{Frame, SAMPLE_RATE};

/// Frames in one AAC packet.
pub const BLOCK: usize = 1024;

/// How long a block waits for the slowest device: 120 ms. The sound of single programs can come 30 ms after the rest.
pub const LATENCY: i64 = SAMPLE_RATE * 120 / 1000;

/// If the thread falls further behind than this (the PC was asleep), the missing time is skipped.
const MAX_BEHIND: i64 = SAMPLE_RATE;

/// What a captured stream contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Everything the default output device plays.
    System,
    Game,
    Voice,
    /// The output of the chat program, or its voices captured anew. Only compared with the voices, never in a track.
    VoiceReference,
    Music,
    Microphone,
}

/// The sources that make up a track.
pub fn sources_of(track: AudioTrack, has_game: bool) -> &'static [Source] {
    match track {
        AudioTrack::Mix => &[Source::System, Source::Microphone, Source::Voice],
        AudioTrack::Game if has_game => &[Source::Game],
        AudioTrack::Game => &[Source::System],
        AudioTrack::Voice => &[Source::Voice],
        AudioTrack::Music => &[Source::Music],
        AudioTrack::Microphone => &[Source::Microphone],
    }
}

/// Converts between the common clock and frames since the session started.
pub struct Clock {
    origin: Ticks,
    /// First frame of the next block.
    next: i64,
}

impl Clock {
    pub fn new(origin: Ticks) -> Self {
        Self { origin, next: 0 }
    }

    pub fn frame_at(&self, time: Ticks) -> f64 {
        (time - self.origin) as f64 * SAMPLE_RATE as f64 / TICKS_PER_SEC as f64
    }

    pub fn time_of(&self, frame: i64) -> Ticks {
        self.origin + (frame as i128 * TICKS_PER_SEC as i128 / SAMPLE_RATE as i128) as Ticks
    }

    pub fn next(&self) -> i64 {
        self.next
    }

    /// First frame of a block that can be sent, if there is one. `latency` is zero when the session is closing.
    pub fn take_block(&mut self, now: Ticks, latency: i64) -> Option<i64> {
        let complete = self.frame_at(now) as i64 - latency;
        if complete - self.next > MAX_BEHIND {
            self.next = complete - BLOCK as i64;
        }
        (self.next + BLOCK as i64 <= complete).then(|| {
            let start = self.next;
            self.next += BLOCK as i64;
            start
        })
    }
}

/// Lowers the volume for a moment when the sum of the sources would distort.
pub struct Limiter {
    gain: f32,
}

impl Limiter {
    /// Volume comes back over about 100 ms.
    const RELEASE: f32 = 1.0 / 4800.0;

    pub fn new() -> Self {
        Self { gain: 1.0 }
    }

    pub fn write_pcm(&mut self, input: &[Frame], out: &mut Vec<u8>) {
        out.clear();
        for &[l, r] in input {
            let peak = l.abs().max(r.abs());
            self.gain += (1.0 - self.gain) * Self::RELEASE;
            if peak * self.gain > 1.0 {
                self.gain = 1.0 / peak;
            }
            for s in [l, r] {
                let s = (s * self.gain * 32767.0).round() as i16;
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
}

/// The Windows encoder accepts only these bitrates.
pub fn supported_kbps(requested: u32) -> u32 {
    [96_u32, 128, 160, 192].into_iter().min_by_key(|k| k.abs_diff(requested)).unwrap_or(160)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_follow_each_other_without_drifting() {
        let origin = 123_456_789;
        let mut clock = Clock::new(origin);
        let mut now = origin;
        let mut expected = 0;
        // One hour, waking up at uneven moments.
        for i in 0..180_000 {
            now += if i % 3 == 0 { 310_000 } else { 145_000 };
            while let Some(start) = clock.take_block(now, LATENCY) {
                assert_eq!(start, expected);
                expected += BLOCK as i64;
            }
        }
        let behind = now - clock.time_of(clock.next());
        assert!(behind < (LATENCY + BLOCK as i64 + 1) * 10_000 / 48);
        assert_eq!(clock.time_of(48_000 * 3600), origin + 3600 * TICKS_PER_SEC);
    }

    #[test]
    fn after_sleep_the_missing_time_is_skipped() {
        let mut clock = Clock::new(0);
        let now = 8 * 3600 * TICKS_PER_SEC;
        let start = clock.take_block(now, LATENCY).unwrap();
        assert!(now - clock.time_of(start) < TICKS_PER_SEC / 5);
        assert_eq!(clock.take_block(now, LATENCY), None);
    }

    #[test]
    fn the_limiter_leaves_normal_sound_alone_and_never_wraps() {
        let mut limiter = Limiter::new();
        let mut out = Vec::new();
        limiter.write_pcm(&[[0.5, -0.5]], &mut out);
        assert_eq!(out, [0x00, 0x40, 0x00, 0xC0]);
        limiter.write_pcm(&[[3.0, -1.5], [2.5, 0.0]], &mut out);
        let first = i16::from_le_bytes([out[0], out[1]]);
        let second = i16::from_le_bytes([out[2], out[3]]);
        assert_eq!((first, second), (32767, -16384));
        assert!(i16::from_le_bytes([out[4], out[5]]) > 27_000);
    }

    #[test]
    fn bitrate_is_rounded_to_what_windows_accepts() {
        assert_eq!(supported_kbps(0), 96);
        assert_eq!(supported_kbps(160), 160);
        assert_eq!(supported_kbps(320), 192);
    }

    #[test]
    fn the_game_track_needs_a_game() {
        assert_eq!(sources_of(AudioTrack::Game, true), [Source::Game]);
        assert_eq!(sources_of(AudioTrack::Game, false), [Source::System]);
    }
}
