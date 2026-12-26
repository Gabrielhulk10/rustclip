//! The audio thread.

mod aac;
mod stream;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use clip_core::{
    AudioCapture, AudioConfig, AudioTrack, ClipWriter, EngineEvents, Error, Event, Packet, PacketKind, PacketSink,
    Result, StreamInfo, Ticks, TrackId, TrackInfo, TICKS_PER_SEC,
};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, E_FAIL};
use windows::Win32::Media::Audio::IMMDeviceEnumerator;
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{
    CoDecrementMTAUsage, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED, CO_MTA_USAGE_COOKIE,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW};

use self::aac::{Encoder, CHANNELS, PACKET_TICKS};
use self::stream::Stream;
use crate::compress::{Compressor, Encode};
use crate::mixer::{sources_of, supported_kbps, Clock, Limiter, Source, BLOCK, LATENCY};
use crate::processes::{tree_roots, Process};
use crate::timeline::{Frame, SAMPLE_RATE};
use crate::volume::{self, VolumeCorrection};
use crate::writer::{self, CompressingWriter};

/// Must stay well below the 200 ms that Windows buffers.
const WAKE_EVERY: Duration = Duration::from_millis(20);
/// How often to look for new voice and music programs, and for a change of device.
const LOOK_EVERY: Ticks = 2 * TICKS_PER_SEC;
const LONGEST_RETRY: Ticks = 30 * TICKS_PER_SEC;
/// Each program costs a stream, so a name that matches many programs cannot use up the PC.
const MAX_PROGRAMS: usize = 6;

/// The audio module, ready to start.
pub fn capture() -> Box<dyn AudioCapture> {
    Box::new(Capture::default())
}

