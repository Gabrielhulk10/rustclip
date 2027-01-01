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
    /// Asking for a copy of the last picture.
    Repeat,
    /// Opening the capture again after a silence.
    Reopen,
    /// Handing a packet to the engine.
    Deliver,
    /// Woken up later than asked: Windows did not run the thread.
    Asleep,
}

const STEPS: usize = 9;

impl Step {
    /// The video thread can do nothing else meanwhile.
    fn blocks(self) -> bool {
        !matches!(self, Self::Encode | Self::Wait)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Picture => "picture",
            Self::Submit => "submit",
            Self::Collect => "collect",
            Self::Encode => "encode",
            Self::Wait => "wait",
            Self::Repeat => "repeat",
            Self::Reopen => "reopen",
            Self::Deliver => "deliver",
            Self::Asleep => "asleep",
        }
    }
}

/// The window the person is using.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Front {
    /// The one being recorded, or a whole monitor is.
    Game,
    /// Our own window, whose player uses the graphics card too.
    Ours,
    Other,
}

/// The times the video thread stood still in one second.
struct Stall {
    second: i64,
    times: u32,
    frames: u64,
    /// The longest thing it did meanwhile. If it is much shorter than the stall, the cause is somewhere else.
    longest: Option<(Step, Ticks)>,
    front: Front,
}

/// Late frames in a row that make a stall. Fewer are only a thread that woke up a little late. Real bursts are made of
/// many short stalls, of a tenth of a second at most.
pub const STALL: u64 = 2;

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
    worst: [([Ticks; STEPS], usize); 2],
    /// Second of the session and frames dropped in it, by cause.
    by_second: Vec<(i64, [u64; 4])>,
    stalls: Vec<Stall>,
    /// Second of the slowest packet. If nothing moved then, no frame counts as lost: see `spared`.
    slowest_encode: i64,
    /// The longest blocking step since the last frame was due.
    longest: Option<(Step, Ticks)>,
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

    /// Call it each time a frame is due, with the frames that were missed for being late.
    pub fn late(&mut self, frames: u64, front: impl FnOnce() -> Front) {
        let longest = self.longest.take();
        self.miss(Missing::Late, frames);
        if frames < STALL {
            return;
        }
        let second = self.elapsed / TICKS_PER_SEC;
        if let Some(s) = self.stalls.last_mut().filter(|s| s.second == second) {
            s.times += 1;
            s.frames += frames;
            if longest.map(|(_, t)| t) > s.longest.map(|(_, t)| t) {
                s.longest = longest;
                s.front = front();
            }
        } else if self.stalls.len() < MAX_LISTED {
            self.stalls.push(Stall { second, times: 1, frames, longest, front: front() });
        }
    }

    /// Repeats that had been counted as frames and left the queue to a new picture.
    pub fn replaced(&mut self, repeats: usize) {
        let repeats = repeats as u64;
        self.frames -= repeats;
        self.repeated -= repeats;
        self.spared += repeats;
    }

    pub fn time(&mut self, step: Step, took: Ticks) {
        if step.blocks() && self.longest.is_none_or(|(_, t)| took > t) {
            self.longest = Some((step, took));
        }
        let sum = match step {
            Step::Encode => Some(&mut self.encode),
            Step::Wait => Some(&mut self.wait),
            _ => None,
        };
        if let Some(sum) = sum.filter(|_| self.in_front) {
            *sum = (sum.0 + took, sum.1 + 1);
        }
        let second = self.elapsed / TICKS_PER_SEC;
        let worst = &mut self.phase().0[step as usize];
        if took > *worst {
            *worst = took;
            if step == Step::Encode {
                self.slowest_encode = second;
            }
        }
    }

    /// Average time from a frame to its packet, in milliseconds.
    pub fn mean_encode(&self) -> f64 {
        mean(self.encode)
    }

    /// Average wait before the encoder takes a frame, in milliseconds.
    pub fn mean_wait(&self) -> f64 {
        mean(self.wait)
    }

    /// Sum and count of the encoding times while the recorded window was in front.
    pub fn encode_times(&self) -> (Ticks, u64) {
        self.encode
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

    /// The most frames that the encoder had at once.
    pub fn most_inside(&self) -> usize {
        self.worst[0].1.max(self.worst[1].1)
    }

    fn phase(&mut self) -> &mut ([Ticks; STEPS], usize) {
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
            let [picture, submit, collect, encode, wait, repeat, reopen, deliver, asleep] =
                steps.map(|t| t as f64 / 1e4);
            write!(
                f,
                "; slowest {when}: picture {picture:.1} ms, submit {submit:.1}, collect {collect:.1}, encode \
                 {encode:.1}, wait {wait:.1}, repeat {repeat:.1}, reopen {reopen:.1}, deliver {deliver:.1}, \
                 asleep {asleep:.1}, {inside} in encoder"
            )?;
        }
        write!(f, "; slowest encode at second {}", self.slowest_encode)?;
        write!(f, "; average in front: wait {:.1} ms, encode {:.1} ms", self.mean_wait(), self.mean_encode())?;
        if let Some((low, middle, high)) = self.quantisers() {
            write!(f, "; QP {low}/{middle}/{high}")?;
        }
        if !self.stalls.is_empty() {
            write!(f, "; stalls second:frames in times/longest step/window in front")?;
            for s in &self.stalls {
                write!(f, " {}:{} in {}/", s.second, s.frames, s.times)?;
                if let Some((step, took)) = s.longest {
                    write!(f, "{} {:.0} ms", step.name(), took as f64 / 1e4)?;
                }
                let front = match s.front {
                    Front::Game => "game",
                    Front::Ours => "ours",
                    Front::Other => "other",
                };
                write!(f, "/{front}")?;
            }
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
    fn a_stall_names_the_step_that_caused_it() {
        let mut s = Stats::default();
        s.at(263 * TICKS_PER_SEC);
        s.time(Step::Submit, 5_000);
        s.late(0, || unreachable!());
        s.time(Step::Repeat, 19_600_000);
        s.time(Step::Submit, 5_000);
        // The encoder works by itself: a late packet does not block the thread.
        s.time(Step::Encode, 19_700_000);
        s.late(117, || Front::Ours);
        s.time(Step::Submit, 900_000);
        s.late(8, || unreachable!());
        s.at(264 * TICKS_PER_SEC);
        s.late(1, || unreachable!());
        s.late(3, || Front::Other);
        let text = s.to_string();
        assert!(text.contains("window in front 263:125 in 2/repeat 1960 ms/ours 264:3 in 1//other;"), "{text}");
        assert!(text.contains("slowest encode at second 263;"), "{text}");
        assert_eq!(s.dropped(), 129);
    }

    #[test]
    fn a_replaced_repeat_is_not_a_lost_frame() {
        let mut s = Stats { frames: 10, repeated: 4, ..Stats::default() };
        s.replaced(2);
        assert_eq!((s.frames, s.repeated, s.spared, s.dropped()), (8, 2, 2, 0));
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
            s.time(Step::Picture, 2 * TICKS_PER_SEC);
            s.late(10, || Front::Game);
        }
        assert_eq!(s.dropped(), 108_000);
        assert!(s.to_string().len() < 2500);
    }
}
