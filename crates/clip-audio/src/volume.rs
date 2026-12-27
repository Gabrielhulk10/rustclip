//! Keeps the Windows volume out of the recording.
//!
//! What we copy from an output has already been through its volume on some devices and not on others, and no property
//! says which: those without a hardware volume are of both kinds. The game's own sound is copied before that volume, so
//! comparing the two tells. Until there is proof, nothing is changed: sound raised by mistake would be distorted.
//!
//! The same comparison shows how much later than the output Windows gives the sound of single programs. The output is
//! the one in time with the picture.

use crate::matching::{Match, Matcher};
use crate::mixer::BLOCK;
use crate::timeline::{Frame, JUMP, SAMPLE_RATE};

/// What the Windows volume of an output does to the sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Volume {
    /// 1 leaves the sound as it is.
    pub level: f32,
    pub muted: bool,
}

/// Volume at the first and at the last frame of a block. In between it changes evenly.
pub type Ramp = [f32; 2];

/// What was found out about an output. It stays true until the program closes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Known {
    /// The sound of this output has its volume in it.
    pub lowered: bool,
    /// Frames by which the sound of single programs comes after the same sound here.
    pub late: Option<i64>,
}

pub struct VolumeCorrection {
    known: Known,
    /// The delay already taken away from the game compared here.
    applied: i64,
    /// Signs that the volume is in the sound, or that it is not.
    signs: (u32, u32),
    /// The delay seen last, beyond the known one, and how many times in a row.
    delays: (i64, u32),
    /// Blocks for which a new small delay is still being reached.
    stretching: u32,
    /// The programs are later than blocks could wait for.
    too_late: bool,
    matcher: Matcher,
    searches: u32,
    last: Option<Match>,
    /// The last changes of delay, for the log: when, to what, and the comparison behind it.
    moves: Vec<(i64, i64, Match)>,
    moved: u32,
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
    /// Above this the volume cannot be told from no volume, and makes no real difference.
    const NEARLY_FULL: f32 = 0.85;
    /// Below this the output counts as silent.
    const NEARLY_SILENT: f32 = 0.01;
    /// How close a measured volume must be.
    const TOLERANCE: f32 = 0.1;
    const PROOF: u32 = 4;
    /// More, because after it the question is closed for this session.
    const DISPROOF: u32 = 40;
    /// Delays closer than this are the same: 1 ms.
    const SAME: i64 = 48;
    /// How many comparisons in a row must agree on the first delay, or on a large change of it.
    const AGREEING: u32 = 4;
    /// And on a small change, when comparisons are rare.
    const AGREEING_LATER: u32 = 3;
    /// Another place this good leaves the first delay open.
    const RIVAL: f32 = 0.95;
    /// And this good a large change of a delay already known. Sounds that repeat can look moved when others cover them.
    const RIVAL_LATER: f32 = 0.8;
    /// Longer delays are not believed, and blocks could not wait for them: 100 ms.
    const LONGEST: i64 = SAMPLE_RATE / 10;
    const MOVES_KEPT: usize = 8;
    /// Comparisons without an answer after which they become rare. The game may play on another output.
    const PATIENCE: u32 = 400;
    /// Blocks between two rare comparisons: 2 seconds.
    const REST: u32 = 94;
    /// Blocks until a new delay is in everything that is compared: half a second, more than any sound waits.
    const ON_ITS_WAY: u32 = 24;
    /// Blocks until the timeline has stretched away a small delay: 15 seconds.
    const STRETCHING: u32 = 700;

    /// `known` is what an earlier session found out about the same output, and `applied` the delay taken away until now.
    pub fn new(known: Known, applied: i64) -> Self {
        let mut matcher = Matcher::default();
        if known.late.is_some_and(|late| late != applied) {
            matcher.restart(Self::ON_ITS_WAY);
        }
        Self {
            known,
            applied: known.late.unwrap_or(applied),
            signs: (0, 0),
            delays: (0, 0),
            stretching: 0,
            too_late: false,
            matcher,
            searches: 0,
            last: None,
            moves: Vec::new(),
            moved: 0,
            changes: Vec::new(),
            output: None,
            game: 0.0,
        }
    }

    /// Only finds the delay, for sound whose volume does not matter.
    pub fn of_delay_only(applied: i64) -> Self {
        let full = Volume { level: 1.0, muted: false };
        Self { changes: vec![(0, full)], ..Self::new(Known::default(), applied) }
    }

    pub fn known(&self) -> Known {
        self.known
    }

    /// How good another place was for the delay found last, from 0 to 1.
    pub fn rival(&self) -> f32 {
        self.moves.last().map_or(1.0, |(_, _, found)| found.rival)
    }

    /// How many times the delay has changed.
    pub fn changes(&self) -> u32 {
        self.moved
    }