#[derive(Default)]
struct Capture {
    muted: Arc<AtomicBool>,
    lowered: Arc<Mutex<Vec<String>>>,
    running: Option<Running>,
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl AudioCapture for Capture {
    fn start(
        &mut self,
        config: &AudioConfig,
        first_track: u8,
        sink: Arc<dyn PacketSink>,
        events: Arc<dyn EngineEvents>,
    ) -> Result<Vec<TrackInfo>> {
        self.stop();
        if config.tracks.is_empty() {
            return Ok(Vec::new());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, answer) = mpsc::sync_channel(1);
        let session = Setup {
            config: config.clone(),
            first_track,
            sink,
            events,
            muted: self.muted.clone(),
            lowered: self.lowered.clone(),
            stop: stop.clone(),
        };
        let thread = std::thread::Builder::new().name("audio".into()).spawn(move || session.run(&ready))?;
        match answer.recv() {
            Ok(Ok(tracks)) => {
                self.running = Some(Running { stop, thread });
                Ok(tracks)
            }
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(Error::Other("the audio thread stopped at once".into())),
        }
    }

    fn set_microphone_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    fn stop(&mut self) {
        if let Some(Running { stop, thread }) = self.running.take() {
            stop.store(true, Ordering::Relaxed);
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Setup {
    config: AudioConfig,
    first_track: u8,
    sink: Arc<dyn PacketSink>,
    events: Arc<dyn EngineEvents>,
    muted: Arc<AtomicBool>,
    /// Outputs whose sound reaches us after their Windows volume, found out since the program started.
    lowered: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl Setup {
    fn run(self, ready: &mpsc::SyncSender<Result<Vec<TrackInfo>>>) {
        let _com = Com::start();
        let started = MediaFoundation::start().and_then(|mf| Ok((mf, Session::new(self)?)));
        let (_mf, mut session) = match started {
            Ok(started) => started,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        let _ = ready.send(Ok(session.info()));

        // Asks Windows to keep this thread on time while a game uses all of the CPU.
        let mut task = 0;
        let priority = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task) };
        if let Err(e) = session.run() {
            session
                .setup
                .events
                .emit(Event::DeviceLost { module: "audio", reason: format!("the AAC encoder stopped: {e}") });
        }
        if let Ok(priority) = priority {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(priority);
            }
        }
    }
}

struct Track {
    kind: AudioTrack,
    sources: &'static [Source],
    limiter: Limiter,
    /// `None` delivers uncompressed sound.
    compressor: Option<Compressor<Encoder>>,
}

struct Session {
    setup: Setup,
    devices: IMMDeviceEnumerator,
    clock: Clock,
    kbps: u32,
    /// AudioSpecificConfig, the same for every track. Empty for uncompressed sound.
    header: Vec<u8>,
    tracks: Vec<Track>,
    inputs: Vec<Input>,
    look_at: Ticks,
}

impl Session {
    fn new(setup: Setup) -> Result<Self> {
        let config = &setup.config;
        let has_game = config.game_pid.is_some();
        let kbps = supported_kbps(config.kbps_per_track);
        // Fails here, and not in the middle of a recording, if this PC has no encoder. The first track uses it; the
        // others make their own when there is something to hear.
        let mut encoder = if config.compress { Some(Encoder::new(kbps)?) } else { aac::check().map(|()| None)? };
        let header = encoder.as_ref().map_or_else(Vec::new, |e| e.header().to_vec());
        let tracks: Vec<Track> = config
            .tracks
            .iter()
            .map(|&kind| Track {
                kind,
                sources: sources_of(kind, has_game),
                limiter: Limiter::new(),
                compressor: config.compress.then(|| Compressor::new(encoder.take())),
            })
            .collect();

        let uses = |source| tracks.iter().any(|t| t.sources.contains(&source));
        let mut inputs = Vec::new();
        if uses(Source::System) {
            inputs.push(Input::new(Source::System, Target::System));
        }
        if let Some(pid) = config.game_pid.filter(|_| uses(Source::Game)) {
            inputs.push(Input::new(Source::Game, Target::Process(pid)));
        }
        if uses(Source::Microphone) && config.microphone_volume > 0 {
            let target = Target::Microphone(config.microphone.clone());
            inputs.push(Input::new(Source::Microphone, target));
        }
        let devices =
            stream::enumerator().map_err(|e| Error::Unsupported(format!("Windows audio is not available: {e}")))?;
        Ok(Self { devices, clock: Clock::new(now()), kbps, header, tracks, inputs, look_at: 0, setup })
    }

    fn info(&self) -> Vec<TrackInfo> {
        self.tracks
            .iter()
            .map(|t| TrackInfo::Audio {
                track: t.kind,
                sample_rate: SAMPLE_RATE as u32,
                channels: CHANNELS as u8,
                header: self.header.clone(),
            })
            .collect()
    }

    fn run(&mut self) -> Result<()> {
        let microphone_volume = self.setup.config.microphone_volume as f32 / 100.0;
        let (mut mix, mut pcm) = (Vec::new(), Vec::new());
        loop {
            let stopping = self.setup.stop.load(Ordering::Relaxed);
            let time = now();
            if time >= self.look_at {
                self.look_at = time + LOOK_EVERY;
                self.follow_programs();
                self.follow_devices();
            }
            let muted = self.setup.muted.load(Ordering::Relaxed);
            for input in &mut self.inputs {
                input.open(&*self.setup.events);
                let gain = match input.source {
                    Source::Microphone if muted => 0.0,
                    Source::Microphone => microphone_volume,
                    _ => 1.0,
                };
                input.read(&self.clock, gain, &self.setup.lowered);
            }
            let latency = if stopping { 0 } else { LATENCY };
            while let Some(start) = self.clock.take_block(now(), latency) {
                self.send_block(start, &mut mix, &mut pcm)?;
            }
            if stopping {
                break;
            }
            std::thread::park_timeout(WAKE_EVERY);
        }
        for (id, track) in (self.setup.first_track..).zip(self.tracks.drain(..)) {
            if let Some(c) = track.compressor {
                c.finish(&mut |time, data| send(&*self.setup.sink, id, time, data))?;
            }
        }
        Ok(())
    }

    fn send_block(&mut self, start: i64, mix: &mut Vec<[f32; 2]>, pcm: &mut Vec<u8>) -> Result<()> {
        let time = self.clock.time_of(start);
        let game = self.inputs.iter().find(|i| i.source == Source::Game && matches!(i.target, Target::Process(_)));
        let game = game.and_then(|i| i.block(start));
        let mut outputs = Vec::new();
        for input in &mut self.inputs {
            if let (Some(correction), State::Open(stream)) = (&mut input.correction, &input.state) {
                let mut sound = vec![[0.0; 2]; BLOCK];
                stream.timeline.add_to(start, &mut sound);
                let known = correction.proven();
                let (gain, game_gain) = correction.block(start, &sound, game.as_deref());
                if let (false, true, Some(device)) = (known, correction.proven(), &stream.device) {
                    self.setup.lowered.lock().unwrap_or_else(|e| e.into_inner()).push(device.clone());
                }
                outputs.push((input.source, sound, gain, game_gain));
            }
        }
        for (id, track) in (self.setup.first_track..).zip(&mut self.tracks) {
            mix.clear();
            mix.resize(BLOCK, [0.0; 2]);
            for input in &self.inputs {
                let wanted = track.sources.contains(&input.source) && input.correction.is_none();
                if let (true, State::Open(stream)) = (wanted, &input.state) {
                    stream.timeline.add_to(start, mix);
                }
            }
            for (_, sound, gain, game_gain) in outputs.iter().filter(|o| track.sources.contains(&o.0)) {
                volume::add(sound, *gain, mix);
                if let Some(game) = &game {
                    volume::add(game, *game_gain, mix);
                }
            }
            track.limiter.write_pcm(mix, pcm);
            let deliver = &mut |time, data: &[u8]| send(&*self.setup.sink, id, time, data);
            match &mut track.compressor {
                Some(c) => c.push(pcm, time, || Encoder::new(self.kbps), deliver)?,
                None => deliver(time, writer::pack(pcm)),
            }
        }
        for input in &mut self.inputs {
            if let State::Open(stream) = &mut input.state {
                stream.timeline.release(start, BLOCK);
            }
        }
        Ok(())
    }

    /// Voice and music programs can be opened and closed while recording.
    fn follow_programs(&mut self) {
        let config = &self.setup.config;
        let wanted = [(Source::Voice, &config.voice_apps), (Source::Music, &config.music_apps)]
            .into_iter()
            .filter(|(source, apps)| !apps.is_empty() && self.tracks.iter().any(|t| t.sources.contains(source)))
            .collect::<Vec<_>>();
        if wanted.is_empty() {
            return;
        }
        let processes = processes();
        for (source, apps) in wanted {
            let mut roots = tree_roots(&processes, apps);
            roots.truncate(MAX_PROGRAMS);
            let is_wanted = |input: &Input| match input.target {
                Target::Process(pid) => roots.contains(&pid),
                _ => false,
            };
            self.inputs.retain(|i| i.source != source || is_wanted(i));
            for pid in roots {
                let target = Target::Process(pid);
                if !self.inputs.iter().any(|i| i.source == source && i.target == target) {
                    self.inputs.push(Input::new(source, target));
                }
            }
        }
    }

    /// The default device can change, and a chosen microphone can come back. The old device does not say so: it keeps
    /// working, often in silence.
    fn follow_devices(&mut self) {
        for input in &mut self.inputs {
            let State::Open(stream) = &input.state else {
                continue;
            };
            let right = match &input.target {
                Target::System => stream::system_id(&self.devices),
                Target::Microphone(id) => stream::microphone_id(&self.devices, id.as_deref()),
                Target::Process(_) => continue,
            };
            if right.is_ok_and(|id| Some(id) != stream.device) {
                input.state = State::Closed { retry_at: 0 };
            }
        }
    }
}

fn send(sink: &dyn PacketSink, track: TrackId, time: Ticks, data: &[u8]) {
    sink.push(Packet {
        track,
        kind: PacketKind::Audio,
        pts: time,
        dts: time,
        duration: PACKET_TICKS,
        data: data.into(),
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    System,
    Process(u32),
    Microphone(Option<String>),
}

enum State {
    Closed { retry_at: Ticks },
    Opening(mpsc::Receiver<windows::core::Result<Box<Stream>>>),
    Open(Box<Stream>),
}

/// Something to listen to, open or not.
struct Input {
    source: Source,
    target: Target,
    state: State,
    failures: u32,
    /// For the sound of a whole output, once it is open.
    correction: Option<VolumeCorrection>,
}

impl Input {
    fn new(source: Source, target: Target) -> Self {
        Self { source, target, state: State::Closed { retry_at: 0 }, failures: 0, correction: None }
    }

    /// Takes the next step towards being open. Never waits.
    fn open(&mut self, events: &dyn EngineEvents) {
        let time = now();
        let result = match &self.state {
            State::Open(_) => return,
            State::Closed { retry_at } if time < *retry_at => return,
            State::Closed { .. } => {
                self.state = State::Opening(open_apart(self.target.clone()));
                return;
            }
            State::Opening(answer) => match answer.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(windows::core::Error::new(E_FAIL, "the device could not be opened"))
                }
                Ok(result) => result,
            },
        };
        match result {
            Ok(stream) => {
                self.failures = 0;
                self.state = State::Open(stream);
            }
            Err(e) => self.failed(time, &e, events),
        }
    }

    fn failed(&mut self, time: Ticks, error: &windows::core::Error, events: &dyn EngineEvents) {
        self.failures += 1;
        let wait = (TICKS_PER_SEC << self.failures.min(8)).min(LONGEST_RETRY);
        self.state = State::Closed { retry_at: time + wait };
        let mut reason = match self.source {
            Source::System => format!("no sound from the PC: {error}"),
            Source::Game if self.target == Target::System => {
                format!("no sound for the game track: {error}")
            }
            Source::Game => format!("no sound from the game alone: {error}"),
            Source::Voice => format!("no sound from the voice program: {error}"),
            Source::Music => format!("no sound from the music program: {error}"),
            Source::Microphone => format!("no sound from the microphone: {error}"),
        };
        if self.source == Source::Game && self.target != Target::System {
            // Windows 10 before version 2004 cannot separate programs. All the sound is better than none.
            self.target = Target::System;
            self.state = State::Closed { retry_at: 0 };
            self.failures = 0;
            reason.push_str(". The game track has all the sound of the PC instead");
        } else if self.failures > 1 {
            return;
        }
        events.emit(Event::DeviceLost { module: "audio", reason });
    }

    fn read(&mut self, clock: &Clock, gain: f32, lowered: &Mutex<Vec<String>>) {
        let State::Open(stream) = &mut self.state else {
            self.correction = None;
            return;
        };
        if stream.read(clock, gain).is_err() {
            self.state = State::Closed { retry_at: 0 };
            return;
        }
        if let Some(volume) = stream.volume() {
            let correction = self.correction.get_or_insert_with(|| {
                let known = lowered.lock().unwrap_or_else(|e| e.into_inner());
                VolumeCorrection::new(stream.device.as_ref().is_some_and(|d| known.contains(d)))
            });
            correction.note(clock.frame_at(now()) as i64, volume);
        }
    }

    fn block(&self, start: i64) -> Option<Vec<Frame>> {
        let State::Open(stream) = &self.state else { return None };
        let mut sound = vec![[0.0; 2]; BLOCK];
        stream.timeline.add_to(start, &mut sound);
        Some(sound)
    }
}

/// Opens a device on a thread of its own, which then ends. Some devices, such as Bluetooth headsets, take seconds, and
/// the sound of the others would be lost in the meantime.
fn open_apart(target: Target) -> mpsc::Receiver<windows::core::Result<Box<Stream>>> {
    let (answer, answered) = mpsc::sync_channel(1);
    let open = move || {
        let _com = Com::start();
        let result = match target {
            Target::Process(pid) => stream::enumerator().and_then(|d| Stream::process(&d, pid)),
            Target::System => stream::enumerator().and_then(|d| Stream::system(&d)),
            Target::Microphone(name) => stream::enumerator().and_then(|d| Stream::microphone(&d, name.as_deref())),
        };
        // If the session has ended in the meantime, this gives the stream back and it closes here.
        let _ = answer.send(result.map(Box::new));
    };
    // If the thread does not start, `answer` is dropped and the receiver notices.
    let _ = std::thread::Builder::new().name("audio-open".into()).spawn(open);
    answered
}

struct Com(bool);

impl Com {
    fn start() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Wraps the function that creates a clip's file, so that uncompressed sound is compressed on its way there. Sound that
/// is already compressed passes unchanged.
pub fn clip_writer(
    info: &StreamInfo,
    kbps: u32,
    file: impl FnOnce(&StreamInfo) -> Result<Box<dyn ClipWriter>>,
) -> Result<Box<dyn ClipWriter>> {
    let tracks = writer::uncompressed(info);
    let file = file(&writer::compressed(info))?;
    if tracks.is_empty() {
        return Ok(file);
    }
    let (kbps, windows) = (supported_kbps(kbps), (MediaFoundation::start()?, Mta::keep()?));
    let new_encoder = move || {
        let _in_use = &windows;
        Encoder::new(kbps)
    };
    Ok(Box::new(CompressingWriter::new(file, &tracks, PACKET_TICKS, new_encoder)))
}

/// Keeps COM's multithreaded apartment alive. Unlike [`Com`], it belongs to no thread: a file can be created on one
/// thread and written on another.
struct Mta(CO_MTA_USAGE_COOKIE);

impl Mta {
    fn keep() -> Result<Self> {
        unsafe { CoIncrementMTAUsage() }.map(Self).map_err(|e| Error::Other(format!("COM: {e}")))
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        unsafe {
            let _ = CoDecrementMTAUsage(self.0);
        }
    }
}

// SAFETY: the cookie is only a number for Windows, which any thread may give back.
unsafe impl Send for Mta {}

struct MediaFoundation;

impl MediaFoundation {
    fn start() -> Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }
            .map(|()| Self)
            .map_err(|e| Error::Unsupported(format!("Media Foundation is missing: {e}")))
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// The common clock: QueryPerformanceCounter in units of 100 ns.
fn now() -> Ticks {
    static FREQUENCY: OnceLock<i64> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut f = 0;
        // Cannot fail since Windows XP.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1)
    });
    let mut count = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut count) };
    (count as i128 * TICKS_PER_SEC as i128 / frequency as i128) as Ticks
}

