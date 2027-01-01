//! The notification over the game (design: `in-gioco.html`).
//!
//! The way the window behaves is adapted from Rewind (`src/overlay/`), GPL-3.0-only. It never takes the focus from
//! the game and Windows leaves it out of captures, so it does not end up in the next clip.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

use clip_core::Command;
use clip_lang::{say, t};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetCursorInfo, GetForegroundWindow, GetWindowLongW, KillTimer, SetTimer,
    SetWindowDisplayAffinity, SetWindowLongW, SetWindowPos, ShowWindow, CURSORINFO, CURSOR_SHOWING,
    GWL_EXSTYLE, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
    SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_TIMER, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

use crate::canvas::{key_chip, palette::*, Canvas, Color, Font, Rect};
use crate::icons::{self, Icon};
use crate::pump::SHELL;
use crate::{hotkeys, popup, text, tray, Notice, SavedClip};

const TIMER_FRAME: usize = 1;
const TIMER_HIDE: usize = 2;
const FRAME_MS: u32 = 15;
const FADE_MS: f32 = 160.0;
const MARGIN: f32 = 24.0;

const CARD_SIZE: (f32, f32) = (344.0, 89.0);
const LINE_HEIGHT: f32 = 52.0;
const CLOSE: Rect = Rect::new(311.0, 11.0, 22.0, 22.0);
const COPY: Rect = Rect::new(136.0, 50.0, 197.0, 28.0);

/// Shows a notice. Does not wait. Any `reason` appears as it is, so write it in the person's language.
pub fn notify(notice: Notice) {
    let _ = SHELL.post(move || show(notice));
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Copy {
    Ready,
    Working,
    Done,
}

enum Content {
    /// The latest saved clip.
    Clip(Copy),
    /// Only an icon and a few words.
    Line {
        icon: Icon,
        title: &'static str,
        detail: Option<String>,
        bad: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Button {
    Close,
    Copy,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    In,
    Still,
    Out,
}

struct Toast {
    window: HWND,
    content: Content,
    clip: Option<SavedClip>,
    /// Kept only while the notice is on screen.
    canvas: Option<Canvas>,
    at: POINT,
    scale: f32,
    phase: Phase,
    since: Instant,
    stay_ms: u32,
    over: Option<Button>,
}

thread_local! {
    static TOAST: RefCell<Option<Toast>> = const { RefCell::new(None) };
}

/// Windows can call [`wndproc`] again from inside its own functions. Do not show or hide in here.
fn with<T>(f: impl FnOnce(&mut Toast) -> T) -> Option<T> {
    TOAST.with_borrow_mut(|t| t.as_mut().map(f))
}

fn show(notice: Notice) {
    if TOAST.with_borrow(|t| t.is_none()) {
        let Some(toast) = create() else { return };
        TOAST.set(Some(toast));
    }
    let line = |icon, title, detail| Content::Line {
        icon,
        title,
        detail,
        bad: false,
    };
    let bad = |title, reason| Content::Line {
        icon: Icon::Warning,
        title,
        detail: Some(reason),
        bad: true,
    };
    let have_clip = with(|t| t.clip.is_some()) == Some(true);
    let (content, stay_ms) = match notice {
        Notice::ClipSaved { clip, sound } => {
            with(|t| t.clip = Some(clip));
            if sound {
                play();
            }
            (Content::Clip(Copy::Ready), 5_000)
        }
        // After a restart there may be a clip to copy that we know nothing about.
        Notice::Copying if have_clip => (Content::Clip(Copy::Working), 60_000),
        Notice::Copying => (line(Icon::Copy, t("Preparo la clip…"), None), 60_000),
        Notice::Copied if have_clip => (Content::Clip(Copy::Done), 2_200),
        Notice::Copied => (line(Icon::Check, t("Copiata per Discord"), None), 2_200),
        Notice::SaveFailed { reason } => (bad(t("Clip non salvata"), reason), 6_000),
        Notice::CopyFailed { reason } => (bad(t("Copia non riuscita"), reason), 6_000),
        Notice::RecordingStarted => {
            let stop = hotkeys::label(&Command::ToggleRecording);
            let detail = stop.map(|k| say!("{key} per fermare", key = k));
            (line(Icon::Record, t("Registrazione avviata"), detail), 2_200)
        }
        Notice::RecordingSaved { duration } => {
            let detail = Some(text::clock(duration));
            (line(Icon::Check, t("Registrazione salvata"), detail), 3_500)
        }
        Notice::Replay { on } => {
            let title = if on { t("Replay attivo") } else { t("Replay spento") };
            (line(Icon::Replay, title, None), 2_200)
        }
        Notice::Microphone { muted } => {
            let title = if muted {
                t("Microfono spento")
            } else {
                t("Microfono attivo")
            };
            (line(Icon::Microphone, title, None), 2_200)
        }
        Notice::Bookmark { at } => {
            let detail = Some(text::clock(at));
            (line(Icon::Bookmark, t("Segnalibro aggiunto"), detail), 1_500)
        }
        Notice::AutoClipsSetup { game } => {
            let detail = Some(say!("Apri {app} per attivarle in {game}", app = crate::APP_NAME, game));
            (line(Icon::Bookmark, t("Clip automatiche"), detail), 5_000)
        }
        Notice::Updated { version } => {
            let detail = Some(format!("{} {version}", crate::APP_NAME));
            (line(Icon::Check, t("Aggiornamento installato"), detail), 3_500)
        }
        Notice::BookmarkFailed { reason } => (bad(t("Segnalibro non aggiunto"), reason), 3_500),
    };
    with(|t| {
        t.content = content;
        t.stay_ms = stay_ms;
    });
    appear();
}

fn create() -> Option<Toast> {
    let extra = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
    let window = popup::create(w!("ClipSystemNotice"), Some(wndproc), extra)?;
    unsafe {
        // Refused before Windows 10 version 2004: there the notice may appear in clips.
        let _ = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
    }
    Some(Toast {
        window,
        content: Content::Clip(Copy::Ready),
        clip: None,
        canvas: None,
        at: POINT::default(),
        scale: 1.0,
        phase: Phase::Hidden,
        since: Instant::now(),
        stay_ms: 0,
        over: None,
    })
}

fn appear() {
    let front = unsafe { GetForegroundWindow() };
    let screen = popup::screen(unsafe { MonitorFromWindow(front, MONITOR_DEFAULTTOPRIMARY) });
    let margin = (MARGIN * screen.scale).round() as i32;
    let window = with(|t| {
        t.scale = screen.scale;
        t.at = POINT {
            x: screen.work.left + margin,
            y: screen.work.top + margin,
        };
        // If a notice is already there, only its content changes.
        if matches!(t.phase, Phase::Hidden | Phase::Out) {
            t.phase = Phase::In;
            t.since = Instant::now();
            t.over = None;
        } else {
            t.phase = Phase::Still;
        }
        t.window
    });
    let Some(window) = window else { return };
    let clickable =
        matches!(with(|t| matches!(t.content, Content::Clip(_))), Some(true)) && cursor_visible();
    unsafe {
        // Without a visible cursor the game is using the mouse: let every click through.
        let style = GetWindowLongW(window, GWL_EXSTYLE) as u32;
        let style = if clickable {
            style & !WS_EX_TRANSPARENT.0
        } else {
            style | WS_EX_TRANSPARENT.0
        };
        SetWindowLongW(window, GWL_EXSTYLE, style as i32);
    }
    redraw();
    unsafe {
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        // Some games put themselves above every window.
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, keep);
    }
    animate(window);
}

fn cursor_visible() -> bool {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut info) }.is_ok() && info.flags == CURSOR_SHOWING
}

