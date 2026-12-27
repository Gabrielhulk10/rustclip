//! Lowers the volume around the loudest moments instead of cutting them.

use std::collections::VecDeque;

use clip_core::Result;

use super::sound::Stereo;

/// Nothing comes out louder. A little below 1, because encoding the sound can raise it again.
const LIMIT: f32 = 0.98;
/// How far it looks ahead, in samples: 5 ms at 48 kHz. The volume goes down in this time, just before the peak.
const AHEAD: usize = 240;
/// The volume comes back slowly, about 0.2 s, or it would follow the single waves and distort them.
const BACK: u64 = 9_600;
/// What is taken away from the volume is a whole number, so that sums are exact and quiet sounds do not change at all.
const ONE: f64 = (1 << 24) as f64;

/// While nothing is over the limit, what goes in comes out unchanged and in time: it reads ahead by itself.
#[derive(Default)]
pub struct Limiter {
    /// Read but not given yet.
    waiting: VecDeque<Stereo>,
    /// Samples read since the start.
    read: usize,
    /// The largest cuts among the waiting samples, each with its number: from the largest, in order of time.
    peaks: VecDeque<(usize, u64)>,
    /// The cuts chosen for the last samples, and their sum. The average makes the change smooth, and is enough for each
    /// peak, because all the cuts in it have already seen that peak.
    cuts: VecDeque<u64>,
    sum: u64,
    buffer: Vec<Stereo>,
}

impl Limiter {
    /// Call it when the sound continues from another place.
    pub fn clear(&mut self) {
        *self = Self { buffer: std::mem::take(&mut self.buffer), ..Self::default() };
    }

