//! Where each piece is in the result, and which part of it shows in the chosen shape.

use clip_core::{Error, Result, Ticks, TICKS_PER_SEC};
use clip_shared::{EditJob, Framing, Shape, TransitionKind};

const MS: Ticks = TICKS_PER_SEC / 1000;
/// Shorter than this is a mistake, not a piece.
const MIN_LENGTH: Ticks = TICKS_PER_SEC / 10;

/// From the job to our time, without overflowing on absurd values.
pub fn ticks(ms: u64) -> Ticks {
    Ticks::try_from(ms).unwrap_or(Ticks::MAX).min(Ticks::MAX / 4 / MS) * MS
}

/// A piece in the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Where it begins in its clip.
    pub from: Ticks,
    /// Times of the result.
    pub start: Ticks,
    pub end: Ticks,
    /// For this long from `start`, the piece before is still there.
    pub overlap: Ticks,
    pub kind: TransitionKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Timeline {
    pub spans: Vec<Span>,
    pub length: Ticks,
    fade_in: Ticks,
    fade_out: Ticks,
}

/// What shows at a moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moment {
    pub piece: usize,
    /// During a transition, how much of it is done, from 0 to 1. The other piece is the one before.
    pub change: Option<(TransitionKind, f32)>,
}

impl Timeline {
    /// `durations` of the clips of the pieces, in the same order.
    pub fn new(job: &EditJob, durations: &[Ticks]) -> Result<Self> {
        let mut spans: Vec<Span> = Vec::new();
        for (piece, duration) in job.pieces.iter().zip(durations) {
            let from = ticks(piece.start_ms);
            let length = piece.end_ms.map_or(*duration, ticks).min(*duration) - from;
            if length < MIN_LENGTH {
                return Err(Error::Unsupported("a piece is too short".into()));
            }
            let kind = piece.transition.kind;
            let (start, overlap) = match spans.last() {
                Some(last) if kind != TransitionKind::Cut => {
                    // At most half of each piece, so that two transitions never meet.
                    let room = (last.end - last.start).min(length) / 2;
                    let overlap = ticks(piece.transition.ms.into()).min(room);
                    (last.end - overlap, overlap)
                }
                Some(last) => (last.end, 0),
                None => (0, 0),
            };
            spans.push(Span { from, start, end: start + length, overlap, kind });
        }
        let length = spans.last().ok_or(Error::NothingToSave)?.end;
        let fade = |ms: u32| ticks(ms.into()).min(length / 2);
        Ok(Self { length, fade_in: fade(job.fade_in_ms), fade_out: fade(job.fade_out_ms), spans })
    }

    /// Before the start and after the end it is the first or the last picture.
    pub fn at(&self, t: Ticks) -> Moment {
        let piece = self.spans.iter().rposition(|s| s.start <= t).unwrap_or(0);
        let s = &self.spans[piece];
        let change = (s.start..s.start + s.overlap).contains(&t).then(|| (s.kind, part(t - s.start, s.overlap)));
        Moment { piece, change }
    }

    /// Of the whole picture and of the whole sound: 0 at the ends, if they fade, and 1 in between.
    pub fn brightness(&self, t: Ticks) -> f32 {
        part(t, self.fade_in).min(part(self.length - t, self.fade_out))
    }

    /// Volume of a piece, without clicks where it is cut.
    pub fn loudness(&self, piece: usize, t: Ticks) -> f32 {
        let s = &self.spans[piece];
        let enter = side(s.kind, t - s.start, s.overlap);
        let leave = match self.spans.get(piece + 1) {
            Some(next) => side(next.kind, s.end - t, next.overlap),
            None => 1.0,
        };
        enter.min(leave)
    }
}

/// Volume at `t` from the edge of a piece that overlaps another for `length`.
fn side(kind: TransitionKind, t: Ticks, length: Ticks) -> f32 {
    match kind {
        _ if length == 0 => part(t, 3 * MS),
        // One goes away before the other comes.
        TransitionKind::Black | TransitionKind::White => (part(t, length) * 2.0 - 1.0).max(0.0),
        // Together they are as loud as one.
        _ => (part(t, length) * std::f32::consts::FRAC_PI_2).sin(),
    }
}

