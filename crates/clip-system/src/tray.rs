//! The icon near the clock and its menu (design: `menu.html`).
//!
//! Based on the tray of Rewind (`tray_wnd_proc` in `src/bin/rewind_daemon.rs`), GPL-3.0-only.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clip_core::{Command, Error, OpenTarget, Result, SaveOrigin, Status, TICKS_PER_SEC};
use clip_lang::t;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_UP};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyIcon, DestroyWindow, GetSystemMetrics, KillTimer,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, ShowWindow, HICON, SM_CXSMICON, SW_HIDE,
    SW_SHOW, WINDOW_EX_STYLE, WM_ACTIVATE, WM_APP, WM_CONTEXTMENU, WM_ENDSESSION, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETTINGCHANGE, WM_TIMER, WM_USER,
};

use crate::canvas::{key_chip, key_chip_width, palette::*, Canvas, Color, Font, Rect};
use crate::icons::{self, Icon};
use crate::pump::SHELL;
use crate::{hotkeys, popup, text, APP_NAME};

const WM_ICON: u32 = WM_APP + 2;
/// The icon was chosen with the keyboard.
const NIN_KEYSELECT: u32 = WM_USER + 1;
const ICON_ID: u32 = 1;
/// Moves the recording time forward while the menu is open.
const TIMER_CLOCK: usize = 1;
/// At sign-in the taskbar may not be ready for icons yet.
const TIMER_ADD_AGAIN: usize = 2;

/// The icon stays near the clock until this is dropped.
pub struct Tray(());

/// Shows the icon. `on_command` also receives the clicks on the notification.
pub fn tray(on_command: Box<dyn Fn(Command) + Send>) -> Result<Tray> {
    SHELL.call(move || {
        remove();
        let window = popup::create(w!("ClipSystemTray"), Some(wndproc), WINDOW_EX_STYLE(0))
            .ok_or_else(|| Error::Other("cannot create the tray window".into()))?;
        STATE.set(Some(State {
            window,
            on_command: Rc::new(on_command),
            status: Status::default(),
            icon: HICON::default(),
            menu: None,
            closed: None,
        }));
        add_icon();
        Ok(Tray(()))
    })?
}

impl Tray {
    /// Cheap: call it whenever something changes. Does not wait.
    pub fn update(&self, status: &Status) {
        let status = status.clone();
        let _ = SHELL.post(move || {
            let (look_changed, menu_open) = with(|s| {
                let look = |s: &Status| (dot(s), tip(s));
                let changed = look(&s.status) != look(&status);
                s.status = status;
                (changed, s.menu.is_some())
            })
            .unwrap_or_default();
            if look_changed {
                refresh_icon();
            }
            if menu_open {
                redraw();
            }
        });
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // Wait a little: if the program ends first, the icon stays there until the mouse passes over it.
        let (tx, rx) = mpsc::sync_channel(1);
        let sent = SHELL.post(move || {
            remove();
            let _ = tx.send(());
        });
        if sent.is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    }
}

struct State {
    window: HWND,
    on_command: Rc<dyn Fn(Command)>,
    status: Status,
    icon: HICON,
    menu: Option<Menu>,
    closed: Option<Instant>,
}

struct Menu {
    at: POINT,
    scale: f32,
    selected: Option<Action>,
    pressed: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Windows can call [`wndproc`] again from inside its own functions. Do not show, hide or activate in here.
fn with<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with_borrow_mut(|s| s.as_mut().map(f))
}

/// Sends a command as if it came from the menu. Shell thread only.
pub fn send(command: Command) {
    if let Some(on_command) = with(|s| s.on_command.clone()) {
        on_command(command);
    }
}

fn remove() {
    if let Some(state) = STATE.take() {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(state.window));
            let _ = DestroyIcon(state.icon);
            let _ = DestroyWindow(state.window);
        }
    }
}

// The icon

fn dot(s: &Status) -> Color {
    if s.recording_since.is_some() {
        DANGER
    } else if s.replay_on {
        ACCENT
    } else {
        MUTED
    }
}