    /// Tells the delay taken away from this program because of another one, until its own is known.
    pub fn assume(&mut self, applied: i64) {
        if self.known.late.is_none() && self.applied != applied {
            self.applied = applied;
            self.delays = (0, 0);
            self.matcher = Matcher::default();
            self.matcher.restart(Self::ON_ITS_WAY);
        }
    }

    /// Whether the programs were found too late to be moved, since the last call.
    pub fn take_too_late(&mut self) -> bool {
        std::mem::take(&mut self.too_late)
    }

    /// The program is captured anew, so its delay is another one. The old one stays until this is known.
    pub fn opened_again(&mut self) {
        self.known.late = None;
        self.delays = (0, 0);
        self.stretching = 0;
        self.searches = 0;
        // Without the rest that may be going on.
        self.matcher = Matcher::default();
        self.matcher.restart(Self::ON_ITS_WAY);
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

        if let Some(game) = game {
            self.compare(start, steady.then_some(level), output, game);
        }
        let silent =
            (muted && output.iter().all(|f| *f == [0.0; 2])) || (self.known.lowered && level < Self::NEARLY_SILENT);
        let (output, instead) = match (silent, self.known.lowered) {
            (true, _) => (0.0, 1.0),
            (false, true) => (1.0 / level.min(1.0), 0.0),
            (false, false) => (1.0, 0.0),
        };
        let before = (self.output.replace(output).unwrap_or(output), std::mem::replace(&mut self.game, instead));
        ([before.0, output], [before.1, instead])
    }

    /// Learns from the same sound in the output and in the game. `level` is `None` while the volume is unsteady.
    fn compare(&mut self, start: i64, level: Option<f32>, output: &[Frame], game: &[Frame]) {
        self.stretching = self.stretching.saturating_sub(1);
        let Some(level) = level else { return self.matcher.restart(0) };
        let Some(found) = self.matcher.hear(output, game) else { return };
        self.last = Some(found);
        self.searches += 1;
        self.judge_volume(level, &found);
        self.judge_delay(start, &found);
        if self.known.late.is_some() && self.delays.1 > 0 && self.delays.0.abs() >= JUMP {
            // It looks moved. The next comparisons, each with other sound, come at once.
            return self.matcher.restart(0);
        }
        let decided = self.known.lowered || self.signs.1 >= Self::DISPROOF || level >= Self::NEARLY_FULL;
        if (decided && self.known.late.is_some()) || self.searches > Self::PATIENCE {
            self.matcher.restart(Self::REST);
        }
    }

    fn judge_volume(&mut self, level: f32, found: &Match) {
        if self.known.lowered || self.signs.1 >= Self::DISPROOF || level >= Self::NEARLY_FULL {
            return;
        }
        // The clearer the game is in the output, the more a sign is worth.
        let worth = match found.likeness {
            0.95.. => 2,
            0.6.. => 1,
            _ => return,
        };
        let near = |volume: f32| (found.share / volume - 1.0).abs() < Self::TOLERANCE;
        if near(level) {
            self.signs.0 += worth;
            self.known.lowered = self.signs.0 >= Self::PROOF;
        } else if near(1.0) {
            self.signs = (0, self.signs.1 + worth);
        } else {
            self.signs.0 = self.signs.0.saturating_sub(1);
        }
    }

    fn judge_delay(&mut self, start: i64, found: &Match) {
        let is_sure = if self.known.late.is_some() && found.late.abs() >= JUMP {
            found.rival < Self::RIVAL_LATER && found.here < Self::RIVAL_LATER
        } else {
            found.rival < Self::RIVAL
        };
        if found.likeness < 0.9 || !is_sure || self.stretching > 0 {
            return;
        }
        let (late, times) = self.delays;
        self.delays = if (found.late - late).abs() <= Self::SAME { (late, times + 1) } else { (found.late, 1) };
        let is_new = self.known.late.is_none() || self.delays.0.abs() >= JUMP;
        if self.delays.1 < if is_new { Self::AGREEING } else { Self::AGREEING_LATER } {
            return;
        }
        if (self.applied + self.delays.0).abs() > Self::LONGEST {
            self.too_late = true;
        } else if self.delays.0.abs() > Self::SAME || self.known.late.is_none() {
            self.applied += self.delays.0;
            self.known.late = Some(self.applied);
            if self.moves.len() == Self::MOVES_KEPT {
                self.moves.remove(0);
            }
            self.moved += 1;
            self.moves.push((start, self.applied, *found));
            if self.delays.0.abs() < JUMP {
                self.stretching = Self::STRETCHING;
            } else {
                // What is on its way still has the old delay.
                self.matcher.restart(Self::ON_ITS_WAY);
            }
        }
        self.delays = (0, 0);
    }
}

