//! Compresses one track, and does without an encoder while the track is silent.
//!
//! The voice track without a call, the music track without music or a muted microphone are silent for hours. An encoder
//! costs memory and fills the replay at the full bitrate all the same, so silence uses one ready-made packet instead.

use clip_core::{Result, Ticks};

use crate::mixer::BLOCK;
use crate::timeline::SAMPLE_RATE;

/// One block of silence in AAC-LC, 48 kHz, stereo.
const SILENCE: [u8; 9] = [0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];

/// Blocks of silence before the encoder is given up: 30 seconds, so pauses in a conversation do not count.
const PATIENCE: u32 = (30 * SAMPLE_RATE / BLOCK as i64) as u32;

/// An AAC encoder that delivers each block when it gets the next one, like the one in Windows.
pub trait Encode: Sized {
    fn encode(&mut self, pcm: &[u8], time: Ticks, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()>;
    /// Delivers what is still inside.
    fn finish(self, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()>;
}

pub struct Compressor<E> {
    state: State<E>,
}

enum State<E> {
    /// The last block, all silent, waits here: the encoder must start from it if sound follows. A block of AAC is
    /// rebuilt from two packets, so the packet before the first sound already carries a part of it.
    Silent {
        last: Option<Ticks>,
    },
    Sound {
        encoder: E,
        silent_blocks: u32,
    },
}

impl<E: Encode> Compressor<E> {
    /// `encoder` is one that is ready, if there is one to use.
    pub fn new(encoder: Option<E>) -> Self {
        let state = match encoder {
            Some(encoder) => State::Sound { encoder, silent_blocks: 0 },
            None => State::Silent { last: None },
        };
        Self { state }
    }

    /// Takes one block of 16-bit stereo sound. Every block gives one packet, one block later.
    pub fn push(
        &mut self,
        pcm: &[u8],
        time: Ticks,
        new_encoder: impl FnOnce() -> Result<E>,
        packet: &mut dyn FnMut(Ticks, &[u8]),
    ) -> Result<()> {
        let silent = pcm.iter().all(|&b| b == 0);
        match &mut self.state {
            State::Silent { last } if silent => {
                if let Some(last) = last.replace(time) {
                    packet(last, &SILENCE);
                }
            }
            State::Silent { last } => {
                let mut encoder = new_encoder()?;
                if let Some(last) = *last {
                    encoder.encode(&vec![0; pcm.len()], last, packet)?;
                }
                encoder.encode(pcm, time, packet)?;
                self.state = State::Sound { encoder, silent_blocks: 0 };
            }
            State::Sound { silent_blocks, .. } if silent && *silent_blocks >= PATIENCE => {
                let sound = std::mem::replace(&mut self.state, State::Silent { last: Some(time) });
                if let State::Sound { encoder, .. } = sound {
                    encoder.finish(packet)?;
                }
            }
            State::Sound { encoder, silent_blocks } => {
                *silent_blocks = if silent { *silent_blocks + 1 } else { 0 };
                encoder.encode(pcm, time, packet)?;
            }
        }
        Ok(())
    }

    pub fn finish(self, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()> {
        match self.state {
            State::Silent { last } => {
                if let Some(last) = last {
                    packet(last, &SILENCE);
                }
                Ok(())
            }
            State::Sound { encoder, .. } => encoder.finish(packet),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    /// Gives back the first byte of each block, one block late.
    struct Fake {
        inside: Option<(Ticks, u8)>,
        alive: Rc<Cell<i32>>,
    }

    impl Encode for Fake {
        fn encode(&mut self, pcm: &[u8], time: Ticks, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()> {
            if let Some((time, value)) = self.inside.replace((time, pcm[0])) {
                packet(time, &[value]);
            }
            Ok(())
        }

        fn finish(mut self, packet: &mut dyn FnMut(Ticks, &[u8])) -> Result<()> {
            if let Some((time, value)) = self.inside.take() {
                packet(time, &[value]);
            }
            Ok(())
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.alive.set(self.alive.get() - 1);
        }
    }

    #[derive(Default)]
    struct Run {
        alive: Rc<Cell<i32>>,
        packets: Vec<(Ticks, Vec<u8>)>,
        blocks: Ticks,
    }

    impl Run {
        fn encoder(alive: &Rc<Cell<i32>>) -> Fake {
            alive.set(alive.get() + 1);
            Fake { inside: None, alive: alive.clone() }
        }

        fn push(&mut self, c: &mut Compressor<Fake>, value: u8, blocks: u32) {
            for _ in 0..blocks {
                let packets = &mut self.packets;
                c.push(&[value; 8], self.blocks, || Ok(Self::encoder(&self.alive)), &mut |t, d| {
                    packets.push((t, d.to_vec()))
                })
                .unwrap();
                self.blocks += 1;
            }
        }

        /// Checks that every block gave one packet, in order, and returns what is in them.
        fn end(mut self, c: Compressor<Fake>) -> Vec<Vec<u8>> {
            c.finish(&mut |t, d| self.packets.push((t, d.to_vec()))).unwrap();
            assert_eq!(self.alive.get(), 0);
            assert!(self.packets.iter().map(|p| p.0).eq(0..self.blocks));
            self.packets.into_iter().map(|p| p.1).collect()
        }
    }

    #[test]
    fn a_silent_track_never_makes_an_encoder() {
        let (mut run, mut c) = (Run::default(), Compressor::new(None));
        run.push(&mut c, 0, 5000);
        assert_eq!(run.alive.get(), 0);
        assert!(run.end(c).iter().all(|p| *p == SILENCE));
    }

    #[test]
    fn the_encoder_starts_one_block_before_the_sound() {
        let (mut run, mut c) = (Run::default(), Compressor::new(None));
        run.push(&mut c, 0, 3);
        run.push(&mut c, 7, 2);
        assert_eq!(run.alive.get(), 1);
        let s = SILENCE.to_vec();
        assert_eq!(run.end(c), [s.clone(), s, vec![0], vec![7], vec![7]]);
    }

    #[test]
    fn a_short_pause_keeps_the_encoder_and_a_long_one_frees_it() {
        let (mut run, mut c) = (Run::default(), Compressor::new(None));
        run.push(&mut c, 7, 10);
        run.push(&mut c, 0, PATIENCE);
        run.push(&mut c, 7, 1);
        run.push(&mut c, 0, PATIENCE);
        assert_eq!(run.alive.get(), 1);
        run.push(&mut c, 0, 1);
        assert_eq!(run.alive.get(), 0);
        run.push(&mut c, 0, 100);
        run.push(&mut c, 9, 4);
        assert_eq!(run.alive.get(), 1);
        let packets = run.end(c);
        assert_eq!(packets.iter().filter(|p| **p == SILENCE).count(), 100);
        assert!(packets.ends_with(&[vec![0], vec![9], vec![9], vec![9], vec![9]]));
    }

    #[test]
    fn stopping_at_any_moment_loses_nothing() {
        for (first, second) in [(0, 0), (1, 0), (0, 1), (3, 2)] {
            let (mut run, mut c) = (Run::default(), Compressor::new(Some(Run::encoder(&Rc::default()))));
            // The encoder that was ready is counted apart.
            run.push(&mut c, 0, first);
            run.push(&mut c, 7, second);
            assert_eq!(run.end(c).len(), (first + second) as usize);
        }
    }
}
