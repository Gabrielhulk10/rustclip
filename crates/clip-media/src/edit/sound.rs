//! Joins the sound of the pieces and the music.

use clip_core::{Result, Ticks, TICKS_PER_SEC};
use clip_shared::Music;

use super::limiter::Limiter;
use super::timeline::{part, ticks, Timeline};

/// Left and right.
pub type Stereo = [f32; 2];

pub const RATE: u32 = 48_000;

/// Sound that comes a little at a time, always at [`RATE`].
pub trait Source {
    /// The next call to `read` starts here, in samples from the start of the file. A little before zero is allowed.
    fn seek(&mut self, at: i64) -> Result<()>;
    /// Replaces `out` with what comes next. Returns how much of it is real: less than all only at the end.
    fn read(&mut self, out: &mut [Stereo]) -> Result<usize>;
}

/// Opens the sound of a piece, or the music.
pub type Open<'a> = Box<dyn FnMut(Input) -> Result<Box<dyn Source + 'a>> + 'a>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Piece(usize),
    Music,
}

pub struct Sound<'a> {
    timeline: Timeline,
    open: Open<'a>,
    pieces: Vec<(usize, Box<dyn Source + 'a>)>,
    music: Option<Song<'a>>,
    at: i64,
    /// How loud the clip is now, for lowering the music.
    loud: f32,
    buffer: Vec<Stereo>,
    limiter: Limiter,
}

struct Song<'a> {
    how: Music,
    source: Box<dyn Source + 'a>,
    /// In samples of the result.
    start: i64,
    end: i64,
    /// Where to start in the song.
    from: i64,
}

pub fn to_samples(t: Ticks) -> i64 {
    (i128::from(t) * i128::from(RATE)).div_euclid(TICKS_PER_SEC.into()) as i64
}

fn to_ticks(samples: i64) -> Ticks {
    (i128::from(samples) * i128::from(TICKS_PER_SEC) / i128::from(RATE)) as Ticks
}

impl<'a> Sound<'a> {
    pub fn new(timeline: Timeline, music: Option<&Music>, mut open: Open<'a>) -> Result<Self> {
        let length = timeline.length;
        // A song that starts after the end, or that nobody hears, is not even opened.
        let heard = music.filter(|m| m.percent > 0 && ticks(m.start_ms) < m.end_ms.map_or(length, ticks).min(length));
        let music = heard
            .map(|m| -> Result<Song> {
                Ok(Song {
                    source: open(Input::Music)?,
                    start: to_samples(ticks(m.start_ms)),
                    end: to_samples(m.end_ms.map_or(length, ticks).min(length)),
                    from: to_samples(ticks(m.from_ms)),
                    how: m.clone(),
                })
            })
            .transpose()?;
        let (pieces, buffer, limiter) = (Vec::new(), Vec::new(), Limiter::default());
        let mut this = Self { timeline, open, pieces, music, at: 0, loud: 0.0, buffer, limiter };
        this.seek(0)?;
        Ok(this)
    }

    /// To a time of the result. A little before zero is allowed.
    pub fn seek(&mut self, t: Ticks) -> Result<()> {
        self.at = to_samples(t);
        self.loud = 0.0;
        self.limiter.clear();
        self.pieces.clear();
        self.music.as_mut().map_or(Ok(()), |m| m.seek(self.at))
    }

    /// Replaces `out` with what comes next.
    pub fn read(&mut self, out: &mut [Stereo]) -> Result<()> {
        let mut limiter = std::mem::take(&mut self.limiter);
        let result = limiter.read(out, |out| self.mix(out));
        self.limiter = limiter;
        result
    }