impl std::fmt::Display for VolumeCorrection {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let ms = |frames: i64| frames as f32 * 1000.0 / SAMPLE_RATE as f32;
        let level = self.changes.last().map_or(1.0, |(_, v)| v.level);
        write!(f, "volume {level:.3} {}", if self.known.lowered { "undone" } else { "not undone" })?;
        match self.known.late {
            Some(late) => write!(f, ", programs moved {:.1} ms earlier", ms(late))?,
            None => write!(f, ", programs not moved")?,
        }
        write!(f, ", {} comparisons", self.searches)?;
        let write_match = |f: &mut std::fmt::Formatter, m: &Match| {
            write!(f, "share {:.3}, likeness {:.2}, rival {:.2}, here {:.2}", m.share, m.likeness, m.rival, m.here)
        };
        if let Some(last) = &self.last {
            write!(f, ", last: {:.1} ms late, ", ms(last.late))?;
            write_match(f, last)?;
        }
        for (at, late, found) in &self.moves {
            write!(f, "; at {} s to {:.1} ms (", at / SAMPLE_RATE, ms(*late))?;
            write_match(f, found)?;
            write!(f, ")")?;
        }
        Ok(())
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
        let mut correction = VolumeCorrection::new(Known::default(), 0);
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
        assert_eq!(after(12, HALF, |_, game| scaled(game, 0.5)), 1.0);
        assert_eq!(after(13, HALF, |_, game| scaled(game, 0.5)), 2.0);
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
            let mut correction = VolumeCorrection::new(Known::default(), 0);
            correction.note(0, HALF);
            for b in 0..14 {
                let game = sound(b, loudness);
                correction.block(b * BLOCK as i64, &scaled(&game, 0.5), Some(&game));
            }
            assert_eq!(correction.block(14 * BLOCK as i64, &sound(0, 0.0), None).0[1], gain);
        }
    }

    #[test]
    fn other_sounds_over_the_game_neither_hide_nor_fake_the_volume() {
        for seed in 0..8 {
            for (volume, gain) in [(0.5, 2.0), (1.0, 1.0)] {
                let mut correction = VolumeCorrection::new(Known::default(), 0);
                correction.note(0, HALF);
                for b in 0..150 {
                    let game = noise(b, seed, 0.1);
                    let mut out = scaled(&game, volume);
                    // As loud as the game is there.
                    add(&noise(b, seed + 100, 0.1), [volume, volume], &mut out);
                    correction.block(b * BLOCK as i64, &out, Some(&game));
                }
                assert_eq!(correction.known().lowered, gain == 2.0, "{seed} {volume}");
            }
        }
    }

    /// What the volume correction finds out when the game comes `late` frames after the output, and the game really
    /// moves, some time later, as soon as it is told to. Also the seconds until the volume was proven.
    fn learned(known: Known, late: impl Fn(i64) -> i64, seconds: i64) -> (VolumeCorrection, i64, f32) {
        let real = Volume { level: 0.537, muted: false };
        let frames = (seconds + 1) * SAMPLE_RATE;
        let all = crate::matching::tests::noise(frames as usize, 1, 0.1);
        let other = crate::matching::tests::noise(frames as usize, 2, 0.006);
        let mut correction = VolumeCorrection::new(known, 0);
        let mut moves = std::collections::VecDeque::from([known.late.unwrap_or(0); 12]);
        let (mut proven_at, mut applied) = (f32::INFINITY, 0);
        for start in (10_000..seconds * SAMPLE_RATE).step_by(BLOCK) {
            correction.note(start, real);
            applied = moves.pop_front().unwrap();
            let span = |from: i64| from as usize..from as usize + BLOCK;
            let mut output = scaled(&all[span(start)], real.level);
            add(&other[span(start)], [1.0, 1.0], &mut output);
            correction.block(start, &output, Some(&all[span(start - late(start) + applied)]));
            moves.push_back(correction.known().late.unwrap_or(0));
            if correction.known().lowered {
                proven_at = proven_at.min((start - 10_000) as f32 / SAMPLE_RATE as f32);
            }
        }
        (correction, applied, proven_at)
    }

    #[test]
    fn the_delay_measured_on_a_real_pc_is_found_and_taken_away() {
        // 29 ms, and others as far as 60 ms.
        for late in [1392, -1392, 2880, -2880, 300, 0] {
            let (correction, applied, proven_at) = learned(Known::default(), |_| late, 8);
            assert!((applied - late).abs() <= 1, "{late}: {applied}");
            assert!(proven_at < 0.35, "{late}: {proven_at}");
            assert!(correction.last.unwrap().late.abs() <= 1, "{correction}");
        }
    }

    #[test]
    fn a_delay_that_grows_is_followed_in_a_few_seconds() {
        // As seen on a real PC: from 32.7 to 61.8 ms while playing.
        let changed = 5 * SAMPLE_RATE;
        let late = |at: i64| if at < changed { 1570 } else { 2966 };
        let (correction, applied, _) = learned(Known::default(), late, 10);
        assert!((applied - 2966).abs() <= 1, "{correction}");
        let after = (correction.moves[1].0 - changed) as f32 / SAMPLE_RATE as f32;
        assert!(after < 4.0, "{after}");
    }

    #[test]
    fn a_delay_too_long_asks_for_a_new_capture_and_then_is_found_again() {
        let known = Known { lowered: true, late: Some(4500) };
        let far = Match { share: 0.5, likeness: 0.99, late: 1400, rival: 0.3, here: 0.2 };
        let mut correction = VolumeCorrection::new(known, 4500);
        assert!(!correction.take_too_late());
        for _ in 0..VolumeCorrection::AGREEING {
            correction.judge_delay(0, &far);
        }
        assert!(correction.take_too_late() && !correction.take_too_late());
        assert_eq!(correction.known.late, Some(4500));
        correction.opened_again();
        for _ in 0..VolumeCorrection::AGREEING {
            correction.judge_delay(0, &Match { late: -3100, ..far });
        }
        assert_eq!(correction.known, Known { lowered: true, late: Some(1400) });
    }

    #[test]
    fn a_program_starts_from_the_delay_of_another_and_finds_its_own() {
        let voice = crate::matching::tests::noise(150_000, 8, 0.05);
        let mut delay = VolumeCorrection::of_delay_only(0);
        for start in (10_000..100_000).step_by(BLOCK) {
            delay.assume(1392);
            let applied = delay.known().late.unwrap_or(1392) as usize;
            let own = scaled(&voice[start - 2300 + applied..][..BLOCK], 0.4);
            delay.block(start as i64, &voice[start..][..BLOCK], Some(&own));
        }
        assert_eq!(delay.known(), Known { lowered: false, late: Some(2300) });
    }

    #[test]
    fn a_large_change_of_a_known_delay_needs_a_clear_place() {
        let clear = Match { share: 0.5, likeness: 0.95, late: 3360, rival: 0.3, here: 0.2 };
        for (found, late) in [
            (clear, 4500),
            // The same sound again and again.
            (Match { rival: 0.9, ..clear }, 1140),
            (Match { here: 0.9, ..clear }, 1140),
            // Longer than blocks could wait.
            (Match { late: 3800, ..clear }, 1140),
        ] {
            let mut correction = VolumeCorrection::new(Known { lowered: true, late: Some(1140) }, 1140);
            for _ in 0..20 {
                correction.judge_delay(0, &found);
                if correction.known.late != Some(1140) {
                    break;
                }
            }
            assert_eq!(correction.known.late, Some(late), "{found:?}");
        }
    }

    #[test]
    fn a_small_drift_is_left_alone_and_a_known_delay_is_checked() {
        // 0.4 ms in 6 seconds, as measured.
        let (_, applied, _) = learned(Known::default(), |at| 1392 + at / 15_000, 12);
        assert!((1390..=1394).contains(&applied), "{applied}");
        for before in [1392, 1000, -500] {
            let known = Known { lowered: true, late: Some(before) };
            let (_, applied, _) = learned(known, |_| 1392, 12);
            assert!((applied - 1392).abs() <= 1, "{before}: {applied}");
        }
    }

    #[test]
    fn the_delay_is_found_at_full_volume_too() {
        let all = crate::matching::tests::noise(100_000, 5, 0.1);
        let mut correction = VolumeCorrection::new(Known::default(), 0);
        for start in (2_000..60_000).step_by(BLOCK) {
            correction.note(start as i64, Volume { level: 1.0, muted: false });
            correction.block(start as i64, &all[start..][..BLOCK], Some(&all[start - 1392..][..BLOCK]));
            if correction.known().late.is_some() {
                break;
            }
        }
        assert_eq!(correction.known(), Known { lowered: false, late: Some(1392) });
    }

    #[test]
    fn a_change_of_volume_never_makes_a_burst() {
        for (old, new) in [(0.1, 1.0), (1.0, 0.1)] {
            // The sound changes up to 40 ms before or after we see the new volume.
            for shift in [-1900, 0, 1900] {
                let mut correction = VolumeCorrection::new(Known { lowered: true, late: None }, 0);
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
        let mut correction = VolumeCorrection::new(Known::default(), 0);
        let game = sound(0, 0.1);
        correction.note(0, Volume { level: 0.5, muted: true });
        assert_eq!(correction.block(0, &sound(0, 0.0), Some(&game)), ([0.0, 0.0], [0.0, 1.0]));
        // Muted by the headset itself: the sound still reaches us, so the game would be there twice.
        assert_eq!(correction.block(BLOCK as i64, &game, Some(&game)), ([0.0, 1.0], [1.0, 0.0]));
    }
}
