//! Plays a clip in the window.

use std::path::Path;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use clip_core::{Result, Ticks, TICKS_PER_SEC};
use clip_shared::{EditJob, TrackVolume};
use clip_storage::Mp4Reader;
use windows::Win32::Media::MediaFoundation::MFVideoFormat_RGB32;

use super::audio::{Mixer, Stereo};
use super::montage;
use super::speaker::{Clock, Speaker};
use super::video::{fit_clip, Frame, Picture, VideoDecoder};
use super::{explain, gpu, Session};
use crate::edit::render::Renderer;
use crate::edit::sound::{Sound, RATE};
use crate::edit::Montage;
use crate::export::{audio_tracks, gains, only_mix};
use crate::plan::fit;

/// Called from the thread of the player: pass it on to the window and return at once.
pub enum PlayerEvent {
    /// Show it now. `pts` is the position of the playback.
    Frame(Frame),
    /// The playback reached the end and stopped.
    Ended,
    /// The player has stopped for good. Technical text, for the log.
    Failed(String),
}

enum Order {
    Play,
    Pause,
    Seek(Ticks),
    Volumes(Vec<TrackVolume>),
    End(Option<Ticks>),
}

/// A clip that can be played. It opens paused, on its first picture. Dropping it stops everything and gives back the
/// memory.
pub struct Player {
    orders: Option<Sender<Order>>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// Returns at once: errors arrive as [`PlayerEvent::Failed`]. Pictures fit in `max` (width and height).
    pub fn open(path: &Path, max: (u32, u32), event: Box<dyn FnMut(PlayerEvent) + Send>) -> Result<Self> {
        let path = path.to_owned();
        Self::start(event, move |inbox, event| {
            let _session = Session::start().map_err(explain("starting Media Foundation"))?;
            // A variable, so that it goes away before the session.
            let mut clip = Clip::open(&path, max)?;
            run(&mut clip, inbox, event)
        })
    }

    /// Plays a montage as it will be exported, but smaller. Times are those of the result, and the volumes are in the
    /// job: `set_volumes` does nothing. When the job changes, drop this player, open another and `seek`.
    pub fn open_edit(job: &EditJob, max: (u32, u32), event: Box<dyn FnMut(PlayerEvent) + Send>) -> Result<Self> {
        let job = job.clone();
        Self::start(event, move |inbox, event| {
            let _session = Session::start().map_err(explain("starting Media Foundation"))?;
            let mut edited = Edited::open(&Montage::new(&job)?, max)?;
            run(&mut edited, inbox, event)
        })
    }

    fn start(
        mut event: Box<dyn FnMut(PlayerEvent) + Send>,
        run: impl FnOnce(&Receiver<Order>, &mut dyn FnMut(PlayerEvent)) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let (orders, inbox) = channel();
        let thread = thread::Builder::new().name("clip-player".into()).spawn(move || {
            if let Err(e) = run(&inbox, &mut *event) {
                event(PlayerEvent::Failed(e.to_string()));
            }
        })?;
        Ok(Self { orders: Some(orders), thread: Some(thread) })
    }

    fn order(&self, order: Order) {
        if let Some(orders) = &self.orders {
            // Fails only after `Failed`.
            let _ = orders.send(order);
        }
    }

    /// From the end, it starts over.
    pub fn play(&self) {
        self.order(Order::Play);
    }

    pub fn pause(&self) {
        self.order(Order::Pause);
    }

    /// Shows the exact picture at `pts`, also when paused. While dragging, call it as often as you like: only the
    /// last one counts.
    pub fn seek(&self, pts: Ticks) {
        self.order(Order::Seek(pts));
    }

    /// Same meaning as in [`clip_shared::ExportJob::volumes`], so the player sounds like the exported file.
    pub fn set_volumes(&self, volumes: &[TrackVolume]) {
        self.order(Order::Volumes(volumes.to_vec()));
    }

