//! Reads one Windows audio stream: an output device, a microphone or a process tree.
//!
//! Adapted from Rewind (https://github.com/BioBuch/Rewind), src/audio.rs, GPL-3.0-only.

use std::sync::mpsc::{sync_channel, SyncSender};
use std::time::Duration;

use clip_core::{Ticks, TICKS_PER_SEC};
use windows::core::{implement, Error, Interface, Result, GUID, HRESULT, PCWSTR, PROPVARIANT, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, AudioSessionStateActive,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IAgileObject, IAgileObject_Impl, CLSCTX_ALL, STGM_READ,
};
use windows::Win32::System::Threading::CreateEventW;

use super::now;
use crate::drift::Wait;
use crate::mixer::Clock;
use crate::speakers::{to_stereo, Speakers};
use crate::timeline::{Frame, Timeline, Timing, SAMPLE_RATE};
use crate::voices::Sound;
use crate::volume::Volume;

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// What Windows keeps for us if the thread is late: 200 ms.
const BUFFER_TICKS: Ticks = 2_000_000;
/// A device timestamp further from the present than this is wrong.
const PLAUSIBLE_TICKS: Ticks = 10_000_000;
const MONO: Speakers = Speakers { channels: 1, mask: 0x4 };
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);

/// Windows converts every device to this format. The number of channels should be the device's own: see [`Speakers`].
fn format(speakers: Speakers) -> WAVEFORMATEXTENSIBLE {
    let Speakers { channels, mask } = speakers;
    let plain = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: channels,
        nSamplesPerSec: SAMPLE_RATE as u32,
        nAvgBytesPerSec: SAMPLE_RATE as u32 * channels as u32 * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    if channels <= 2 {
        // With `cbSize` zero, Windows reads only this first part.
        return WAVEFORMATEXTENSIBLE { Format: plain, ..Default::default() };
    }
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
            ..plain
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: mask,
        SubFormat: SUBTYPE_IEEE_FLOAT,
    }
}

pub struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// Share of each channel that goes left and right.
    weights: Vec<Frame>,
    microphone: bool,
    pub timeline: Timeline,
    /// Between the times that Windows gives and the arrival.
    pub wait: Wait,
    /// `None` for a process.
    pub device: Option<String>,
    late: i64,
    /// Only for an output.
    volume: Option<IAudioEndpointVolume>,
    _event: Option<Event>,
}

// SAFETY: every thread that touches a stream is in the multithreaded apartment, where COM objects belong to no thread
// in particular. The other fields are plain data and an event handle.
unsafe impl Send for Stream {}

impl Stream {
    pub fn system(devices: &IMMDeviceEnumerator) -> Result<Self> {
        unsafe {
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let mut stream = Self::played_by(&device)?;
            stream.volume = device.Activate(CLSCTX_ALL, None).ok();
            Ok(stream)
        }
    }

    /// What the output with this id plays, without its volume.
    pub fn output(devices: &IMMDeviceEnumerator, id: &str) -> Result<Self> {
        let id: Vec<u16> = id.encode_utf16().chain([0]).collect();
        unsafe { Self::played_by(&devices.GetDevice(PCWSTR(id.as_ptr()))?) }
    }

    unsafe fn played_by(device: &IMMDevice) -> Result<Self> {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let own = own_speakers(&client).unwrap_or(Speakers::STEREO);
        let (client, speakers) =
            initialize_wide(client, own, AUDCLNT_STREAMFLAGS_LOOPBACK, || device.Activate(CLSCTX_ALL, None))?;
        Self::start(client, speakers, false, Some(device_id(device)?), None)
    }

    /// See [`microphone_device`] for `wanted`.
    pub fn microphone(devices: &IMMDeviceEnumerator, wanted: Option<&str>) -> Result<Self> {
        unsafe {
            let device = microphone_device(devices, wanted)?;
            // A microphone with one channel is asked for one, so nothing depends on how Windows would double it.
            let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let one = own_speakers(&client).is_some_and(|s| s.channels == 1);
            let mut speakers = if one { MONO } else { Speakers::STEREO };
            if initialize(&client, 0, speakers).is_err() {
                speakers = if one { Speakers::STEREO } else { MONO };
                client = device.Activate(CLSCTX_ALL, None)?;
                initialize(&client, 0, speakers)?;
            }
            Self::start(client, speakers, true, Some(device_id(&device)?), None)
        }
    }

