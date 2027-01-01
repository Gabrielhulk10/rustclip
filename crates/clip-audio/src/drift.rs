//! Finds the delay of the voices of a chat program, and keeps it small.
//!
//! The first time they are compared with the output where they play. After that they fall behind. On a real PC, with the
//! chat program on a USB headset, it was 2.5 ms a minute: the headset takes sound a little faster than Windows gives us
//! that of the program, and the rest waits in the capture. When the PC stops for a moment, Windows throws away what
//! waits, and the delay falls by up to 80 ms at once, often without a sign of it in the times.
//!
//! So later the voices are compared often with themselves, captured anew for a moment. In a new capture nothing waits
//! yet. Once the old one is far enough behind, a new one takes its place while nobody talks.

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

/// What the voices should be compared with now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reference {
    /// The output where they play.
    Output,
    /// The voices captured anew, moved this much earlier.
    Anew { late: i64 },
}

/// The delay of the voices.
#[derive(Default)]
pub struct VoiceDelay {
    late: Option<i64>,
    /// The delay of a new capture.
    when_new: Option<i64>,
    comparison: Option<Comparison>,
    /// No comparison starts before this frame.
    due: i64,
    signs: u32,
    too_late: bool,
    /// The capture should be made anew as soon as nobody talks.
    behind: bool,
    renew: bool,
    comparisons: u32,
    last: i64,
    /// The last changes: when and to what, for the log.
    found: Vec<(i64, i64)>,
    /// Comparisons ended without an answer.
    unanswered: u32,
}

struct Comparison {
    with: Reference,
    until: i64,
    delay: VolumeCorrection,
    /// Blocks with sound in both.
    audible: u32,
}

impl VoiceDelay {
    /// Between a comparison and the next one.
    const EVERY: i64 = 30 * SAMPLE_RATE;
    /// After one without an answer.
    const AGAIN: i64 = 10 * SAMPLE_RATE;
    /// The second capture is not used for longer than this.
    const LONGEST: i64 = 60 * SAMPLE_RATE;
    /// After a sign that something moved, until all the captures go on regularly.
    const SETTLING: i64 = 2 * SAMPLE_RATE;
    /// Below this nobody is talking.
    const AUDIBLE: f32 = 0.003;
    /// The voices are found in a new capture of them after about 50 blocks. After 10 seconds they are too far away.
    const LOST: u32 = 470;
    /// Another place this good leaves a large change open.
    const RIVAL: f32 = 0.8;
    const FOUND_KEPT: usize = 8;
    /// Smaller changes are left alone: 8 ms. Nobody hears them, and two new captures can differ by almost as much.
    const SMALL: i64 = SAMPLE_RATE * 8 / 1000;
    /// A new capture cannot have more delay than this, 60 ms, nor less than none.
    const LONGEST_NEW: i64 = SAMPLE_RATE * 60 / 1000;

    pub fn known(&self) -> Option<i64> {
        self.late
    }

    /// What should be captured now besides the voices.
    pub fn wants(&self) -> Option<Reference> {
        self.comparison.as_ref().map(|c| c.with)
    }

    /// Takes one block of the voices, and of what [`Self::wants`] asks for once it is captured. `guess` is the delay to
    /// use until the voices' own is known. `signs` grows whenever a capture shows that something may have moved.
    pub fn hear(&mut self, start: i64, voices: &[Frame], reference: Option<&[Frame]>, guess: i64, signs: u32) {
        if signs != self.signs {
            self.signs = signs;
            self.due = self.due.min(start + Self::SETTLING);
        }
        if self.behind && !is_audible(voices) {
            (self.behind, self.renew) = (false, true);
        }
        let applied = self.late.unwrap_or(guess);
        let Some(comparison) = &mut self.comparison else {
            if start >= self.due && is_audible(voices) {
                let with = match self.late {
                    Some(late) => Reference::Anew { late: self.when_new.unwrap_or(late) },
                    None => Reference::Output,
                };
                let delay = VolumeCorrection::of_delay_only(applied);
                self.comparison = Some(Comparison { with, until: start + Self::LONGEST, delay, audible: 0 });
            }
            return;
        };
        let delay = &mut comparison.delay;
        delay.assume(applied);
        if let Some(reference) = reference {
            delay.block(start, reference, Some(voices));
            comparison.audible += u32::from(is_audible(voices) && is_audible(reference));
        }
        let (found, rival, with) = (delay.known().late, delay.rival(), comparison.with);
        let is_lost = with != Reference::Output && comparison.audible >= Self::LOST;
        if let Some(found) = found {
            self.comparison = None;
            self.due = start + if self.learn(start, found, rival, with) { Self::EVERY } else { Self::AGAIN };
            if self.when_new.is_none() {
                self.due = start + Self::SETTLING;
            }
        } else if delay.take_too_late() || is_lost {
            self.too_late = true;
            self.comparison = None;
            self.due = start + Self::EVERY;
        } else if start >= comparison.until {
            self.comparison = None;
            self.unanswered += 1;
            self.due = start + Self::AGAIN;
        }
    }