    /// Where to stop, for a cut. `None` is the end of the clip.
    pub fn set_end(&self, end: Option<Ticks>) {
        self.order(Order::End(end));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.orders = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What can be played.
trait Film {
    /// A picture that is not ready to be shown yet.
    type Picture;

    fn duration(&self) -> Ticks;
    /// Moves the pictures, not the sound, and gives the one at `at`.
    fn go(&mut self, at: Ticks) -> Result<Option<Frame>>;
    /// The next picture and its time.
    fn next(&mut self) -> Result<Option<(Ticks, Self::Picture)>>;
    fn frame(&mut self, picture: Self::Picture) -> Result<Frame>;
    /// `None` without sound.
    fn rate(&self) -> Option<u32>;
    fn go_sound(&mut self, at: Ticks) -> Result<()>;
    fn read_sound(&mut self, out: &mut [Stereo]) -> Result<()>;
    /// True if the sound has to start again.
    fn set_volumes(&mut self, volumes: &[TrackVolume]) -> Result<bool>;
}

struct Clip {
    path: std::path::PathBuf,
    video: VideoDecoder,
    tracks: usize,
    mixer: Option<Mixer>,
}

impl Clip {
    fn open(path: &Path, max: (u32, u32)) -> Result<Self> {
        let clip = Mp4Reader::open(path)?;
        let size = fit_clip(&clip, max);
        let tracks = audio_tracks(&clip).len();
        let video = VideoDecoder::open(clip, gpu().ok().as_ref(), MFVideoFormat_RGB32, size)?;
        let mixer = if tracks > 0 { Some(Mixer::open(path, &only_mix(tracks))?) } else { None };
        Ok(Self { path: path.to_owned(), video, tracks, mixer })
    }
}

impl Film for Clip {
    type Picture = Picture;

    fn duration(&self) -> Ticks {
        self.video.duration()
    }

    fn go(&mut self, at: Ticks) -> Result<Option<Frame>> {
        self.video.seek(at)?;
        self.video.picture_at(at)?.map(|p| self.video.frame(&p)).transpose()
    }

    fn next(&mut self) -> Result<Option<(Ticks, Picture)>> {
        Ok(self.video.next()?.map(|p| (p.pts, p)))
    }

    fn frame(&mut self, picture: Picture) -> Result<Frame> {
        self.video.frame(&picture)
    }

    fn rate(&self) -> Option<u32> {
        self.mixer.as_ref().map(|m| m.rate)
    }

    fn go_sound(&mut self, at: Ticks) -> Result<()> {
        self.mixer.as_mut().map_or(Ok(()), |m| m.seek(at))
    }

    fn read_sound(&mut self, out: &mut [Stereo]) -> Result<()> {
        self.mixer.as_mut().map_or(Ok(()), |m| m.read(out))
    }

    fn set_volumes(&mut self, volumes: &[TrackVolume]) -> Result<bool> {
        if self.tracks == 0 {
            return Ok(false);
        }
        let gains = gains(volumes, self.tracks).unwrap_or_else(|| only_mix(self.tracks));
        self.mixer = Some(Mixer::open(&self.path, &gains)?);
        Ok(true)
    }
}

struct Edited<'a> {
    renderer: Renderer<'a>,
    sound: Sound<'a>,
    /// Number of the next picture, and how many there are in a second.
    next: i64,
    fps: i64,
}

impl<'a> Edited<'a> {
    fn open(montage: &Montage<'a>, max: (u32, u32)) -> Result<Self> {
        let full = montage.picture();
        let size = fit(full.width, full.height, max);
        Ok(Self {
            renderer: montage::renderer(montage, size, gpu().ok().as_ref())?,
            sound: montage::sound(montage)?,
            next: 0,
            fps: full.fps.into(),
        })
    }
}

impl Film for Edited<'_> {
    /// They are made only when they are shown, so a slow PC skips some and stays in time.
    type Picture = Ticks;

    fn duration(&self) -> Ticks {
        self.renderer.length()
    }

    fn go(&mut self, at: Ticks) -> Result<Option<Frame>> {
        self.next = at * self.fps / TICKS_PER_SEC + 1;
        self.frame(at).map(Some)
    }

    fn next(&mut self) -> Result<Option<(Ticks, Ticks)>> {
        let at = self.next * TICKS_PER_SEC / self.fps;
        self.next += 1;
        Ok((at < self.renderer.length()).then_some((at, at)))
    }

    fn frame(&mut self, at: Ticks) -> Result<Frame> {
        let p = self.renderer.at(at)?;
        Ok(Frame { width: p.width as u32, height: p.height as u32, pts: at, bgra: p.to_bgra() })
    }

    fn rate(&self) -> Option<u32> {
        Some(RATE)
    }

    fn go_sound(&mut self, at: Ticks) -> Result<()> {
        self.sound.seek(at)
    }