/// Names and parents only: no process is opened.
fn processes() -> Vec<Process> {
    let mut found = Vec::new();
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut entry);
        while more.is_ok() {
            let name = &entry.szExeFile;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            found.push(Process {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                exe: String::from_utf16_lossy(&name[..len]),
            });
            more = Process32NextW(list, &mut entry);
        }
        let _ = CloseHandle(list);
    }
    found
}

/// A microphone to offer in the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Microphone {
    /// Goes in `AudioConfig::microphone`.
    pub id: String,
    pub name: String,
}

pub fn microphones() -> Result<Vec<Microphone>> {
    let _com = Com::start();
    stream::enumerator()
        .and_then(|devices| stream::microphones(&devices))
        .map(|all| all.into_iter().map(|(id, name)| Microphone { id, name }).collect())
        .map_err(|e| Error::Other(format!("cannot list the microphones: {e}")))
}

/// Pid of a running program, for the test program.
#[doc(hidden)]
pub fn program_pid(name: &str) -> Option<u32> {
    tree_roots(&processes(), &[name.to_owned()]).first().copied()
}

/// The AudioSpecificConfig, and each packet with its time.
#[doc(hidden)]
pub type Compressed = (Vec<u8>, Vec<(Ticks, Vec<u8>)>);

/// One second of silence with a single click at frame 24,000, compressed. Shows how much the encoder delays the
/// sound. For the test program.
#[doc(hidden)]
pub fn encoder_check() -> Result<Compressed> {
    const CLICK: usize = 24_000;
    let _com = Com::start();
    let _mf = MediaFoundation::start()?;
    let mut encoder = Encoder::new(160)?;
    let header = encoder.header().to_vec();
    let clock = Clock::new(0);
    let mut packets = Vec::new();
    let mut keep = |time, data: &[u8]| packets.push((time, data.to_vec()));
    for block in 0..SAMPLE_RATE as usize / BLOCK {
        let start = block * BLOCK;
        let mut pcm = vec![0; BLOCK * 4];
        if (start..start + BLOCK).contains(&CLICK) {
            let at = (CLICK - start) * 4;
            pcm[at..at + 4].copy_from_slice(&[0, 0x70, 0, 0x70]);
        }
        encoder.encode(&pcm, clock.time_of(start as i64), &mut keep)?;
    }
    encoder.finish(&mut keep)?;
    Ok((header, packets))
}

