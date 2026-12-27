//! Tells which of two clocks is wrong when the voices and the output where they play move apart.
//!
//! Windows gives each piece of sound a time. If the times of an output run slow, its sound seems earlier and earlier,
//! and the voices compared with it later and later, although they are not. But no sound can reach us earlier or later
//! than it really is by more and more: what shows wrong times is the wait between the time of the sound and its
//! arrival, which grows with the error.

use clip_core::{Ticks, TICKS_PER_SEC};

use crate::timeline::{Frame, SAMPLE_RATE};
use crate::volume::VolumeCorrection;

/// The shortest wait between the end of a sound, as its times say, and its arrival.
#[derive(Debug, Default)]
pub struct Wait {
    since: Option<Ticks>,
    shortest: Option<Ticks>,
    first: Option<Ticks>,
    last: Option<Ticks>,
}

impl Wait {
    /// Long enough that some sound is read as soon as it arrives.
    const PERIOD: Ticks = 10 * TICKS_PER_SEC;

    pub fn see(&mut self, end: Ticks, arrived: Ticks) {
        let wait = arrived - end;
        self.shortest = Some(self.shortest.map_or(wait, |s| s.min(wait)));
        if arrived - *self.since.get_or_insert(arrived) >= Self::PERIOD {
            self.since = Some(arrived);
            self.last = self.shortest.take();
            self.first = self.first.or(self.last);
        }
    }

    /// Frames by which it has grown since the start.
    pub fn growth(&self) -> i64 {
        let grown = self.last.zip(self.first).map_or(0, |(last, first)| last - first);
        grown * SAMPLE_RATE / TICKS_PER_SEC
    }

    /// The last one, in milliseconds.
    pub fn last_ms(&self) -> f64 {
        self.last.map_or(0.0, |w| w as f64 * 1000.0 / TICKS_PER_SEC as f64)
    }
}

/// The delay of the voices against the picture.
pub struct VoiceDelay {
    /// The delay against the output, whose sound is already corrected by `slow`.
    against_output: VolumeCorrection,
    /// The first delay found, when the times of the output are taken as right.
    first: Option<i64>,
    /// Frames by which the times of the output have fallen behind.
    slow: i64,
}

impl VoiceDelay {
    /// Smaller changes of the wait are chance: 2 ms.
    const SURE: i64 = SAMPLE_RATE * 2 / 1000;

    /// `assumed` is the delay already taken away.
    pub fn new(assumed: i64) -> Self {
        Self { against_output: VolumeCorrection::of_delay_only(assumed), first: None, slow: 0 }
    }

    pub fn known(&self) -> Option<i64> {
        self.against_output.known().late
    }

    /// Frames by which the times of the output are behind. Its sound must be moved this much later.
    pub fn output_slow(&self) -> i64 {
        self.slow
    }

    /// See [`VolumeCorrection::assume`].
    pub fn assume(&mut self, applied: i64) {
        self.against_output.assume(applied);
    }

    /// Compares one block of each. `growth` is that of the output's [`Wait`].
    pub fn compare(&mut self, start: i64, output: &[Frame], voices: &[Frame], growth: i64) {
        self.against_output.block(start, output, Some(voices));
        let Some(late) = self.known() else { return };
        let first = *self.first.get_or_insert(late);
        // Only what shows in both ways is an error of the output: the wait alone also changes with the size of its
        // buffers, and the delay alone when the voices really come later.
        let moved = late + self.slow - first;
        let slow = if growth.signum() == moved.signum() { growth.signum() * growth.abs().min(moved.abs()) } else { 0 };
        if (slow - self.slow).abs() >= Self::SURE {
            self.slow = slow;
        }
    }

    pub fn take_too_late(&mut self) -> bool {
        self.against_output.take_too_late()
    }

    /// The voices are captured anew. What is known about the output stays.
    pub fn opened_again(&mut self) {
        self.against_output.opened_again();
        self.first = None;
    }

    /// The output is another one, or captured anew, with times that start again.
    pub fn output_opened_again(&mut self) {
        self.slow = 0;
        self.first = None;
    }
}

