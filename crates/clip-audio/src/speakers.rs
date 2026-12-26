//! Turns surround sound into stereo without making it quieter.
//!
//! Many gaming headsets show up in Windows as a 7.1 output even though they have two speakers. Asked for stereo,
//! Windows adds the eight channels together and divides by the loudest sum they could ever reach, so ordinary stereo
//! sound, which leaves six of them empty, comes out almost four times too quiet. Here the front channels keep their
//! volume, and the limiter of each track deals with the rare moments when everything is loud at once.

use crate::timeline::Frame;

/// The channels of an output device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Speakers {
    pub channels: u16,
    /// Which speaker each channel is for, one bit each (`SPEAKER_*` in Windows). Zero if the device does not say.
    pub mask: u32,
}

impl Speakers {
    pub const STEREO: Self = Self { channels: 2, mask: 0x3 };

    /// Share of each channel that goes left and right. The usual 3 dB less for the centre and the sides; the subwoofer
    /// is left out, as players do.
    pub fn weights(self) -> Vec<Frame> {
        const LOWER: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let mask = if self.mask.count_ones() == self.channels.into() { self.mask } else { usual_mask(self.channels) };
        let mut weights: Vec<Frame> = (0..32)
            .filter(|bit| mask & (1 << bit) != 0)
            .map(|bit| match bit {
                0 => [1.0, 0.0],
                1 => [0.0, 1.0],
                2 => [LOWER; 2],
                // Back left, front left of centre, side left, and the ones above.
                4 | 6 | 9 | 12 | 15 => [LOWER, 0.0],
                5 | 7 | 10 | 14 | 17 => [0.0, LOWER],
                // Back centre, and the ones above in the middle.
                8 | 11 | 13 | 16 => [0.5; 2],
                _ => [0.0; 2],
            })
            .collect();
        if self.channels == 1 {
            weights = vec![[1.0; 2]];
        }
        weights.resize(self.channels.into(), [0.0; 2]);
        weights
    }
}

fn usual_mask(channels: u16) -> u32 {
    match channels {
        4 => 0x33,
        6 => 0x3F,
        8 => 0x63F,
        // Nobody knows what the others are for.
        _ => 0x3,
    }
}

/// Mixes one frame of 32-bit samples down to stereo.
pub fn to_stereo(frame: &[u8], weights: &[Frame]) -> Frame {
    let mut out = [0.0; 2];
    for (sample, [left, right]) in frame.chunks_exact(4).zip(weights) {
        let sample = f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]);
        out[0] += sample * left;
        out[1] += sample * right;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mix(speakers: Speakers, frame: &[f32]) -> Frame {
        let bytes: Vec<u8> = frame.iter().flat_map(|s| s.to_le_bytes()).collect();
        to_stereo(&bytes, &speakers.weights())
    }

    #[test]
    fn stereo_sound_keeps_its_volume_on_every_output() {
        for (channels, mask) in [(2, 0x3), (4, 0x33), (6, 0x3F), (6, 0x60F), (8, 0x63F), (8, 0xFF), (8, 0), (3, 0)] {
            let mut frame = vec![0.0; channels.into()];
            (frame[0], frame[1]) = (0.5, -0.25);
            assert_eq!(mix(Speakers { channels, mask }, &frame), [0.5, -0.25], "{channels} {mask:x}");
        }
    }

    #[test]
    fn the_other_speakers_are_heard_on_their_side() {
        let s = Speakers { channels: 8, mask: 0x63F };
        let only = |i: usize| {
            let mut frame = [0.0; 8];
            frame[i] = 1.0;
            mix(s, &frame)
        };
        let lower = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(only(2), [lower, lower]);
        assert_eq!(only(3), [0.0, 0.0]);
        for (left, right) in [(4, 5), (6, 7)] {
            assert_eq!((only(left), only(right)), ([lower, 0.0], [0.0, lower]));
        }
    }

    #[test]
    fn one_channel_goes_to_both_sides() {
        assert_eq!(mix(Speakers { channels: 1, mask: 0x4 }, &[0.5]), [0.5, 0.5]);
    }
}
