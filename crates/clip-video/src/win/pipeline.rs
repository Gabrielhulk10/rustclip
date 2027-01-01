//! The video thread: one frame at each tick, from the screen to the packets.

use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use clip_core::{
    CaptureTarget, EngineEvents, Error, Event, PacketSink, Result, Ticks, TrackId, TrackInfo, VideoConfig,
    VideoPipeline, TICKS_PER_SEC,
};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MF_VERSION};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

use super::capture::{Capture, Look};
use super::card::Card;
use super::convert::{Converter, Surface};
use super::device::{self, Adapter, Monitor};
use super::encoder::Encoder;
use super::explain;
use super::signal::{now, Signal, Timer};
use crate::geometry::{is_usable, output_size};
use crate::load::{Load, Reading};
use crate::pacing::Pacer;
use crate::quality::{Effort, VENDOR_INTEL};
use crate::stats::{Missing, Stats, Step};

const MODULE: &str = "video";
/// Starting an encoder normally takes well under a second, but drivers wake slowly from sleep.
const START_LIMIT: Duration = Duration::from_secs(10);
/// How long a monitor must keep its new size before a new session is worth it.
const SETTLE: Ticks = TICKS_PER_SEC;

#[derive(Default)]
pub struct GpuVideoPipeline {
    running: Option<(Arc<Signal>, JoinHandle<()>)>,
}

impl VideoPipeline for GpuVideoPipeline {
    fn start(
        &mut self,
        config: &VideoConfig,
        track: u8,
        sink: Arc<dyn PacketSink>,
        events: Arc<dyn EngineEvents>,
    ) -> Result<TrackInfo> {
        self.stop();
        let signal = Arc::new(Signal::new().map_err(explain("starting the video thread"))?);
        let (ready, started) = mpsc::sync_channel(1);
        let handle = thread::Builder::new().name("clip-video".into()).spawn({
            let (signal, config) = (signal.clone(), config.clone());
            move || run(&config, track, &*sink, &*events, &signal, ready)
        })?;
        self.running = Some((signal, handle));
        let result = started
            .recv_timeout(START_LIMIT)
            .unwrap_or_else(|_| Err(Error::Other("the video encoder did not produce any frame".into())));
        if result.is_err() {
            self.stop();
        }
        result
    }

    fn request_keyframe(&self) {
        if let Some((signal, _)) = &self.running {
            signal.force_keyframe.store(true, Ordering::Release);
        }
    }

    fn stop(&mut self) {
        if let Some((signal, handle)) = self.running.take() {
            signal.stop();
            let _ = handle.join();
        }
    }
}

impl Drop for GpuVideoPipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

static DIAGNOSTICS: Mutex<String> = Mutex::new(String::new());

/// See `clip_video::diagnostics`.
pub fn diagnostics() -> String {
    DIAGNOSTICS.lock().map(|d| d.clone()).unwrap_or_default()
}

type Ready = mpsc::SyncSender<Result<TrackInfo>>;

fn run(
    config: &VideoConfig,
    track: TrackId,
    sink: &dyn PacketSink,
    events: &dyn EngineEvents,
    signal: &Arc<Signal>,
    ready: Ready,
) {
    let mut ready = Some(ready);
    let result = Platform::start().and_then(|_platform| {
        // Dropped before `_platform`, because its objects need Media Foundation.
        let mut session = Session::open(config, track, events, signal)?;
        let result = session.run(sink, &mut ready);
        session.describe();
        result
    });
    let (event, error) = match result {
        Ok(true) => return,
        Ok(false) => (Event::SourceClosed, Error::Other("the window was closed".into())),
        Err(e) => (Event::DeviceLost { module: MODULE, reason: e.to_string() }, e),
    };
    match ready.take() {
        Some(ready) => {
            let _ = ready.send(Err(error));
        }
        None => events.emit(event),
    }
}

/// What Windows needs on this thread. When it is dropped, Media Foundation frees its memory.
pub struct Platform;

impl Platform {
    pub fn start() -> Result<Self> {
        // SAFETY: called once at the start of the thread, and undone in `drop` on the same thread.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED).map_err(explain("starting the Windows runtime"))?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                RoUninitialize();
                return Err(explain("starting Media Foundation")(e));
            }
            // Window positions in real pixels, whatever the scale of the monitor.
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            // The thread works for a small part of each frame, but it must wake on time while a game uses the CPU.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
        Ok(Self)
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: matches the calls in `start`.
        unsafe {
            let _ = MFShutdown();
            RoUninitialize();
        }
    }
}

/// What the memory program (`misura-ram`) compares. Recording uses the default.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tuning {
    /// No worker threads of the graphics driver in our process.
    pub no_driver_threads: bool,
    /// Desktop Duplication for a whole monitor, instead of Windows Graphics Capture.
    pub duplication: bool,
}

static TUNING: Mutex<Tuning> = Mutex::new(Tuning { no_driver_threads: false, duplication: false });

