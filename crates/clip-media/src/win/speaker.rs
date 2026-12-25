//! Plays sound on the default device, and tells the time from it.

use std::time::Instant;

use clip_core::{Ticks, TICKS_PER_SEC};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioClock, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use super::audio::Stereo;
use super::WinResult;

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// Sound ready in advance.
const BUFFER: Ticks = TICKS_PER_SEC / 5;

pub struct Speaker {
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    frequency: u64,
    capacity: u32,
}

impl Speaker {
    pub fn open(rate: u32) -> WinResult<Self> {
        // SAFETY: plain calls on live objects.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IAudioClient =
                devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: 2,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, convert, BUFFER, 0, &format, None)?;
            let clock: IAudioClock = client.GetService()?;
            Ok(Self {
                render: client.GetService()?,
                frequency: clock.GetFrequency()?.max(1),
                capacity: client.GetBufferSize()?,
                clock,
                client,
            })
        }
    }

    /// Samples that can be written now.
    fn room(&self) -> WinResult<u32> {
        // SAFETY: plain query on a live object.
        Ok(self.capacity.saturating_sub(unsafe { self.client.GetCurrentPadding()? }))
    }

    fn write(&self, sound: &[Stereo]) -> WinResult<()> {
        // SAFETY: Windows gives room for exactly this many samples of two 32-bit values.
        unsafe {
            let to = self.render.GetBuffer(sound.len() as u32)?;
            std::ptr::copy_nonoverlapping(sound.as_ptr().cast::<u8>(), to, std::mem::size_of_val(sound));
            self.render.ReleaseBuffer(sound.len() as u32, 0)
        }
    }

    fn played(&self) -> WinResult<Ticks> {
        let mut position = 0;
        // SAFETY: writes to a local variable.
        unsafe { self.clock.GetPosition(&mut position, None)? };
        Ok((u128::from(position) * TICKS_PER_SEC as u128 / u128::from(self.frequency)) as Ticks)
    }

    fn clear(&self) -> WinResult<()> {
        // SAFETY: plain calls on a live object.
        unsafe {
            self.client.Stop()?;
            self.client.Reset()
        }
    }
}

/// The time of the playback. It follows the sound; without a sound device it follows the clock of the PC.
pub struct Clock {
    speaker: Option<Speaker>,
    /// Time in the clip when the sound device was at zero.
    base: Ticks,
    since: Option<Instant>,
}

impl Clock {
    pub fn new(speaker: Option<Speaker>) -> Self {
        Self { speaker, base: 0, since: None }
    }

    /// The device failed, for example because the headphones were unplugged. Playback goes on without sound.
    fn lose_speaker(&mut self, now: Ticks) {
        self.speaker = None;
        self.base = now;
        self.since = self.since.map(|_| Instant::now());
    }

    pub fn has_sound(&self) -> bool {
        self.speaker.is_some()
    }

    pub fn now(&self) -> Ticks {
        let Some(since) = self.since else { return self.base };
        let clock = || (since.elapsed().as_nanos() / 100) as Ticks;
        self.base + self.speaker.as_ref().and_then(|s| s.played().ok()).unwrap_or_else(clock)
    }

    /// Stops and forgets the sound that was ready. The time stays at `at`.
    pub fn set(&mut self, at: Ticks) {
        if self.speaker.as_ref().is_some_and(|s| s.clear().is_err()) {
            self.lose_speaker(at);
        }
        self.base = at;
        self.since = None;
    }

    /// Call it after the first sound has been written.
    pub fn start(&mut self) {
        self.since = Some(Instant::now());
        // SAFETY: plain call on a live object.
        if self.speaker.as_ref().is_some_and(|s| unsafe { s.client.Start() }.is_err()) {
            self.lose_speaker(self.base);
        }
    }

    /// Asks `fill` for as much sound as fits.
    pub fn play(&mut self, fill: impl FnOnce(&mut [Stereo])) {
        let Some(speaker) = &self.speaker else { return };
        let written = speaker.room().and_then(|room| {
            // Not for a few samples at a time.
            if room < speaker.capacity / 8 {
                return Ok(());
            }
            let mut sound = vec![[0.0; 2]; room as usize];
            fill(&mut sound);
            speaker.write(&sound)
        });
        if written.is_err() {
            self.lose_speaker(self.now());
        }
    }
}
