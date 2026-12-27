//! Places the sound of one device on the common clock.
//!
//! A sound card runs on its own clock, a little faster or slower than the one of the PC. Left alone, an hour of audio
//! ends up tens or hundreds of milliseconds away from the video. Here the sound is stretched by a few parts per
//! million, too little to hear, so that it stays where its timestamps say.

use std::sync::OnceLock;

pub type Frame = [f32; 2];

pub const SAMPLE_RATE: i64 = 48_000;

/// About 340 ms. Must hold the latency of the mixer plus the 200 ms that Windows buffers while the thread is late.
const CAPACITY: usize = 16_384;

/// Beyond this distance the sound is moved at once: there was a pause or a loss.
const RESYNC: f64 = 0.030 * SAMPLE_RATE as f64;
/// The same, when Windows itself says that something was lost.
const RESYNC_AFTER_LOSS: f64 = 0.005 * SAMPLE_RATE as f64;
/// Without a timestamp from the device, the time of arrival is only good for noticing a pause.
const RESYNC_ON_ARRIVAL: f64 = 0.100 * SAMPLE_RATE as f64;

/// From this distance on, a change of delay moves the sound at once. Smaller ones are stretched away in 15 seconds.
pub const JUMP: i64 = SAMPLE_RATE * 5 / 1000;

/// The error is corrected over about this many frames. Slow, because single timestamps can be wrong by milliseconds.
const CORRECTION_FRAMES: f64 = 5.0 * SAMPLE_RATE as f64;
/// Share of the error taken from each packet, which is usually 10 ms.
const SMOOTHING: f64 = 0.01;
const MAX_CORRECTION: f64 = 0.002;

/// Frames for a full change of volume, so muting makes no click.
const RAMP_FRAMES: f32 = 240.0;

const TAPS: usize = 16;
const BEFORE: usize = TAPS / 2 - 1;
const AFTER: usize = TAPS / 2;
const PHASES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Timing {
    /// Time of the first frame, from the device.
    Device { frame: f64, after_loss: bool },
    /// Estimate from the moment the sound was read.
    Arrival { frame: f64 },
}

pub struct Timeline {
    /// Frame `n` of the session is at `n % CAPACITY`. Frames not written yet are zero.
    ring: Box<[Frame]>,
    /// Next frame to write. `None` until the first sound.
    end: Option<i64>,
    gain: f32,
    error: f64,
    /// How many times the sound was moved at once because of its times, and by how much the last one.
    jumps: (u32, f64),
    /// Input not used up yet, with the frames before it that the filter needs.
    pending: Vec<Frame>,
    /// Where the next output frame falls in `pending`.
    at: f64,
}

impl Timeline {
    pub fn new() -> Self {
        Self {
            ring: vec![[0.0; 2]; CAPACITY].into_boxed_slice(),
            end: None,
            gain: 0.0,
            error: 0.0,
            jumps: (0, 0.0),
            pending: Vec::with_capacity(2048),
            at: 0.0,
        }
    }

    /// Adds sound. Frames before `start`, already sent to the encoder, are lost.
    pub fn write(&mut self, timing: Timing, input: impl Iterator<Item = Frame>, gain: f32, start: i64) {
        let (frame, limit, exact) = match timing {
            Timing::Device { frame, after_loss: true } => (frame, RESYNC_AFTER_LOSS, true),
            Timing::Device { frame, .. } => (frame, RESYNC, true),
            Timing::Arrival { frame } => (frame, RESYNC_ON_ARRIVAL, false),
        };
        // Time at which the next output frame should be, given what is still waiting in `pending`.
        let error = self.end.map(|end| frame + self.at - self.pending.len() as f64 - end as f64);
        let mut end = match (self.end, error) {
            (Some(end), Some(error)) if error.abs() <= limit => {
                if exact {
                    self.error += (error - self.error) * SMOOTHING;
                }
                end
            }
            _ => {
                if let Some(error) = error {
                    self.jumps = (self.jumps.0 + 1, error);
                }
                self.error = 0.0;
                self.pending.clear();
                self.pending.resize(BEFORE, [0.0; 2]);
                self.at = BEFORE as f64;
                frame.round() as i64
            }
        };
        let correction = (self.error / CORRECTION_FRAMES).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        let step = 1.0 - correction;

        for [l, r] in input {
            let change = (gain - self.gain).clamp(-1.0 / RAMP_FRAMES, 1.0 / RAMP_FRAMES);
            self.gain += change;
            let clean = |s: f32| if s.is_finite() { s * self.gain } else { 0.0 };
            self.pending.push([clean(l), clean(r)]);
        }

        let limit = start + CAPACITY as i64;
        while self.at as usize + AFTER < self.pending.len() {
            if (start..limit).contains(&end) {
                self.ring[end as usize % CAPACITY] = interpolate(&self.pending, self.at);
            }
            end += 1;
            self.at += step;
        }
        let used = self.at as usize - BEFORE;
        self.pending.drain(..used);
        self.at -= used as f64;
        self.end = Some(end);
    }

