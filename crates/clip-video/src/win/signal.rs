//! Clock, timer and the event that wakes the video thread.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use clip_core::{Ticks, TICKS_PER_SEC};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, ResetEvent, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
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

/// Tells when the graphics card has finished a piece of work.
pub struct Done(OwnedHandle);

impl Done {
    /// Starts as finished.
    pub fn new() -> WinResult<Self> {
        // SAFETY: the handle is new and nobody else closes it.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, true, true, PCWSTR::null())?.0) }))
    }

    /// Back to unfinished. The caller passes the handle to whatever will set it.
    pub fn restart(&self) -> HANDLE {
        // SAFETY: the handle lives as long as `self`.
        let _ = unsafe { ResetEvent(raw(&self.0)) };
        raw(&self.0)
    }

    pub fn is_set(&self) -> bool {
        // SAFETY: as above, and it does not wait.
        unsafe { WaitForSingleObject(raw(&self.0), 0) == WAIT_OBJECT_0 }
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

    /// Returns when `due` arrives, when the signal wakes it or when `done` is finished, whichever comes first.
    pub fn wait(&self, signal: &Signal, done: Option<&Done>, due: Ticks) -> WinResult<()> {
        let left = due - now();
        if left <= 0 {
            return Ok(());
        }
        // SAFETY: both handles are alive and the due time is read before the call returns.
        unsafe {
            SetWaitableTimer(raw(&self.0), &-left, 0, None, None, false)?;
            let handles = [raw(&signal.event), raw(&self.0), done.map_or(HANDLE::default(), |d| raw(&d.0))];
            WaitForMultipleObjects(&handles[..2 + usize::from(done.is_some())], false, INFINITE);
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
        timer.wait(&signal, None, t + TICKS_PER_SEC / 20).unwrap();
        assert!(now() - t >= TICKS_PER_SEC / 25);

        signal.stop();
        assert!(signal.stopping());
        let t = now();
        timer.wait(&signal, None, t + 30 * TICKS_PER_SEC).unwrap();
        assert!(now() - t < 5 * TICKS_PER_SEC);

        let done = Done::new().unwrap();
        assert!(done.is_set());
        let handle = done.restart();
        assert!(!done.is_set());
        // SAFETY: `done` is alive.
        unsafe { SetEvent(handle).unwrap() };
        let t = now();
        timer.wait(&signal, Some(&done), t + 30 * TICKS_PER_SEC).unwrap();
        assert!(done.is_set() && now() - t < 5 * TICKS_PER_SEC);
    }
}
