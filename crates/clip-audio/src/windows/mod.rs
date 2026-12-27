//! The audio thread.

mod aac;
mod stream;

use std::collections::HashMap;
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
use crate::drift::VoiceDelay;
use crate::mixer::{sources_of, supported_kbps, Clock, Limiter, Source, BLOCK, LATENCY};
use crate::processes::{tree_roots, Process};
use crate::timeline::{Frame, SAMPLE_RATE};
use crate::voices::{self, Playing, Recipe, Rest};
use crate::volume::{self, Known, Ramp, VolumeCorrection};
use crate::writer::{self, CompressingWriter};

/// Must stay well below the 200 ms that Windows buffers.
const WAKE_EVERY: Duration = Duration::from_millis(20);
/// If a new capture did not help, another one soon would not either.
const RENEW_EVERY: Ticks = 600 * TICKS_PER_SEC;
/// What a sound needs to reach us beyond its delay: 40 ms.
const MARGIN: i64 = SAMPLE_RATE * 40 / 1000;
/// How often to look for new voice and music programs, and for a change of device.
const LOOK_EVERY: Ticks = 2 * TICKS_PER_SEC;
const LONGEST_RETRY: Ticks = 30 * TICKS_PER_SEC;
/// Each program costs a stream, so a name that matches many programs cannot use up the PC.
const MAX_PROGRAMS: usize = 6;

static DESCRIPTION: Mutex<String> = Mutex::new(String::new());