impl std::fmt::Display for VoiceDelay {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let slow = self.slow as f64 * 1000.0 / SAMPLE_RATE as f64;
        write!(f, "times of their output {slow:.1} ms behind, {}", self.against_output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::tests::noise;
    use crate::mixer::BLOCK;
    use crate::timeline::{Timeline, Timing};

    /// 5 ms of sound, as the devices give it.
    const PACKET: usize = 240;
    /// More than any real clock, so that the test is short.
    const DRIFT: f64 = 200e-6;
    const FIRST: f64 = 900.0;

    #[derive(Clone, Copy, PartialEq)]
    enum Wrong {
        /// The voices wait longer and longer in Windows before they reach us, with times that do not say so.
        VoicesQueue,
        /// The times of the voices run fast.
        VoiceTimes,
        /// The times of the output run slow.
        OutputTimes,
    }

    /// Runs both captures for `seconds`, with the clocks apart from the first second on. Gives how many frames the
    /// voices and the output are from the picture at the end, and how often the voices had to be captured anew.
    fn drifted(wrong: Wrong, seconds: i64, queued: f64) -> (f64, f64, u32) {
        let sound = noise(((seconds + 1) * SAMPLE_RATE) as usize, 9, 0.1);
        let ticks = |frame: f64| (frame * TICKS_PER_SEC as f64 / SAMPLE_RATE as f64) as Ticks;
        let mut wait = Wait::default();
        let (mut output, mut voices) = (Timeline::new(), Timeline::new());
        let mut delay = VoiceDelay::new(1200);
        let (mut applied, mut renewed, mut opened_at) = (1200, 0, 0.0);
        let (mut extra, mut next) = (0.0, 0_i64);
        for packet in 20..seconds * SAMPLE_RATE / PACKET as i64 {
            let real = (packet * PACKET as i64) as f64;
            let drift = DRIFT * real;
            let content = |from: f64| sound[from as usize..].iter().take(PACKET).copied();

            let slow = delay.output_slow();
            let time = if wrong == Wrong::OutputTimes { real - drift } else { real };
            // It is read up to 20 ms after it is there.
            let arrived = real + (PACKET as i64 + packet * 77 % 960) as f64;
            wait.see(ticks(time + PACKET as f64), ticks(arrived));
            output.write(Timing::Device { frame: time + slow as f64, after_loss: false }, content(real), 1.0, next);

            let late = delay.known().unwrap_or(1200);
            voices.move_earlier(late - std::mem::replace(&mut applied, late));
            extra = FIRST + if wrong == Wrong::OutputTimes { 0.0 } else { queued + DRIFT * (real - opened_at) };
            if renewed > 0 {
                extra -= queued;
            }
            let time = Timing::Device { frame: real - applied as f64, after_loss: false };
            voices.write(time, content(real - extra), 1.0, next);

            while next + BLOCK as i64 + 6_000 < real as i64 {
                let mut blocks = [vec![[0.0; 2]; BLOCK], vec![[0.0; 2]; BLOCK]];
                output.add_to(next, &mut blocks[0]);
                voices.add_to(next, &mut blocks[1]);
                delay.assume(1200);
                delay.compare(next, &blocks[0], &blocks[1], wait.growth());
                output.release(next, BLOCK);
                voices.release(next, BLOCK);
                next += BLOCK as i64;
            }
            if delay.take_too_late() {
                (renewed, opened_at) = (renewed + 1, real);
                delay.opened_again();
            }
        }
        let end = (seconds * SAMPLE_RATE) as f64;
        let behind = if wrong == Wrong::OutputTimes { DRIFT * end } else { 0.0 };
        (extra - applied as f64, behind - delay.output_slow() as f64, renewed)
    }

    /// 5 ms, which nobody notices.
    const CLOSE: f64 = 240.0;

    #[test]
    fn voices_that_really_come_later_are_followed() {
        for wrong in [Wrong::VoicesQueue, Wrong::VoiceTimes] {
            let (voices, output, _) = drifted(wrong, 100, 0.0);
            assert!(voices.abs() < CLOSE && output == 0.0, "{voices} {output}");
        }
    }

    #[test]
    fn voices_stay_in_place_when_the_clock_of_the_output_is_wrong() {
        // It falls 24 ms behind.
        let (voices, output, _) = drifted(Wrong::OutputTimes, 120, 0.0);
        assert!(voices.abs() < CLOSE && output.abs() < CLOSE, "{voices} {output}");
    }

    #[test]
    fn a_long_session_captures_the_voices_anew_before_they_are_too_late() {
        // As after half an hour: 95 ms late and growing.
        let (voices, _, renewed) = drifted(Wrong::VoicesQueue, 90, 3_660.0);
        assert!(renewed == 1 && voices.abs() < CLOSE, "{voices} {renewed}");
    }

    #[test]
    fn a_longer_wait_alone_moves_nothing() {
        let mut wait = Wait::default();
        let second = TICKS_PER_SEC;
        for n in 0..4_000 {
            let end = n * second / 100;
            // The device takes 10 ms more from the middle on.
            wait.see(end, end + second / 200 + if n < 2_000 { 0 } else { second / 100 });
        }
        assert_eq!(wait.growth(), 480);
        let sound = noise(60_000, 4, 0.1);
        let mut delay = VoiceDelay::new(0);
        for start in (4_000..50_000).step_by(BLOCK) {
            delay.compare(start as i64, &sound[start..][..BLOCK], &sound[start..][..BLOCK], 480);
        }
        assert_eq!((delay.known(), delay.output_slow()), (Some(0), 0));
    }
}