fn state_text(s: &Status) -> &'static str {
    if s.recording_since.is_some() {
        t("Registrazione in corso")
    } else if s.replay_on {
        t("Replay attivo")
    } else {
        t("Replay spento")
    }
}

fn tip(s: &Status) -> String {
    match &s.game {
        Some(game) => format!("{APP_NAME}: {}\n{game}", state_text(s)),
        None => format!("{APP_NAME}: {}", state_text(s)),
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ICON_ID,
        ..Default::default()
    };
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    data
}

fn add_icon() {
    let Some((window, data)) = with(|s| (s.window, look(s))) else {
        return;
    };
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
            let _ = KillTimer(window, TIMER_ADD_AGAIN);
        } else {
            SetTimer(window, TIMER_ADD_AGAIN, 3_000, None);
        }
    }
}

fn refresh_icon() {
    if let Some(data) = with(look) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

/// Draws the icon for the current state and describes it to the taskbar.
fn look(s: &mut State) -> NOTIFYICONDATAW {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as f32;
    let frame = if light_taskbar() { CARD } else { TEXT };
    let drawn = Canvas::new(size, size, 1.0).and_then(|mut c| {
        icons::mark(&mut c, 0.0, 0.0, size, frame, dot(&s.status));
        c.icon()
    });
    if let Some(icon) = drawn {
        let old = std::mem::replace(&mut s.icon, icon);
        unsafe {
            let _ = DestroyIcon(old);
        }
    }
    let mut data = icon_data(s.window);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_ICON;
    data.hIcon = s.icon;
    let room = data.szTip.len() - 1;
    for (to, unit) in data.szTip[..room]
        .iter_mut()
        .zip(tip(&s.status).encode_utf16())
    {
        *to = unit;
    }
    data
}

fn light_taskbar() -> bool {
    let mut light = 0u32;
    let mut len = size_of::<u32>() as u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut len),
        );
    }
    light != 0
}

// The menu

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Save,
    Record,
    Replay,
    Microphone,
    Library,
    Settings,
    Quit,
}

/// `None` is a line.
const ROWS: [Option<Action>; 11] = [
    None,
    Some(Action::Save),
    Some(Action::Record),
    None,
    Some(Action::Replay),
    Some(Action::Microphone),
    None,
    Some(Action::Library),
    Some(Action::Settings),
    None,
    Some(Action::Quit),
];

const WIDTH: f32 = 280.0;
/// Border and padding.
const EDGE: f32 = 7.0;
const HEAD: f32 = 33.0;
const ITEM: f32 = 36.0;
const LINE_SPACE: f32 = 9.0;
const GAP: f32 = 2.0;

fn rows() -> impl Iterator<Item = (Option<Action>, Rect)> {
    let mut y = EDGE + HEAD;
    ROWS.into_iter().map(move |row| {
        let height = if row.is_some() { ITEM } else { LINE_SPACE };
        let rect = Rect::new(EDGE, y + GAP, WIDTH - 2.0 * EDGE, height);
        y += GAP + height;
        (row, rect)
    })
}

fn menu_height() -> f32 {
    rows().last().map_or(0.0, |(_, r)| r.y + r.h) + EDGE
}

impl Action {
    fn enabled(self, s: &Status) -> bool {
        self != Action::Save || s.replay_on
    }

    /// Switches keep the menu open, so the person sees them move.
    fn keeps_open(self) -> bool {
        matches!(self, Action::Replay | Action::Microphone)
    }

    fn command(self, s: &Status) -> Command {
        match self {
            Action::Save => Command::SaveReplay {
                origin: SaveOrigin::Interface,
            },
            Action::Record => Command::ToggleRecording,
            Action::Replay => Command::SetReplay(!s.replay_on),
            Action::Microphone => Command::ToggleMicrophone,
            Action::Library => Command::OpenInterface(OpenTarget::Library),
            Action::Settings => Command::OpenInterface(OpenTarget::Settings),
            Action::Quit => Command::Quit,
        }
    }

