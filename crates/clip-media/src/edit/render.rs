//! Makes the pictures of the result, one at a time.

use clip_core::{Result, Ticks};
use clip_shared::{EditJob, TransitionKind};

use super::picture::Nv12;
use super::text::{Label, Writer};
use super::timeline::{framing, Moment, Placement, Timeline};

/// The pictures of one piece, already cut and scaled as its [`Placement`] says.
pub trait Pictures {
    /// What shows at `t`, a time of the clip. Going forward is fast.
    fn at(&mut self, t: Ticks) -> Result<&Nv12>;
}

/// Opens the clip of a piece.
pub type Open<'a> = Box<dyn FnMut(usize, &Placement) -> Result<Box<dyn Pictures + 'a>> + 'a>;

pub struct Renderer<'a> {
    timeline: Timeline,
    placements: Vec<Placement>,
    labels: Vec<Label>,
    open: Open<'a>,
    /// Only the pieces that show now: a decoder takes a lot of memory.
    pieces: Vec<(usize, Box<dyn Pictures + 'a>)>,
    canvas: Nv12,
    /// The other piece, in a transition.
    other: Nv12,
}

impl<'a> Renderer<'a> {
    /// `sizes` of the clips of the pieces. `out` is the size of the result, with even sides.
    pub fn new(
        job: &EditJob,
        timeline: Timeline,
        sizes: &[(u32, u32)],
        out: (u32, u32),
        write: &Writer,
        open: Open<'a>,
    ) -> Result<Self> {
        let labels = job.texts.iter().filter_map(|t| Label::new(t, out, timeline.length, write).transpose());
        let canvas = Nv12::new(out.0 as usize, out.1 as usize);
        Ok(Self {
            labels: labels.collect::<Result<_>>()?,
            placements: sizes.iter().map(|s| Placement::new(*s, out, framing(job.shape))).collect(),
            timeline,
            open,
            pieces: Vec::new(),
            other: canvas.clone(),
            canvas,
        })
    }

    pub fn length(&self) -> Ticks {
        self.timeline.length
    }

    /// The picture at `t`, a time of the result.
    pub fn at(&mut self, t: Ticks) -> Result<&Nv12> {
        let t = t.clamp(0, self.timeline.length - 1);
        let Moment { piece, change } = self.timeline.at(t);
        let first = if change.is_some() { piece - 1 } else { piece };
        self.pieces.retain(|(p, _)| (first..=piece).contains(p));

        match change {
            None => self.show(piece, t, false)?,
            // Only one of the two shows.
            Some((TransitionKind::Black | TransitionKind::White, done)) => {
                self.show(if done < 0.5 { first } else { piece }, t, false)?;
                let white = matches!(change, Some((TransitionKind::White, _)));
                self.canvas.cover(white, 1.0 - (done * 2.0 - 1.0).abs());
            }
            Some((kind, done)) => {
                self.show(first, t, false)?;
                self.show(piece, t, true)?;
                // Slow, fast, slow.
                let smooth = done * done * (3.0 - 2.0 * done);
                match kind {
                    TransitionKind::SlideLeft => self.push(self.canvas.width, 0, smooth),
                    TransitionKind::SlideUp => self.push(0, self.canvas.height, smooth),
                    _ => self.canvas.melt(&self.other, done),
                }
            }
        }
        for label in &self.labels {
            label.draw(&mut self.canvas, t);
        }
        self.canvas.cover(false, 1.0 - self.timeline.brightness(t));
        Ok(&self.canvas)
    }

    /// Moves the old picture out and the new one in, over this distance.
    fn push(&mut self, x: usize, y: usize, done: f32) {
        let old = self.canvas.clone();
        let moved = |size: usize| (size as f32 * done / 2.0).round() as isize * 2;
        let (dx, dy) = (moved(x), moved(y));
        self.canvas.put(&old, -dx, -dy);
        self.canvas.put(&self.other, x as isize - dx, y as isize - dy);
    }