pub fn tune(tuning: Tuning) {
    if let Ok(mut t) = TUNING.lock() {
        *t = tuning;
    }
}

pub fn tuning() -> Tuning {
    TUNING.lock().map(|t| *t).unwrap_or_default()
}

pub fn open_device(adapter: &Adapter) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let normal = || adapter.open(true);
    if tuning().no_driver_threads { adapter.open(false).or_else(|_| normal()) } else { normal() }
        .map_err(explain("opening the graphics card"))
}

struct Session<'a> {
    config: &'a VideoConfig,
    events: &'a dyn EngineEvents,
    signal: &'a Arc<Signal>,
    capture: Capture,
    converter: Converter,
    encoder: Encoder,
    out: (u32, u32),
    gpu: String,
    priority: &'static str,
    hdr: bool,
    /// Shown again while nothing moves.
    last: Option<Rc<Surface>>,
    opened: Ticks,
    stats: Stats,
    card: Card,
    load: Load,
    /// A whole monitor is recorded, not a window.
    follows_monitor: bool,
    resize: Resize,
}

impl<'a> Session<'a> {
    fn open(
        config: &'a VideoConfig,
        track: TrackId,
        events: &'a dyn EngineEvents,
        signal: &'a Arc<Signal>,
    ) -> Result<Self> {
        let monitor = Monitor::of(&config.target)?;
        let mut failure = None;
        for adapter in device::adapters(&monitor)? {
            match Self::open_on(&adapter, &monitor, config, track, events, signal) {
                Ok(session) => return Ok(session),
                // The monitor's GPU matters most, so its error is the one to report.
                Err(e) => {
                    failure.get_or_insert(e);
                }
            }
        }
        Err(failure.unwrap_or_else(|| Error::Unsupported("no graphics card found".into())))
    }

    fn open_on(
        adapter: &Adapter,
        monitor: &Monitor,
        config: &'a VideoConfig,
        track: TrackId,
        events: &'a dyn EngineEvents,
        signal: &'a Arc<Signal>,
    ) -> Result<Self> {
        let (device, context) = open_device(adapter)?;
        // OBS leaves Intel out too: there the graphics card is part of the processor.
        let priority = if adapter.vendor == VENDOR_INTEL { "normal" } else { device::go_first(&device, true) };
        let capture = Capture::open(&device, adapter, &config.target, monitor, config.show_cursor)?;
        let source = capture.size();
        if !is_usable(source) {
            return Err(Error::Other("the window is minimised or too small to record".into()));
        }
        // The shape of the monitor, not of the window: the window may change size at any moment, and a replay cannot
        // go on with another size.
        let out = output_size(monitor.desktop_size(), config.height);
        let effort = Effort::new(out, config.fps);
        let encoder = Encoder::open(&device, adapter, config, out, effort, track, signal)?;
        let white = if adapter.hdr { monitor.sdr_white() } else { 1.0 };
        let converter = Converter::new(&device, &context, out, config.fps, white)
            .map_err(explain("preparing the video converter"))?;
        let (card, parts) = Card::open(adapter.luid);
        let session = Self {
            gpu: adapter.name.clone(),
            priority,
            hdr: adapter.hdr,
            config,
            events,
            signal,
            capture,
            converter,
            encoder,
            out,
            last: None,
            opened: now(),
            stats: Stats::default(),
            card,
            load: Load::new(parts),
            follows_monitor: matches!(config.target, CaptureTarget::Monitor(_)),
            resize: Resize::default(),
        };
        session.describe();
        Ok(session)
    }

    fn describe(&self) {
        if let Ok(mut d) = DIAGNOSTICS.lock() {
            *d = format!(
                "{}, {}, {}{}, GPU priority: {}{}; {}; {}; {}",
                self.gpu,
                self.encoder.name,
                self.capture.method(),
                if self.hdr { ", HDR" } else { "" },
                self.priority,
                self.capture.trouble(),
                self.converter.need,
                self.load,
                self.stats
            );
        }
    }

