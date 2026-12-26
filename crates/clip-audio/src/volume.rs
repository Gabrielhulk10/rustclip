//! Keeps the Windows volume out of the recording.
//!
//! What we copy from an output has already been through its volume on some devices and not on others, and no property
//! says which: those without a hardware volume are of both kinds. The game's own sound is copied before that volume, so
//! comparing the two tells. Until there is proof, nothing is changed: sound raised by mistake would be distorted.

use crate::mixer::BLOCK;
use crate::timeline::{Frame, SAMPLE_RATE};

/// What the Windows volume of an output does to the sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Volume {
    /// 1 leaves the sound as it is.
    pub level: f32,
    pub muted: bool,
}

/// Volume at the first and at the last frame of a block. In between it changes evenly.
pub type Ramp = [f32; 2];

pub struct VolumeCorrection {
    /// The sound of this output has its volume in it.
    proven: bool,
    /// Signs that the volume is in the sound, or that it is not.
    signs: (u32, u32),
    /// The last sound of the output and of the game, in one channel, not compared yet.
    heard: (Vec<f32>, Vec<f32>),
    /// When the volume changed, and to what.
    changes: Vec<(i64, Volume)>,
    output: Option<f32>,
    game: f32,
}

impl VolumeCorrection {
    /// A change of volume reaches the sound a little before or after we notice it.
    const MARGIN: i64 = SAMPLE_RATE * 60 / 1000;
    /// Blocks can be this late.
    const KEPT: i64 = 2 * SAMPLE_RATE;
    /// Frames compared together: 64 ms.
    const GROUP: usize = 3 * BLOCK;
    /// The two sounds can be this far apart: 10 ms.
    const SHIFT: usize = 480;
    /// Above this the volume cannot be told from no volume, and makes no real difference.
    const NEARLY_FULL: f32 = 0.85;
    /// Below this the output counts as silent.
    const NEARLY_SILENT: f32 = 0.01;
    /// The game is compared from this average level on. Nobody hears it, so the proof is often there before the sound.
    const ENOUGH: f32 = 0.000_03;
    /// How close a measured volume must be.
    const TOLERANCE: f32 = 0.1;
    const PROOF: u32 = 4;
    /// More, because after it the question is closed for this session.
    const DISPROOF: u32 = 40;

    /// `proven` if an earlier session found it out for the same output.
    pub fn new(proven: bool) -> Self {
        Self { proven, signs: (0, 0), heard: Default::default(), changes: Vec::new(), output: None, game: 0.0 }
    }

    pub fn proven(&self) -> bool {
        self.proven
    }

    /// Call it often with the volume of this moment.
    pub fn note(&mut self, frame: i64, volume: Volume) {
        if self.changes.last().is_none_or(|(_, last)| *last != volume) {
            self.changes.push((frame, volume));
        }
        while self.changes.get(1).is_some_and(|(next, _)| *next < frame - Self::KEPT) {
            self.changes.remove(0);
        }
    }

    /// How loud the output, and the game in its place, should be in the block that starts at `start`. `game` is `None`
    /// when the game has no sound of its own.
    pub fn block(&mut self, start: i64, output: &[Frame], game: Option<&[Frame]>) -> (Ramp, Ramp) {
        let (from, to) = (start - Self::MARGIN, start + BLOCK as i64 + Self::MARGIN);
        let first = self.changes.iter().rposition(|(at, _)| *at <= from).unwrap_or(0);
        let near = || self.changes[first..].iter().take_while(|(at, _)| *at < to).map(|(_, v)| *v);
        // Of two volumes, the higher one: better a moment too quiet than a burst.
        let level = near().map(|v| v.level).reduce(f32::max).unwrap_or(1.0);
        let muted = near().any(|v| v.muted);
        let steady = near().count() == 1 && !muted;

        if let Some(game) = game.filter(|_| steady && !self.proven && level < Self::NEARLY_FULL) {
            self.compare(level, output, game);
        } else {
            self.heard.0.clear();
            self.heard.1.clear();
        }
        let silent = (muted && output.iter().all(|f| *f == [0.0; 2])) || (self.proven && level < Self::NEARLY_SILENT);
        let (output, instead) = match (silent, self.proven) {
            (true, _) => (0.0, 1.0),
            (false, true) => (1.0 / level.min(1.0), 0.0),
            (false, false) => (1.0, 0.0),
        };
        let before = (self.output.replace(output).unwrap_or(output), std::mem::replace(&mut self.game, instead));
        ([before.0, output], [before.1, instead])
    }