    fn show(&mut self, piece: usize, t: Ticks, on_other: bool) -> Result<()> {
        let (place, span) = (self.placements[piece], self.timeline.spans[piece]);
        if !self.pieces.iter().any(|(p, _)| *p == piece) {
            self.pieces.push((piece, (self.open)(piece, &place)?));
        }
        let Some((_, pictures)) = self.pieces.iter_mut().find(|(p, _)| *p == piece) else { unreachable!() };
        let picture = pictures.at(span.from + t - span.start)?;
        let canvas = if on_other { &mut self.other } else { &mut self.canvas };
        if (picture.width, picture.height) != (canvas.width, canvas.height) {
            canvas.fill_blurred(picture);
        }
        canvas.put(picture, place.at.0 as isize, place.at.1 as isize);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use clip_core::TICKS_PER_SEC;
    use clip_shared::{Framing, Shape};

    use super::super::timeline::tests::{job, piece};
    use super::*;

    const MS: Ticks = TICKS_PER_SEC / 1000;

    /// Grey: each piece has its own, and it gets lighter by one every 100 ms.
    struct Grey<'a> {
        piece: usize,
        picture: Nv12,
        open: &'a RefCell<Vec<usize>>,
    }

    impl Pictures for Grey<'_> {
        fn at(&mut self, t: Ticks) -> Result<&Nv12> {
            let (w, h) = (self.picture.width, self.picture.height);
            self.picture.data[..w * h].fill((50 + 100 * self.piece) as u8 + (t / MS / 100) as u8);
            Ok(&self.picture)
        }
    }

    impl Drop for Grey<'_> {
        fn drop(&mut self) {
            self.open.borrow_mut().retain(|p| *p != self.piece);
        }
    }

    fn render(job: &EditJob, out: (u32, u32), check: impl FnOnce(&mut dyn FnMut(i64) -> Nv12, &RefCell<Vec<usize>>)) {
        let open = RefCell::new(Vec::new());
        let n = job.pieces.len();
        let timeline = Timeline::new(job, &vec![TICKS_PER_SEC * 60; n]).unwrap();
        let start = |piece, place: &Placement| {
            open.borrow_mut().push(piece);
            let picture = Nv12::new(place.size.0 as usize, place.size.1 as usize);
            Ok(Box::new(Grey { piece, picture, open: &open }) as Box<dyn Pictures>)
        };
        let nothing = |_: &super::super::text::Writing| unreachable!();
        let mut r = Renderer::new(job, timeline, &vec![(160, 90); n], out, &nothing, Box::new(start)).unwrap();
        check(&mut |ms| r.at(ms * MS).unwrap().clone(), &open);
    }

    fn two(kind: TransitionKind) -> EditJob {
        job(vec![piece(0, 2000, TransitionKind::Cut, 0), piece(1000, 3000, kind, 1000)])
    }

    #[test]
    fn each_moment_shows_the_right_part_of_the_clip() {
        render(&two(TransitionKind::Fade), (160, 90), |at, open| {
            assert_eq!(at(0).data[0], 50);
            assert_eq!(at(950).data[0], 59);
            assert_eq!(*open.borrow(), [0]);
            // Half of 65 and half of 165.
            assert_eq!(at(1500).data[0], 115);
            assert_eq!(*open.borrow(), [0, 1]);
            assert_eq!(at(2000).data[0], 170);
            // The first clip is closed.
            assert_eq!(*open.borrow(), [1]);
            assert_eq!(at(99_000).data[0], 179);
            // Back to the start, as when the player moves the cursor.
            assert_eq!(at(0).data[0], 50);
        });
    }

    #[test]
    fn transitions_through_a_colour_and_slides() {
        render(&two(TransitionKind::Black), (160, 90), |at, _| {
            assert_eq!((at(1000).data[0], at(1500).data[0], at(2000).data[0]), (60, 16, 170));
        });
        render(&two(TransitionKind::White), (160, 90), |at, _| assert_eq!(at(1500).data[0], 235));
        render(&two(TransitionKind::SlideLeft), (160, 90), |at, _| {
            let p = at(1500);
            assert_eq!((p.data[0], p.data[79], p.data[80], p.data[159]), (65, 65, 165, 165));
        });
        render(&two(TransitionKind::SlideUp), (160, 90), |at, _| {
            let p = at(1500);
            assert_eq!((p.data[0], p.data[80 * 160]), (65, 165));
        });
    }

    #[test]
    fn a_vertical_result_has_a_background_and_fades_at_the_ends() {
        let vertical = EditJob {
            shape: Shape::Vertical(Framing { zoom: 0, position: 50 }),
            fade_in_ms: 200,
            fade_out_ms: 200,
            ..job(vec![piece(0, 1000, TransitionKind::Cut, 0)])
        };
        render(&vertical, (90, 160), |at, _| {
            assert!(at(0).data[..90 * 160].iter().all(|v| *v == 16));
            let p = at(500);
            // Darker behind.
            assert_eq!((p.data[0], p.data[80 * 90]), (16 + 21, 55));
            assert!(at(999).data[80 * 90] < 20);
        });
    }
}
