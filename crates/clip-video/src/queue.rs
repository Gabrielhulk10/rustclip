//! The frames that wait for the encoder. A new picture takes the place of the repeats: when a still picture starts to
//! move, they would fill the queue just as the pictures that matter arrive.

use std::collections::VecDeque;

/// Frames that may wait for the graphics card and the encoder, to get over a short slow moment. Beyond this it is not
/// keeping up, and new pictures are skipped: a longer queue only costs memory.
pub const MAX_WAITING: usize = 4;

pub struct Queue<T> {
    /// Each with whether it only repeats the picture before.
    frames: VecDeque<(T, bool)>,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self { frames: VecDeque::new() }
    }
}

impl<T> Queue<T> {
    /// False when a new picture would have to be skipped.
    pub fn has_room(&self) -> bool {
        self.frames.len() < MAX_WAITING || self.frames.iter().any(|(_, repeat)| *repeat)
    }

    /// True when frames pile up. One may wait: the graphics card is still making it.
    pub fn is_behind(&self) -> bool {
        self.frames.len() > 1
    }

    /// Adds a new picture. If frames pile up the repeats go, and it says how many: nothing is lost, because the picture
    /// before each of them lasts longer.
    pub fn picture(&mut self, frame: T) -> usize {
        let before = self.frames.len();
        if self.is_behind() {
            self.frames.retain(|(_, repeat)| !repeat);
        }
        let gone = before - self.frames.len();
        self.frames.push_back((frame, false));
        gone
    }

    pub fn repeat(&mut self, frame: T) {
        self.frames.push_back((frame, true));
    }

    pub fn first(&self) -> Option<&T> {
        self.frames.front().map(|(frame, _)| frame)
    }

    pub fn take(&mut self) -> Option<T> {
        self.frames.pop_front().map(|(frame, _)| frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_picture_leaves_its_place_when_it_moves() {
        let mut queue = Queue::default();
        // The encoder takes nothing, and the pipeline repeats only while it is not behind.
        for t in 0..10 {
            if !queue.is_behind() {
                queue.repeat(t);
            }
        }
        let mut gone = 0;
        for t in 10..14 {
            assert!(queue.has_room(), "picture {t} lost");
            gone += queue.picture(t);
        }
        assert_eq!(gone, 2);
        assert!(!queue.has_room());
        assert_eq!(std::iter::from_fn(|| queue.take()).collect::<Vec<_>>(), [10, 11, 12, 13]);
    }

    #[test]
    fn a_full_queue_with_repeats_still_takes_a_picture() {
        let mut queue = Queue::default();
        queue.picture(0);
        queue.repeat(1);
        queue.repeat(2);
        queue.repeat(3);
        assert!(queue.has_room());
        assert_eq!(queue.picture(4), 3);
        assert_eq!((queue.first(), queue.is_behind()), (Some(&0), true));
    }

    #[test]
    fn an_encoder_that_keeps_up_gets_the_repeats_too() {
        let mut queue = Queue::default();
        queue.repeat(0);
        assert_eq!(queue.picture(1), 0);
        assert_eq!(queue.take(), Some(0));
    }
}