/// Starts the timer that the current phase needs. While the notice is still, nothing runs until it has to go.
fn animate(window: HWND) {
    let Some((phase, stay_ms)) = with(|t| (t.phase, t.stay_ms)) else {
        return;
    };
    unsafe {
        let _ = KillTimer(window, TIMER_FRAME);
        let _ = KillTimer(window, TIMER_HIDE);
        match phase {
            Phase::In | Phase::Out => SetTimer(window, TIMER_FRAME, FRAME_MS, None),
            Phase::Still => SetTimer(window, TIMER_HIDE, stay_ms, None),
            Phase::Hidden => 0,
        };
    }
}

fn frame(window: HWND) {
    let Some(phase) = with(|t| {
        if t.since.elapsed().as_secs_f32() * 1000.0 >= FADE_MS {
            t.phase = match t.phase {
                Phase::In => Phase::Still,
                Phase::Out => Phase::Hidden,
                other => other,
            };
        }
        t.phase
    }) else {
        return;
    };
    match phase {
        Phase::Hidden => {
            unsafe {
                let _ = ShowWindow(window, SW_HIDE);
            }
            with(|t| t.canvas = None);
            animate(window);
        }
        Phase::Still => {
            present();
            animate(window);
        }
        Phase::In | Phase::Out => present(),
    }
}

fn hide(window: HWND) {
    with(|t| {
        if t.phase != Phase::Hidden {
            t.phase = Phase::Out;
            t.since = Instant::now();
        }
    });
    animate(window);
}

fn redraw() {
    with(|t| t.canvas = paint(t));
    present();
}

