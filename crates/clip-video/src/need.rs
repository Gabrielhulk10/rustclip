//! How many pictures the encoder really needs at the same time.

use std::fmt;

use clip_core::{Ticks, TICKS_PER_SEC};

/// Pictures made for a slow moment are freed between one and two periods after it.
const SHORT: Ticks = 10 * TICKS_PER_SEC;
/// Used when pictures were freed too soon. A game with a slow moment every few seconds keeps its pictures, because making
/// them again takes time just when there is none.
const LONG: Ticks = 30 * TICKS_PER_SEC;
/// Changes to list in the log.
const MAX_LISTED: usize = 30;

#[derive(Debug, Default)]
pub struct Need {
    most: usize,
    since: Option<Ticks>,
    patient: bool,
    freed: Option<Ticks>,
    start: Ticks,
    /// Second and pictures held from then on.
    held: Vec<(i64, usize)>,
    made: u32,
    slowest: Ticks,
}

impl Need {
    /// Takes the pictures in use now and those held. At the end of each period it says how many to keep, if fewer.
    pub fn see(&mut self, used: usize, held: usize, t: Ticks) -> Option<usize> {
        if self.since.is_none() {
            self.start = t;
        }
        self.most = self.most.max(used);
        let period = if self.patient { LONG } else { SHORT };
        if t - *self.since.get_or_insert(t) < period {
            return None;
        }
        self.since = Some(t);
        let enough = std::mem::take(&mut self.most);
        (enough < held).then_some(enough)
    }

    /// Pictures were freed, and `held` are left.
    pub fn freed(&mut self, held: usize, t: Ticks) {
        self.freed = Some(t);
        self.patient = false;
        self.list(held, t);
    }

    /// One more picture was made, in the time `took`.
    pub fn made(&mut self, held: usize, took: Ticks, t: Ticks) {
        self.patient |= self.freed.is_some_and(|f| t - f < LONG);
        self.made += 1;
        self.slowest = self.slowest.max(took);
        self.list(held, t);
    }

    fn list(&mut self, held: usize, t: Ticks) {
        let second = (t - self.start) / TICKS_PER_SEC;
        if let Some(last) = self.held.last_mut().filter(|last| last.0 == second) {
            last.1 = held;
        } else if self.held.len() < MAX_LISTED {
            self.held.push((second, held));
        }
    }
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} pictures made, slowest {:.1} ms, second:held", self.made, self.slowest as f64 / 1e4)?;
        self.held.iter().try_for_each(|(second, held)| write!(f, " {second}:{held}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `seconds` with the pictures in use given by `used`, as the converter does.
    fn play(seconds: i64, used: impl Fn(i64) -> usize) -> Need {
        let (mut need, mut held) = (Need::default(), 0);
        for second in 0..=seconds {
            let t = second * TICKS_PER_SEC;
            let used = used(second);
            if let Some(enough) = need.see(used, held, t) {
                held = enough;
                need.freed(held, t);
            }
            while held < used {
                held += 1;
                need.made(held, 10_000, t);
            }
        }
        need
    }

    #[test]
    fn pictures_of_a_slow_moment_go_within_two_periods() {
        let need = play(300, |s| if s == 11 { 6 } else { 3 });
        assert_eq!(need.to_string(), "6 pictures made, slowest 1.0 ms, second:held 0:3 11:6 30:3");
    }

    #[test]
    fn frequent_slow_moments_keep_their_pictures() {
        // Freed once too soon, then kept.
        let need = play(600, |s| if s % 25 == 24 { 5 } else { 3 });
        assert_eq!(need.held, [(0, 3), (24, 5), (40, 3), (49, 5)]);
    }

    #[test]
    fn after_a_bad_patch_it_is_quick_again() {
        let need = play(600, |s| if (s % 25 == 24 && s < 100) || s == 400 { 5 } else { 3 });
        assert_eq!(need.held.last(), Some(&(410, 3)), "{need}");
        assert!(!need.patient);
    }

    #[test]
    fn a_long_session_does_not_grow_the_log() {
        let need = play(36_000, |s| if s % 70 == 0 { 9 } else { 3 });
        assert_eq!(need.held.len(), MAX_LISTED);
    }
}
