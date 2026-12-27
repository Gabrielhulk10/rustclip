//! Receives the encoder's events. Windows calls this from its own threads, so the video thread can sleep.

use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::sync::Arc;

use clip_core::Ticks;
use windows::core::{implement, IUnknownImpl, HRESULT};
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::Media::MediaFoundation::{
    IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFMediaEventGenerator, MEError, METransformHaveOutput,
    METransformNeedInput, MF_E_SHUTDOWN,
};

use super::signal::{now, Signal};
use super::WinResult;

/// What one encoder has asked for so far. Each encoder has its own, so a late event of one that failed to start
/// cannot confuse the next.
pub struct Requests {
    signal: Arc<Signal>,
    /// Frames the encoder is ready to take, and packets it has ready.
    need_input: AtomicU32,
    have_output: AtomicU32,
    failure: AtomicI32,
    /// When the last packet was announced.
    output_at: AtomicI64,
}

impl Requests {
    pub fn new(signal: Arc<Signal>) -> Self {
        Self {
            signal,
            need_input: AtomicU32::new(0),
            have_output: AtomicU32::new(0),
            failure: AtomicI32::new(0),
            output_at: AtomicI64::new(0),
        }
    }

    /// Uses up one request for a frame, if there is one.
    pub fn take_input(&self) -> bool {
        take(&self.need_input)
    }

    /// Uses up one announced packet, if there is one.
    pub fn take_output(&self) -> bool {
        take(&self.have_output)
    }

    /// When the last packet was ready. The video thread may take it later.
    pub fn output_at(&self) -> Ticks {
        self.output_at.load(Ordering::Acquire)
    }

    /// What went wrong in the encoder, if anything.
    pub fn failure(&self) -> WinResult<()> {
        HRESULT(self.failure.load(Ordering::Acquire)).ok()
    }
}

/// Only the video thread takes, so the count cannot go down between the two steps.
fn take(count: &AtomicU32) -> bool {
    let any = count.load(Ordering::Acquire) > 0;
    if any {
        count.fetch_sub(1, Ordering::AcqRel);
    }
    any
}

#[implement(IMFAsyncCallback)]
struct EncoderEvents {
    source: IMFMediaEventGenerator,
    requests: Arc<Requests>,
}

/// Starts listening. It ends when the encoder is shut down.
pub fn listen(source: &IMFMediaEventGenerator, requests: Arc<Requests>) -> WinResult<()> {
    let callback: IMFAsyncCallback = EncoderEvents { source: source.clone(), requests }.into();
    // SAFETY: both objects are alive; Media Foundation keeps its own reference to the callback.
    unsafe { source.BeginGetEvent(&callback, None) }
}

impl EncoderEvents_Impl {
    fn receive(&self, result: Option<&IMFAsyncResult>) -> WinResult<()> {
        // SAFETY: `result` is the one Media Foundation passed for this very request.
        unsafe {
            let event = self.source.EndGetEvent(result)?;
            let kind = event.GetType()? as i32;
            if kind == METransformNeedInput.0 {
                self.requests.need_input.fetch_add(1, Ordering::AcqRel);
            } else if kind == METransformHaveOutput.0 {
                self.requests.output_at.store(now(), Ordering::Release);
                self.requests.have_output.fetch_add(1, Ordering::AcqRel);
            } else if kind == MEError.0 {
                event.GetStatus()?.ok()?;
            }
            self.requests.signal.wake();
            let again: IMFAsyncCallback = self.to_interface();
            self.source.BeginGetEvent(&again, None)
        }
    }
}

impl IMFAsyncCallback_Impl for EncoderEvents_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Option<&IMFAsyncResult>) -> WinResult<()> {
        if let Err(e) = self.receive(result) {
            if e.code() != MF_E_SHUTDOWN {
                self.requests.failure.store(e.code().0, Ordering::Release);
                self.requests.signal.wake();
            }
        }
        Ok(())
    }
}