fn present() {
    with(|t| {
        let Some(canvas) = &t.canvas else { return };
        let step = (t.since.elapsed().as_secs_f32() * 1000.0 / FADE_MS).clamp(0.0, 1.0);
        let shown = match t.phase {
            Phase::In => step,
            Phase::Out => 1.0 - step,
            Phase::Still => 1.0,
            Phase::Hidden => 0.0,
        };
        let eased = 1.0 - (1.0 - shown).powi(2);
        let at = POINT {
            x: t.at.x,
            y: t.at.y - ((1.0 - eased) * 8.0 * t.scale).round() as i32,
        };
        canvas.present(t.window, at, (eased * 255.0).round() as u8);
    });
}

fn paint(t: &Toast) -> Option<Canvas> {
    match (&t.content, &t.clip) {
        (Content::Clip(copy), Some(clip)) => paint_clip(clip, *copy, t.over, t.scale),
        (Content::Clip(_), None) => None,
        (
            Content::Line {
                icon,
                title,
                detail,
                bad,
            },
            _,
        ) => paint_line(*icon, title, detail.as_deref(), *bad, t.scale),
    }
}

const TITLE: Font = Font {
    size: 13.0,
    weight: 700,
};
const DETAIL: Font = Font {
    size: 11.5,
    weight: 400,
};

/// The box with the coloured edge on the left.
fn card(width: f32, height: f32, scale: f32, [fill, border, edge]: [Color; 3]) -> Option<Canvas> {
    let mut c = Canvas::new(width, height, scale)?;
    let all = Rect::new(0.0, 0.0, width, height);
    c.panel(all, 8.0, fill, border);
    c.fill_left(all, 8.0, 4.0, edge);
    Some(c)
}

fn paint_clip(clip: &SavedClip, copy: Copy, over: Option<Button>, scale: f32) -> Option<Canvas> {
    let mut c = card(
        CARD_SIZE.0,
        CARD_SIZE.1,
        scale,
        [SURFACE, ACCENT_BORDER, ACCENT],
    )?;

    let picture = Rect::new(14.0, 13.0, 112.0, 63.0);
    c.panel(picture, 4.0, 0x0B0D10, LINE);
    match &clip.thumbnail {
        Some(image) => c.image(picture.inset(1.0), 3.0, image),
        None => icons::mark(&mut c, 58.0, 32.5, 24.0, LINE_STRONG, ACCENT_BORDER),
    }
    let duration = text::clock(clip.duration);
    let font = Font {
        size: 10.5,
        weight: 700,
    };
    let width = c.text_width(&duration, font);
    let badge = Rect::new(picture.x + 107.0 - width - 10.0, 57.0, width + 10.0, 15.0);
    c.panel(badge, 3.0, 0x0C0E12, 0x2F3642);
    c.text(
        Rect::new(badge.x + 5.0, badge.y, width, badge.h),
        &duration,
        font,
        TEXT,
    );

    let (title, icon) = match copy {
        Copy::Done => (t("Copiata per Discord"), Icon::Check),
        _ => (t("Clip salvata"), Icon::Check),
    };
    icons::draw(&mut c, icon, 136.0, 12.0, 14.0, ACCENT);
    c.text(Rect::new(155.0, 10.0, 150.0, 18.0), title, TITLE, TEXT);
    let name = clip.game.clone().unwrap_or_else(|| {
        let stem = clip.path.file_stem().unwrap_or_default();
        stem.to_string_lossy().into_owned()
    });
    // The size stays visible even when the name is long.
    let size = format!(" · {}", text::size(clip.bytes));
    let size_width = c.text_width(&size, DETAIL);
    let name_width = c.text_width(&name, DETAIL).min(170.0 - size_width);
    c.text(
        Rect::new(136.0, 27.0, name_width, 17.0),
        &name,
        DETAIL,
        MUTED,
    );
    let at = Rect::new(136.0 + name_width, 27.0, size_width, 17.0);
    c.text(at, &size, DETAIL, MUTED);

    if over == Some(Button::Close) {
        c.panel(CLOSE, 4.0, CONTROL, LINE_STRONG);
    }
    let cross = if over == Some(Button::Close) {
        TEXT
    } else {
        MUTED
    };
    icons::draw(
        &mut c,
        Icon::Close,
        CLOSE.x + 5.0,
        CLOSE.y + 5.0,
        12.0,
        cross,
    );

    let (label, icon, fill, border, ink) = match copy {
        Copy::Ready if over == Some(Button::Copy) => (
            t("Copia per Discord"),
            Icon::Copy,
            ACCENT_HOVER,
            ACCENT_HOVER,
            ACCENT_INK,
        ),
        Copy::Ready => (t("Copia per Discord"), Icon::Copy, ACCENT, ACCENT, ACCENT_INK),
        Copy::Working => (
            t("Preparo la clip…"),
            Icon::Copy,
            ACCENT_SOFT,
            ACCENT_BORDER,
            ACCENT_TEXT,
        ),
        Copy::Done => (t("Copiata"), Icon::Check, ACCENT_SOFT, ACCENT, ACCENT_TEXT),
    };
    c.panel(COPY, 6.0, fill, border);
    icons::draw(&mut c, icon, COPY.x + 10.0, COPY.y + 8.0, 12.0, ink);
    let font = Font {
        size: 11.5,
        weight: 700,
    };
    let at = Rect::new(COPY.x + 27.0, COPY.y, 115.0, COPY.h);
    c.text(at, label, font, ink);
    if let Some(key) = hotkeys::label(&Command::CopyLastClip) {
        let colors = if copy == Copy::Ready {
            [0x143F29, 0x143F29, 0xD6FBE7]
        } else {
            [0x214A36, 0x214A36, 0xB7F5D5]
        };
        let right = COPY.x + COPY.w - 8.0;
        key_chip(&mut c, (right, COPY.y + COPY.h / 2.0), &key, 10.5, colors);
    }
    Some(c)
}

