//! Takes pictures of a window or a monitor.
//!
//! Adapted from Rewind, `src/capture.rs`. There are two ways: Windows Graphics Capture (WGC), which follows a window
//! and can draw the cursor, and Desktop Duplication, which only sees a whole monitor. Windows 10 draws a yellow
//! border around whatever WGC captures, so there Desktop Duplication is used whenever it can do the job.

use clip_core::{CaptureTarget, Error, Result, Ticks, WindowId, TICKS_PER_SEC};
use windows::core::{h, Interface};
use windows::Foundation::Metadata::ApiInformation;
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
    GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D, D3D11_TEXTURE2D_DESC};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic};

use super::device::{self, Adapter, Monitor};
use super::pipeline::tuning;
use super::signal::now;
use super::{explain, WinResult};
use crate::geometry::{client_crop, is_usable, Rect};
use crate::stats::Front;

/// How long a capture that has just been opened may take to give its first picture.
const FIRST_PICTURE: Ticks = TICKS_PER_SEC;
/// Silence after which a window in front is captured anew. It doubles every time it does not help.
const SILENCE: Ticks = 2 * TICKS_PER_SEC;
const MAX_SILENCE: Ticks = 60 * TICKS_PER_SEC;
/// Pictures in a row that may fail before the capture is given up. One can fail while a window changes size.
const MAX_FAILURES: u32 = 60;

pub struct Capture {
    device: ID3D11Device,
    window: Option<WindowId>,
    monitor: Monitor,
    output: Option<IDXGIOutput>,
    hdr: bool,
    show_cursor: bool,
    source: Source,
    opened: Ticks,
    pictures: u32,
    last_picture: Ticks,
    silence: Ticks,
    /// Failures since the last good picture, all of them so far, and what the last one was.
    failures: u32,
    skipped: u32,
    last_failure: String,
}

enum Source {
    Wgc(Wgc),
    Duplication(Duplication),
}

/// What one look at the screen gave.
#[derive(Debug, PartialEq, Eq)]
pub enum Look {
    Picture,
    Nothing,
    /// The way of capturing changed: textures seen before are not coming back.
    Reopened,
    /// The window is gone.
    Closed,
}

fn has(property: &windows::core::HSTRING) -> bool {
    ApiInformation::IsPropertyPresent(h!("Windows.Graphics.Capture.GraphicsCaptureSession"), property).unwrap_or(false)
}

fn can_hide_border() -> bool {
    has(h!("IsBorderRequired"))
}

impl Capture {
    pub fn open(
        device: &ID3D11Device,
        adapter: &Adapter,
        target: &CaptureTarget,
        monitor: &Monitor,
        show_cursor: bool,
    ) -> Result<Self> {
        let window = match target {
            CaptureTarget::Window(id) => Some(*id),
            CaptureTarget::Monitor(_) => None,
        };
        // Desktop Duplication gives the picture of a rotated monitor lying on its side.
        let output = adapter.output.clone().filter(|o| !device::is_rotated(o));
        let whole_monitor = window.is_none_or(|w| device::covers_monitor(w, monitor));
        let duplicate = || match &output {
            Some(o) if whole_monitor => Duplication::open(device, o, adapter.hdr),
            _ => Err(windows::Win32::Foundation::E_NOTIMPL.into()),
        };
        let wgc = || Wgc::open(device, window, monitor, adapter.hdr, show_cursor);

        let source = if can_hide_border() && !tuning().duplication {
            wgc().map(Source::Wgc).or_else(|e| duplicate().map(Source::Duplication).map_err(|_| e))
        } else {
            duplicate().map(Source::Duplication).or_else(|_| wgc().map(Source::Wgc))
        }
        .map_err(explain("starting the screen capture"))?;

        let t = now();
        Ok(Self {
            device: device.clone(),
            window,
            monitor: monitor.clone(),
            output,
            hdr: adapter.hdr,
            show_cursor,
            source,
            opened: t,
            pictures: 0,
            last_picture: t,
            silence: SILENCE,
            failures: 0,
            skipped: 0,
            last_failure: String::new(),
        })
    }

