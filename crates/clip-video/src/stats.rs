//! Why frames are missing and which step is slow. Ends up in the log through `clip_video::diagnostics`.

use std::fmt;

use clip_core::{Ticks, TICKS_PER_SEC};

/// A frame that is not in the video, by cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// The thread woke up, or finished the previous frame, too late.
    Late,
    /// Too many frames are waiting for the encoder.
    EncoderFull,
    /// No free surface for a new picture.
    NoSurface,
    /// No free surface to repeat the last picture.
    NoSurfaceToRepeat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Taking the picture and converting it.
    Picture,
    /// Handing a frame to the encoder.
    Submit,
    /// Taking a packet from the encoder.
    Collect,
    /// From handing a frame over to its packet.
    Encode,
}

/// The encoder and the graphics card are slow to wake up, which would hide everything that comes later.
const STARTUP: Ticks = 3 * TICKS_PER_SEC;
/// Seconds with dropped frames to list. Enough for a pattern without filling the log.
const MAX_LISTED: usize = 30;

/// Counts for a whole session.
#[derive(Default)]
pub struct Stats {
    pub frames: u64,
    pub repeated: u64,
    missing: [u64; 4],
    /// The slowest of each step and the most frames in the encoder: first at the start, then in the rest.
    worst: [([Ticks; 4], usize); 2],
    /// Second of the session and frames dropped in it, by cause.
    by_second: Vec<(i64, [u64; 4])>,
    elapsed: Ticks,
    reported: u64,
    reported_at: Option<Ticks>,
}

impl Stats {
    /// Sets the time since the session started. What is counted next belongs to this moment.
    pub fn at(&mut self, elapsed: Ticks) {
        self.elapsed = elapsed;
    }

    pub fn miss(&mut self, cause: Missing, frames: u64) {
        if frames == 0 {
            return;
        }
        self.missing[cause as usize] += frames;
        let second = self.elapsed / TICKS_PER_SEC;
        if self.by_second.last().is_none_or(|(s, _)| *s != second) {
            if self.by_second.len() == MAX_LISTED {
                return;
            }
            self.by_second.push((second, [0; 4]));
        }
        if let Some((_, counts)) = self.by_second.last_mut() {
            counts[cause as usize] += frames;
        }
    }

    pub fn time(&mut self, step: Step, took: Ticks) {
        let worst = &mut self.phase().0[step as usize];
        *worst = took.max(*worst);
    }

    pub fn inside(&mut self, frames: usize) {
        let most = &mut self.phase().1;
        *most = frames.max(*most);
    }

    fn phase(&mut self) -> &mut ([Ticks; 4], usize) {
        &mut self.worst[usize::from(self.elapsed >= STARTUP)]
    }

    pub fn dropped(&self) -> u64 {
        self.missing.iter().sum()
    }

    /// The total, if it grew and a second has passed since it was last reported.
    pub fn news(&mut self) -> Option<u64> {
        let total = self.dropped();
        let recent = self.reported_at.is_some_and(|r| self.elapsed - r < TICKS_PER_SEC);
        if total == self.reported || recent {
            return None;
        }
        self.reported = total;
        self.reported_at = Some(self.elapsed);
        Some(total)
    }
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [late, full, surface, repeat] = self.missing;
        write!(
            f,
            "{:.1} s, {} frames, {} repeated, {} dropped ({late} late, {full} encoder full, {surface} no surface, \
             {repeat} no surface to repeat)",
            self.elapsed as f64 / TICKS_PER_SEC as f64,
            self.frames,
            self.repeated,
            self.dropped()
        )?;
        for (when, (steps, inside)) in ["first 3 s", "later"].iter().zip(self.worst) {
            let [picture, submit, collect, encode] = steps.map(|t| t as f64 / 1e4);
            write!(
                f,
                "; slowest {when}: picture {picture:.1} ms, submit {submit:.1}, collect {collect:.1}, encode \
                 {encode:.1}, {inside} in encoder"
            )?;
        }
        if !self.by_second.is_empty() {
            write!(f, "; second:late/full/surface/repeat")?;
            for (second, [a, b, c, d]) in &self.by_second {
                write!(f, " {second}:{a}/{b}/{c}/{d}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn causes_and_seconds_are_kept_apart() {
        let mut s = Stats::default();
        assert_eq!(s.news(), None);
        s.miss(Missing::Late, 2);
        s.miss(Missing::EncoderFull, 3);
        s.time(Step::Encode, 900_000);
        assert_eq!(s.news(), Some(5));
        s.at(12 * TICKS_PER_SEC);
        s.miss(Missing::NoSurface, 1);
        s.time(Step::Encode, 50_000);
        let text = s.to_string();
        assert!(text.contains("6 dropped (2 late, 3 encoder full, 1 no surface, 0 no"), "{text}");
        assert!(text.contains("encode 90.0") && text.contains("encode 5.0"), "{text}");
        assert!(text.ends_with(" 0:2/3/0/0 12:0/0/1/0"), "{text}");
    }

    #[test]
    fn reported_at_most_once_a_second() {
        let mut s = Stats::default();
        s.miss(Missing::Late, 1);
        assert_eq!(s.news(), Some(1));
        s.at(TICKS_PER_SEC / 2);
        s.miss(Missing::Late, 1);
        assert_eq!(s.news(), None);
        s.at(TICKS_PER_SEC);
        assert_eq!(s.news(), Some(2));
        s.at(3 * TICKS_PER_SEC);
        assert_eq!(s.news(), None);
    }

    #[test]
    fn a_bad_session_does_not_grow_without_end() {
        let mut s = Stats::default();
        for second in 0..3600 {
            s.at(second * TICKS_PER_SEC);
            s.miss(Missing::EncoderFull, 20);
        }
        assert_eq!(s.dropped(), 72_000);
        assert!(s.to_string().len() < 1200);
    }
}
