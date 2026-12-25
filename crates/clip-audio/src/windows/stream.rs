//! Reads one Windows audio stream: an output device, a microphone or a process tree.
//!
//! Adapted from Rewind (https://github.com/BioBuch/Rewind), src/audio.rs, GPL-3.0-only.

use std::sync::mpsc::{sync_channel, SyncSender};
use std::time::Duration;

use clip_core::Ticks;
use windows::core::{implement, Error, Interface, Result, HRESULT, PCWSTR, PROPVARIANT, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IAgileObject, IAgileObject_Impl, CLSCTX_ALL, STGM_READ,
};
use windows::Win32::System::Threading::CreateEventW;

use super::now;
use crate::mixer::Clock;
use crate::timeline::{Timeline, Timing, SAMPLE_RATE};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// What Windows keeps for us if the thread is late: 200 ms.
const BUFFER_TICKS: Ticks = 2_000_000;
/// A device timestamp further from the present than this is wrong.
const PLAUSIBLE_TICKS: Ticks = 10_000_000;
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);

/// Windows converts every device to this format, including the number of channels.
fn format(channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: channels,
        nSamplesPerSec: SAMPLE_RATE as u32,
        nAvgBytesPerSec: SAMPLE_RATE as u32 * channels as u32 * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

pub struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: usize,
    microphone: bool,
    pub timeline: Timeline,
    /// `None` for a process.
    pub device: Option<String>,
    _event: Option<Event>,
}

// SAFETY: every thread that touches a stream is in the multithreaded apartment, where COM objects belong to no thread
// in particular. The other fields are plain data and an event handle.
unsafe impl Send for Stream {}

impl Stream {
    pub fn system(devices: &IMMDeviceEnumerator) -> Result<Self> {
        unsafe {
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            initialize(&client, AUDCLNT_STREAMFLAGS_LOOPBACK, 2)?;
            Self::start(client, 2, false, Some(device_id(&device)?), None)
        }
    }

    /// See [`microphone_device`] for `wanted`.
    pub fn microphone(devices: &IMMDeviceEnumerator, wanted: Option<&str>) -> Result<Self> {
        unsafe {
            let device = microphone_device(devices, wanted)?;
            // A microphone with one channel is asked for one, so nothing depends on how Windows would double it.
            let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mut channels = if own_channels(&client) == Some(1) { 1 } else { 2 };
            if initialize(&client, 0, channels).is_err() {
                channels = 3 - channels;
                client = device.Activate(CLSCTX_ALL, None)?;
                initialize(&client, 0, channels)?;
            }
            Self::start(client, channels, true, Some(device_id(&device)?), None)
        }
    }

    /// The process and all of its children. Needs Windows 10 version 2004 or later.
    pub fn process(pid: u32) -> Result<Self> {
        unsafe {
            let client = activate_process(pid)?;
            initialize(&client, AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 2)?;
            // Windows requires the event for this kind of stream, but the thread has its own rhythm.
            let event = Event(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(event.0)?;
            Self::start(client, 2, false, None, Some(event))
        }
    }

    unsafe fn start(
        client: IAudioClient,
        channels: u16,
        microphone: bool,
        device: Option<String>,
        event: Option<Event>,
    ) -> Result<Self> {
        let capture = client.GetService()?;
        client.Start()?;
        Ok(Self {
            client,
            capture,
            channels: channels as usize,
            microphone,
            timeline: Timeline::new(),
            device,
            _event: event,
        })
    }

    /// Moves everything Windows has ready onto the timeline. An error means that the device is gone.
    pub fn read(&mut self, clock: &Clock, gain: f32) -> Result<()> {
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
                    Timing::Device {
                        frame: clock.frame_at(time),
                        after_loss: has(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0),
                    }
                } else {
                    Timing::Arrival { frame: clock.frame_at(now) - frames as f64 }
                };
                let start = clock.next();
                if has(AUDCLNT_BUFFERFLAGS_SILENT.0) || data.is_null() {
                    let silence = std::iter::repeat_n([0.0; 2], frames as usize);
                    self.timeline.write(timing, silence, gain, start);
                } else {
                    let bytes = std::slice::from_raw_parts(data, frames as usize * self.channels * 4);
                    let sample = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    if self.channels == 1 {
                        let input = bytes.chunks_exact(4).map(|b| [sample(b); 2]);
                        self.timeline.write(timing, input, gain, start);
                    } else {
                        let input = || bytes.chunks_exact(8).map(|b| [sample(b), sample(&b[4..])]);
                        // Many microphones are plugged into one side of a stereo input: use that side for both.
                        let silent = |side: usize| self.microphone && input().all(|f| f[side] == 0.0);
                        if silent(1) {
                            let left = input().map(|f| [f[0]; 2]);
                            self.timeline.write(timing, left, gain, start);
                        } else if silent(0) {
                            let right = input().map(|f| [f[1]; 2]);
                            self.timeline.write(timing, right, gain, start);
                        } else {
                            self.timeline.write(timing, input(), gain, start);
                        }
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

unsafe fn initialize(client: &IAudioClient, flags: u32, channels: u16) -> Result<()> {
    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        BUFFER_TICKS,
        0,
        &format(channels),
        None,
    )
}

unsafe fn own_channels(client: &IAudioClient) -> Option<u16> {
    let format = client.GetMixFormat().ok()?;
    let channels = (*format).nChannels;
    CoTaskMemFree(Some(format.cast()));
    Some(channels)
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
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

fn activate_process(pid: u32) -> Result<IAudioClient> {
    let (answer, answered) = sync_channel(1);
    let request = Box::new(Request::new(pid));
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
    fn new(pid: u32) -> Self {
        const VT_BLOB: u16 = 65;
        let parameters = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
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
