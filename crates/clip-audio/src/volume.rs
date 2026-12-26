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
    score: u32,
    /// Blocks heard so far, and the energy of the output and of the game in them.
    heard: (u32, f64, f64),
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
    /// Blocks compared together, about 85 ms, so that a small shift between the two sounds does not matter.
    const GROUP: u32 = 4;
    /// Above this the volume cannot be told from no volume, and makes no real difference.
    const NEARLY_FULL: f32 = 0.9;
    /// Below this the output counts as silent.
    const NEARLY_SILENT: f32 = 0.01;
    /// Average level at which the game counts as audible.
    const AUDIBLE: f64 = 0.001;
    const PROOF: u32 = 8;

    /// `proven` if an earlier session found it out for the same output.
    pub fn new(proven: bool) -> Self {
        Self { proven, score: 0, heard: (0, 0.0, 0.0), changes: Vec::new(), output: None, game: 0.0 }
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
        let energy = |sound: &[Frame]| sound.iter().flatten().map(|s| (*s as f64).powi(2)).sum::<f64>();
        let (count, o, g) = self.heard;
        self.heard = (count + 1, o + energy(output), g + energy(game));
        if self.heard.0 < Self::GROUP {
            return;
        }
        let (count, output, game) = std::mem::take(&mut self.heard);
        if game < Self::AUDIBLE.powi(2) * (count as usize * BLOCK * 2) as f64 {
            return;
        }
        // The output has the game and maybe more. With the volume in it, it can be quieter than the game.
        let ratio = (output / game).sqrt() as f32;
        if (level * 0.85..level.sqrt()).contains(&ratio) {
            self.score += 1;
            self.proven = self.score >= Self::PROOF;
        } else {
            self.score = self.score.saturating_sub(2);
        }
    }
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
        assert_eq!(after(20, HALF, |_, game| scaled(game, 0.5)), 1.0);
        assert_eq!(after(40, HALF, |_, game| scaled(game, 0.5)), 2.0);
    }

    #[test]
    fn sound_without_the_volume_in_it_is_left_alone() {
        assert_eq!(after(2000, HALF, |_, game| game.to_vec()), 1.0);
        // The game plays on another output, where nothing or something else is heard.
        assert_eq!(after(2000, HALF, |_, _| sound(0, 0.0)), 1.0);
        assert_eq!(after(2000, HALF, |b, _| sound(b * 7, if b % 40 < 20 { 0.3 } else { 0.01 })), 1.0);
        // At full volume there is nothing to undo.
        assert_eq!(after(2000, Volume { level: 1.0, muted: false }, |_, game| game.to_vec()), 1.0);
    }

    #[test]
    fn music_over_the_game_only_delays_the_proof() {
        let gain = after(400, HALF, |b, game| {
            let mut out = scaled(game, 0.5);
            if b < 300 {
                add(&sound(b, 0.4), [1.0, 1.0], &mut out);
            }
            out
        });
        assert_eq!(gain, 2.0);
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
