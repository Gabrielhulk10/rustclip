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
    /// From asking for a picture to handing it over: the graphics card making it, and the queue.
    Wait,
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
    /// Repeats left out because the encoder was behind. Nothing is lost: the picture before lasts longer.
    pub spared: u64,
    /// Frames due while the recorded window was not in front.
    pub behind: u64,
    missing: [u64; 4],
    /// The slowest of each step and the most frames in the encoder: first at the start, then in the rest.
    worst: [([Ticks; 5], usize); 2],
    /// Second of the session and frames dropped in it, by cause.
    by_second: Vec<(i64, [u64; 4])>,
    /// The recorded window is in front. Averages count only that time: behind other windows a game leaves the card idle.
    pub in_front: bool,
    /// Sum and count of the times from a frame to its packet, and of the wait before.
    encode: (Ticks, u64),
    wait: (Ticks, u64),
    /// Frames for each quantiser found in the stream.
    qp: Vec<u32>,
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
        let sum = match step {
            Step::Encode => Some(&mut self.encode),
            Step::Wait => Some(&mut self.wait),
            _ => None,
        };
        if let Some(sum) = sum.filter(|_| self.in_front) {
            *sum = (sum.0 + took, sum.1 + 1);
        }
        let worst = &mut self.phase().0[step as usize];
        *worst = took.max(*worst);
    }

    /// Average time from a frame to its packet, in milliseconds.
    pub fn mean_encode(&self) -> f64 {
        mean(self.encode)
    }

    /// Average wait before the encoder takes a frame, in milliseconds.
    pub fn mean_wait(&self) -> f64 {
        mean(self.wait)
    }

    /// Counts the quantiser of a frame.
    pub fn quantiser(&mut self, qp: u32) {
        let at = qp as usize;
        if self.qp.len() <= at {
            self.qp.resize(at + 1, 0);
        }
        self.qp[at] += 1;
    }

    /// Lowest, middle and highest quantiser so far.
    pub fn quantisers(&self) -> Option<(usize, usize, usize)> {
        let half = self.qp.iter().sum::<u32>().div_ceil(2);
        let mut seen = 0;
        let middle = self.qp.iter().position(|n| {
            seen += n;
            seen >= half
        })?;
        Some((self.qp.iter().position(|n| *n > 0)?, middle, self.qp.iter().rposition(|n| *n > 0)?))
    }

    pub fn inside(&mut self, frames: usize) {
        let most = &mut self.phase().1;
        *most = frames.max(*most);
    }

    fn phase(&mut self) -> &mut ([Ticks; 5], usize) {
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

fn mean((sum, count): (Ticks, u64)) -> f64 {
    sum as f64 / 1e4 / count.max(1) as f64
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [late, full, surface, repeat] = self.missing;
        write!(
            f,
            "{:.1} s, {} frames, {} repeated, {} repeats spared, {} not in front, {} dropped ({late} late, {full} encoder full, {surface} no surface, \
             {repeat} no surface to repeat)",
            self.elapsed as f64 / TICKS_PER_SEC as f64,
            self.frames,
            self.repeated,
            self.spared,
            self.behind,
            self.dropped()
        )?;
        for (when, (steps, inside)) in ["first 3 s", "later"].iter().zip(self.worst) {
            let [picture, submit, collect, encode, wait] = steps.map(|t| t as f64 / 1e4);
            write!(
                f,
                "; slowest {when}: picture {picture:.1} ms, submit {submit:.1}, collect {collect:.1}, encode \
                 {encode:.1}, wait {wait:.1}, {inside} in encoder"
            )?;
        }
        write!(f, "; average in front: wait {:.1} ms, encode {:.1} ms", self.mean_wait(), self.mean_encode())?;
        if let Some((low, middle, high)) = self.quantisers() {
            write!(f, "; QP {low}/{middle}/{high}")?;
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
    fn quantisers_are_summed_up() {
        let mut s = Stats::default();
        assert_eq!(s.quantisers(), None);
        for qp in [24, 24, 24, 20, 40] {
            s.quantiser(qp);
        }
        assert_eq!(s.quantisers(), Some((20, 24, 40)));
        assert!(s.to_string().contains("; QP 20/24/40"));
    }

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
