//! Finds the sound of one capture inside another: how loud it is there and how much earlier or later.
//!
//! Windows gives the sound of a program and that of a whole output each with its own times, which can be tens of
//! milliseconds apart for the very same sound. The distance is another one on each PC, and slowly changes.

use crate::mixer::BLOCK;
use crate::timeline::Frame;

/// The two can be this far apart: 80 ms.
const REACH: usize = 3840;
/// Frames looked for: 85 ms. The rest of what is kept is for the reach.
const PART: usize = 4096;
const KEPT: usize = PART + 2 * REACH;
/// The first look takes one frame out of this many, because a full one would cost too much.
const COARSE: usize = 8;
/// How far around the first look the second one goes.
const FINE: usize = 12;
/// Places closer than this are the same: 1 ms.
const SAME: usize = 48;
/// The sound is looked for from this average level on. Nobody hears it, so the answer is often there before the sound.
const ENOUGH: f32 = 0.000_03;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    /// How loud the program is in the output. Other sounds hardly change it, because they do not follow the program.
    pub share: f32,
    /// How much of the output the program explains there, from 0 to 1.
    pub likeness: f32,
    /// Frames by which the program's own sound comes after the same sound in the output.
    pub late: i64,
    /// How good the best of the other places is, from 0 to 1, where 1 is as good as this one. Steady tones are alike in
    /// many places, and so are sounds that repeat.
    pub rival: f32,
    /// The same for the place where the two are now.
    pub here: f32,
}

/// The last sound of both, in one channel.
#[derive(Default)]
pub struct Matcher {
    output: Vec<f32>,
    program: Vec<f32>,
    wait: u32,
}

impl Matcher {
    /// Forgets what it has heard, and hears nothing for `blocks`, or for longer if it was already waiting.
    pub fn restart(&mut self, blocks: u32) {
        let waiting = if self.output.is_empty() { self.wait } else { 0 };
        self.output.clear();
        self.program.clear();
        self.wait = blocks.max(waiting);
    }

    /// Takes one block of each. Now and then it has an answer.
    pub fn hear(&mut self, output: &[Frame], program: &[Frame]) -> Option<Match> {
        if self.wait > 0 && self.output.is_empty() {
            self.wait -= 1;
            return None;
        }
        for (all, new) in [(&mut self.output, output), (&mut self.program, program)] {
            all.extend(new.iter().map(|f| (f[0] + f[1]) / 2.0));
            all.drain(..all.len().saturating_sub(KEPT));
        }
        if self.output.len() < KEPT {
            return None;
        }
        search(&self.output, &self.program[REACH..][..PART])
    }
}

const _: () = assert!(KEPT > BLOCK);