    pub fn method(&self) -> &'static str {
        match self.source {
            Source::Wgc(_) => "Windows Graphics Capture",
            Source::Duplication(_) => "Desktop Duplication",
        }
    }

    /// False while the recorded window is behind another or minimised. Then Windows may give no new pictures.
    pub fn in_front(&self) -> bool {
        self.window.is_none_or(device::is_foreground)
    }

    /// Whose window is in front, for the log.
    pub fn front(&self) -> Front {
        device::front(self.window)
    }

    /// Pictures skipped because of an error, and the last error. Empty if there were none.
    pub fn trouble(&self) -> String {
        match self.skipped {
            0 => String::new(),
            n => format!(", {n} pictures skipped (last: {})", self.last_failure),
        }
    }

    /// Size of what will be recorded.
    pub fn size(&self) -> (u32, u32) {
        match &self.source {
            Source::Wgc(w) => {
                let size = (w.size.Width.max(0) as u32, w.size.Height.max(0) as u32);
                let crop = crop(self.window, size);
                (crop.w, crop.h)
            }
            Source::Duplication(d) => d.size,
        }
    }

    /// Gives the newest picture to `take`, if there is a new one. Never waits.
    pub fn look(&mut self, take: impl FnOnce(&ID3D11Texture2D, Rect) -> WinResult<()>) -> Result<Look> {
        let t = now();
        let mut converting = false;
        let take = |texture: &ID3D11Texture2D, crop: Rect| {
            converting = true;
            take(texture, crop)
        };
        let got = match &mut self.source {
            Source::Wgc(w) => w.look(self.window, take),
            // Duplication sees the whole monitor: while the game is behind something else, keep the last picture
            // instead of recording other programs.
            Source::Duplication(_) if self.window.is_some_and(|w| !device::is_foreground(w)) => Ok(false),
            Source::Duplication(d) => d.look(&self.device, take),
        };
        let got = match got {
            Ok(got) => got,
            Err(e) => {
                let doing = if converting { "converting a picture of the screen" } else { "capturing the screen" };
                self.fail(doing, e)?;
                false
            }
        };

        if got {
            self.failures = 0;
            self.pictures = self.pictures.saturating_add(1);
            self.last_picture = t;
            // The first picture always comes when a capture opens. Only the next ones prove that it works.
            if self.pictures > 1 {
                self.silence = SILENCE;
            }
            return Ok(Look::Picture);
        }
        if self.window.is_some_and(|w| !device::is_window(w)) {
            return Ok(Look::Closed);
        }
        if self.reopen_if_stuck(t) {
            return Ok(Look::Reopened);
        }
        Ok(Look::Nothing)
    }

    /// Lets a picture go, unless the graphics card is lost or it keeps happening.
    fn fail(&mut self, doing: &str, e: windows::core::Error) -> Result<()> {
        // SAFETY: plain query on a live object.
        unsafe { self.device.GetDeviceRemovedReason() }.map_err(explain(doing))?;
        let error = explain(doing)(e);
        self.failures += 1;
        self.skipped = self.skipped.saturating_add(1);
        self.last_failure = error.to_string();
        if self.failures > MAX_FAILURES || matches!(error, Error::DeviceLost(_)) {
            return Err(error);
        }
        Ok(())
    }

    /// WGC can go silent when a game changes fullscreen mode. A still picture looks the same from here, but then
    /// opening it again just gives the same picture, so trying does no harm.
    fn reopen_if_stuck(&mut self, t: Ticks) -> bool {
        if !matches!(self.source, Source::Wgc(_)) {
            return false;
        }
        let first_missing = self.pictures == 0 && t - self.opened > FIRST_PICTURE;
        let silent = self.pictures > 0
            && t - self.last_picture > self.silence
            && self.window.is_some_and(device::is_foreground)
            && can_hide_border();
        if first_missing {
            // Opening it did not help: look at the monitor instead, if the game fills it.
            let fills = self.window.is_none_or(|w| device::covers_monitor(w, &self.monitor));
            let duplication =
                self.output.as_ref().filter(|_| fills).and_then(|o| Duplication::open(&self.device, o, self.hdr).ok());
            self.opened = t;
            if let Some(d) = duplication {
                self.source = Source::Duplication(d);
                return true;
            }
        } else if silent {
            self.silence = (self.silence * 2).min(MAX_SILENCE);
            self.last_picture = t;
            if let Ok(w) = Wgc::open(&self.device, self.window, &self.monitor, self.hdr, self.show_cursor) {
                self.source = Source::Wgc(w);
                self.opened = t;
                self.pictures = 0;
                return true;
            }
        }
        false
    }
}