/// How much of `length` is done at `t`.
pub fn part(t: Ticks, length: Ticks) -> f32 {
    if length <= 0 {
        return if t >= 0 { 1.0 } else { 0.0 };
    }
    (t as f64 / length as f64).clamp(0.0, 1.0) as f32
}

/// The part of a clip that shows, and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// Left, top, width and height in the clip.
    pub crop: (u32, u32, u32, u32),
    /// Size and position in the result. Always even, as the pictures need.
    pub size: (u32, u32),
    pub at: (u32, u32),
}

impl Placement {
    pub fn new(source: (u32, u32), out: (u32, u32), framing: Framing) -> Self {
        let (sw, sh) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
        let (w, h) = (f64::from(out.0), f64::from(out.1));
        let (whole, full) = ((w / sw).min(h / sh), (w / sw).max(h / sh));
        let scale = whole + (full - whole) * f64::from(framing.zoom.min(100)) / 100.0;
        // At least 2, and never more than the result.
        let even = |v: f64, max: u32| ((v / 2.0).round() as u32 * 2).clamp(2, max.max(2));
        let size = (even(sw * scale, out.0), even(sh * scale, out.1));
        let at = (((out.0 - size.0) / 2) & !1, ((out.1 - size.1) / 2) & !1);
        // Only one of the two directions is cut.
        let cut = |size: u32, source: u32| {
            let seen = ((f64::from(size) / scale / 2.0).round() as u32 * 2).clamp(2, source.max(2));
            let start = f64::from(source.saturating_sub(seen)) * f64::from(framing.position.min(100)) / 100.0;
            ((start / 2.0).round() as u32 * 2, seen)
        };
        let ((left, width), (top, height)) = (cut(size.0, source.0), cut(size.1, source.1));
        Self { crop: (left, top, width, height), size, at }
    }
}

/// Size of the result in the best quality, for a first piece of this size.
pub fn full_size(shape: Shape, (width, height): (u32, u32)) -> (u32, u32) {
    match shape {
        Shape::Original => (width & !1, height & !1),
        Shape::Vertical(_) => (1080, 1920),
        Shape::Square(_) => (1080, 1080),
        Shape::Wide(_) => {
            let height = height.clamp(360, 1440) & !1;
            ((height * 16 / 9) & !1, height)
        }
    }
}

pub fn framing(shape: Shape) -> Framing {
    match shape {
        // Pieces of other shapes show whole.
        Shape::Original => Framing { zoom: 0, position: 50 },
        Shape::Vertical(f) | Shape::Square(f) | Shape::Wide(f) => f,
    }
}

#[cfg(test)]
pub mod tests {
    use clip_shared::{ExportSize, Piece, Transition};

    use super::*;

    pub fn piece(start_ms: u64, end_ms: u64, kind: TransitionKind, ms: u32) -> Piece {
        Piece {
            source: "a.mp4".into(),
            start_ms,
            end_ms: Some(end_ms),
            volumes: Vec::new(),
            transition: Transition { kind, ms },
        }
    }

    pub fn job(pieces: Vec<Piece>) -> EditJob {
        EditJob {
            pieces,
            shape: Shape::Original,
            texts: Vec::new(),
            music: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            size: ExportSize::Original,
            output: "b.mp4".into(),
            copy: false,
        }
    }

    #[test]
    fn pieces_follow_each_other_and_overlap_in_transitions() {
        let pieces = vec![
            piece(1000, 4000, TransitionKind::Fade, 500),
            piece(5000, 7000, TransitionKind::Fade, 500),
            piece(0, 1000, TransitionKind::Cut, 500),
            // Only half of the shortest piece.
            piece(0, 60_000, TransitionKind::Black, 5000),
        ];
        let t = Timeline::new(&job(pieces), &[10 * TICKS_PER_SEC; 4]).unwrap();
        let spans: Vec<_> = t.spans.iter().map(|s| (s.start / MS, s.end / MS, s.overlap / MS)).collect();
        assert_eq!(spans, [(0, 3000, 0), (2500, 4500, 500), (4500, 5500, 0), (5000, 15_000, 500)]);
        assert_eq!(t.length, 15 * TICKS_PER_SEC);

        assert_eq!(t.at(-5), Moment { piece: 0, change: None });
        assert_eq!(t.at(2750 * MS), Moment { piece: 1, change: Some((TransitionKind::Fade, 0.5)) });
        assert_eq!(t.at(3000 * MS), Moment { piece: 1, change: None });
        assert_eq!(t.at(4500 * MS), Moment { piece: 2, change: None });
        assert_eq!(t.at(99_000 * MS).piece, 3);
    }

