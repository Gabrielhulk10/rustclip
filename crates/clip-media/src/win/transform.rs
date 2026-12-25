//! A Media Foundation decoder, encoder or scaler that works on the calling thread.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use clip_core::Ticks;
use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};

use super::{filled, WinResult};

pub struct Transform {
    pub mft: IMFTransform,
}

pub enum Output {
    Sample(IMFSample),
    /// Needs more input, or it is over after `drain`.
    Empty,
    /// The format changed: choose the output type again.
    NewFormat,
}

impl Transform {
    pub fn create(class: &GUID) -> WinResult<Self> {
        // SAFETY: plain call. COM is on: see `Session`.
        let mft = unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)? };
        Ok(Self { mft })
    }

    /// The best one of a category that Windows has for these formats.
    pub fn find(category: GUID, kind: GUID, input: Option<GUID>, output: Option<GUID>) -> WinResult<Self> {
        let info = |subtype| MFT_REGISTER_TYPE_INFO { guidMajorType: kind, guidSubtype: subtype };
        let (input, output) = (input.map(info), output.map(info));
        let (mut list, mut count) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0);
        // SAFETY: Windows allocates the list. Each item is moved out once, then the list is freed.
        let found: Vec<IMFActivate> = unsafe {
            MFTEnumEx(
                category,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                input.as_ref().map(|i| i as *const _),
                output.as_ref().map(|o| o as *const _),
                &mut list,
                &mut count,
            )?;
            if list.is_null() {
                Vec::new()
            } else {
                let found = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
                CoTaskMemFree(Some(list.cast()));
                found
            }
        };
        let mut result = Err(MF_E_TOPO_CODEC_NOT_FOUND.into());
        for activate in found {
            // SAFETY: plain call on a live object.
            result = unsafe { activate.ActivateObject() }.map(|mft| Self { mft });
            if result.is_ok() {
                break;
            }
        }
        result
    }

    /// Lets it work on the GPU. False if it cannot.
    pub fn use_gpu(&self, gpu: &IMFDXGIDeviceManager) -> bool {
        // SAFETY: the transform keeps its own reference to the manager.
        unsafe {
            let aware = self.mft.GetAttributes().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE));
            aware.is_ok_and(|v| v != 0)
                && self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.as_raw() as usize).is_ok()
        }
    }

    /// Chooses the first output type that `wanted` accepts.
    pub fn choose_output(&self, wanted: impl Fn(&IMFMediaType) -> bool) -> WinResult<IMFMediaType> {
        for i in 0.. {
            // SAFETY: plain calls on live objects. Past the last type it is an error, which ends the loop.
            unsafe {
                let t = self.mft.GetOutputAvailableType(0, i)?;
                if wanted(&t) {
                    self.mft.SetOutputType(0, &t, 0)?;
                    return Ok(t);
                }
            }
        }
        unreachable!("the loop ends with an error")
    }

    /// False if it has to give some output first.
    pub fn push(&self, sample: &IMFSample) -> WinResult<bool> {
        // SAFETY: plain call on live objects.
        match unsafe { self.mft.ProcessInput(0, sample, 0) } {
            Ok(()) => Ok(true),
            Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn pull(&self) -> WinResult<Output> {
        let start = Instant::now();
        loop {
            match self.try_pull() {
                // On the GPU there is a fixed number of frames. One comes back as soon as the encoder is done with it.
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY && start.elapsed() < Duration::from_secs(5) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                other => return other,
            }
        }
    }

    fn try_pull(&self) -> WinResult<Output> {
        // SAFETY: the sample and the events are owned by `output` and released exactly once, below.
        unsafe {
            let info = self.mft.GetOutputStreamInfo(0)?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let sample = if info.dwFlags & provides != 0 {
                None
            } else {
                let sample = MFCreateSample()?;
                let align = info.cbAlignment.max(16) - 1;
                sample.AddBuffer(&MFCreateAlignedMemoryBuffer(info.cbSize.max(1), align)?)?;
                Some(sample)
            };
            let mut output = MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(sample), ..Default::default() };
            let mut status = 0;
            let result = self.mft.ProcessOutput(0, std::slice::from_mut(&mut output), &mut status);
            let sample = ManuallyDrop::take(&mut output.pSample);
            ManuallyDrop::drop(&mut output.pEvents);
            match result {
                Ok(()) => Ok(Output::Sample(filled(sample)?)),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::Empty),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::NewFormat),
                Err(e) => Err(e),
            }
        }
    }

    /// Asks for everything that is still inside.
    pub fn drain(&self) -> WinResult<()> {
        // SAFETY: plain call on a live object.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
    }

    /// Forgets everything that is inside.
    pub fn flush(&self) -> WinResult<()> {
        // SAFETY: plain call on a live object.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) }
    }
}

pub fn sample(parts: &[&[u8]], pts: Ticks, duration: Ticks) -> WinResult<IMFSample> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    // SAFETY: the buffer is locked while it is filled, and has room for all the parts.
    unsafe {
        let buffer = MFCreateMemoryBuffer(len as u32)?;
        let mut to = std::ptr::null_mut();
        buffer.Lock(&mut to, None, None)?;
        for part in parts {
            std::ptr::copy_nonoverlapping(part.as_ptr(), to, part.len());
            to = to.add(part.len());
        }
        buffer.Unlock()?;
        buffer.SetCurrentLength(len as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(pts)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

/// Gives the bytes of a sample to `read`.
pub fn bytes<T>(sample: &IMFSample, read: impl FnOnce(&[u8]) -> T) -> WinResult<T> {
    // SAFETY: the slice is used only while the buffer is locked.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut start, mut len) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut len))?;
        let result = read(if start.is_null() { &[] } else { std::slice::from_raw_parts(start, len as usize) });
        buffer.Unlock()?;
        Ok(result)
    }
}

pub fn time(sample: &IMFSample) -> WinResult<Ticks> {
    // SAFETY: plain query on a live object.
    unsafe { sample.GetSampleTime() }
}

pub fn subtype(t: &IMFMediaType) -> Option<GUID> {
    // SAFETY: plain query on a live object.
    unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.ok()
}