    fn icon(self) -> Icon {
        match self {
            Action::Save => Icon::Save,
            Action::Record => Icon::Record,
            Action::Replay => Icon::Replay,
            Action::Microphone => Icon::Microphone,
            Action::Library => Icon::Library,
            Action::Settings => Icon::Settings,
            Action::Quit => Icon::Quit,
        }
    }

    fn label(self, s: &Status) -> &'static str {
        match self {
            Action::Save => t("Salva clip"),
            Action::Record if s.recording_since.is_some() => t("Ferma registrazione"),
            Action::Record => t("Registra"),
            Action::Replay => t("Replay"),
            Action::Microphone => t("Microfono"),
            Action::Library => t("Apri libreria"),
            Action::Settings => t("Impostazioni"),
            Action::Quit => t("Esci"),
        }
    }

    fn key(self) -> Option<String> {
        match self {
            // The key and the menu send different origins.
            Action::Save => hotkeys::label(&Command::SaveReplay {
                origin: SaveOrigin::Hotkey,
            }),
            Action::Record => hotkeys::label(&Command::ToggleRecording),
            Action::Microphone => hotkeys::label(&Command::ToggleMicrophone),
            _ => None,
        }
    }
}

fn toggle_menu(anchor: POINT) {
    let Some((window, open, just_closed)) = with(|s| {
        let recent = |t: Instant| t.elapsed() < Duration::from_millis(250);
        (s.window, s.menu.is_some(), s.closed.is_some_and(recent))
    }) else {
        return;
    };
    // Clicking the icon takes the focus from the menu, which closes it just before this click arrives.
    if open || just_closed {
        return close();
    }
    let monitor = unsafe { MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST) };
    let screen = popup::screen(monitor);
    let real = |v: f32| (v * screen.scale).round() as i32;
    let (w, h, gap, work) = (real(WIDTH), real(menu_height()), real(10.0), screen.work);
    // Above the icon, or below if the taskbar is at the top.
    let above = anchor.y - h - gap;
    let y = if above >= work.top {
        above
    } else {
        anchor.y + gap
    };
    let at = POINT {
        x: (anchor.x - w / 2)
            .min(work.right - w - gap)
            .max(work.left + gap),
        y: y.min(work.bottom - h - gap).max(work.top + gap),
    };
    with(|s| {
        s.menu = Some(Menu {
            at,
            scale: screen.scale,
            selected: None,
            pressed: false,
        })
    });
    redraw();
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        // Needed to notice a click elsewhere. Allowed, because the person has just clicked our icon.
        let _ = SetForegroundWindow(window);
        SetTimer(window, TIMER_CLOCK, 1_000, None);
    }
}

fn close() {
    let was_open = with(|s| {
        s.menu.take()?;
        s.closed = Some(Instant::now());
        Some(s.window)
    });
    if let Some(Some(window)) = was_open {
        unsafe {
            let _ = KillTimer(window, TIMER_CLOCK);
            let _ = ShowWindow(window, SW_HIDE);
        }
    }
}

fn redraw() {
    with(|s| {
        let menu = s.menu.as_ref()?;
        paint(menu, &s.status)?.present(s.window, menu.at, 255);
        Some(())
    });
}

fn choose(action: Action) {
    let Some(command) = with(|s| action.enabled(&s.status).then(|| action.command(&s.status)))
    else {
        return;
    };
    if let Some(command) = command {
        if !action.keeps_open() {
            close();
        }
        send(command);
    }
}

/// Changes the selection or the pressed state and redraws only if needed.
fn point(selected: Option<Action>, pressed: bool) {
    let changed = with(|s| {
        let menu = s.menu.as_mut()?;
        let new = (selected, pressed);
        let changed = (menu.selected, menu.pressed) != new;
        (menu.selected, menu.pressed) = new;
        Some(changed)
    });
    if changed == Some(Some(true)) {
        redraw();
    }
}

fn under_mouse(lp: LPARAM) -> Option<Action> {
    let scale = with(|s| s.menu.as_ref().map(|m| m.scale))??;
    let (x, y) = popup::mouse(lp);
    let hit = rows().find(|(_, r)| r.contains(x / scale, y / scale));
    hit.and_then(|(action, _)| action)
}