/// What the last session found out about the volume and the delays, for the log.
pub fn diagnostics() -> String {
    DESCRIPTION.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The audio module, ready to start.
pub fn capture() -> Box<dyn AudioCapture> {
    Box::new(Capture::default())
}

/// What was found out about each output since the program started, by its id.
type Outputs = Mutex<HashMap<String, Known>>;

#[derive(Default)]
struct Capture {
    muted: Arc<AtomicBool>,
    outputs: Arc<Outputs>,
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
            outputs: self.outputs.clone(),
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
    outputs: Arc<Outputs>,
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
    voices: Voices,
    /// Frames by which Windows gives the sound of single programs after that of the output.
    late: i64,
    /// Blocks sent before all the sound of the game had arrived.
    short: u32,
    /// The programs are not captured anew before this moment.
    renew_at: Ticks,
    /// How many times the game was captured anew.
    renewed: u32,
}

struct Look {
    processes: Vec<Process>,
    playing: Playing,
    /// The id of the output where the chat program plays.
    voice_output: Option<String>,
}

/// The chat programs, for the mix.
struct Voices {
    recipe: Recipe,
    /// Never forgotten during a session, so the source of the mix does not go back and forth.
    can_exclude: bool,
    others_elsewhere: bool,
    looking: Option<mpsc::Receiver<Look>>,
    /// The next recipe, and the sound it needs instead of the present one, which goes on until that is open.
    next: Option<(Recipe, Target)>,
    /// The id of the output where the voices play. The last one stays when they are quiet.
    output: Option<String>,
    /// Their own delay, found by comparing them with that output. Their volume is not looked at.
    delay: VoiceDelay,
    /// How loud the output, the game in its place and the voices were in the last block.
    gains: [f32; 3],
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
        if let Some(pid) = config.game_pid.filter(|_| uses(Source::Game) || uses(Source::System)) {
            inputs.push(Input::new(Source::Game, Target::Process(pid)));
        }
        if uses(Source::Microphone) && config.microphone_volume > 0 {
            let target = Target::Microphone(config.microphone.clone());
            inputs.push(Input::new(Source::Microphone, target));
        }
        let devices =
            stream::enumerator().map_err(|e| Error::Unsupported(format!("Windows audio is not available: {e}")))?;
        let voices = Voices {
            recipe: Recipe { rest: Rest::Output, add_voices: false },
            can_exclude: true,
            others_elsewhere: false,
            looking: None,
            next: None,
            output: None,
            delay: VoiceDelay::new(0),
            gains: [1.0, 0.0, 0.0],
        };
        Ok(Self {
            devices,
            clock: Clock::new(now()),
            kbps,
            header,
            tracks,
            inputs,
            look_at: 0,
            voices,
            late: 0,
            short: 0,
            renew_at: 0,
            renewed: 0,
            setup,
        })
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
        let voice_volume = self.setup.config.voice_volume as f32 / 100.0;
        let (mut mix, mut pcm) = (Vec::new(), Vec::new());
        loop {
            let stopping = self.setup.stop.load(Ordering::Relaxed);
            let time = now();
            if time >= self.look_at {
                self.look_at = time + LOOK_EVERY;
                self.look_for_programs();
                self.follow_devices();
                self.describe();
            }
            self.follow_programs();
            let muted = self.setup.muted.load(Ordering::Relaxed);
            let voices_late = self.voices_late();
            for input in &mut self.inputs {
                input.open(&*self.setup.events);
                let gain = match input.source {
                    Source::Microphone if muted => 0.0,
                    Source::Microphone => microphone_volume,
                    Source::Voice => voice_volume,
                    _ => 1.0,
                };
                let late = match input.source {
                    Source::Voice => voices_late,
                    Source::VoiceOutput => -self.voices.delay.output_slow(),
                    _ => self.late,
                };
                input.read(&self.clock, gain, late, &self.setup.outputs);
            }
            self.change_recipe();
            self.renew_programs(time);
            // Sound that comes later is waited for a little longer. At the end nothing is.
            let latency = if stopping { 0 } else { LATENCY.max(self.late.max(self.voices_late()) + MARGIN) };
            while let Some(start) = self.clock.take_block(now(), latency) {
                self.short += u32::from(!stopping && self.is_short(start));
                self.send_block(start, &mut mix, &mut pcm)?;
            }
            if stopping {
                self.describe();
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
        self.compare_voices(start);
        let mut outputs = Vec::new();
        for input in &mut self.inputs {
            if let (Some(correction), State::Open(stream)) = (&mut input.correction, &input.state) {
                let mut sound = vec![[0.0; 2]; BLOCK];
                stream.timeline.add_to(start, &mut sound);
                let known = correction.known();
                let (gain, game_gain) = correction.block(start, &sound, game.as_deref());
                if let (true, Some(device)) = (known != correction.known(), &stream.device) {
                    let mut outputs = self.setup.outputs.lock().unwrap_or_else(|e| e.into_inner());
                    outputs.insert(device.clone(), correction.known());
                }
                if input.source == Source::System {
                    self.late = correction.known().late.unwrap_or(self.late);
                }
                outputs.push((input.source, sound, gain, game_gain));
            }
        }
        let Recipe { rest, add_voices } = self.voices.recipe;
        let on = |yes: bool| f32::from(u8::from(yes));
        let gains = [on(rest != Rest::Game), on(rest == Rest::Game), on(add_voices)];
        let before = std::mem::replace(&mut self.voices.gains, gains);
        let [rest_ramp, game_ramp, voice_ramp]: [Ramp; 3] = std::array::from_fn(|i| [before[i], gains[i]]);
        for (id, track) in (self.setup.first_track..).zip(&mut self.tracks) {
            let is_mix = track.kind == AudioTrack::Mix;
            mix.clear();
            mix.resize(BLOCK, [0.0; 2]);
            for input in &self.inputs {
                let wanted = track.sources.contains(&input.source) && input.correction.is_none();
                if let (true, State::Open(stream)) = (wanted, &input.state) {
                    let ramp = match input.source {
                        Source::System if is_mix => rest_ramp,
                        Source::Voice if is_mix => voice_ramp,
                        _ => [1.0, 1.0],
                    };
                    if ramp == [1.0, 1.0] {
                        stream.timeline.add_to(start, mix);
                    } else if ramp != [0.0, 0.0] {
                        volume::add(&input.block(start).unwrap_or_default(), ramp, mix);
                    }
                }
            }
            for (_, sound, gain, game_gain) in outputs.iter().filter(|o| track.sources.contains(&o.0)) {
                let scale = |gain: &Ramp| if is_mix { [gain[0] * rest_ramp[0], gain[1] * rest_ramp[1]] } else { *gain };
                volume::add(sound, scale(gain), mix);
                if let Some(game) = &game {
                    volume::add(game, scale(game_gain), mix);
                }
            }
            if let (true, Some(game)) = (is_mix, &game) {
                volume::add(game, game_ramp, mix);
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

    /// Whether the sound of the game has not all arrived for the block at `start`.
    fn is_short(&self, start: i64) -> bool {
        self.inputs.iter().filter(|i| i.source == Source::Game).any(|i| match &i.state {
            State::Open(stream) => stream.timeline.end().is_some_and(|end| end < start + BLOCK as i64),
            _ => false,
        })
    }

    fn describe(&self) {
        let mut text = format!("{} blocks without all the sound of the game", self.short);
        for correction in self.inputs.iter().filter_map(|i| i.correction.as_ref()) {
            text.push_str(&format!("; output: {correction}"));
        }
        for input in &self.inputs {
            if let State::Open(stream) = &input.state {
                let (count, last) = stream.timeline.jumps();
                let last = last * 1000.0 / SAMPLE_RATE as f64;
                let (wait, grown) = (stream.wait.last_ms(), stream.wait.growth() as f64 / 48.0);
                text.push_str(&format!("; {:?} jumped {count} times, last {last:.1} ms", input.source));
                text.push_str(&format!(", arrives {wait:.1} ms after its times, {grown:+.1} since the start"));
            }
        }
        if self.inputs.iter().any(|i| i.source == Source::Voice) {
            text.push_str(&format!(
                "; voices {:.1} ms earlier: {}",
                self.voices_late() as f64 / 48.0,
                self.voices.delay
            ));
        }
        if self.renewed > 0 {
            text.push_str(&format!("; programs captured anew {} times", self.renewed));
        }
        *DESCRIPTION.lock().unwrap_or_else(|e| e.into_inner()) = text;
    }

    fn has(&self, kind: AudioTrack) -> bool {
        self.tracks.iter().any(|t| t.kind == kind)
    }

    /// Voice and music programs can be opened and closed while recording, and move to another output.
    fn look_for_programs(&mut self) {
        let config = &self.setup.config;
        let voices = !config.voice_apps.is_empty() && (self.has(AudioTrack::Mix) || self.has(AudioTrack::Voice));
        let music = !config.music_apps.is_empty() && self.has(AudioTrack::Music);
        if (voices || music) && self.voices.looking.is_none() {
            self.voices.looking = Some(look_apart(config.voice_apps.clone()));
        }
    }

    /// Acts on what the last look has found, once it is there.
    fn follow_programs(&mut self) {
        let Some(answer) = &self.voices.looking else { return };
        let found = answer.try_recv();
        if matches!(found, Err(mpsc::TryRecvError::Empty)) {
            return;
        }
        self.voices.looking = None;
        let Ok(Look { processes, playing, voice_output }) = found else { return };
        let config = &self.setup.config;
        let voices = config.voice_volume > 0 && (self.has(AudioTrack::Mix) || self.has(AudioTrack::Voice));
        for (source, apps, wanted) in [
            (Source::Voice, &config.voice_apps, voices),
            (Source::Music, &config.music_apps, self.has(AudioTrack::Music)),
        ] {
            let mut roots = if wanted { tree_roots(&processes, apps) } else { Vec::new() };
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
        if self.has(AudioTrack::Mix) {
            self.choose_recipe(&tree_roots(&processes, &config.voice_apps), playing);
        }
        self.follow_voice_output(voice_output);
    }

    /// Listens to the output where the voices play, to compare them. Nothing of it is recorded.
    fn follow_voice_output(&mut self, found: Option<String>) {
        // With two chat programs there would be two delays.
        let one_voice = self.inputs.iter().filter(|i| i.source == Source::Voice).count() == 1;
        self.voices.output = found.or(self.voices.output.take()).filter(|_| one_voice);
        let is_mix = |i: &Input| match &i.state {
            State::Open(stream) if i.target == Target::System => stream.device == self.voices.output,
            _ => false,
        };
        // On the default output, the sound of the mix is good for this too.
        let wanted = self.voices.output.clone().filter(|_| !self.inputs.iter().any(is_mix)).map(Target::Output);
        self.inputs.retain(|i| i.source != Source::VoiceOutput || Some(&i.target) == wanted.as_ref());
        if let Some(target) = wanted.filter(|_| !self.inputs.iter().any(|i| i.source == Source::VoiceOutput)) {
            self.voices.delay.output_opened_again();
            self.inputs.push(Input::new(Source::VoiceOutput, target));
        }
    }

    /// Finds the voices' own delay. Until it is known, that of the game is the best guess.
    fn compare_voices(&mut self, start: i64) {
        let is_open = |i: &&Input| matches!(i.state, State::Open(_));
        let mut voices = self.inputs.iter().filter(|i| i.source == Source::Voice);
        let (Some(voice), None) = (voices.next(), voices.next()) else { return };
        if !is_open(&voice) {
            // The next capture has a delay of its own.
            if self.voices.delay.known().is_some() {
                self.voices.delay = VoiceDelay::new(self.late);
            }
            return;
        }
        self.voices.delay.assume(self.late);
        let output = self.inputs.iter().filter(is_open).find(|i| match i.source {
            Source::VoiceOutput => true,
            Source::System => i.target == Target::System && i.device() == self.voices.output.as_deref(),
            _ => false,
        });
        let Some(Input { source, state: State::Open(stream), .. }) = output else { return };
        // The sound of the mix stays where it is: nothing is known to be wrong with its times.
        let growth = if *source == Source::VoiceOutput { stream.wait.growth() } else { 0 };
        if let (Some(voice), Some(output)) = (voice.block(start), output.and_then(|o| o.block(start))) {
            self.voices.delay.compare(start, &output, &voice, growth);
        }
    }

    fn voices_late(&self) -> i64 {
        self.voices.delay.known().unwrap_or(self.late)
    }

    fn choose_recipe(&mut self, roots: &[u32], playing: Playing) {
        let config = &self.setup.config;
        let refused = |i: &Input| matches!(i.target, Target::AllBut(_)) && i.failures > 0;
        self.voices.can_exclude &= !self.inputs.iter().any(refused);
        self.voices.others_elsewhere |= playing.others_elsewhere;
        let playing = Playing { others_elsewhere: self.voices.others_elsewhere, ..playing };
        let can_exclude = self.voices.can_exclude && roots.len() == 1;
        let recipe = match roots {
            [] => Recipe { rest: Rest::Output, add_voices: false },
            _ => voices::recipe(config.voice_volume, playing, can_exclude, config.game_pid.is_some()),
        };
        let target = match (recipe.rest, roots) {
            (Rest::AllButVoices, [pid]) => Target::AllBut(*pid),
            _ => Target::System,
        };
        // Something that was on its way and is no longer needed is not waited for.
        let present = self.inputs.iter().position(|i| i.source == Source::System);
        let mut place = 0;
        self.inputs.retain(|i| {
            place += 1;
            i.source != Source::System || Some(place - 1) == present || i.target == target
        });
        if !self.inputs.iter().any(|i| i.source == Source::System && i.target == target) {
            self.inputs.push(Input::new(Source::System, target.clone()));
        }
        self.voices.next = Some((recipe, target));
    }

    /// The delay of the programs can grow during a session. A new capture starts again from a short one.
    fn renew_programs(&mut self, time: Ticks) {
        let too_late = self.inputs.iter_mut().filter_map(|i| i.correction.as_mut()).any(|c| c.take_too_late());
        let too_late = self.voices.delay.take_too_late() || too_late;
        if too_late && time >= self.renew_at {
            self.renew_at = time + RENEW_EVERY;
            for input in &mut self.inputs {
                let is_program = matches!(input.target, Target::Process(_) | Target::AllBut(_));
                if is_program && matches!(input.state, State::Open(_)) {
                    input.fresh = Some(open_apart(input.target.clone()));
                }
            }
        }
        let (mut game_renewed, mut voice_renewed) = (false, false);
        for input in &mut self.inputs {
            let renewed = input.renew();
            game_renewed |= renewed && input.source == Source::Game;
            voice_renewed |= renewed && input.source == Source::Voice;
        }
        if voice_renewed {
            // Until the new delay is known, that of the game takes its place.
            self.voices.delay.opened_again();
        }
        if game_renewed {
            self.renewed += 1;
            for correction in self.inputs.iter_mut().filter_map(|i| i.correction.as_mut()) {
                correction.opened_again();
            }
        }
    }

    /// Changes over when the new sound is open, so the mix has neither a long hole nor a voice twice.
    fn change_recipe(&mut self) {
        let Some((_, target)) = &self.voices.next else { return };
        let is_open = |i: &Input| matches!(i.state, State::Open(_));
        let system = || self.inputs.iter().filter(|i| i.source == Source::System);
        if system().any(|i| i.target == *target && is_open(i)) || !system().any(is_open) {
            if let Some((recipe, target)) = self.voices.next.take() {
                self.inputs.retain(|i| i.source != Source::System || i.target == target);
                self.voices.recipe = recipe;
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
                Target::Process(_) | Target::AllBut(_) | Target::Output(_) => continue,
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
    /// Everything on every output, without this process and its children.
    AllBut(u32),
    Microphone(Option<String>),
    /// What the output with this id plays.
    Output(String),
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
    /// The same sound captured anew, on its way.
    fresh: Option<mpsc::Receiver<windows::core::Result<Box<Stream>>>>,
    /// For the sound of a whole output, once it is open.
    correction: Option<VolumeCorrection>,
}

impl Input {
    fn new(source: Source, target: Target) -> Self {
        Self { source, target, state: State::Closed { retry_at: 0 }, failures: 0, fresh: None, correction: None }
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

    /// Puts the sound captured anew in place of the old one, once it is there. Until then nothing is lost.
    fn renew(&mut self) -> bool {
        let Some(answer) = &self.fresh else { return false };
        let result = answer.try_recv();
        if matches!(result, Err(mpsc::TryRecvError::Empty)) {
            return false;
        }
        self.fresh = None;
        // If it could not be opened, the old one goes on.
        let (Ok(Ok(mut stream)), State::Open(old)) = (result, &mut self.state) else { return false };
        stream.timeline.continue_from(&mut old.timeline);
        *old = stream;
        true
    }

    fn failed(&mut self, time: Ticks, error: &windows::core::Error, events: &dyn EngineEvents) {
        self.failures += 1;
        let wait = (TICKS_PER_SEC << self.failures.min(8)).min(LONGEST_RETRY);
        self.state = State::Closed { retry_at: time + wait };
        if self.source == Source::VoiceOutput {
            // The voices are recorded all the same.
            return;
        }
        let mut reason = match self.source {
            Source::System => format!("no sound from the PC: {error}"),
            Source::Game if self.target == Target::System => {
                format!("no sound for the game track: {error}")
            }
            Source::Game => format!("no sound from the game alone: {error}"),
            Source::Voice | Source::VoiceOutput => format!("no sound from the voice program: {error}"),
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

    fn read(&mut self, clock: &Clock, gain: f32, late: i64, outputs: &Outputs) {
        let State::Open(stream) = &mut self.state else {
            self.correction = None;
            return;
        };
        let own_late = if !matches!(self.target, Target::System | Target::Microphone(_)) { late } else { 0 };
        if stream.read(clock, gain, own_late).is_err() {
            self.state = State::Closed { retry_at: 0 };
            return;
        }
        if let Some(volume) = stream.volume() {
            let correction = self.correction.get_or_insert_with(|| {
                let outputs = outputs.lock().unwrap_or_else(|e| e.into_inner());
                let known = stream.device.as_ref().and_then(|d| outputs.get(d)).copied();
                VolumeCorrection::new(known.unwrap_or_default(), late)
            });
            correction.note(clock.frame_at(now()) as i64, volume);
        }
    }

    fn device(&self) -> Option<&str> {
        match &self.state {
            State::Open(stream) => stream.device.as_deref(),
            _ => None,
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
            Target::Process(pid) => stream::enumerator().and_then(|d| Stream::process(&d, pid, false)),
            Target::AllBut(pid) => stream::enumerator().and_then(|d| Stream::process(&d, pid, true)),
            Target::System => stream::enumerator().and_then(|d| Stream::system(&d)),
            Target::Output(id) => stream::enumerator().and_then(|d| Stream::output(&d, &id)),
            Target::Microphone(name) => stream::enumerator().and_then(|d| Stream::microphone(&d, name.as_deref())),
        };
        // If the session has ended in the meantime, this gives the stream back and it closes here.
        let _ = answer.send(result.map(Box::new));
    };
    // If the thread does not start, `answer` is dropped and the receiver notices.
    let _ = std::thread::Builder::new().name("audio-open".into()).spawn(open);
    answered
}

/// Finds the running programs, and where they play if a chat program is among them. On a thread of its own, which then
/// ends: Windows can take longer to answer than the audio thread may be away. The next look makes up for a failed one.
fn look_apart(apps: Vec<String>) -> mpsc::Receiver<Look> {
    let (answer, answered) = mpsc::sync_channel(1);
    let look = move || {
        let _com = Com::start();
        let processes = processes();
        let roots = tree_roots(&processes, &apps);
        let (playing, voice_output) = if roots.is_empty() {
            Default::default()
        } else {
            let Ok(sounds) = stream::enumerator().and_then(|d| stream::sounds(&d)) else { return };
            (voices::playing(&processes, &roots, &sounds), voices::output_of(&processes, &roots, &sounds))
        };
        let _ = answer.send(Look { processes, playing, voice_output });
    };
    let _ = std::thread::Builder::new().name("audio-look".into()).spawn(look);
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
                    let _ = stream.read(&clock, 0.0, 0);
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