    /// The next sound comes with times this much earlier. It does not wait for them to say so, because each time alone
    /// can be wrong by milliseconds.
    pub fn move_earlier(&mut self, frames: i64) {
        if frames.abs() >= JUMP {
            self.end = self.end.map(|end| end - frames);
        }
    }

    /// Takes the place of `old`, with the sound of it that was not sent yet.
    pub fn continue_from(&mut self, old: &mut Self) {
        std::mem::swap(&mut self.ring, &mut old.ring);
        self.gain = old.gain;
    }

    /// How many times the sound was moved at once because its times were wrong, and by how many frames the last time.
    pub fn jumps(&self) -> (u32, f64) {
        self.jumps
    }

    /// The first frame that has not arrived yet.
    pub fn end(&self) -> Option<i64> {
        self.end
    }

    /// Adds the frames from `start` on to `out`.
    pub fn add_to(&self, start: i64, out: &mut [Frame]) {
        for (n, out) in (start..).zip(out) {
            let [l, r] = self.ring[n as usize % CAPACITY];
            out[0] += l;
            out[1] += r;
        }
    }

    /// Frees `count` frames from `start`, which every track has read.
    pub fn release(&mut self, start: i64, count: usize) {
        for n in (start..).take(count.min(CAPACITY)) {
            self.ring[n as usize % CAPACITY] = [0.0; 2];
        }
    }
}

/// Windowed sinc. At a whole position it returns the input frame exactly.
fn interpolate(input: &[Frame], at: f64) -> Frame {
    let whole = at as usize;
    let phase = (at - whole as f64) * PHASES as f64;
    let row = phase as usize;
    let mix = (phase - row as f64) as f32;
    let table = filter();
    let (a, b) = (&table[row], &table[row + 1]);
    let mut out = [0.0; 2];
    for (i, frame) in input[whole - BEFORE..=whole + AFTER].iter().enumerate() {
        let k = a[i] + (b[i] - a[i]) * mix;
        out[0] += frame[0] * k;
        out[1] += frame[1] * k;
    }
    out
}