    /// The same, but it can be too loud.
    fn mix(&mut self, out: &mut [Stereo]) -> Result<()> {
        out.fill([0.0; 2]);
        let (at, end) = (self.at, self.at + out.len() as i64);
        self.buffer.resize(out.len(), [0.0; 2]);
        for (i, s) in self.timeline.spans.iter().enumerate() {
            // The first one also gives the sound before its cut, which is under the hidden pictures.
            let start = if i == 0 { i64::MIN } else { to_samples(s.start) };
            let (first, last) = (start.max(at), to_samples(s.end).min(end));
            if first >= last {
                self.pieces.retain(|(p, _)| *p != i);
                continue;
            }
            let known = self.pieces.iter().position(|(p, _)| *p == i);
            let known = match known {
                Some(k) => k,
                None => {
                    let mut source = (self.open)(Input::Piece(i))?;
                    source.seek(first - to_samples(s.start) + to_samples(s.from))?;
                    self.pieces.push((i, source));
                    self.pieces.len() - 1
                }
            };
            let part = &mut self.buffer[..(last - first) as usize];
            self.pieces[known].1.read(part)?;
            for (j, (o, v)) in out[(first - at) as usize..].iter_mut().zip(part).enumerate() {
                let t = to_ticks(first + j as i64);
                let volume = if t < 0 { 1.0 } else { self.timeline.loudness(i, t) };
                o[0] += v[0] * volume;
                o[1] += v[1] * volume;
            }
        }
        if let Some(song) = &mut self.music {
            song.mix(at, out, &mut self.buffer, &mut self.loud)?;
        }
        for (i, v) in out.iter_mut().enumerate() {
            let volume = self.timeline.brightness(to_ticks(at + i as i64).max(0));
            *v = v.map(|v| v * volume);
        }
        self.at = end;
        Ok(())
    }
}

impl Song<'_> {
    /// `at` is in samples of the result.
    fn seek(&mut self, at: i64) -> Result<()> {
        let into = (at - self.start).max(0);
        self.source.seek(self.from + into)?;
        if self.how.repeat && into > 0 {
            // Maybe it has already started again: goes through it, because its length is not known in advance.
            self.source.seek(self.from)?;
            let mut skipped = vec![[0.0; 2]; 8192];
            let mut left = into;
            while left > 0 {
                let part = left.min(skipped.len() as i64) as usize;
                self.read(&mut skipped[..part])?;
                left -= part as i64;
            }
        }
        Ok(())
    }

    fn read(&mut self, out: &mut [Stereo]) -> Result<()> {
        let mut done = self.source.read(out)?;
        while self.how.repeat && done < out.len() {
            self.source.seek(self.from)?;
            let more = self.source.read(&mut out[done..])?;
            if more == 0 {
                break;
            }
            done += more;
        }
        out[done..].fill([0.0; 2]);
        Ok(())
    }

    fn mix(&mut self, at: i64, out: &mut [Stereo], buffer: &mut [Stereo], loud: &mut f32) -> Result<()> {
        let (first, last) = (self.start.max(at), self.end.min(at + out.len() as i64));
        if first >= last {
            return Ok(());
        }
        let part_of_song = &mut buffer[..(last - first) as usize];
        self.read(part_of_song)?;
        let volume = f32::from(self.how.percent.min(200)) / 100.0;
        // Without a fade, just enough not to click.
        let fade = |ms: u32| to_samples(ticks(ms.max(5).into()));
        let (fade_in, fade_out) = (fade(self.how.fade_in_ms), fade(self.how.fade_out_ms));
        for (i, (o, v)) in out[(first - at) as usize..].iter_mut().zip(part_of_song).enumerate() {
            let now = first + i as i64;
            let mut volume = volume * part(now - self.start, fade_in).min(part(self.end - now, fade_out));
            if self.how.duck {
                // Follows the clip quickly when it gets loud, and slowly when it stops: about 30 and 700 ms.
                let level = o[0].abs().max(o[1].abs());
                let speed = if level > *loud { 1.0 / (0.03 * RATE as f32) } else { 1.0 / (0.7 * RATE as f32) };
                *loud += (level - *loud) * speed;
                // From normal volume below 0.02 to a quarter above 0.12.
                volume *= 1.0 - 0.75 * ((*loud - 0.02) / 0.1).clamp(0.0, 1.0);
            }
            o[0] += v[0] * volume;
            o[1] += v[1] * volume;
        }
        Ok(())
    }
}