    fn compare(&mut self, level: f32, output: &[Frame], game: &[Frame]) {
        if self.signs.1 >= Self::DISPROOF {
            return;
        }
        let (o, g) = &mut self.heard;
        o.extend(output.iter().map(|f| f[0] + f[1]));
        g.extend(game.iter().map(|f| f[0] + f[1]));
        if g.len() < Self::GROUP {
            return;
        }
        let found = share(o, g, Self::SHIFT, Self::ENOUGH);
        o.clear();
        g.clear();
        let Some((share, likeness)) = found else { return };
        // The clearer the game is in the output, the more a sign is worth.
        let worth = match likeness {
            0.95.. => 2,
            0.6.. => 1,
            _ => return,
        };
        let near = |volume: f32| (share / volume - 1.0).abs() < Self::TOLERANCE;
        if near(level) {
            self.signs.0 += worth;
            self.proven = self.signs.0 >= Self::PROOF;
        } else if near(1.0) {
            self.signs = (0, self.signs.1 + worth);
        } else {
            self.signs.0 = self.signs.0.saturating_sub(1);
        }
    }
}

/// How loud `part` is inside `whole`, where it can be up to `shift` frames early or late, and how much of `whole` it
/// explains, from 0 to 1. Other sounds in `whole` lower the second number and hardly touch the first, because they do
/// not follow `part`. `None` when `part` is quieter than `enough`.
fn share(whole: &[f32], part: &[f32], shift: usize, enough: f32) -> Option<(f32, f32)> {
    let product = |a: &[f32], b: &[f32]| {
        // Eight sums side by side: the compiler turns them into one vector.
        let mut sums = [0.0_f32; 8];
        for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
            for i in 0..8 {
                sums[i] += a[i] * b[i];
            }
        }
        sums.iter().sum::<f32>()
    };
    let part = part.get(shift..part.len().checked_sub(shift)?)?;
    let energy = product(part, part);
    // Both channels are added up in one, hence the 2.
    if energy <= (2.0 * enough).powi(2) * part.len() as f32 {
        return None;
    }
    let windows = whole.windows(part.len());
    let (common, there) = windows.map(|w| (product(w, part), w)).max_by(|a, b| a.0.total_cmp(&b.0))?;
    let whole = product(there, there);
    Some((common / energy, common / (energy * whole).sqrt().max(f32::MIN_POSITIVE)))
}