    /// The process and all of its children, or everything except them, on every output. Needs Windows 10 version 2004 or later.
    pub fn process(devices: &IMMDeviceEnumerator, pid: u32, except: bool) -> Result<Self> {
        unsafe {
            // A program can play on any output, not only the default one, and this kind of stream does not say which.
            let own = widest_speakers(devices).unwrap_or(Speakers::STEREO);
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            let (client, speakers) =
                initialize_wide(activate_process(pid, except)?, own, flags, || activate_process(pid, except))?;
            // Windows requires the event for this kind of stream, but the thread has its own rhythm.
            let event = Event(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(event.0)?;
            Self::start(client, speakers, false, None, Some(event))
        }
    }

    unsafe fn start(
        client: IAudioClient,
        speakers: Speakers,
        microphone: bool,
        device: Option<String>,
        event: Option<Event>,
    ) -> Result<Self> {
        let capture = client.GetService()?;
        client.Start()?;
        Ok(Self {
            client,
            capture,
            weights: speakers.weights(),
            microphone,
            timeline: Timeline::new(),
            wait: Wait::default(),
            device,
            late: 0,
            volume: None,
            _event: event,
        })
    }

    /// The Windows volume of the output at this moment.
    pub fn volume(&self) -> Option<Volume> {
        let volume = self.volume.as_ref()?;
        unsafe {
            let decibels = volume.GetMasterVolumeLevel().ok()?;
            Some(Volume { level: 10.0_f32.powf(decibels / 20.0), muted: volume.GetMute().ok()?.as_bool() })
        }
    }

    /// Moves everything Windows has ready onto the timeline. An error means that the device is gone.
    /// `late` is how many frames this sound comes after its real time.
    pub fn read(&mut self, clock: &Clock, gain: f32, late: i64) -> Result<()> {
        self.timeline.move_earlier(late - std::mem::replace(&mut self.late, late));
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                let mut time = 0;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut time))?;
                if frames == 0 {
                    break;
                }
                let has = |flag: i32| flags & flag as u32 != 0;
                let time = time as Ticks;
                let now = now();
                let timing = if !has(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0) && (now - time).abs() < PLAUSIBLE_TICKS {
                    self.wait.see(time + Ticks::from(frames) * TICKS_PER_SEC / SAMPLE_RATE, now);
                    Timing::Device {
                        frame: clock.frame_at(time) - late as f64,
                        after_loss: has(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0),
                    }
                } else {
                    Timing::Arrival { frame: clock.frame_at(now) - frames as f64 - late as f64 }
                };
                let start = clock.next();
                if has(AUDCLNT_BUFFERFLAGS_SILENT.0) || data.is_null() {
                    let silence = std::iter::repeat_n([0.0; 2], frames as usize);
                    self.timeline.write(timing, silence, gain, start);
                } else {
                    let size = self.weights.len() * 4;
                    let bytes = std::slice::from_raw_parts(data, frames as usize * size);
                    let input = || bytes.chunks_exact(size).map(|f| to_stereo(f, &self.weights));
                    // Many microphones are plugged into one side of a stereo input: use that side for both.
                    let silent = |side: usize| self.microphone && input().all(|f| f[side] == 0.0);
                    if silent(1) {
                        self.timeline.write(timing, input().map(|f| [f[0]; 2]), gain, start);
                    } else if silent(0) {
                        self.timeline.write(timing, input().map(|f| [f[1]; 2]), gain, start);
                    } else {
                        self.timeline.write(timing, input(), gain, start);
                    }
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

unsafe fn initialize(client: &IAudioClient, flags: u32, speakers: Speakers) -> Result<()> {
    let format = format(speakers);
    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        BUFFER_TICKS,
        0,
        (&raw const format).cast(),
        None,
    )
}

/// Asks for all the channels, or for stereo if Windows refuses: quiet sound is better than none. A client that has
/// refused once cannot be used again, so `another` makes a new one.
unsafe fn initialize_wide(
    client: IAudioClient,
    own: Speakers,
    flags: u32,
    another: impl FnOnce() -> Result<IAudioClient>,
) -> Result<(IAudioClient, Speakers)> {
    if own.channels > 2 {
        if initialize(&client, flags, own).is_ok() {
            return Ok((client, own));
        }
        let client = another()?;
        initialize(&client, flags, Speakers::STEREO)?;
        return Ok((client, Speakers::STEREO));
    }
    initialize(&client, flags, Speakers::STEREO)?;
    Ok((client, Speakers::STEREO))
}

unsafe fn own_speakers(client: &IAudioClient) -> Option<Speakers> {
    let format = client.GetMixFormat().ok()?;
    let plain = *format;
    let mask = if plain.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
        (*format.cast::<WAVEFORMATEXTENSIBLE>()).dwChannelMask
    } else {
        0
    };
    CoTaskMemFree(Some(format.cast()));
    Some(Speakers { channels: plain.nChannels, mask })
}

