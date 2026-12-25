//! What the tray menu and the notification share: a window without a frame, drawn by a [`crate::canvas::Canvas`].

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, WINDOW_EX_STYLE, WNDPROC, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use crate::pump;

pub fn create(class: PCWSTR, wndproc: WNDPROC, extra: WINDOW_EX_STYLE) -> Option<HWND> {
    pump::register_class(class, wndproc);
    let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | extra;
    let ours = pump::instance();
    unsafe {
        CreateWindowExW(
            style, class, class, WS_POPUP, 0, 0, 0, 0, None, None, ours, None,
        )
        .ok()
    }
}

pub struct Screen {
    /// Without the taskbar.
    pub work: RECT,
    pub scale: f32,
}

pub fn screen(monitor: HMONITOR) -> Screen {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut dpi, mut dpi_y) = (96, 96);
    unsafe {
        let _ = GetMonitorInfoW(monitor, &mut info);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    }
    Screen {
        work: info.rcWork,
        scale: dpi as f32 / 96.0,
    }
}

/// Asks for one `WM_MOUSELEAVE`.
pub fn tell_when_mouse_leaves(window: HWND) {
    let mut ask = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: window,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut ask);
    }
}

/// Mouse position inside the window, in real pixels.
pub fn mouse(lp: LPARAM) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as i16;
    let y = (lp.0 >> 16 & 0xFFFF) as i16;
    (x as f32, y as f32)
}