    /// Whether the answer of a comparison is believed.
    fn learn(&mut self, start: i64, found: i64, rival: f32, with: Reference) -> bool {
        // A large change needs a clear answer. Without one it is tried again with other sound.
        if self.late.is_some_and(|late| (found - late).abs() >= JUMP) && rival >= Self::RIVAL {
            self.unanswered += 1;
            return false;
        }
        if let (Some(late), None, Reference::Anew { .. }) = (self.late, self.when_new, with) {
            // Nobody may have talked for long before the first comparison, so the capture may already be behind.
            let when_new = late - (found - late);
            if !(0..=Self::LONGEST_NEW).contains(&when_new) {
                self.late = None;
                self.unanswered += 1;
                return false;
            }
            self.when_new = Some(when_new);
            self.behind = late - when_new >= Self::SMALL;
            return true;
        }
        self.comparisons += 1;
        self.last = found;
        if self.late.is_none_or(|late| (found - late).abs() >= Self::SMALL) {
            self.late = Some(found);
            self.behind = self.when_new.is_some_and(|new| (found - new).abs() >= Self::SMALL);
            if self.found.len() == Self::FOUND_KEPT {
                self.found.remove(0);
            }
            self.found.push((start, found));
        }
        true
    }

    /// Whether the voices should be captured anew now, since the last call.
    pub fn take_renew(&mut self) -> bool {
        std::mem::take(&mut self.renew)
    }

    /// See [`VolumeCorrection::take_too_late`].
    pub fn take_too_late(&mut self) -> bool {
        std::mem::take(&mut self.too_late)
    }

    /// The voices are captured anew.
    pub fn opened_again(&mut self) {
        self.late = self.when_new;
        self.comparison = None;
        (self.behind, self.renew) = (false, false);
        self.due = 0;
    }
}

fn is_audible(sound: &[Frame]) -> bool {
    sound.iter().any(|f| f[0].abs().max(f[1].abs()) > VoiceDelay::AUDIBLE)
}

impl std::fmt::Display for VoiceDelay {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let ms = |frames: i64| frames as f64 * 1000.0 / SAMPLE_RATE as f64;
        if let Some(late) = self.when_new {
            write!(f, "{:.1} ms when new, ", ms(late))?;
        }
        write!(
            f,
            "{} comparisons, last {:.1} ms, {} without an answer, ",
            self.comparisons,
            ms(self.last),
            self.unanswered
        )?;
        write!(f, "moved")?;
        for (at, late) in &self.found {
            write!(f, " to {:.1} ms at {} s,", ms(*late), at / SAMPLE_RATE)?;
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
        /// How much earlier the output seems for each frame, whenever its capture started.
        output_drift: f64,
        stall: Option<i64>,
        /// What the stall adds to the delay of the voices.
        voices_step: f64,
        /// Captured anew, the voices lose this.
        queued: f64,
    }