fn paint_line(
    icon: Icon,
    title: &str,
    detail: Option<&str>,
    bad: bool,
    scale: f32,
) -> Option<Canvas> {
    let (colors, title_color, icon_color) = if bad {
        (
            [DANGER_SOFT, DANGER_BORDER, DANGER],
            DANGER_TITLE,
            DANGER_TEXT,
        )
    } else {
        ([SURFACE, LINE_STRONG, ACCENT], TEXT, ACCENT)
    };
    // Measured first, because the window is as wide as its words.
    let ruler = Canvas::new(1.0, 1.0, scale)?;
    let words = ruler
        .text_width(title, TITLE)
        .max(detail.map_or(0.0, |d| ruler.text_width(d, DETAIL)));
    let width = (words + 58.0).clamp(180.0, 420.0);
    let height = if detail.is_some() { LINE_HEIGHT } else { 40.0 };
    let mut c = card(width, height, scale, colors)?;
    icons::draw(&mut c, icon, 16.0, height / 2.0 - 8.0, 16.0, icon_color);
    let row = |y: f32, h: f32| Rect::new(42.0, y, width - 54.0, h);
    match detail {
        Some(detail) => {
            c.text(row(8.0, 18.0), title, TITLE, title_color);
            c.text(row(26.0, 17.0), detail, DETAIL, MUTED);
        }
        None => c.text(row(0.0, height), title, TITLE, title_color),
    }
    Some(c)
}

fn under_mouse(lp: LPARAM) -> Option<Button> {
    let (x, y) = popup::mouse(lp);
    with(|t| {
        let (x, y) = (x / t.scale, y / t.scale);
        match t.content {
            Content::Clip(_) if CLOSE.contains(x, y) => Some(Button::Close),
            Content::Clip(Copy::Ready) if COPY.contains(x, y) => Some(Button::Copy),
            _ => None,
        }
    })?
}

fn point(window: HWND, over: Option<Button>) {
    let changed = with(|t| std::mem::replace(&mut t.over, over) != over);
    if changed == Some(true) {
        redraw();
        // The person is using it: start counting again.
        if with(|t| t.phase == Phase::Still) == Some(true) {
            animate(window);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == TIMER_FRAME => frame(hwnd),
        WM_TIMER => hide(hwnd),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            popup::tell_when_mouse_leaves(hwnd);
            point(hwnd, under_mouse(lp));
        }
        WM_MOUSELEAVE => point(hwnd, None),
        WM_LBUTTONUP => match under_mouse(lp) {
            Some(Button::Close) => hide(hwnd),
            // This clip, even if a newer one arrives before the engine gets to it.
            Some(Button::Copy) => {
                if let Some(Some(clip)) = with(|t| t.clip.as_ref().map(|c| c.path.clone())) {
                    tray::send(Command::CopyClip(clip));
                }
            }
            None => {}
        },
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// Two short rising notes, made here instead of shipping a file.
fn play() {
    static SOUND: OnceLock<Vec<u8>> = OnceLock::new();
    let wav = SOUND.get_or_init(sound);
    unsafe {
        // SAFETY: Windows reads the sound after this returns, and it lives until the program ends.
        let _ = PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

fn sound() -> Vec<u8> {
    const RATE: u32 = 22_050;
    let note = |hz: f32, secs: f32| {
        let count = (RATE as f32 * secs) as u32;
        (0..count).map(move |i| {
            let t = i as f32 / RATE as f32;
            let fade = (t / 0.005).min(1.0) * (1.0 - t / secs);
            ((t * hz * std::f32::consts::TAU).sin() * fade * 5_000.0) as i16
        })
    };
    let samples: Vec<u8> = note(880.0, 0.07)
        .chain(note(1318.5, 0.14))
        .flat_map(i16::to_le_bytes)
        .collect();
    let mut wav = Vec::with_capacity(44 + samples.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    // PCM, one channel.
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    // Bytes per sample, bits per sample.
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(&samples);
    wav
}