    /// Fills `out`. `source` replaces what it is given with the sound that comes next, and silence after the end.
    pub fn read(&mut self, out: &mut [Stereo], source: impl FnOnce(&mut [Stereo]) -> Result<()>) -> Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.resize(out.len() + AHEAD - self.waiting.len(), [0.0; 2]);
        let result = source(&mut buffer);
        if result.is_ok() {
            let mut out = out.iter_mut();
            for sound in &buffer {
                self.push(*sound);
                if self.waiting.len() > AHEAD {
                    if let (Some(to), Some(sound)) = (out.next(), self.pull()) {
                        *to = sound;
                    }
                }
            }
        }
        self.buffer = buffer;
        result
    }

    fn push(&mut self, sound: Stereo) {
        let peak = sound[0].abs().max(sound[1].abs());
        if peak > LIMIT {
            let cut = ((1.0 - f64::from(LIMIT / peak)) * ONE).ceil() as u64;
            while self.peaks.back().is_some_and(|(_, c)| *c <= cut) {
                self.peaks.pop_back();
            }
            self.peaks.push_back((self.read, cut));
        }
        self.waiting.push_back(sound);
        self.read += 1;
    }

    fn pull(&mut self) -> Option<Stereo> {
        let number = self.read - self.waiting.len();
        let sound = self.waiting.pop_front()?;
        let needed = self.peaks.front().map_or(0, |(_, cut)| *cut);
        if self.peaks.front().is_some_and(|(n, _)| *n == number) {
            self.peaks.pop_front();
        }
        // The first time there is nothing before: as if it had always been like this.
        let last = self.cuts.back().copied().unwrap_or(needed);
        let cut = needed.max(last - last.div_ceil(BACK));
        if self.cuts.is_empty() {
            self.cuts.resize(AHEAD, cut);
            self.sum = cut * AHEAD as u64;
        }
        self.cuts.push_back(cut);
        self.sum += cut;
        let volume = if self.sum == 0 { 1.0 } else { (1.0 - self.sum as f64 / self.cuts.len() as f64 / ONE) as f32 };
        self.sum -= self.cuts.pop_front().unwrap_or(0);
        Some(sound.map(|v| (v * volume).clamp(-1.0, 1.0)))
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    /// Goes through the limiter in blocks of an odd size.
    fn limited(sound: &[Stereo], block: usize) -> Vec<Stereo> {
        let mut limiter = Limiter::default();
        let mut next = sound.iter().copied();
        let mut out = vec![[9.0; 2]; sound.len()];
        for part in out.chunks_mut(block) {
            let source = |to: &mut [Stereo]| {
                to.fill_with(|| next.next().unwrap_or_default());
                Ok(())
            };
            limiter.read(part, source).unwrap();
        }
        out
    }

    fn sine(hz: f64, peak: f64, samples: usize) -> Vec<Stereo> {
        (0..samples).map(|i| [(peak * (TAU * hz * i as f64 / 48_000.0).sin()) as f32; 2]).collect()
    }

    /// How much of the sound is not the original wave, from 0 to 1. The sound has to last whole waves.
    fn distortion(sound: &[Stereo], hz: f64) -> f64 {
        let angle = |i: usize| TAU * hz * i as f64 / 48_000.0;
        let part = |f: fn(f64) -> f64| {
            let sum: f64 = sound.iter().enumerate().map(|(i, v)| f64::from(v[0]) * f(angle(i))).sum();
            sum * 2.0 / sound.len() as f64
        };
        let (sin, cos) = (part(f64::sin), part(f64::cos));
        let own = |i| sin * angle(i).sin() + cos * angle(i).cos();
        let wrong: f64 = sound.iter().enumerate().map(|(i, v)| (f64::from(v[0]) - own(i)).powi(2)).sum();
        (wrong * 2.0 / sound.len() as f64).sqrt() / sin.hypot(cos)
    }

    #[test]
    fn what_fits_comes_out_unchanged_and_in_time() {
        let sound = sine(440.0, 0.979, 10_000);
        assert!(limited(&sound, 777) == sound);
    }

    #[test]
    fn a_loud_sound_is_lowered_and_not_distorted() {
        for hz in [60.0, 440.0, 5000.0] {
            for peak in [1.0, 1.2, 1.8, 6.0] {
                let out = limited(&sine(hz, peak, 96_000), 1021);
                let top = out.iter().fold(0.0_f32, |m, v| m.max(v[0].abs()));
                assert!(top <= 0.9801, "{hz} Hz, {peak}: {top}");
                // The second second: what matters is the sound that lasts.
                let wrong = distortion(&out[48_000..], hz);
                assert!(wrong < 0.01, "{hz} Hz, {peak}: {wrong}");
            }
        }
    }

    #[test]
    fn a_single_peak_moves_the_volume_smoothly_and_it_comes_back() {
        let mut sound = vec![[0.5, -0.25]; 96_000];
        sound[20_000] = [0.1, 2.0];
        let out = limited(&sound, 480);
        assert!(out[20_000][1] <= 0.9801);
        // Both sides together, or the sound would move to one of them.
        assert!(out.iter().zip(&sound).all(|(o, s)| (o[0] / s[0] - o[1] / s[1]).abs() < 1e-5));
        let volume = |i: usize| out[i][0] / sound[i][0];
        assert!((1..sound.len()).all(|i| (volume(i) - volume(i - 1)).abs() < 0.005));
        assert!(volume(20_000 - 2 * AHEAD - 1) == 1.0 && volume(20_000) < 0.5);
        assert!(volume(21_000) < volume(30_000) && volume(30_000) > 0.75);
        assert!(volume(95_999) > 0.9999);
    }

    #[test]
    fn the_size_of_the_blocks_changes_nothing() {
        let sound = sine(100.0, 1.7, 20_000);
        assert!(limited(&sound, 64) == limited(&sound, 20_000));
    }

    #[test]
    fn a_loud_start_is_already_under_the_limit() {
        assert!(limited(&vec![[1.9; 2]; 2000], 333).iter().all(|v| v[0] <= 0.9801 && v[0] > 0.9));
    }
}
