//! Plays a clip in the window.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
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

/// How long a pause can be before the player gives back its memory.
const REST: Duration = Duration::from_secs(30);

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
    Size((u32, u32)),
    RestAfter(Duration),
}

/// A clip that can be played. It opens paused, on its first picture. Dropping it stops everything and gives back the
/// memory.
///
/// After 30 seconds of pause it rests: it closes the file, the decoder, the GPU and the sound device, and keeps only
/// the position. The window has nothing to do: its last picture is still the right one, and `play` and `seek` open
/// everything again, a little later than usual.
pub struct Player {
    orders: Option<Sender<Order>>,
    resting: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// Returns at once: errors arrive as [`PlayerEvent::Failed`]. Pictures fit in `max` (width and height).
    pub fn open(path: &Path, max: (u32, u32), event: Box<dyn FnMut(PlayerEvent) + Send>) -> Result<Self> {
        let path = path.to_owned();
        Self::start(max, event, move |inbox, kept, event| {
            let _session = Session::start().map_err(explain("starting Media Foundation"))?;
            // A variable, so that it goes away before the session.
            let mut clip = Clip::open(&path, kept.max)?;
            run(&mut clip, inbox, kept, event)
        })
    }

    /// Plays a montage as it will be exported, but smaller. Times are those of the result, and the volumes are in the
    /// job: `set_volumes` does nothing. When the job changes, drop this player, open another and `seek`.
    pub fn open_edit(job: &EditJob, max: (u32, u32), event: Box<dyn FnMut(PlayerEvent) + Send>) -> Result<Self> {
        let job = job.clone();
        Self::start(max, event, move |inbox, kept, event| {
            let _session = Session::start().map_err(explain("starting Media Foundation"))?;
            let mut edited = Edited::open(Montage::new(&job)?, kept.max)?;
            run(&mut edited, inbox, kept, event)
        })
    }

