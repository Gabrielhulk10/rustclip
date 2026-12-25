//! Follows the window in front and tells when a game starts or ends.
//!
//! Adapted from Rewind (`src/game_detector.rs`), GPL-3.0-only. It asks Windows for the program's path and never
//! opens the memory of a game.

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};

use clip_core::{Error, GameInfo, GameWatcher, Result, WindowId};
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, KillTimer,
    SetTimer, GWL_STYLE, WS_CAPTION,
};

use crate::pump::INPUT;
use crate::rules::{self, Lists, Window};

/// Asking which window is in front costs a few microseconds, so once a second is enough and needs no hook in the
/// other programs.
const TICK_MS: u32 = 1_000;

pub fn game_watcher() -> Box<dyn GameWatcher> {
    Box::new(Watcher)
}

struct Watcher;

struct Watch {
    timer: usize,
    front: WindowId,
    /// Seconds since `front` came to the front.
    seconds: u32,
    game: Option<GameInfo>,
    on_change: Rc<dyn Fn(Option<GameInfo>)>,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

static LISTS: Mutex<Lists> = Mutex::new(Lists {
    games: Vec::new(),
    ignored: Vec::new(),
});

fn lists() -> MutexGuard<'static, Lists> {
    LISTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Programs the person wants treated as games, or never as games. By file name; a full path is fine too.
pub fn set_game_lists(games: Vec<String>, ignored: Vec<String>) {
    *lists() = Lists { games, ignored };
    let _ = INPUT.post(|| {
        // The current game may have just been ignored.
        let game = WATCH.with_borrow(|w| w.as_ref()?.game.clone());
        let ignored = |g: GameInfo| lists().ignores(&g.exe);
        if game.is_some_and(ignored) {
            change(None);
        }
        // Look at the window in front again with the new lists.
        WATCH.with_borrow_mut(|w| {
            if let Some(w) = w {
                w.front = WindowId(0);
            }
        });
        tick();
    });
}

impl GameWatcher for Watcher {
    /// Reports the game already in front, if there is one, before returning.
    fn start(&mut self, on_change: Box<dyn Fn(Option<GameInfo>) + Send>) -> Result<()> {
        INPUT.call(move || {
            stop();
            let timer = unsafe { SetTimer(None, 0, TICK_MS, Some(on_timer)) };
            if timer == 0 {
                return Err(Error::Other("SetTimer refused".into()));
            }
            WATCH.set(Some(Watch {
                timer,
                front: WindowId(0),
                seconds: 0,
                game: None,
                on_change: Rc::new(on_change),
            }));
            tick();
            Ok(())
        })?
    }

    fn stop(&mut self) {
        let _ = INPUT.call(stop);
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        GameWatcher::stop(self);
    }
}

fn stop() {
    if let Some(watch) = WATCH.take() {
        unsafe {
            let _ = KillTimer(None, watch.timer);
        }
    }
}

unsafe extern "system" fn on_timer(_hwnd: HWND, _msg: u32, _id: usize, _time: u32) {
    tick();
}

/// The game stays the current one while its window exists, even behind other windows. This way Alt+Tab does not
/// interrupt the replay.
fn tick() {
    let front = WindowId(unsafe { GetForegroundWindow() }.0 as isize);
    let Some((current, look)) = WATCH.with_borrow_mut(|w| {
        let w = w.as_mut()?;
        w.seconds += 1;
        if w.front != front {
            (w.front, w.seconds) = (front, 0);
        }
        // A new window gets its title, its size and the full screen a little at a time. Later it can still change,
        // for example with Alt+Enter.
        let look = matches!(w.seconds, 0..=4 | 8) || w.seconds % 15 == 0;
        Some((w.game.clone(), look))
    }) else {
        return;
    };
    if look {
        if let Some(found) = classify(front) {
            // A title that changes during the game is not a new game.
            let same = |c: &GameInfo| (c.window, c.pid) == (found.window, found.pid);
            if !current.as_ref().is_some_and(same) {
                change(Some(found));
            }
            return;
        }
    }
    if current.is_some_and(|c| !still_there(&c)) {
        change(None);
    }
}

fn change(game: Option<GameInfo>) {
    // The callback runs after the borrow ends, because it may stop the watcher.
    let on_change = WATCH.with_borrow_mut(|w| {
        let w = w.as_mut()?;
        w.game = game.clone();
        Some(w.on_change.clone())
    });
    if let Some(on_change) = on_change {
        on_change(game);
    }
}

fn hwnd(id: WindowId) -> HWND {
    HWND(id.0 as *mut c_void)
}

fn pid_of(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

/// Windows reuses window numbers, so the process has to match too.
fn still_there(game: &GameInfo) -> bool {
    let window = content_window(hwnd(game.window));
    unsafe { IsWindow(hwnd(game.window)) }.as_bool() && pid_of(window) == game.pid
}

fn classify(id: WindowId) -> Option<GameInfo> {
    let window = hwnd(id);
    let pid = pid_of(content_window(window));
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let path = program_path(pid).unwrap_or_default();
    if same_folder_as_us(&path) {
        return None;
    }
    let (width, height, fullscreen) = shape(window);
    let facts = Window {
        class: class_name(window),
        title: title(window),
        path,
        fullscreen,
        width,
        height,
    };
    let name = rules::classify(&facts, &lists())?;
    Some(GameInfo {
        window: id,
        pid,
        exe: rules::file_name(&facts.path).to_owned(),
        name,
    })
}

/// Our own window is not a game.
fn same_folder_as_us(path: &str) -> bool {
    let us = std::env::current_exe().ok();
    let folder = us.as_deref().and_then(|p| p.parent());
    folder.is_some_and(|f| std::path::Path::new(path).parent() == Some(f))
}

/// Store apps sit inside a frame that belongs to Windows. The window inside belongs to the app.
fn content_window(window: HWND) -> HWND {
    if class_name(window) != "ApplicationFrameWindow" {
        return window;
    }
    unsafe { FindWindowExW(window, None, w!("Windows.UI.Core.CoreWindow"), None) }.unwrap_or(window)
}

fn program_path(pid: u32) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        // The weakest right there is: enough for the path, not for the memory.
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let got = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        got.ok()?;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn class_name(window: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(window, &mut buf) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

fn title(window: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(window, &mut buf) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// Width, height and whether it is in full screen.
fn shape(window: HWND) -> (i32, i32, bool) {
    unsafe {
        let mut r = RECT::default();
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || GetWindowRect(window, &mut r).is_err()
        {
            return (0, 0, false);
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let m = if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcMonitor
        } else {
            return (r.right - r.left, r.bottom - r.top, false);
        };
        let covers =
            r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        // A maximised window covers the monitor too when the taskbar hides itself, but it keeps its title bar.
        let has_title_bar = GetWindowLongW(window, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        (r.right - r.left, r.bottom - r.top, covers && !has_title_bar)
    }
}
