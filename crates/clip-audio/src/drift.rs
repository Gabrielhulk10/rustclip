//! Finds the delay of the voices of a chat program by comparing them with the output where they play.
//!
//! That output cannot be trusted for long. On a real PC a capture that had been open for minutes moved away from the
//! voices by 2.5 ms a minute, and by 60 ms at once when the PC stopped for a moment. A new capture has none of this
//! behind it. So the output is captured only for the moment of a comparison, and anew for each.

use clip_core::{Ticks, TICKS_PER_SEC};

use crate::timeline::{Frame, JUMP, SAMPLE_RATE};
use crate::volume::VolumeCorrection;

/// The shortest wait between the end of a sound, as its times say, and its arrival. If it grows, the times are wrong.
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

/// The delay of the voices.
#[derive(Default)]
pub struct VoiceDelay {
    late: Option<i64>,
    comparison: Option<Comparison>,
    /// No comparison starts before this frame.
    due: i64,
    signs: u32,
    too_late: bool,
    /// When the last ones were found, for the log.
    found: Vec<(i64, i64)>,
    /// Comparisons ended without an answer.
    unanswered: u32,
}

struct Comparison {
    until: i64,
    delay: VolumeCorrection,
}

impl VoiceDelay {
    /// Between a comparison and the next one: 2 minutes.
    const EVERY: i64 = 120 * SAMPLE_RATE;
    /// The capture of the output is not used for longer than this.
    const LONGEST: i64 = 60 * SAMPLE_RATE;
    /// After a sign that something moved, until all the captures go on regularly.
    const SETTLING: i64 = 2 * SAMPLE_RATE;
    /// Below this nobody is talking.
    const AUDIBLE: f32 = 0.003;
    /// Another place this good leaves a large change open.
    const RIVAL: f32 = 0.8;
    const FOUND_KEPT: usize = 8;

    pub fn known(&self) -> Option<i64> {
        self.late
    }

    /// Whether the output where the voices play should be captured now.
    pub fn wants_output(&self) -> bool {
        self.comparison.is_some()
    }

    /// Takes one block of the voices, and of the output once it is captured. `guess` is the delay to use until the
    /// voices' own is known. `signs` grows whenever a capture shows that something may have moved.
    pub fn hear(&mut self, start: i64, voices: &[Frame], output: Option<&[Frame]>, guess: i64, signs: u32) {
        if signs != self.signs {
            self.signs = signs;
            self.due = self.due.min(start + Self::SETTLING);
        }
        let applied = self.late.unwrap_or(guess);
        let Some(comparison) = &mut self.comparison else {
            if start >= self.due && voices.iter().any(|f| f[0].abs().max(f[1].abs()) > Self::AUDIBLE) {
                let delay = VolumeCorrection::of_delay_only(applied);
                self.comparison = Some(Comparison { until: start + Self::LONGEST, delay });
            }
            return;
        };
        let delay = &mut comparison.delay;
        delay.assume(applied);
        if let Some(output) = output {
            delay.block(start, output, Some(voices));
        }
        if let Some(late) = delay.known().late {
            // A large change needs a clear answer. Without one it is tried again with other sound.
            let is_sure = self.late.is_none_or(|l| (late - l).abs() < JUMP) || delay.rival() < Self::RIVAL;
            self.comparison = None;
            if is_sure {
                self.late = Some(late);
                self.due = start + Self::EVERY;
                if self.found.len() == Self::FOUND_KEPT {
                    self.found.remove(0);
                }
                self.found.push((start, late));
            } else {
                self.unanswered += 1;
            }
        } else if delay.take_too_late() {
            self.too_late = true;
            self.comparison = None;
            self.due = start + Self::EVERY;
        } else if start >= comparison.until {
            self.comparison = None;
            self.unanswered += 1;
        }
    }

    /// See [`VolumeCorrection::take_too_late`].
    pub fn take_too_late(&mut self) -> bool {
        std::mem::take(&mut self.too_late)
    }

    /// The voices are captured anew, so their delay is another one.
    pub fn opened_again(&mut self) {
        self.late = None;
        self.comparison = None;
        self.due = 0;
    }
}