    /// `run` opens everything, and closes it when it returns.
    fn start(
        max: (u32, u32),
        mut event: Box<dyn FnMut(PlayerEvent) + Send>,
        mut run: impl FnMut(&Receiver<Order>, &mut Kept, &mut dyn FnMut(PlayerEvent)) -> Result<Leave> + Send + 'static,
    ) -> Result<Self> {
        let (orders, inbox) = channel();
        let resting = Arc::<AtomicBool>::default();
        let rests = resting.clone();
        let thread = thread::Builder::new().name("clip-player".into()).spawn(move || {
            let mut kept = Kept { max, at: 0, end: None, volumes: None, rest: REST, wake: None };
            loop {
                match run(&inbox, &mut kept, &mut *event) {
                    Ok(Leave::Closed) => return,
                    Ok(Leave::Resting) => {}
                    Err(e) => return event(PlayerEvent::Failed(e.to_string())),
                }
                rests.store(true, Ordering::Relaxed);
                let woken = kept.sleep(&inbox);
                rests.store(false, Ordering::Relaxed);
                if !woken {
                    return;
                }
            }
        })?;
        Ok(Self { orders: Some(orders), resting, thread: Some(thread) })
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

    /// Another size for the pictures, as `max` in [`Self::open`]: call it when the space for the video changes, as often
    /// as you like. In a pause the picture arrives again at once.
    pub fn set_size(&self, max: (u32, u32)) {
        self.order(Order::Size(max));
    }

    /// Changes how long a pause can be before the player rests: 30 seconds if nobody says otherwise.
    pub fn rest_after(&self, pause: Duration) {
        self.order(Order::RestAfter(pause));
    }

    /// True while it is closed because of a long pause. For tests and measures.
    pub fn is_resting(&self) -> bool {
        self.resting.load(Ordering::Relaxed)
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

/// Why the clip was closed.
enum Leave {
    /// The window no longer wants the player.
    Closed,
    /// The pause is long. It goes on from what was kept.
    Resting,
}

/// What stays in memory while the player rests.
struct Kept {
    max: (u32, u32),
    at: Ticks,
    end: Option<Ticks>,
    volumes: Option<Vec<TrackVolume>>,
    rest: Duration,
    /// What ended the rest. `None` the first time that the clip is opened.
    wake: Option<Order>,
}

impl Kept {
    /// Waits for an order that needs the clip. False if the window no longer wants the player.
    fn sleep(&mut self, inbox: &Receiver<Order>) -> bool {
        while let Ok(order) = inbox.recv() {
            match order {
                Order::Play | Order::Seek(_) => {
                    self.wake = Some(order);
                    return true;
                }
                // The picture on the screen has the old size.
                Order::Size(max) if max != self.max => {
                    self.max = max;
                    self.wake = Some(Order::Seek(self.at));
                    return true;
                }
                Order::Pause | Order::Size(_) => {}
                Order::Volumes(volumes) => self.volumes = Some(volumes),
                Order::End(end) => self.end = end,
                Order::RestAfter(pause) => self.rest = pause,
            }
        }
        false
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
    /// The pictures fit in `max` from now on.
    fn set_size(&mut self, max: (u32, u32)) -> Result<()>;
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
        let gpu = gpu().ok();
        // For quicker jumps. Not with the processor, which decodes several pictures at once only if it can wait.
        let low_latency = gpu.is_some() && VideoDecoder::is_simple(&clip);
        let video = VideoDecoder::open_with(clip, gpu.as_ref(), MFVideoFormat_RGB32, size, low_latency)?;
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

    fn set_size(&mut self, max: (u32, u32)) -> Result<()> {
        let (width, height) = self.video.source();
        self.video.set_size(fit(width, height, max))
    }
}

struct Edited<'a> {
    montage: Montage<'a>,
    renderer: Renderer<'a>,
    sound: Sound<'a>,
    /// Number of the next picture, and how many there are in a second.
    next: i64,
    fps: i64,
}

impl<'a> Edited<'a> {
    fn open(montage: Montage<'a>, max: (u32, u32)) -> Result<Self> {
        Ok(Self {
            renderer: Self::renderer(&montage, max)?,
            sound: montage::sound(&montage)?,
            next: 0,
            fps: montage.picture().fps.into(),
            montage,
        })
    }

    fn renderer(montage: &Montage<'a>, max: (u32, u32)) -> Result<Renderer<'a>> {
        let full = montage.picture();
        montage::renderer(montage, fit(full.width, full.height, max), gpu().ok().as_ref())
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

    /// Texts and pieces are prepared at one size, so they are all made again.
    fn set_size(&mut self, max: (u32, u32)) -> Result<()> {
        self.renderer = Self::renderer(&self.montage, max)?;
        Ok(())
    }
}

struct Playback<'a, F: Film> {
    film: &'a mut F,
    clock: Clock,
    /// Decoded, but its time has not come yet.
    waiting: Option<(Ticks, F::Picture)>,
    playing: bool,
    end: Ticks,
    kept: &'a mut Kept,
    event: &'a mut dyn FnMut(PlayerEvent),
}

fn run<F: Film>(
    film: &mut F,
    inbox: &Receiver<Order>,
    kept: &mut Kept,
    event: &mut dyn FnMut(PlayerEvent),
) -> Result<Leave> {
    let speaker = film.rate().and_then(|rate| Speaker::open(rate).ok());
    let mut wake = kept.wake.take();
    let mut p = Playback { film, clock: Clock::new(speaker), waiting: None, playing: false, end: 0, kept, event };
    p.set_end();
    if wake.is_some() {
        // The window still has the picture, and the order that ended the rest brings the next one.
        p.clock.set(p.kept.at);
        if let Some(volumes) = &p.kept.volumes {
            p.film.set_volumes(volumes)?;
        }
    } else {
        p.seek(0)?;
    }
    loop {
        let order = if let Some(order) = wake.take() {
            Ok(order)
        } else if p.playing {
            let pause = p.step()?;
            inbox.recv_timeout(pause)
        } else {
            let order = inbox.recv_timeout(p.kept.rest);
            if matches!(order, Err(RecvTimeoutError::Timeout)) {
                p.kept.at = p.clock.now();
                return Ok(Leave::Resting);
            }
            order
        };
        let mut order = match order {
            Ok(order) => order,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(Leave::Closed),
        };
        let (mut seek, mut size) = (None, None);
        loop {
            match order {
                Order::Size(max) => size = Some(max),
                Order::Seek(at) => seek = Some(at),
                other => p.obey(other, &mut seek)?,
            }
            match inbox.try_recv() {
                Ok(next) => order = next,
                Err(_) => break,
            }
        }
        if let Some(max) = size.filter(|max| *max != p.kept.max) {
            p.kept.max = max;
            p.film.set_size(max)?;
            if !p.playing {
                seek = seek.or_else(|| Some(p.clock.now()));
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
            // Only the last one counts: see `run`.
            Order::Size(_) => {}
            Order::Volumes(volumes) => {
                // Starts the sound again from here.
                if self.film.set_volumes(&volumes)? && self.playing {
                    *seek = Some(now);
                }
                self.kept.volumes = Some(volumes);
            }
            Order::End(end) => {
                self.kept.end = end;
                self.set_end();
            }
            Order::RestAfter(pause) => self.kept.rest = pause,
        }
        Ok(())
    }

    fn set_end(&mut self) {
        self.end = self.kept.end.unwrap_or(Ticks::MAX).min(self.film.duration());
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
        let over = now >= self.end;
        // A picture that starts at the end is already outside.
        let now = now.min(self.end - 1);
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
        // Only now: if it was late, the last picture had not been shown yet.
        if over {
            self.playing = false;
            self.clock.set(self.end);
            (self.event)(PlayerEvent::Ended);
            return Ok(Duration::ZERO);
        }
        // Wakes up often enough to keep the sound going.
        let wait = self.waiting.as_ref().map_or(TICKS_PER_SEC / 50, |(pts, _)| pts - self.clock.now());
        Ok(Duration::from_nanos(wait.clamp(0, TICKS_PER_SEC / 50) as u64 * 100))
    }
}