fn filter() -> &'static [[f32; TAPS]] {
    static TABLE: OnceLock<Vec<[f32; TAPS]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        use std::f64::consts::PI;
        (0..=PHASES)
            .map(|row| {
                let mut taps = std::array::from_fn(|i| {
                    let x = i as f64 - BEFORE as f64 - row as f64 / PHASES as f64;
                    if x == 0.0 {
                        return 1.0;
                    }
                    if x == x.trunc() {
                        return 0.0;
                    }
                    let w = x / (TAPS / 2) as f64;
                    let window = 0.42 + 0.5 * (PI * w).cos() + 0.08 * (2.0 * PI * w).cos();
                    (PI * x).sin() / (PI * x) * window
                });
                let sum: f64 = taps.iter().sum();
                taps.iter_mut().for_each(|t| *t /= sum);
                taps.map(|t| t as f32)
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(frame: f64) -> Timing {
        Timing::Device { frame, after_loss: false }
    }

    /// A timeline whose volume is already up.
    fn ready() -> Timeline {
        Timeline { gain: 1.0, ..Timeline::new() }
    }

    fn read(t: &Timeline, start: i64, len: usize) -> Vec<f32> {
        let mut out = vec![[0.0; 2]; len];
        t.add_to(start, &mut out);
        out.iter().map(|f| f[0]).collect()
    }

    #[test]
    fn a_new_capture_keeps_the_sound_not_sent_yet() {
        let (mut old, mut new) = (ready(), Timeline::new());
        old.write(device(1_000.0), (0..2_000).map(|_| [0.5; 2]), 1.0, 0);
        new.continue_from(&mut old);
        new.write(device(2_000.0), (0..2_000).map(|_| [0.25; 2]), 1.0, 0);
        assert_eq!([1_500, 2_500, 3_500].map(|at| read(&new, at, 1)[0]), [0.5, 0.25, 0.25]);
        assert_eq!(new.jumps().0, 0);
    }

    #[test]
    fn a_new_delay_moves_the_sound_exactly_even_if_single_times_are_wrong() {
        let mut t = ready();
        for n in 0..20 {
            let late = if n < 10 { 0 } else { 1392 };
            if n == 10 {
                t.move_earlier(late);
            }
            // Times are up to 4 ms wrong.
            let wrong = [0.0, 190.0, -150.0][n % 3];
            let time = 5_000 + n as i64 * 480;
            let input = (time..time + 480).map(|k| [k as f32 / 20_000.0; 2]);
            t.write(device((time - late) as f64 + wrong), input, 1.0, 0);
        }
        for (at, late) in [(8_000, 0), (12_000, 1392)] {
            let heard = read(&t, at, 1)[0] * 20_000.0;
            assert!((heard - (at + late) as f32).abs() < 2.0, "{at}: {heard}");
        }
    }

    #[test]
    fn sound_lands_on_its_timestamp_unchanged() {
        let mut t = ready();
        let sound: Vec<Frame> = (1..=480).map(|i| [i as f32 / 480.0, 0.0]).collect();
        t.write(device(1000.0), sound.iter().copied(), 1.0, 0);
        let out = read(&t, 990, 200);
        assert!(out[..10].iter().all(|&s| s == 0.0));
        for i in 0..190 {
            assert_eq!(out[10 + i], sound[i][0]);
        }
    }

    #[test]
    fn a_pause_becomes_silence_of_the_same_length() {
        let mut t = ready();
        t.write(device(0.0), std::iter::repeat_n([0.5; 2], 480), 1.0, 0);
        t.write(device(5000.0), std::iter::repeat_n([0.5; 2], 480), 1.0, 0);
        let out = read(&t, 0, 5400);
        assert!(out[600..5000].iter().all(|&s| s == 0.0));
        assert_eq!(out[5100], 0.5);
    }

    #[test]
    fn late_sound_does_not_touch_what_comes_next() {
        let mut t = ready();
        t.write(device(0.0), std::iter::repeat_n([0.5; 2], 480), 1.0, 10_000);
        // Frame 0 and frame CAPACITY share a place in the ring.
        assert!(read(&t, 10_000, CAPACITY).iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_timestamp_far_ahead_is_ignored() {
        let mut t = ready();
        t.write(device(1e7), std::iter::repeat_n([0.5; 2], 480), 1.0, 0);
        assert!(read(&t, 0, CAPACITY).iter().all(|&s| s == 0.0));
    }

    /// Two minutes of a 1 kHz tone from a sound card that runs at the wrong speed, with timestamps that are up to 5
    /// frames wrong.
    fn drift(ppm: f64) {
        let rate = 1.0 + ppm / 1e6;
        let tone = |real_frame: f64| (real_frame * std::f64::consts::TAU * 1000.0 / 48_000.0).sin() as f32 * 0.5;
        let mut t = ready();
        let mut start = 0_i64;
        let mut worst = 0.0_f32;
        let mut jitter = 1_u32;
        for packet in 0..12_000_i64 {
            let first = packet * 480;
            jitter = jitter.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let noise = (jitter >> 16) as f64 / 65_536.0 * 10.0 - 5.0;
            let input = (first..first + 480).map(|n| [tone(n as f64 / rate); 2]);
            t.write(device(first as f64 / rate + noise), input, 1.0, start);
            while (first as f64 / rate) as i64 > start + 2048 {
                let out = read(&t, start, 1024);
                // Skip the first 40 seconds, while the correction settles.
                if packet > 4000 {
                    for (i, s) in out.iter().enumerate() {
                        worst = worst.max((s - tone((start + i as i64) as f64)).abs());
                    }
                }
                t.release(start, 1024);
                start += 1024;
            }
        }
        // The correction leaves a steady error of `ppm` times 5 seconds. The rest is for the jitter.
        let allowed = std::f32::consts::TAU * 1000.0 * (ppm.abs() as f32 * 5e-6 + 60e-6) * 0.5;
        assert!(worst < allowed, "{ppm} ppm: {worst} >= {allowed}");
    }

    #[test]
    fn a_fast_sound_card_stays_in_sync() {
        drift(200.0);
    }

    #[test]
    fn a_slow_sound_card_stays_in_sync() {
        drift(-200.0);
    }

    #[test]
    fn jitter_alone_is_smoothed_out() {
        drift(0.0);
    }

    #[test]
    fn arrival_times_do_not_move_continuous_sound() {
        let mut t = ready();
        for i in 0..20 {
            let late = if i % 2 == 0 { 900.0 } else { 0.0 };
            let timing = Timing::Arrival { frame: i as f64 * 480.0 + late };
            t.write(timing, std::iter::repeat_n([0.5; 2], 480), 1.0, 0);
        }
        let out = read(&t, 900, 9000);
        assert!(out.iter().all(|&s| s == 0.5));
    }

    #[test]
    fn muting_fades_instead_of_cutting() {
        let mut t = ready();
        t.write(device(0.0), std::iter::repeat_n([1.0; 2], 960), 1.0, 0);
        t.write(device(960.0), std::iter::repeat_n([1.0; 2], 960), 0.0, 0);
        let out = read(&t, 0, 1900);
        assert!(out.windows(2).all(|w| (w[0] - w[1]).abs() < 0.02));
        assert!(out[1300..].iter().all(|s| s.abs() < 1e-4));
    }
}