/// The part of the picture to record: all of it for a monitor, without title bar and borders for a window.
fn crop(window: Option<WindowId>, picture: (u32, u32)) -> Rect {
    let whole = Rect { x: 0, y: 0, w: picture.0, h: picture.1 };
    window.and_then(client_area).and_then(|c| client_crop(picture, c)).unwrap_or(whole)
}

/// Client area relative to the visible frame of the window, which is what WGC captures.
fn client_area(id: WindowId) -> Option<(i32, i32, i32, i32)> {
    let window = device::hwnd(id);
    let (mut client, mut frame, mut origin) = (RECT::default(), RECT::default(), POINT::default());
    // SAFETY: each call writes to a local variable of the size it expects.
    unsafe {
        if IsIconic(window).as_bool() {
            return None;
        }
        GetClientRect(window, &mut client).ok()?;
        DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut frame).cast(), size_of::<RECT>() as u32)
            .ok()?;
        ClientToScreen(window, &mut origin).ok().ok()?;
    }
    Some((origin.x - frame.left, origin.y - frame.top, client.right, client.bottom))
}

struct Wgc {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: IDirect3DDevice,
    format: DirectXPixelFormat,
    size: SizeInt32,
}

const POOL: i32 = 2;

impl Wgc {
    fn open(
        device: &ID3D11Device,
        window: Option<WindowId>,
        monitor: &Monitor,
        hdr: bool,
        show_cursor: bool,
    ) -> WinResult<Self> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: the handles come from Windows, and an old one only makes the call fail.
        let (item, device): (GraphicsCaptureItem, IDirect3DDevice) = unsafe {
            let item = match window {
                Some(w) => interop.CreateForWindow(device::hwnd(w))?,
                None => interop.CreateForMonitor(monitor.handle)?,
            };
            let dxgi: IDXGIDevice = device.cast()?;
            (item, CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?)
        };
        let size = item.Size()?;
        // On an HDR monitor the usual format cuts off everything brighter than SDR white.
        let format =
            if hdr { DirectXPixelFormat::R16G16B16A16Float } else { DirectXPixelFormat::B8G8R8A8UIntNormalized };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format, POOL, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // Closes the session if one of the next steps fails.
        let wgc = Self { pool, session, device, format, size };
        if can_hide_border() && wgc.session.SetIsBorderRequired(false).is_err() {
            let _ = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
                .and_then(|request| request.get());
            let _ = wgc.session.SetIsBorderRequired(false);
        }
        if has(h!("IsCursorCaptureEnabled")) {
            wgc.session.SetIsCursorCaptureEnabled(show_cursor)?;
        }
        if has(h!("MinUpdateInterval")) {
            // The default can hold back pictures. A limit close to our own frame rate would round up to a multiple
            // of the screen's: at 144 Hz, one picture every two refreshes, and a 60 fps video would then advance by
            // two or four refreshes instead of two or three. The pool is limit enough: Windows makes at most `POOL`
            // copies between two frames of ours.
            let interval = TimeSpan { Duration: TICKS_PER_SEC / 1000 };
            let _ = wgc.session.SetMinUpdateInterval(interval);
        }
        wgc.session.StartCapture()?;
        Ok(wgc)
    }

    fn look(
        &mut self,
        window: Option<WindowId>,
        take: impl FnOnce(&ID3D11Texture2D, Rect) -> WinResult<()>,
    ) -> WinResult<bool> {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(old) = newest.replace(frame) {
                let _ = old.Close();
            }
        }
        let Some(frame) = newest else {
            return Ok(false);
        };
        let result = self.deliver(&frame, window, take);
        let _ = frame.Close();
        result
    }

    fn deliver(
        &mut self,
        frame: &Direct3D11CaptureFrame,
        window: Option<WindowId>,
        take: impl FnOnce(&ID3D11Texture2D, Rect) -> WinResult<()>,
    ) -> WinResult<bool> {
        let content = frame.ContentSize()?;
        if content != self.size {
            // The window changed size and this picture is still cut to the old one. Skip it: the next is right.
            if content.Width > 0 && content.Height > 0 {
                self.pool.Recreate(&self.device, self.format, POOL, content)?;
                self.size = content;
            }
            return Ok(false);
        }
        let size = (content.Width as u32, content.Height as u32);
        if !is_usable(size) {
            return Ok(false);
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the surface of a capture frame is always a texture.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: writes to a local variable.
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Width < size.0 || desc.Height < size.1 {
            // Made before the pool got its new size: part of the picture is missing.
            return Ok(false);
        }
        take(&texture, crop(window, size))?;
        Ok(true)
    }
}