/// Changes the rate of a sound, a block at a time.
pub struct Resampler {
    step: f64,
    /// Position of the next sample to give, from the first of `kept`.
    at: f64,
    kept: Vec<Stereo>,
}

impl Resampler {
    pub fn new(rate: u32) -> Self {
        Self { step: f64::from(rate.max(1)) / f64::from(RATE), at: 0.0, kept: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.at = 0.0;
        self.kept.clear();
    }

    pub fn push(&mut self, sound: &[Stereo]) {
        let Some(first) = sound.first() else { return };
        if self.kept.is_empty() {
            // The curve needs a point before the first one.
            self.kept.push(*first);
            self.at += 1.0;
        }
        self.kept.extend(sound);
    }

    /// Fills `out` as far as it can, and returns how much.
    pub fn pull(&mut self, out: &mut [Stereo]) -> usize {
        let mut done = 0;
        while done < out.len() {
            let whole = self.at as usize;
            let Some(near) = whole.checked_sub(1).and_then(|w| self.kept.get(w..w + 4)) else { break };
            let x = (self.at - whole as f64) as f32;
            out[done] = std::array::from_fn(|c| {
                let [a, b, d, e] = [near[0][c], near[1][c], near[2][c], near[3][c]];
                // A smooth curve through the four points.
                b + 0.5 * x * (d - a + x * (2.0 * a - 5.0 * b + 4.0 * d - e + x * (3.0 * (b - d) + e - a)))
            });
            done += 1;
            self.at += self.step;
        }
        let used = (self.at as usize).saturating_sub(1).min(self.kept.len().saturating_sub(1));
        if used > 0 {
            self.kept.drain(..used);
            self.at -= used as f64;
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use clip_shared::{EditJob, TransitionKind};

    use super::super::timeline::tests::{job, piece};
    use super::*;

    /// The same value for `length` samples, then nothing.
    struct Steady {
        value: f32,
        length: i64,
        at: i64,
    }

    impl Source for Steady {
        fn seek(&mut self, at: i64) -> Result<()> {
            self.at = at;
            Ok(())
        }
        fn read(&mut self, out: &mut [Stereo]) -> Result<usize> {
            let left = (self.length - self.at).clamp(0, out.len() as i64) as usize;
            out.fill([0.0; 2]);
            out[..left].fill([self.value; 2]);
            self.at += out.len() as i64;
            Ok(left)
        }
    }

    fn music() -> Music {
        Music {
            path: "a.mp3".into(),
            from_ms: 0,
            start_ms: 0,
            end_ms: None,
            percent: 100,
            repeat: false,
            fade_in_ms: 0,
            fade_out_ms: 0,
            duck: false,
        }
    }

    /// The clips have the value `clip`; the song has 0.4 and lasts one second.
    fn sound(job: &EditJob, clip: f32) -> Sound<'static> {
        let timeline = Timeline::new(job, &vec![TICKS_PER_SEC * 60; job.pieces.len()]).unwrap();
        let open = move |input| {
            let (value, length) = if input == Input::Music { (0.4, 48_000) } else { (clip, i64::MAX) };
            Ok(Box::new(Steady { value, length, at: 0 }) as Box<dyn Source>)
        };
        Sound::new(timeline, job.music.as_ref(), Box::new(open)).unwrap()
    }

    fn all(sound: &mut Sound, ms: usize) -> Vec<f32> {
        let mut out = vec![[0.0; 2]; ms * 48];
        // Blocks of an odd size, to find mistakes at their edges.
        out.chunks_mut(1021).for_each(|b| sound.read(b).unwrap());
        out.iter().map(|v| v[0]).collect()
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn the_song_repeats_only_if_asked_and_stays_in_its_time() {
        let base = job(vec![piece(0, 4000, TransitionKind::Cut, 0)]);
        let once = EditJob { music: Some(Music { start_ms: 500, ..music() }), ..base.clone() };
        let s = all(&mut sound(&once, 0.1), 4000);
        let at = |s: &[f32], ms: usize| s[ms * 48];
        assert!(near(at(&s, 400), 0.1) && near(at(&s, 600), 0.5) && near(at(&s, 1400), 0.5) && near(at(&s, 1600), 0.1));

        let again = Music { repeat: true, end_ms: Some(3500), from_ms: 300, ..music() };
        let again = EditJob { music: Some(again), ..base };
        let s = all(&mut sound(&again, 0.1), 4000);
        assert!(s[480..3490 * 48].iter().all(|v| near(*v, 0.5)));
        assert!(near(at(&s, 3600), 0.1));
        // The same after a jump.
        let mut jump = sound(&again, 0.1);
        jump.seek(2 * TICKS_PER_SEC).unwrap();
        assert!(all(&mut jump, 1000).iter().skip(480).all(|v| near(*v, 0.5)));
    }

    #[test]
    fn the_song_goes_down_under_the_clip_and_comes_back() {
        let ducked = |clip| {
            let j = EditJob {
                music: Some(Music { duck: true, repeat: true, ..music() }),
                ..job(vec![piece(0, 4000, TransitionKind::Cut, 0)])
            };
            all(&mut sound(&j, clip), 4000)[3000 * 48]
        };
        assert!(near(ducked(0.0), 0.4));
        assert!(near(ducked(0.3), 0.3 + 0.1));
    }

    #[test]
    fn it_never_goes_over_the_limit_and_fades_at_the_ends() {
        let j = EditJob {
            fade_in_ms: 1000,
            fade_out_ms: 1000,
            music: Some(Music { percent: 200, repeat: true, ..music() }),
            ..job(vec![piece(0, 4000, TransitionKind::Cut, 0)])
        };
        let s = all(&mut sound(&j, 0.9), 4000);
        assert!(s.iter().all(|v| *v < 1.0));
        assert!(s[2000 * 48] > 0.95 && s[0] == 0.0 && s[s.len() - 1] < 0.01);
        assert!(s[100 * 48] < 0.2);
    }

    #[test]
    fn pieces_join_without_holes_and_also_give_the_sound_before_a_cut() {
        let cut = job(vec![piece(1000, 2000, TransitionKind::Cut, 0), piece(0, 1000, TransitionKind::Cut, 0)]);
        let mut s = sound(&cut, 0.5);
        s.seek(-TICKS_PER_SEC / 2).unwrap();
        let s = all(&mut s, 2600);
        assert!(near(s[100], 0.5) && near(s[2000 * 48], 0.5) && s[2550 * 48] == 0.0);
        // Down and up again in a few milliseconds.
        let low = s[480..2490 * 48].iter().filter(|v| **v < 0.45).count();
        assert!((100..400).contains(&low), "{low}");
    }

    #[test]
    fn a_new_rate_keeps_the_note() {
        for rate in [8000, 22_050, 44_100, 48_000, 96_000, 192_000] {
            let mut r = Resampler::new(rate);
            let wave = |i: f64, rate: f64| (i / rate * 200.0 * std::f64::consts::TAU).sin() as f32;
            let sound: Vec<Stereo> = (0..rate).map(|i| [wave(i.into(), rate.into()); 2]).collect();
            let mut out = Vec::new();
            r.push(&[]);
            for part in sound.chunks(777) {
                r.push(part);
                let mut block = [[0.0; 2]; 500];
                loop {
                    let n = r.pull(&mut block);
                    out.extend_from_slice(&block[..n]);
                    if n < block.len() {
                        break;
                    }
                }
            }
            assert!((out.len() as i64 - 48_000).abs() < 30, "{rate}: {}", out.len());
            for (i, v) in out.iter().enumerate() {
                assert!((v[0] - wave(i as f64, 48_000.0)).abs() < 0.02, "{rate}: {i}");
            }
        }
    }
}