impl std::fmt::Display for VoiceDelay {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} comparisons without an answer, found", self.unanswered)?;
        for (at, late) in &self.found {
            write!(f, " {:.1} ms at {} s,", *late as f64 * 1000.0 / SAMPLE_RATE as f64, at / SAMPLE_RATE)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::tests::noise;
    use crate::mixer::BLOCK;
    use crate::timeline::{Timeline, Timing};

    /// 5 ms of sound, as the devices give it.
    const PACKET: i64 = 240;
    const GUESS: i64 = 1200;
    const FIRST: f64 = 900.0;

    /// What goes wrong, in frames. `stall` is the second when the PC stops for a moment.
    #[derive(Clone, Copy, Default)]
    struct Wrong {
        /// How much later the voices come for each frame that passes.
        voices_drift: f64,
        /// How much earlier the output seems for each frame since its capture started.
        output_drift: f64,
        stall: Option<i64>,
        /// What the stall adds to the delay of the voices, and to that of an output being captured.
        voices_step: f64,
        output_step: f64,
        /// Captured anew, the voices lose this.
        queued: f64,
    }

    /// Runs the captures and gives how far the voices are from the picture at the end of each second, and how often
    /// they had to be captured anew.
    fn run(wrong: Wrong, seconds: i64) -> (Vec<f64>, u32) {
        let sound = noise(((seconds + 1) * SAMPLE_RATE) as usize, 9, 0.1);
        let mut voices = Timeline::new();
        let mut output: Option<(Timeline, f64)> = None;
        let mut delay = VoiceDelay::default();
        let (mut applied, mut renewed, mut opened_at) = (GUESS, 0, 0.0);
        let (mut next, mut signs, mut errors) = (0_i64, 0, Vec::new());
        for packet in 20..seconds * SAMPLE_RATE / PACKET {
            let real = packet * PACKET;
            let stalled = wrong.stall.map(|s| (s * SAMPLE_RATE) as f64).filter(|s| *s <= real as f64);
            let content = |from: f64| sound[from as usize..].iter().take(PACKET as usize).copied();

            let queued = if renewed == 0 { wrong.queued } else { 0.0 };
            let step = stalled.filter(|s| *s > opened_at).map_or(0.0, |_| wrong.voices_step);
            let extra = FIRST + queued + step + wrong.voices_drift * (real as f64 - opened_at);
            let late = delay.known().unwrap_or(GUESS);
            voices.move_earlier(late - std::mem::replace(&mut applied, late));
            let time = Timing::Device { frame: (real - applied) as f64, after_loss: false };
            voices.write(time, content(real as f64 - extra), 1.0, next);

            if !delay.wants_output() {
                output = None;
            } else if let Some((timeline, since)) = &mut output {
                let step = stalled.filter(|s| *s > *since).map_or(0.0, |_| wrong.output_step);
                let from = real as f64 - step + wrong.output_drift * (real as f64 - *since);
                timeline.write(Timing::Device { frame: real as f64, after_loss: false }, content(from), 1.0, next);
            } else {
                output = Some((Timeline::new(), real as f64));
            }
            signs += u32::from(stalled == Some(real as f64));

            while next + BLOCK as i64 + 6_000 < real {
                let mut blocks = [vec![[0.0; 2]; BLOCK], vec![[0.0; 2]; BLOCK]];
                voices.add_to(next, &mut blocks[0]);
                voices.release(next, BLOCK);
                if let Some((timeline, _)) = &mut output {
                    timeline.add_to(next, &mut blocks[1]);
                    timeline.release(next, BLOCK);
                }
                let output = output.is_some().then_some(&blocks[1][..]);
                delay.hear(next, &blocks[0], output, GUESS, signs);
                next += BLOCK as i64;
            }
            if delay.take_too_late() {
                (renewed, opened_at) = (renewed + 1, real as f64);
                delay.opened_again();
            }
            if real % SAMPLE_RATE == 0 {
                errors.push(extra - applied as f64);
            }
        }
        (errors, renewed)
    }

    fn largest(errors: &[f64]) -> f64 {
        errors.iter().fold(0.0, |most, e| most.max(e.abs()))
    }

    const MS: f64 = 48.0;

    #[test]
    fn voices_that_really_come_later_are_followed() {
        // More than twice as fast as seen.
        let (errors, _) = run(Wrong { voices_drift: 100e-6, ..Wrong::default() }, 160);
        assert!(largest(&errors[4..]) < 13.0 * MS && largest(&errors[125..]) < 5.0 * MS, "{errors:?}");
    }

    #[test]
    fn a_capture_of_the_output_that_drifts_does_not_move_the_voices() {
        let (errors, _) = run(Wrong { output_drift: 100e-6, ..Wrong::default() }, 160);
        assert!(largest(&errors[4..]) < MS, "{errors:?}");
    }

    #[test]
    fn after_a_stall_the_voices_are_right_again() {
        let stall = Wrong { stall: Some(20), ..Wrong::default() };
        for (voices_step, output_step) in [(0.0, 3_050.0), (1_900.0, 0.0), (-2_300.0, 0.0), (1_400.0, 3_050.0)] {
            let (errors, _) = run(Wrong { voices_step, output_step, ..stall }, 30);
            assert!(largest(&errors[4..18]) < MS && largest(&errors[26..]) < MS, "{voices_step}: {errors:?}");
        }
    }

    #[test]
    fn voices_too_late_are_captured_anew() {
        let (errors, renewed) = run(Wrong { queued: 4_000.0, ..Wrong::default() }, 15);
        assert!(renewed == 1 && largest(&errors[10..]) < MS, "{renewed} {errors:?}");
    }

    #[test]
    fn nothing_is_captured_while_nobody_talks() {
        let mut delay = VoiceDelay::default();
        for n in 0..500 {
            delay.hear(n * BLOCK as i64, &[[0.001; 2]; BLOCK], None, 0, 0);
            assert!(!delay.wants_output());
        }
        // One that cannot be captured is given up after a while.
        let mut open = 0;
        for n in 500..500 + 60 * 47 {
            delay.hear(n * BLOCK as i64, &[[if n == 500 { 0.1 } else { 0.0 }; 2]; BLOCK], None, 0, 0);
            open += u32::from(delay.wants_output());
        }
        assert!(open > 2_700 && !delay.wants_output(), "{open}");
        assert_eq!(delay.unanswered, 1);
    }

    #[test]
    fn the_wait_grows_only_when_the_times_are_wrong() {
        let mut wait = Wait::default();
        for n in 0..4_000 {
            let end = n * TICKS_PER_SEC / 100;
            // Read up to 20 ms after it is there, with times that run 100 parts in a million slow.
            let read = end + end / 10_000 + n * 7 % 20 * TICKS_PER_SEC / 1000;
            wait.see(end, read);
        }
        // 3 ms in 30 seconds.
        assert!((130..160).contains(&wait.growth()), "{}", wait.growth());
    }
}
