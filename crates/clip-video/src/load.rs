//! How busy the graphics card is while frames are lost, against the rest of the time. Tells apart a game that fills the
//! card, another program that uses the encoder, and an encoder that is slow by itself. Never says which program.

use std::fmt;

use clip_core::{Ticks, TICKS_PER_SEC};

/// Frames lost in a second that make it a bad one.
const LOSING: u64 = 3;
/// Parts of the card used less than this are left out of the log.
const IDLE: f64 = 1.0;

/// Time that a part of the card has worked: for everybody, and for us alone.
pub type Worked = (Ticks, Ticks);

/// Totals since the session started, when the card was read.
#[derive(Debug, Clone, Default)]
pub struct Reading {
    pub at: Ticks,
    /// One for each part of the card.
    pub worked: Vec<Worked>,
    pub dropped: u64,
    /// Sum and count of the encoding times.
    pub encode: (Ticks, u64),
}

#[derive(Debug, Default)]
struct Tally {
    time: Ticks,
    worked: Vec<Worked>,
    encode: (Ticks, u64),
}

#[derive(Debug, Default)]
pub struct Load {
    /// What each part of the card does.
    parts: Vec<String>,
    last: Option<Reading>,
    calm: Tally,
    losing: Tally,
}

impl Load {
    pub fn new(parts: Vec<String>) -> Self {
        Self { parts, ..Self::default() }
    }

    /// True when a second has passed since the last reading.
    pub fn is_due(&self, t: Ticks) -> bool {
        !self.parts.is_empty() && self.last.as_ref().is_none_or(|l| t - l.at >= TICKS_PER_SEC)
    }

    /// Leaves out the parts that hardly work.
    pub fn busy(&self, time: Ticks, before: &[Worked], after: &[Worked]) -> String {
        let percent = |from, to| grown(from, to) as f64 * 100.0 / time.max(1) as f64;
        let parts = self.parts.iter().zip(before).zip(after);
        let parts = parts.map(|((name, b), a)| (name, percent(b.0, a.0), percent(b.1, a.1)));
        let parts = parts.filter(|(_, all, _)| *all >= IDLE);
        parts.map(|(name, all, ours)| format!("{name} {all:.0}/{ours:.0}")).collect::<Vec<_>>().join(" ")
    }

    pub fn see(&mut self, now: Reading) {
        if let Some(last) = &self.last {
            let tally = if now.dropped - last.dropped >= LOSING { &mut self.losing } else { &mut self.calm };
            tally.time += now.at - last.at;
            tally.encode.0 += now.encode.0 - last.encode.0;
            tally.encode.1 += now.encode.1 - last.encode.1;
            tally.worked.resize(self.parts.len(), (0, 0));
            for ((sum, now), last) in tally.worked.iter_mut().zip(&now.worked).zip(&last.worked) {
                sum.0 += grown(last.0, now.0);
                sum.1 += grown(last.1, now.1);
            }
        }
        self.last = Some(now);
    }
}

/// A reading that failed is zero, and the next one would count everything since the card started.
fn grown(from: Ticks, to: Ticks) -> Ticks {
    if from > 0 {
        (to - from).max(0)
    } else {
        0
    }
}

impl fmt::Display for Load {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "card busy, % all/ours")?;
        for (name, tally) in [("calm", &self.calm), ("losing frames", &self.losing)] {
            let time = tally.time.max(1) as f64;
            let encode = tally.encode.0 as f64 / 1e4 / tally.encode.1.max(1) as f64;
            write!(f, ", {name} {} s: encode {encode:.1} ms", tally.time / TICKS_PER_SEC)?;
            for (part, (all, ours)) in self.parts.iter().zip(&tally.worked) {
                let (all, ours) = (*all as f64 * 100.0 / time, *ours as f64 * 100.0 / time);
                if all >= IDLE {
                    write!(f, " {part} {all:.0}/{ours:.0}")?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_seconds_are_kept_apart() {
        let mut load = Load::new(vec!["3d".into(), "encoder".into(), "copy".into()]);
        let mut now = Reading { worked: vec![(1, 1); 3], ..Reading::default() };
        assert!(load.is_due(0));
        load.see(now.clone());
        assert!(!load.is_due(TICKS_PER_SEC / 2));
        for second in 1..=10 {
            let bad = second > 8;
            now.at = second * TICKS_PER_SEC;
            assert!(load.is_due(now.at));
            let percent = |p: i64| p * TICKS_PER_SEC / 100;
            now.worked[0].0 += percent(if bad { 99 } else { 60 });
            now.worked[0].1 += percent(2);
            now.worked[1].0 += percent(if bad { 95 } else { 40 });
            now.worked[1].1 += percent(40);
            now.dropped += if bad { 30 } else { 1 };
            let frames = if bad { 30 } else { 60 };
            now.encode.0 += frames * if bad { 400_000 } else { 80_000 };
            now.encode.1 += frames as u64;
            load.see(now.clone());
        }
        assert_eq!(
            load.to_string(),
            "card busy, % all/ours, calm 8 s: encode 8.0 ms 3d 60/2 encoder 40/40, losing frames 2 s: encode 40.0 ms 3d \
             99/2 encoder 95/40"
        );
    }

    #[test]
    fn a_single_stretch_can_be_described() {
        let load = Load::new(vec!["3d".into(), "encoder".into(), "copy".into()]);
        let before = [(100, 100), (200, 100), (5, 5)];
        assert_eq!(load.busy(1000, &before, &[(1000, 150), (700, 300), (5, 5)]), "3d 90/5 encoder 50/20");
    }

    #[test]
    fn a_card_that_cannot_be_read_is_left_alone() {
        assert!(!Load::default().is_due(0));
    }

    #[test]
    fn a_failed_reading_does_not_count_backwards() {
        let mut load = Load::new(vec!["3d".into()]);
        for (at, worked) in [(0, 500), (TICKS_PER_SEC, 0), (2 * TICKS_PER_SEC, 900)] {
            load.see(Reading { at, worked: vec![(worked, 0)], ..Reading::default() });
        }
        assert_eq!(load.calm.worked, [(0, 0)]);
    }
}