fn move_selection(down: bool) {
    let next = with(|s| {
        let menu = s.menu.as_ref()?;
        let enabled = |a: &Action| a.enabled(&s.status);
        let mut actions: Vec<Action> = ROWS.into_iter().flatten().filter(enabled).collect();
        if !down {
            actions.reverse();
        }
        let current = actions.iter().position(|a| Some(*a) == menu.selected);
        let next = current.map_or(0, |i| (i + 1) % actions.len());
        actions.get(next).copied()
    });
    point(next.flatten(), false);
}

fn paint(menu: &Menu, s: &Status) -> Option<Canvas> {
    const BOLD: Font = Font {
        size: 13.0,
        weight: 700,
    };
    const SMALL: Font = Font {
        size: 11.5,
        weight: 600,
    };
    const LABEL: Font = Font {
        size: 12.5,
        weight: 600,
    };
    let height = menu_height();
    let mut c = Canvas::new(WIDTH, height, menu.scale)?;
    c.panel(Rect::new(0.0, 0.0, WIDTH, height), 8.0, CARD, LINE_STRONG);

    let recorded = s
        .recording_since
        .map(|since| text::clock((now() - since) * TICKS_PER_SEC));
    let (left, right) = (EDGE + 10.0, WIDTH - EDGE - 10.0);
    let middle = EDGE + HEAD / 2.0;
    icons::mark(&mut c, left, middle - 8.5, 17.0, TEXT, dot(s));
    let state = match &recorded {
        Some(time) => format!("REC {time}"),
        None => state_text(s).to_owned(),
    };
    let state_color = if recorded.is_some() {
        DANGER_TEXT
    } else {
        dot(s)
    };
    let width = c.text_width(&state, SMALL);
    let head = |x: f32, w: f32| Rect::new(x, EDGE, w, HEAD);
    c.text(head(left + 25.0, 90.0), APP_NAME, BOLD, TEXT);
    c.text(head(right - width, width), &state, SMALL, state_color);
    c.circle(right - width - 9.5, middle, 3.5, dot(s));

    for (row, r) in rows() {
        let Some(action) = row else {
            c.fill(Rect::new(r.x + 6.0, r.y + 4.0, r.w - 12.0, 1.0), 0.0, LINE);
            continue;
        };
        let enabled = action.enabled(s);
        let over = enabled && menu.selected == Some(action);
        let pressed = over && menu.pressed;
        let recording = action == Action::Record && recorded.is_some();

        // Background, border, text, icon.
        let look = match action {
            _ if !enabled => (None, None, DISABLED, DISABLED),
            Action::Save if pressed => (Some(ACCENT_PRESS), None, ACCENT_INK, ACCENT_INK),
            Action::Save if over => (Some(ACCENT), None, ACCENT_INK, ACCENT_INK),
            Action::Save => (Some(ACCENT_SOFT), Some(ACCENT_BORDER), ACCENT_TEXT, ACCENT),
            Action::Record if recording && over => {
                (Some(0x3D2024), Some(DANGER), DANGER_TEXT, DANGER)
            }
            Action::Record if recording => {
                (Some(DANGER_SOFT), Some(DANGER_BORDER), DANGER_TEXT, DANGER)
            }
            Action::Quit if over => (
                Some(DANGER_SOFT),
                Some(DANGER_BORDER),
                DANGER_TEXT,
                DANGER_TEXT,
            ),
            _ if pressed => (Some(CONTROL_HOVER), Some(LINE), TEXT, TEXT),
            _ if over => (Some(CONTROL), Some(LINE), TEXT, TEXT),
            _ => (None, None, TEXT, MUTED),
        };
        let (fill, border, label_color, icon_color) = look;
        if let Some(fill) = fill {
            c.panel(r, 6.0, fill, border.unwrap_or(fill));
        }
        let middle = r.y + r.h / 2.0;
        icons::draw(
            &mut c,
            action.icon(),
            r.x + 11.0,
            middle - 7.0,
            14.0,
            icon_color,
        );
        let label = Rect::new(r.x + 34.0, r.y, 140.0, r.h);
        c.text(label, action.label(s), LABEL, label_color);

        let mut right = r.x + r.w - 11.0;
        let switch = match action {
            Action::Replay => Some(s.replay_on),
            Action::Microphone => Some(!s.microphone_muted),
            _ => None,
        };
        if let Some(on) = switch {
            let (track, thumb, x) = if on {
                (ACCENT, ACCENT_INK, 21.5)
            } else {
                (0x3B424F, TEXT, 8.5)
            };
            c.fill(
                Rect::new(right - 30.0, middle - 8.5, 30.0, 17.0),
                8.5,
                track,
            );
            c.circle(right - 30.0 + x, middle, 6.5, thumb);
            right -= 38.0;
        }
        if let Some(key) = action.key() {
            let colors = match action {
                Action::Save if !enabled => [0x1D2127, 0x282E37, DISABLED],
                Action::Save if over => [0x143F29, 0x143F29, 0xD6FBE7],
                Action::Save => [0x10241B, 0x256E49, 0xC8FAE0],
                _ => [SURFACE, LINE, MUTED],
            };
            key_chip(&mut c, (right, middle), &key, 11.0, colors);
            right -= key_chip_width(&c, &key, 11.0) + 8.0;
        }
        if let (true, Some(time)) = (recording, &recorded) {
            let bold = Font {
                size: 11.5,
                weight: 700,
            };
            let width = c.text_width(time, bold);
            let at = Rect::new(right - width, r.y, width, r.h);
            c.text(at, time, bold, DANGER_TEXT);
        }
    }
    Some(c)
}

