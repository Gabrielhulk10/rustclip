//! A thread with a Windows message queue. It sleeps in `GetMessageW` and uses no CPU while nothing happens.

use std::ffi::c_void;
use std::sync::mpsc;
use std::sync::OnceLock;

use clip_core::{Error, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, LoadCursorW, PostMessageW,
    RegisterClassExW, TranslateMessage, HWND_MESSAGE, IDC_ARROW, MSG, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_HOTKEY, WNDCLASSEXW, WNDPROC,
};

type Job = Box<dyn FnOnce() + Send>;

const WM_JOB: u32 = WM_APP + 1;

/// Keys and games.
pub static INPUT: Pump = Pump::new("clip-input");
/// Tray and notifications. Apart, because a busy taskbar can make its calls wait for seconds.
pub static SHELL: Pump = Pump::new("clip-shell");

pub struct Pump {
    name: &'static str,
    started: OnceLock<Option<Queue>>,
}

struct Queue {
    window: isize,
    thread: u32,
}

impl Pump {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            started: OnceLock::new(),
        }
    }

    /// Runs `job` on the thread, which starts on first use. Does not wait.
    pub fn post(&self, job: impl FnOnce() + Send + 'static) -> Result<()> {
        let queue = self.queue()?;
        let job: *mut Job = Box::into_raw(Box::new(Box::new(job)));
        unsafe {
            let sent = PostMessageW(
                HWND(queue.window as *mut c_void),
                WM_JOB,
                WPARAM(0),
                LPARAM(job as isize),
            );
            sent.map_err(|e| {
                drop(Box::from_raw(job));
                failed(self.name, e)
            })
        }
    }

    /// Runs `job` on the thread and waits for its answer.
    pub fn call<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static) -> Result<T> {
        // A callback may call back into this crate: waiting for our own thread would never end.
        if self.queue()?.thread == unsafe { GetCurrentThreadId() } {
            return Ok(job());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.post(move || {
            let _ = tx.send(job());
        })?;
        rx.recv()
            .map_err(|_| Error::Other(format!("{} stopped", self.name)))
    }

    fn queue(&self) -> Result<&Queue> {
        self.started
            .get_or_init(|| {
                let (tx, rx) = mpsc::sync_channel(1);
                std::thread::Builder::new()
                    .name(self.name.into())
                    .stack_size(256 * 1024)
                    .spawn(move || run(tx))
                    .ok()?;
                rx.recv().ok()
            })
            .as_ref()
            .ok_or_else(|| Error::Other(format!("cannot start {}", self.name)))
    }
}

pub fn failed(what: &str, e: windows::core::Error) -> Error {
    Error::Other(format!("{what}: {e}"))
}

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }.unwrap_or_default().into()
}

/// Registering a class twice fails and changes nothing, so callers need not remember.
pub fn register_class(name: PCWSTR, wndproc: WNDPROC) {
    unsafe {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: wndproc,
            hInstance: instance(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassExW(&class);
    }
}

fn run(ready: mpsc::SyncSender<Queue>) {
    unsafe {
        // Real pixels on every monitor, whatever the rest of the process does.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let class = w!("ClipSystemPump");
        register_class(class, Some(wndproc));
        let Ok(window) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            instance(),
            None,
        ) else {
            return;
        };
        let _ = ready.send(Queue {
            window: window.0 as isize,
            thread: GetCurrentThreadId(),
        });
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_HOTKEY {
                crate::hotkeys::pressed(msg.wParam.0);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_JOB {
        let job = Box::from_raw(lp.0 as *mut Job);
        job();
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