/// The output device with the most channels.
unsafe fn widest_speakers(devices: &IMMDeviceEnumerator) -> Option<Speakers> {
    let all = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()?;
    (0..all.GetCount().ok()?)
        .filter_map(|i| own_speakers(&all.Item(i).ok()?.Activate(CLSCTX_ALL, None).ok()?))
        .max_by_key(|s| s.channels)
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// Every process that is playing now, and where.
pub fn sounds(devices: &IMMDeviceEnumerator) -> Result<Vec<Sound>> {
    let mut found = Vec::new();
    unsafe {
        let default = system_id(devices)?;
        let all = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let device = all.Item(i)?;
            let output = device_id(&device)?;
            let sessions = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?.GetSessionEnumerator()?;
            for s in 0..sessions.GetCount()? {
                let session = sessions.GetSession(s)?.cast::<IAudioSessionControl2>()?;
                if session.GetState()? == AudioSessionStateActive && session.IsSystemSoundsSession() != S_OK {
                    found.push(Sound {
                        on_default: output == default,
                        pid: session.GetProcessId()?,
                        output: output.clone(),
                    });
                }
            }
        }
    }
    Ok(found)
}

/// Id of the device that `Stream::system` would open now.
pub fn system_id(devices: &IMMDeviceEnumerator) -> Result<String> {
    unsafe { device_id(&devices.GetDefaultAudioEndpoint(eRender, eConsole)?) }
}

/// Id of the device that `Stream::microphone` would open now.
pub fn microphone_id(devices: &IMMDeviceEnumerator, wanted: Option<&str>) -> Result<String> {
    unsafe { device_id(&microphone_device(devices, wanted)?) }
}

/// The microphone with this id, or the default one if it is not connected or `wanted` is `None`.
unsafe fn microphone_device(devices: &IMMDeviceEnumerator, wanted: Option<&str>) -> Result<IMMDevice> {
    if let Some(wanted) = wanted {
        let id: Vec<u16> = wanted.encode_utf16().chain([0]).collect();
        if let Ok(device) = devices.GetDevice(PCWSTR(id.as_ptr())) {
            // Windows also finds devices that are unplugged or disabled.
            if device.GetState()? == DEVICE_STATE_ACTIVE {
                return Ok(device);
            }
        }
    }
    devices.GetDefaultAudioEndpoint(eCapture, eConsole)
}

/// Id and name of every microphone that is plugged in and enabled.
pub fn microphones(devices: &IMMDeviceEnumerator) -> Result<Vec<(String, String)>> {
    unsafe {
        let all = devices.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut found = Vec::new();
        for i in 0..all.GetCount()? {
            let device = all.Item(i)?;
            found.push((device_id(&device)?, device_name(&device)?));
        }
        Ok(found)
    }
}

unsafe fn device_id(device: &IMMDevice) -> Result<String> {
    let id: PWSTR = device.GetId()?;
    let text = id.to_string();
    CoTaskMemFree(Some(id.0.cast()));
    Ok(text?)
}

unsafe fn device_name(device: &IMMDevice) -> Result<String> {
    let name = device.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?;
    Ok(name.to_string())
}

fn activate_process(pid: u32, except: bool) -> Result<IAudioClient> {
    let (answer, answered) = sync_channel(1);
    let request = Box::new(Request::new(pid, except));
    let parameters: *const PROPVARIANT = (&raw const request.variant).cast();
    let handler: IActivateAudioInterfaceCompletionHandler = Handler { answer, _request: request }.into();
    let _operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(parameters),
            &handler,
        )?
    };
    answered.recv_timeout(ACTIVATION_TIMEOUT).unwrap_or_else(|_| Err(Error::new(E_FAIL, "Windows did not answer")))
}

/// The parameters, in memory that lives as long as the handler, so as long as Windows can read them.
struct Request {
    variant: BlobVariant,
    _parameters: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
}

/// A PROPVARIANT that holds a blob. The one in the `windows` crate cannot be built with a blob inside.
#[repr(C)]
struct BlobVariant {
    kind: u16,
    reserved: [u16; 3],
    len: u32,
    data: *const AUDIOCLIENT_ACTIVATION_PARAMS,
}

impl Request {
    fn new(pid: u32, except: bool) -> Self {
        const VT_BLOB: u16 = 65;
        let parameters = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if except {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        });
        Self {
            variant: BlobVariant {
                kind: VT_BLOB,
                reserved: [0; 3],
                len: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                data: &*parameters,
            },
            _parameters: parameters,
        }
    }
}

const _: () = assert!(size_of::<BlobVariant>() == size_of::<PROPVARIANT>());

/// `IAgileObject` lets Windows call it from any thread.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Handler {
    answer: SyncSender<Result<IAudioClient>>,
    _request: Box<Request>,
}

impl IAgileObject_Impl for Handler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Handler_Impl {
    fn ActivateCompleted(&self, operation: Option<&IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let client = || {
            let operation = operation.ok_or(E_FAIL)?;
            let (mut result, mut object) = (HRESULT(0), None);
            unsafe { operation.GetActivateResult(&mut result, &mut object)? };
            result.ok()?;
            object.ok_or(E_FAIL)?.cast()
        };
        let _ = self.answer.try_send(client());
        Ok(())
    }
}