    /// Runs the captures and gives how far the voices are from the picture at the end of each second, and how often
    /// they had to be captured anew.
    fn run(wrong: Wrong, seconds: i64) -> (Vec<f64>, u32) {
        let sound = noise(((seconds + 1) * SAMPLE_RATE) as usize, 9, 0.1);
        let mut voices = Timeline::new();
        let mut reference: Option<(Timeline, Reference)> = None;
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

            reference = reference.filter(|(_, with)| delay.wants() == Some(*with));
            if let (None, Some(with)) = (&reference, delay.wants()) {
                reference = Some((Timeline::new(), with));
            }
            match &mut reference {
                Some((timeline, Reference::Output)) => {
                    let time = Timing::Device { frame: real as f64, after_loss: false };
                    timeline.write(time, content(real as f64 + wrong.output_drift * real as f64), 1.0, next);
                }
                Some((timeline, Reference::Anew { late })) => {
                    let time = Timing::Device { frame: (real - *late) as f64, after_loss: false };
                    timeline.write(time, content(real as f64 - FIRST), 1.0, next);
                }
                None => {}
            }
            signs += u32::from(stalled == Some(real as f64));

            while next + BLOCK as i64 + 6_000 < real {
                let mut blocks = [vec![[0.0; 2]; BLOCK], vec![[0.0; 2]; BLOCK]];
                voices.add_to(next, &mut blocks[0]);
                voices.release(next, BLOCK);
                if let Some((timeline, _)) = &mut reference {
                    timeline.add_to(next, &mut blocks[1]);
                    timeline.release(next, BLOCK);
                }
                let reference = reference.is_some().then_some(&blocks[1][..]);
                delay.hear(next, &blocks[0], reference, GUESS, signs);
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
        assert!(largest(&errors[4..]) < 12.0 * MS, "{errors:?}");
    }

    #[test]
    fn an_output_that_drifts_does_not_move_the_voices() {
        let (errors, _) = run(Wrong { output_drift: 100e-6, ..Wrong::default() }, 160);
        assert!(largest(&errors[4..]) < MS, "{errors:?}");
    }

    #[test]
    fn after_a_stall_the_voices_are_right_again() {
        for voices_step in [1_900.0, -700.0, 0.0] {
            let (errors, _) = run(Wrong { voices_step, stall: Some(20), ..Wrong::default() }, 30);
            assert!(largest(&errors[4..18]) < MS && largest(&errors[26..]) < MS, "{voices_step}: {errors:?}");
        }
    }

    #[test]
    fn voices_too_late_are_captured_anew() {
        let (errors, renewed) = run(Wrong { queued: 4_000.0, ..Wrong::default() }, 15);
        assert!(renewed == 1 && largest(&errors[10..]) < MS, "{renewed} {errors:?}");
        let (errors, renewed) = run(Wrong { voices_step: 5_000.0, stall: Some(20), ..Wrong::default() }, 38);
        assert!(renewed == 1 && largest(&errors[34..]) < MS, "{renewed} {errors:?}");
    }

    #[test]
    fn the_first_comparison_can_come_when_the_capture_is_already_behind() {
        // 24 ms behind before anybody talks. Later it falls so far behind that it is captured anew.
        let wrong = Wrong { queued: 1_200.0, voices_step: 3_000.0, stall: Some(10), ..Wrong::default() };
        let (errors, renewed) = run(wrong, 20);
        assert!(renewed == 1 && largest(&errors[4..8]) < MS && largest(&errors[16..]) < MS, "{renewed} {errors:?}");
    }

    #[test]
    fn voices_that_are_behind_are_captured_anew_when_nobody_talks() {
        let mut delay = VoiceDelay { late: Some(900), when_new: Some(900), ..VoiceDelay::default() };
        let anew = Reference::Anew { late: 900 };
        assert!(delay.learn(0, 1_200, 0.0, anew) && delay.known() == Some(900));
        assert!(delay.learn(0, 1_300, 0.0, anew) && delay.known() == Some(1_300));
        delay.hear(0, &[[0.1; 2]; BLOCK], None, 0, 0);
        assert!(!delay.take_renew());
        delay.hear(BLOCK as i64, &[[0.0; 2]; BLOCK], None, 0, 0);
        assert!(delay.take_renew() && !delay.take_renew());
        delay.opened_again();
        assert_eq!(delay.known(), Some(900));
    }

    #[test]
    fn an_impossible_delay_of_a_new_capture_is_not_believed() {
        let mut delay = VoiceDelay::default();
        // The capture is where a new one is, so this cannot be the real delay.
        assert!(delay.learn(0, -900, 0.0, Reference::Output));
        assert!(!delay.learn(0, -900, 0.0, Reference::Anew { late: -900 }) && delay.known().is_none());
        // Here it has lost 1,800 frames.
        assert!(delay.learn(0, -900, 0.0, Reference::Output));
        assert!(delay.learn(0, -2_700, 0.0, Reference::Anew { late: -900 }) && delay.when_new == Some(900));
    }

    #[test]
    fn nothing_is_captured_while_nobody_talks() {
        let mut delay = VoiceDelay::default();
        for n in 0..500 {
            delay.hear(n * BLOCK as i64, &[[0.001; 2]; BLOCK], None, 0, 0);
            assert!(delay.wants().is_none());
        }
        // One that cannot be captured is given up after a while.
        let mut open = 0;
        for n in 500..500 + 60 * 47 {
            delay.hear(n * BLOCK as i64, &[[if n == 500 { 0.1 } else { 0.0 }; 2]; BLOCK], None, 0, 0);
            open += u32::from(delay.wants().is_some());
        }
        assert!(open > 2_700 && delay.wants().is_none(), "{open}");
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