/// Seconds since 1970, as in [`Status::recording_since`].
fn now() -> i64 {
    let since_1970 = SystemTime::now().duration_since(UNIX_EPOCH);
    since_1970.map_or(0, |d| d.as_secs() as i64)
}

fn taskbar_created() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ICON => {
            let event = (lp.0 & 0xFFFF) as u32;
            if matches!(event, NIN_SELECT | NIN_KEYSELECT | WM_CONTEXTMENU) {
                let (x, y) = popup::mouse(LPARAM(wp.0 as isize));
                toggle_menu(POINT {
                    x: x as i32,
                    y: y as i32,
                });
            }
        }
        WM_MOUSEMOVE => {
            popup::tell_when_mouse_leaves(hwnd);
            let held = with(|s| s.menu.as_ref().is_some_and(|m| m.pressed));
            point(under_mouse(lp), held == Some(true));
        }
        WM_MOUSELEAVE => point(None, false),
        WM_LBUTTONDOWN => point(under_mouse(lp), true),
        WM_LBUTTONUP => {
            let action = under_mouse(lp);
            point(action, false);
            if let Some(action) = action {
                choose(action);
            }
        }
        WM_KEYDOWN => {
            let key = wp.0 as u16;
            if key == VK_ESCAPE.0 {
                close();
            } else if key == VK_DOWN.0 || key == VK_UP.0 {
                move_selection(key == VK_DOWN.0);
            } else if key == VK_RETURN.0 || key == VK_SPACE.0 {
                let selected = with(|s| s.menu.as_ref().and_then(|m| m.selected));
                if let Some(Some(action)) = selected {
                    choose(action);
                }
            }
        }
        // The low half is zero when another window becomes active.
        WM_ACTIVATE if wp.0 & 0xFFFF == 0 => close(),
        WM_TIMER if wp.0 == TIMER_ADD_AGAIN => add_icon(),
        WM_TIMER => {
            if with(|s| s.status.recording_since.is_some()) == Some(true) {
                redraw();
            }
        }
        // The person switched between the light and the dark theme, among other things.
        WM_SETTINGCHANGE => refresh_icon(),
        WM_ENDSESSION if wp.0 != 0 => {
            // Windows ends the program as soon as we answer. Give the engine time to complete the file being
            // written: if it finishes earlier, the whole program closes and this wait ends with it.
            send(Command::Quit);
            std::thread::sleep(Duration::from_secs(4));
        }
        // Explorer restarted and lost every icon.
        _ if msg == taskbar_created() => add_icon(),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