impl Drop for Wgc {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct Duplication {
    output: IDXGIOutput,
    hdr: bool,
    size: (u32, u32),
    /// `None` while Windows does not allow it, for example on the lock screen.
    active: Option<IDXGIOutputDuplication>,
    /// The first picture after opening is the whole desktop, even if Windows says that nothing changed.
    first: bool,
    retry_at: Ticks,
}

impl Duplication {
    fn open(device: &ID3D11Device, output: &IDXGIOutput, hdr: bool) -> WinResult<Self> {
        let active = duplicate(device, output, hdr)?;
        // SAFETY: plain query on a live object.
        let mode = unsafe { active.GetDesc() }.ModeDesc;
        Ok(Self {
            output: output.clone(),
            hdr,
            size: (mode.Width, mode.Height),
            active: Some(active),
            first: true,
            retry_at: 0,
        })
    }

    fn look(
        &mut self,
        device: &ID3D11Device,
        take: impl FnOnce(&ID3D11Texture2D, Rect) -> WinResult<()>,
    ) -> WinResult<bool> {
        if self.active.is_none() && now() >= self.retry_at {
            self.active = duplicate(device, &self.output, self.hdr).ok();
            self.first = true;
            self.retry_at = now() + TICKS_PER_SEC / 2;
        }
        let Some(active) = &self.active else {
            return Ok(false);
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: the out pointers are local, and every acquired frame is released below.
        unsafe {
            match active.AcquireNextFrame(0, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(_) => {
                    // Usually a change of resolution or fullscreen mode. If the GPU is really gone, the encoder
                    // or the next conversion says so.
                    self.active = None;
                    self.retry_at = now() + TICKS_PER_SEC / 20;
                    device.GetDeviceRemovedReason()?;
                    return Ok(false);
                }
            }
            // Zero means that only the mouse moved.
            let changed = std::mem::take(&mut self.first) || info.LastPresentTime != 0;
            let result = match resource.filter(|_| changed) {
                Some(r) => r.cast().and_then(|texture: ID3D11Texture2D| {
                    let mut desc = Default::default();
                    texture.GetDesc(&mut desc);
                    self.size = (desc.Width, desc.Height);
                    let whole = Rect { x: 0, y: 0, w: desc.Width, h: desc.Height };
                    take(&texture, whole).map(|()| true)
                }),
                None => Ok(false),
            };
            let _ = active.ReleaseFrame();
            result
        }
    }
}

fn duplicate(device: &ID3D11Device, output: &IDXGIOutput, hdr: bool) -> WinResult<IDXGIOutputDuplication> {
    // SAFETY: plain calls on live objects.
    unsafe {
        if hdr {
            let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
            let result = output.cast::<IDXGIOutput5>().and_then(|o| o.DuplicateOutput1(device, 0, &formats));
            if result.is_ok() {
                return result;
            }
        }
        output.cast::<IDXGIOutput1>()?.DuplicateOutput(device)
    }
}