/// Looks for `part` in `whole`, where it should begin at `REACH`.
fn search(whole: &[f32], part: &[f32]) -> Option<Match> {
    let energy = product(part, part);
    if energy <= ENOUGH.powi(2) * part.len() as f32 {
        return None;
    }
    let (few, few_part) = (thin(whole), thin(part));
    let coarse = likenesses(&few, &few_part);
    let best = highest(coarse.iter().copied().enumerate())?;
    let apart = SAME / COARSE;
    // Only tops count: deep sounds are nearly the same all around the best place.
    let is_top =
        |at: usize| (at.saturating_sub(1)..=at + 1).all(|near| coarse.get(near).is_none_or(|l| *l <= coarse[at]));
    let far = coarse.iter().copied().enumerate().filter(|(at, _)| at.abs_diff(best.0) > apart && is_top(*at));
    let elsewhere = highest(far);
    let compared = |likeness: f32| (likeness / best.1.max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
    let rival = elsewhere.map_or(0.0, |(_, likeness)| compared(likeness));
    let here = compared(coarse[REACH / COARSE]);

    let first = (best.0 * COARSE).saturating_sub(FINE);
    let last = (best.0 * COARSE + FINE).min(whole.len() - part.len());
    let fine = likenesses(&whole[first..last + part.len()], part);
    let (at, likeness) = highest(fine.into_iter().enumerate())?;
    let at = first + at;
    let share = product(&whole[at..][..part.len()], part) / energy;
    Some(Match { share, likeness, late: REACH as i64 - at as i64, rival, here })
}

fn highest(all: impl Iterator<Item = (usize, f32)>) -> Option<(usize, f32)> {
    all.max_by(|a, b| a.1.total_cmp(&b.1))
}

/// How alike `part` and `whole` are at each place where `part` fits.
fn likenesses(whole: &[f32], part: &[f32]) -> Vec<f32> {
    let own = product(part, part);
    // In double precision, because the sum goes on by adding and taking away.
    let mut there: f64 = whole[..part.len()].iter().map(|s| f64::from(*s).powi(2)).sum();
    let mut all = Vec::with_capacity(whole.len() - part.len() + 1);
    for (at, window) in whole.windows(part.len()).enumerate() {
        if at > 0 {
            there += f64::from(window[part.len() - 1]).powi(2) - f64::from(whole[at - 1]).powi(2);
        }
        let both = own * there.max(0.0) as f32;
        // Where the output is silent there is nothing to be alike.
        all.push(if both > f32::MIN_POSITIVE { product(window, part) / both.sqrt() } else { 0.0 });
    }
    all
}

/// One frame out of `COARSE`, each the average of its neighbours.
fn thin(sound: &[f32]) -> Vec<f32> {
    sound.chunks_exact(COARSE).map(|c| c.iter().sum::<f32>() / COARSE as f32).collect()
}

fn product(a: &[f32], b: &[f32]) -> f32 {
    // Eight sums side by side: the compiler turns them into vectors. Every length here is a multiple of eight.
    let mut sums = [0.0_f32; 8];
    for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
        for i in 0..8 {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The same for every run, but like nothing else: `seed` picks another one.
    pub fn noise(frames: usize, seed: u64, loudness: f32) -> Vec<Frame> {
        let mut x = (seed + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut last = 0.0;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // Duller than white noise, as real sounds are.
            last += ((x as i64 as f64 / i64::MAX as f64) as f32 * loudness - last) * 0.3;
            [last, last * 0.8]
        };
        (0..frames).map(|_| next()).collect()
    }

    fn matches(output: &[Frame], program: &[Frame]) -> Vec<Match> {
        let mut m = Matcher::default();
        output.chunks_exact(BLOCK).zip(program.chunks_exact(BLOCK)).filter_map(|(o, p)| m.hear(o, p)).collect()
    }

    #[test]
    fn finds_how_loud_and_how_late_with_other_sounds_on_top() {
        for late in [-3600_i64, -3, 0, 480, 1392, 3601] {
            let all = noise(30_000, 1, 0.1);
            let other = noise(30_000, 2, 0.05);
            let program: Vec<Frame> = (5_000..25_000).map(|n| all[(n - late) as usize]).collect();
            let output: Vec<Frame> = (5_000..25_000).map(|n| [0, 1].map(|c| all[n][c] * 0.537 + other[n][c])).collect();
            let found = matches(&output, &program);
            assert!(found.len() > 5);
            for m in found {
                assert_eq!(m.late, late);
                assert!(m.rival < 0.5, "{m:?}");
                assert!((m.share / 0.537 - 1.0).abs() < 0.1 && m.likeness > 0.6, "{m:?}");
            }
        }
    }

    #[test]
    fn deep_sounds_have_a_single_place_too() {
        let mut all = noise(30_000, 6, 1.0);
        // Below about 100 Hz.
        for _ in 0..2 {
            let mut last = [0.0; 2];
            for f in &mut all {
                last = [0, 1].map(|c| last[c] + (f[c] - last[c]) * 0.013);
                *f = last;
            }
        }
        let found = matches(&all[6_392..], &all[5_000..28_608]);
        assert!(!found.is_empty() && found.iter().all(|m| m.late == 1392 && m.rival < 0.95), "{found:?}");
    }

    #[test]
    fn a_steady_tone_has_no_single_place_and_silence_has_no_answer() {
        let tone: Vec<Frame> = (0..20_000).map(|n| [(n as f32 * 0.06).sin() * 0.1; 2]).collect();
        let found = matches(&tone, &tone);
        assert!(!found.is_empty() && found.iter().all(|m| m.rival > 0.95 && m.likeness > 0.99));
        assert!(matches(&tone, &vec![[0.0; 2]; 20_000]).is_empty());
    }

    #[test]
    fn unrelated_sounds_are_not_alike() {
        assert!(matches(&noise(20_000, 3, 0.1), &noise(20_000, 4, 0.1)).iter().all(|m| m.likeness < 0.5));
    }
}