/// Adds `sound` to `out`.
pub fn add(sound: &[Frame], [from, to]: Ramp, out: &mut [Frame]) {
    let step = (to - from) / sound.len().max(1) as f32;
    for (n, (out, sound)) in out.iter_mut().zip(sound).enumerate() {
        let gain = from + step * (n + 1) as f32;
        out[0] += sound[0] * gain;
        out[1] += sound[1] * gain;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: Volume = Volume { level: 0.5, muted: false };

    /// A sound that grows and fades, as games do.
    fn sound(block: i64, loudness: f32) -> Vec<Frame> {
        let swell = 0.6 + 0.4 * (block as f32 * 0.37).sin();
        (0..BLOCK).map(|n| [(n as f32 * 0.06).sin() * loudness * swell; 2]).collect()
    }

    fn scaled(sound: &[Frame], by: f32) -> Vec<Frame> {
        sound.iter().map(|f| f.map(|s| s * by)).collect()
    }

    /// The same for every run, but like nothing else: `seed` picks another one.
    fn noise(block: i64, seed: u64, loudness: f32) -> Vec<Frame> {
        let mut x = (block as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seed.wrapping_mul(0xD1B5_4A32_D192_ED03);
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x as i64 as f64 / i64::MAX as f64) as f32 * loudness
        };
        (0..BLOCK).map(|_| [next(); 2]).collect()
    }

    /// Gain of the output after `blocks`, given what reaches it when the game plays `sound(block, 0.1)`.
    fn after(blocks: i64, volume: Volume, output: impl Fn(i64, &[Frame]) -> Vec<Frame>) -> f32 {
        let mut correction = VolumeCorrection::new(false);
        let mut gain = 0.0;
        for b in 0..blocks {
            let start = b * BLOCK as i64;
            correction.note(start, volume);
            let game = sound(b, 0.1);
            gain = correction.block(start, &output(b, &game), Some(&game)).0[1];
        }
        gain
    }

    #[test]
    fn a_volume_found_in_the_sound_is_undone() {
        assert_eq!(after(5, HALF, |_, game| scaled(game, 0.5)), 1.0);
        assert_eq!(after(6, HALF, |_, game| scaled(game, 0.5)), 2.0);
    }

    #[test]
    fn sound_without_the_volume_in_it_is_left_alone() {
        assert_eq!(after(300, HALF, |_, game| game.to_vec()), 1.0);
        // The game plays on another output, where nothing or something else is heard.
        assert_eq!(after(300, HALF, |_, _| sound(0, 0.0)), 1.0);
        assert_eq!(after(300, HALF, |b, _| sound(b * 7, if b % 40 < 20 { 0.3 } else { 0.01 })), 1.0);
        // At full volume there is nothing to undo.
        assert_eq!(after(300, Volume { level: 1.0, muted: false }, |_, game| game.to_vec()), 1.0);
    }

    #[test]
    fn a_whisper_is_enough_and_silence_is_not() {
        for (loudness, gain) in [(0.0002, 2.0), (0.0, 1.0)] {
            let mut correction = VolumeCorrection::new(false);
            correction.note(0, HALF);
            for b in 0..6 {
                let game = sound(b, loudness);
                correction.block(b * BLOCK as i64, &scaled(&game, 0.5), Some(&game));
            }
            assert_eq!(correction.block(6 * BLOCK as i64, &sound(0, 0.0), None).0[1], gain);
        }
    }

    #[test]
    fn other_sounds_over_the_game_neither_hide_nor_fake_the_volume() {
        for seed in 0..8 {
            for (volume, gain) in [(0.5, 2.0), (1.0, 1.0)] {
                let mut correction = VolumeCorrection::new(false);
                correction.note(0, HALF);
                for b in 0..150 {
                    let game = noise(b, seed, 0.1);
                    let mut out = scaled(&game, volume);
                    // As loud as the game is there.
                    add(&noise(b, seed + 100, 0.1), [volume, volume], &mut out);
                    correction.block(b * BLOCK as i64, &out, Some(&game));
                }
                assert_eq!(correction.proven(), gain == 2.0, "{seed} {volume}");
            }
        }
    }

    #[test]
    fn the_two_sounds_can_be_a_little_apart() {
        for shift in [-450_i64, -7, 450] {
            let all: Vec<Frame> = (0..16).flat_map(|b| noise(b, 1, 0.1)).collect();
            let mut correction = VolumeCorrection::new(false);
            correction.note(0, HALF);
            for start in (1..14).map(|b| b * BLOCK) {
                let late = (start as i64 - shift) as usize;
                let output = scaled(&all[late..late + BLOCK], 0.5);
                correction.block(start as i64, &output, Some(&all[start..start + BLOCK]));
            }
            assert!(correction.proven(), "{shift}");
        }
    }

    #[test]
    fn a_change_of_volume_never_makes_a_burst() {
        for (old, new) in [(0.1, 1.0), (1.0, 0.1)] {
            // The sound changes up to 40 ms before or after we see the new volume.
            for shift in [-1900, 0, 1900] {
                let mut correction = VolumeCorrection::new(true);
                let seen = 48_000;
                for frame in (0..100_000).step_by(960) {
                    correction.note(frame, Volume { level: if frame < seen { old } else { new }, muted: false });
                }
                let mut last = 0.0;
                for start in (0..90_000).step_by(BLOCK) {
                    let level = |n: i64| if n < seen + shift { old } else { new };
                    let output: Vec<Frame> = (start..).take(BLOCK).map(|n| [level(n) * 0.5; 2]).collect();
                    let mut out = vec![[0.0; 2]; BLOCK];
                    add(&output, correction.block(start, &output, None).0, &mut out);
                    assert!(out.iter().all(|f| f[0] < 0.501), "{old} {new} {shift}");
                    last = out[BLOCK - 1][0];
                }
                assert!((last - 0.5).abs() < 0.001);
            }
        }
    }

    #[test]
    fn the_game_replaces_a_muted_output() {
        let mut correction = VolumeCorrection::new(false);
        let game = sound(0, 0.1);
        correction.note(0, Volume { level: 0.5, muted: true });
        assert_eq!(correction.block(0, &sound(0, 0.0), Some(&game)), ([0.0, 0.0], [0.0, 1.0]));
        // Muted by the headset itself: the sound still reaches us, so the game would be there twice.
        assert_eq!(correction.block(BLOCK as i64, &game, Some(&game)), ([0.0, 1.0], [1.0, 0.0]));
    }
}