    #[test]
    fn the_sound_keeps_its_strength_in_a_fade_and_stops_in_the_middle_of_a_black() {
        let make = |kind| {
            let pieces = vec![piece(0, 2000, TransitionKind::Cut, 0), piece(0, 2000, kind, 1000)];
            Timeline::new(&job(pieces), &[TICKS_PER_SEC * 5; 2]).unwrap()
        };
        let fade = make(TransitionKind::Fade);
        for ms in (1000..2000).step_by(50) {
            let (a, b) = (fade.loudness(0, ms * MS), fade.loudness(1, ms * MS));
            assert!((a * a + b * b - 1.0).abs() < 0.001, "{ms}: {a} {b}");
        }
        let black = make(TransitionKind::Black);
        assert_eq!((black.loudness(0, 1500 * MS), black.loudness(1, 1500 * MS)), (0.0, 0.0));
        assert_eq!((black.loudness(0, 1000 * MS), black.loudness(1, 2000 * MS)), (1.0, 1.0));
    }

    #[test]
    fn wrong_jobs_are_refused() {
        let new = |pieces: Vec<Piece>| {
            let durations = vec![TICKS_PER_SEC; pieces.len()];
            Timeline::new(&job(pieces), &durations)
        };
        assert!(new(Vec::new()).is_err());
        for (start, end) in [(500, 500), (900, 100), (5000, 9000), (u64::MAX, u64::MAX)] {
            assert!(new(vec![piece(start, end, TransitionKind::Cut, 0)]).is_err());
        }
    }

    #[test]
    fn a_vertical_picture_goes_from_whole_to_full() {
        let place = |source, zoom, position| Placement::new(source, (1080, 1920), Framing { zoom, position });
        let whole = place((1920, 1080), 0, 50);
        assert_eq!(whole, Placement { crop: (0, 0, 1920, 1080), size: (1080, 608), at: (0, 656) });
        let full = place((1920, 1080), 100, 50);
        assert_eq!(full, Placement { crop: (656, 0, 608, 1080), size: (1080, 1920), at: (0, 0) });
        assert_eq!(place((1920, 1080), 100, 0).crop.0, 0);
        assert_eq!(place((1920, 1080), 100, 100).crop.0, 1920 - 608);
        // Already vertical.
        assert_eq!(place((1080, 1920), 30, 50).size, (1080, 1920));
    }

    #[test]
    fn placements_never_leave_the_clip_or_the_result_and_keep_the_shape() {
        for source in [(1920, 1080), (3440, 1440), (640, 352), (1080, 1920), (1366, 768)] {
            for out in [(1080, 1920), (1080, 1080), (1920, 1080), (360, 640)] {
                for zoom in (0..=120).step_by(10) {
                    for position in [0, 33, 50, 100, 255] {
                        let p = Placement::new(source, out, Framing { zoom, position });
                        let (left, top, width, height) = p.crop;
                        assert!(left + width <= source.0 && top + height <= source.1, "{source:?} {out:?} {p:?}");
                        assert!(p.at.0 + p.size.0 <= out.0 && p.at.1 + p.size.1 <= out.1, "{source:?} {out:?} {p:?}");
                        assert!([p.at.0, p.at.1, p.size.0, p.size.1].iter().all(|v| v % 2 == 0));
                        let shape = |w, h| f64::from(w) / f64::from(h);
                        let error = shape(width, height) / shape(p.size.0, p.size.1) - 1.0;
                        assert!(error.abs() < 0.02, "{source:?} {out:?} {p:?} {error}");
                    }
                }
            }
        }
    }
}