    /// Returns false if it ended because the window is gone.
    fn run(&mut self, sink: &dyn PacketSink, ready: &mut Option<Ready>) -> Result<bool> {
        let timer = Timer::new().map_err(explain("creating the timer"))?;
        let mut pacer = Pacer::new(self.opened, self.config.fps);
        while !self.signal.stopping() {
            let t = now();
            if t >= pacer.due() {
                let (pts, missed) = pacer.take(t);
                self.stats.at(t - self.opened);
                self.stats.late(missed, || self.capture.front());
                if !self.tick(pts, pacer.frame_duration(), t - self.opened)? {
                    return Ok(false);
                }
                let at = t - self.opened;
                if self.load.is_due(at) {
                    let (dropped, encode) = (self.stats.dropped(), self.stats.encode_times());
                    self.load.see(Reading { at, worked: self.card.worked(), dropped, encode });
                }
                if let Some(total) = self.stats.news() {
                    self.describe();
                    self.events.emit(Event::FramesDropped { total });
                }
            }
            let (out, fps) = (self.out, self.config.fps);
            let (mut first, mut packets) = (ready.is_some(), Vec::new());
            // Collected first because the encoder is borrowed; there is hardly ever more than one.
            self.encoder.pump(&mut self.stats, &mut |p| packets.push(p))?;
            for packet in packets {
                if first && !self.encoder.header.is_empty() {
                    first = false;
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(Ok(TrackInfo::Video {
                            codec: self.encoder.codec,
                            width: out.0,
                            height: out.1,
                            fps,
                            header: self.encoder.header.clone(),
                        }));
                    }
                }
                let begin = now();
                sink.push(packet);
                self.stats.time(Step::Deliver, now() - begin);
            }
            let before = now();
            timer
                .wait(self.signal, self.encoder.unfinished(), pacer.due())
                .map_err(explain("waiting for the next frame"))?;
            // The time to wake up counts from when the frame was due, or from when the wait began if that is later.
            let woken = now();
            self.stats.time(Step::Asleep, woken - pacer.due().max(before).min(woken));
        }
        Ok(true)
    }

    /// Returns false if the window is gone.
    fn tick(&mut self, pts: Ticks, duration: Ticks, running: Ticks) -> Result<bool> {
        self.stats.in_front = self.capture.in_front();
        self.stats.behind += u64::from(!self.stats.in_front);
        if !self.encoder.has_room() {
            // Nothing is lost in the pictures already encoded, so no keyframe is needed.
            self.stats.miss(Missing::EncoderFull, 1);
            return Ok(true);
        }
        let (converter, resize, last) = (&mut self.converter, &mut self.resize, &mut self.last);
        let mut full = false;
        let begin = now();
        let look = self.capture.look(|texture, crop| {
            resize.see((crop.w, crop.h), pts);
            match converter.convert(texture, crop) {
                Ok(Some(surface)) => *last = Some(surface),
                Ok(None) => full = true,
                Err(e) => {
                    // The next picture starts from a clean state.
                    converter.reset();
                    return Err(e);
                }
            }
            Ok(())
        })?;
        let step = if look == Look::Reopened { Step::Reopen } else { Step::Picture };
        self.stats.time(step, now() - begin);
        if look == Look::Closed {
            return Ok(false);
        }
        if look == Look::Reopened {
            self.converter.forget_inputs();
            self.describe();
        }
        // A window always fits in the video, whatever its size. Only a new desktop resolution needs a new session.
        if self.follows_monitor && self.resize.settled(pts) {
            let wanted = Monitor::of(&self.config.target).map(|m| output_size(m.desktop_size(), self.config.height));
            if wanted.is_ok_and(|w| w != self.out) {
                self.events.emit(Event::FormatChanged);
            }
        }
        if full {
            self.stats.miss(Missing::NoSurface, 1);
            return Ok(true);
        }

        let repeat = self.last.is_some() && look != Look::Picture;
        let surface = match (&self.last, look) {
            (Some(s), Look::Picture) => Some(s.clone()),
            // The last picture simply stays longer. Repeating it would take the place of a new one.
            (Some(_), _) if self.encoder.is_behind() => {
                self.stats.spared += 1;
                return Ok(true);
            }
            (Some(s), _) => {
                self.stats.repeated += 1;
                let begin = now();
                let copy = self.converter.duplicate(s).map_err(explain("repeating a frame"))?;
                self.stats.time(Step::Repeat, now() - begin);
                copy
            }
            // Nothing to show yet. After a moment start in black, so that the engine is not kept waiting.
            (None, _) if running < TICKS_PER_SEC => return Ok(true),
            (None, _) => {
                let black = self.converter.black().map_err(explain("making a black frame"))?;
                self.last.clone_from(&black);
                black
            }
        };
        match surface {
            Some(s) => {
                self.stats.frames += 1;
                if repeat {
                    self.encoder.repeat(s, pts, duration);
                } else {
                    self.stats.replaced(self.encoder.submit(s, pts, duration));
                }
            }
            None => self.stats.miss(Missing::NoSurfaceToRepeat, 1),
        }
        Ok(true)
    }
}

/// Follows the size of the source, which can change several times in a moment.
#[derive(Default)]
struct Resize {
    size: Option<(u32, u32)>,
    since: Ticks,
    reported: bool,
}

impl Resize {
    fn see(&mut self, size: (u32, u32), t: Ticks) {
        if self.size != Some(size) {
            *self = Self { size: Some(size), since: t, reported: false };
        }
    }

    /// True once for each new size, when it has lasted long enough.
    fn settled(&mut self, t: Ticks) -> bool {
        let settled = !self.reported && self.size.is_some() && t - self.since >= SETTLE;
        self.reported |= settled;
        settled
    }
}