/// Compresses blocks of sound with one encoder that stays on, as when recording without a replay on disk. For the tests.
#[doc(hidden)]
pub fn compress_live(kbps: u32, blocks: impl Iterator<Item = (Ticks, Vec<u8>)>) -> Result<Vec<(Ticks, Vec<u8>)>> {
    let _com = Com::start();
    let _mf = MediaFoundation::start()?;
    let mut encoder = Encoder::new(kbps)?;
    let mut packets = Vec::new();
    let mut keep = |time, data: &[u8]| packets.push((time, data.to_vec()));
    for (time, pcm) in blocks {
        encoder.encode(&pcm, time, &mut keep)?;
    }
    encoder.finish(&mut keep)?;
    Ok(packets)
}

/// Switches the pieces of this module on one at a time and calls `step` after each, for the program that measures
/// memory. The devices are opened only if `devices` is true, and what they hear is thrown away at once.
#[doc(hidden)]
pub fn memory_steps(devices: bool, step: &mut dyn FnMut(&str)) -> Result<()> {
    step("start");
    let com = Com::start();
    step("COM");
    let mf = MediaFoundation::start()?;
    step("Media Foundation");
    let mut encoders = Vec::new();
    for name in ["encoder 1", "encoder 2", "encoder 3", "encoder 4"] {
        let mut encoder = Encoder::new(160)?;
        for block in 0..200_i64 {
            // A tone, so that the encoder does its real work.
            let pcm: Vec<u8> = (0..BLOCK)
                .map(|i| ((block as usize * BLOCK + i) as f32 * 0.06).sin() * 8000.0)
                .flat_map(|s| [s as i16; 2])
                .flat_map(i16::to_le_bytes)
                .collect();
            encoder.encode(&pcm, block * PACKET_TICKS, &mut |_, _| {})?;
        }
        encoders.push(encoder);
        step(name);
    }
    if devices {
        let mut open = Vec::new();
        for (name, target) in [
            ("PC sound", Target::System),
            ("one program", Target::Process(std::process::id())),
            ("microphone", Target::Microphone(None)),
        ] {
            let stream = open_apart(target).recv().ok().and_then(|r| r.ok());
            let opened = stream.is_some();
            open.extend(stream);
            let mut clock = Clock::new(now());
            for _ in 0..50 {
                std::thread::park_timeout(WAKE_EVERY);
                for stream in &mut open {
                    let _ = stream.read(&clock, 0.0);
                }
                while clock.take_block(now(), LATENCY).is_some() {}
            }
            step(&if opened { name.to_owned() } else { format!("{name}: NOT OPENED") });
        }
        drop(open);
        step("devices closed");
    }
    encoders.clear();
    step("encoders closed");
    drop(mf);
    drop(com);
    step("all closed");
    Ok(())
}