    fn read_sound(&mut self, out: &mut [Stereo]) -> Result<()> {
        self.sound.read(out)
    }

    fn set_volumes(&mut self, _: &[TrackVolume]) -> Result<bool> {
        Ok(false)
    }
}

struct Playback<'a, F: Film> {
    film: &'a mut F,
    clock: Clock,
    /// Decoded, but its time has not come yet.
    waiting: Option<(Ticks, F::Picture)>,
    playing: bool,
    end: Ticks,
    event: &'a mut dyn FnMut(PlayerEvent),
}

fn run<F: Film>(film: &mut F, inbox: &Receiver<Order>, event: &mut dyn FnMut(PlayerEvent)) -> Result<()> {
    let speaker = film.rate().and_then(|rate| Speaker::open(rate).ok());
    let end = film.duration();
    let mut p = Playback { film, clock: Clock::new(speaker), waiting: None, playing: false, end, event };
    p.seek(0)?;
    loop {
        let order = if p.playing {
            let pause = p.step()?;
            inbox.recv_timeout(pause)
        } else {
            inbox.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let mut order = match order {
            Ok(order) => order,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let mut seek = None;
        loop {
            match order {
                Order::Seek(at) => seek = Some(at),
                other => p.obey(other, &mut seek)?,
            }
            match inbox.try_recv() {
                Ok(next) => order = next,
                Err(_) => break,
            }
        }
        if let Some(at) = seek {
            p.seek(at)?;
        }
    }
}

impl<F: Film> Playback<'_, F> {
    fn obey(&mut self, order: Order, seek: &mut Option<Ticks>) -> Result<()> {
        let now = seek.unwrap_or_else(|| self.clock.now());
        match order {
            Order::Play => {
                if !self.playing {
                    self.playing = true;
                    // Less than a frame from the end.
                    let over = now >= self.end - TICKS_PER_SEC / 50;
                    *seek = Some(if over { 0 } else { now });
                }
            }
            Order::Pause => {
                if self.playing {
                    self.playing = false;
                    self.clock.set(now);
                }
            }
            Order::Seek(at) => *seek = Some(at),
            Order::Volumes(volumes) => {
                // Starts the sound again from here.
                if self.film.set_volumes(&volumes)? && self.playing {
                    *seek = Some(now);
                }
            }
            Order::End(end) => self.end = end.unwrap_or(Ticks::MAX).min(self.film.duration()),
        }
        Ok(())
    }

    /// Goes to `at`, shows its picture and, if it was playing, goes on from there.
    fn seek(&mut self, at: Ticks) -> Result<()> {
        let at = at.clamp(0, self.film.duration());
        self.clock.set(at);
        self.waiting = None;
        if let Some(mut frame) = self.film.go(at)? {
            frame.pts = at;
            (self.event)(PlayerEvent::Frame(frame));
        }
        if self.playing {
            self.film.go_sound(at)?;
            self.sound()?;
            self.clock.start();
        }
        Ok(())
    }

    fn sound(&mut self) -> Result<()> {
        if !self.clock.has_sound() {
            return Ok(());
        }
        let mut result = Ok(());
        self.clock.play(|out| result = self.film.read_sound(out));
        result
    }

    /// Does what is due and returns how long to wait.
    fn step(&mut self) -> Result<Duration> {
        self.sound()?;
        let now = self.clock.now();
        if now >= self.end {
            self.playing = false;
            self.clock.set(self.end);
            (self.event)(PlayerEvent::Ended);
            return Ok(Duration::ZERO);
        }
        // Decodes up to the present. If it is late, only the last picture is worth showing.
        let mut due = None;
        loop {
            if self.waiting.is_none() {
                self.waiting = self.film.next()?;
            }
            match self.waiting.take() {
                Some((pts, p)) if pts <= now => due = Some(p),
                other => {
                    self.waiting = other;
                    break;
                }
            }
        }
        if let Some(p) = due {
            let frame = self.film.frame(p)?;
            (self.event)(PlayerEvent::Frame(frame));
        }
        // Wakes up often enough to keep the sound going.
        let wait = self.waiting.as_ref().map_or(TICKS_PER_SEC / 50, |(pts, _)| pts - self.clock.now());
        Ok(Duration::from_nanos(wait.clamp(0, TICKS_PER_SEC / 50) as u64 * 100))
    }
}
