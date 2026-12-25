//! Clock, timer and the event that wakes the video thread.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use clip_core::{Ticks, TICKS_PER_SEC};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

use super::WinResult;

/// The clock every module uses.
pub fn now() -> Ticks {
    static FREQUENCY: OnceLock<i64> = OnceLock::new();
    let mut value = 0;
    // SAFETY: both calls only write to a local variable. They cannot fail on supported Windows versions.
    unsafe {
        let frequency = *FREQUENCY.get_or_init(|| {
            let mut f = 0;
            let _ = QueryPerformanceFrequency(&mut f);
            f.max(1)
        });
        let _ = QueryPerformanceCounter(&mut value);
        (i128::from(value) * i128::from(TICKS_PER_SEC) / i128::from(frequency)) as Ticks
    }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// Shared between the video thread, the encoder's callback and whoever controls the pipeline.
pub struct Signal {
    event: OwnedHandle,
    pub stop: AtomicBool,
    pub force_keyframe: AtomicBool,
}

impl Signal {
    pub fn new() -> WinResult<Self> {
        // SAFETY: the handle is new and nobody else closes it.
        let event = unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, false, false, PCWSTR::null())?.0) };
        Ok(Self { event, stop: AtomicBool::new(false), force_keyframe: AtomicBool::new(false) })
    }

    pub fn wake(&self) {
        // SAFETY: the handle lives as long as `self`.
        let _ = unsafe { SetEvent(raw(&self.event)) };
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake();
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// Wakes at a precise time without spinning and without raising the timer rate of the whole system.
pub struct Timer(OwnedHandle);

impl Timer {
    pub fn new() -> WinResult<Self> {
        // SAFETY: the handle is new and nobody else closes it.
        unsafe {
            let create = |flags| CreateWaitableTimerExW(None, PCWSTR::null(), flags, TIMER_ALL_ACCESS.0);
            // High resolution needs Windows 10 1803.
            let handle = create(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION).or_else(|_| create(0))?;
            Ok(Self(OwnedHandle::from_raw_handle(handle.0)))
        }
    }

    /// Returns when `due` arrives or when the signal wakes it, whichever comes first.
    pub fn wait(&self, signal: &Signal, due: Ticks) -> WinResult<()> {
        let left = due - now();
        if left <= 0 {
            return Ok(());
        }
        // SAFETY: both handles are alive and the due time is read before the call returns.
        unsafe {
            SetWaitableTimer(raw(&self.0), &-left, 0, None, None, false)?;
            WaitForMultipleObjects(&[raw(&signal.event), raw(&self.0)], false, INFINITE);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_waits_until_due_and_the_signal_cuts_it_short() {
        let (timer, signal) = (Timer::new().unwrap(), Signal::new().unwrap());
        let t = now();
        timer.wait(&signal, t + TICKS_PER_SEC / 20).unwrap();
        assert!(now() - t >= TICKS_PER_SEC / 25);

        signal.stop();
        assert!(signal.stopping());
        let t = now();
        timer.wait(&signal, t + 30 * TICKS_PER_SEC).unwrap();
        assert!(now() - t < 5 * TICKS_PER_SEC);
    }
}
