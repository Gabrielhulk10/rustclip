//! The GPU, the monitor and how Windows shows it.
//!
//! Adapted from Rewind, `src/capture.rs` and `src/game_detector.rs`.

use clip_core::{CaptureTarget, Error, Result, WindowId};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Wdk::Graphics::Direct3D::{
    D3DKMTSetProcessSchedulingPriorityClass, D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH, D3DKMT_SCHEDULINGPRIORITYCLASS_NORMAL,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{CloseHandle, BOOL, HMODULE, HWND, LPARAM, POINT, RECT, TRUE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput, IDXGIOutput6,
    DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, DEVMODEW,
    ENUM_REGISTRY_SETTINGS, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindow};

use super::{explain, filled, WinResult};
use crate::geometry::is_usable;
use crate::stats::Front;

/// Reference white of an SDR picture on an HDR desktop when Windows does not say: 200 nits, where 1.0 is 80.
const DEFAULT_SDR_WHITE: f32 = 2.5;

pub fn hwnd(id: WindowId) -> HWND {
    HWND(id.0 as *mut _)
}

pub fn is_window(id: WindowId) -> bool {
    // SAFETY: any value is accepted, even the handle of a window that is gone.
    unsafe { IsWindow(hwnd(id)).as_bool() }
}

pub fn is_foreground(id: WindowId) -> bool {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow() == hwnd(id) }
}

/// Whose window the person is using. `game` is the one being recorded, if it is a window.
pub fn front(game: Option<WindowId>) -> Front {
    if game.is_none_or(is_foreground) {
        return Front::Game;
    }
    let mut path = [0u16; 512];
    let mut length = path.len() as u32;
    // SAFETY: the buffer has the length passed with it, and the handle is closed once.
    let found = unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).is_ok_and(|handle| {
            let read =
                QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length).is_ok();
            let _ = CloseHandle(handle);
            read
        })
    };
    // Only whether it is ours goes in the log, never which other program it is.
    let ours = found && String::from_utf16_lossy(&path[..length as usize]).to_lowercase().ends_with("\\clip-ui.exe");
    if ours {
        Front::Ours
    } else {
        Front::Other
    }
}

/// True for a game in fullscreen, exclusive or borderless.
pub fn covers_monitor(id: WindowId, monitor: &Monitor) -> bool {
    let mut w = RECT::default();
    // SAFETY: writes to a local variable.
    let ok = unsafe { GetWindowRect(hwnd(id), &mut w) }.is_ok();
    let m = monitor.area;
    ok && w.left <= m.left && w.top <= m.top && w.right >= m.right && w.bottom >= m.bottom
}

#[derive(Clone)]
pub struct Monitor {
    pub handle: HMONITOR,
    pub area: RECT,
    /// Device name, such as `\\.\DISPLAY1`, as Windows stores it.
    name: [u16; 32],
}

impl Monitor {
    fn from_handle(handle: HMONITOR) -> Option<Self> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `cbSize` says that the larger structure is there.
        let ok = unsafe { GetMonitorInfoW(handle, (&raw mut info).cast::<MONITORINFO>()).as_bool() };
        ok.then_some(Self { handle, area: info.monitorInfo.rcMonitor, name: info.szDevice })
    }

    pub fn of(target: &CaptureTarget) -> Result<Self> {
        // SAFETY: plain queries.
        let found = unsafe {
            match target {
                CaptureTarget::Window(id) if !is_window(*id) => {
                    return Err(Error::Other("the window is closed".into()));
                }
                CaptureTarget::Window(id) => Self::from_handle(MonitorFromWindow(hwnd(*id), MONITOR_DEFAULTTONEAREST)),
                CaptureTarget::Monitor(None) => {
                    Self::from_handle(MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY))
                }
                CaptureTarget::Monitor(Some(name)) => all_monitors().into_iter().find(|m| m.name() == *name),
            }
        };
        found.ok_or_else(|| Error::Other("monitor not found".into()))
    }

    /// Size of the desktop as the user set it, even while a fullscreen game has changed the resolution for itself.
    pub fn desktop_size(&self) -> (u32, u32) {
        let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        // SAFETY: the name ends with a zero, and `dmSize` says how large the structure is.
        let known =
            unsafe { EnumDisplaySettingsW(PCWSTR(self.name.as_ptr()), ENUM_REGISTRY_SETTINGS, &mut mode).as_bool() };
        let size = (mode.dmPelsWidth, mode.dmPelsHeight);
        if known && is_usable(size) {
            size
        } else {
            let side = |from: i32, to: i32| u32::try_from(to - from).unwrap_or(0).max(2);
            (side(self.area.left, self.area.right), side(self.area.top, self.area.bottom))
        }
    }

    fn name(&self) -> String {
        text(&self.name)
    }

    /// How bright this HDR desktop shows SDR white, where 1.0 is 80 nits.
    pub fn sdr_white(&self) -> f32 {
        self.query_sdr_white().unwrap_or(DEFAULT_SDR_WHITE)
    }

    fn query_sdr_white(&self) -> Option<f32> {
        // SAFETY: the buffers have the sizes Windows asked for, and each header states the size of its structure.
        unsafe {
            let (mut paths_len, mut modes_len) = (0, 0);
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len).ok().ok()?;
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len as usize];
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut paths_len,
                paths.as_mut_ptr(),
                &mut modes_len,
                modes.as_mut_ptr(),
                None,
            )
            .ok()
            .ok()?;
            paths.truncate(paths_len as usize);
            for path in &paths {
                let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: path.sourceInfo.adapterId,
                        id: path.sourceInfo.id,
                    },
                    ..Default::default()
                };
                if DisplayConfigGetDeviceInfo(&mut source.header) != 0 || source.viewGdiDeviceName != self.name {
                    continue;
                }
                let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                        size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                        adapterId: path.targetInfo.adapterId,
                        id: path.targetInfo.id,
                    },
                    ..Default::default()
                };
                if DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel > 0 {
                    return Some(white.SDRWhiteLevel as f32 / 1000.0);
                }
            }
            None
        }
    }
}

fn all_monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector passed below, and the calls happen before `EnumDisplayMonitors` returns.
        let list = unsafe { &mut *(list.0 as *mut Vec<Monitor>) };
        list.extend(Monitor::from_handle(m));
        TRUE
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: see `add`.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut list as isize)) };
    list
}

/// A GPU that could do the work.
pub struct Adapter {
    adapter: IDXGIAdapter1,
    pub name: String,
    pub vendor: u32,
    /// Identifies the GPU, so that the encoder comes from the same one.
    pub luid: [u8; 8],
    /// Present if the monitor is connected to this GPU.
    pub output: Option<IDXGIOutput>,
    pub hdr: bool,
}

/// The GPU that drives the monitor comes first, because there the picture does not have to move.
pub fn adapters(monitor: &Monitor) -> Result<Vec<Adapter>> {
    let mut found = Vec::new();
    // SAFETY: plain queries on live objects.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(explain("listing the graphics cards"))?;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let output = (0..)
                .map_while(|i| adapter.EnumOutputs(i).ok())
                .find(|o| o.GetDesc().is_ok_and(|d| d.Monitor == monitor.handle));
            let mut luid = [0; 8];
            luid[..4].copy_from_slice(&desc.AdapterLuid.LowPart.to_ne_bytes());
            luid[4..].copy_from_slice(&desc.AdapterLuid.HighPart.to_ne_bytes());
            found.push(Adapter {
                adapter,
                name: text(&desc.Description),
                vendor: desc.VendorId,
                luid,
                hdr: output.as_ref().is_some_and(is_hdr),
                output,
            });
        }
    }
    let hdr = found.iter().any(|a| a.hdr);
    for a in &mut found {
        a.hdr = hdr;
    }
    found.sort_by_key(|a| a.output.is_none());
    if found.is_empty() {
        return Err(Error::Unsupported("no graphics card found".into()));
    }
    Ok(found)
}

fn is_hdr(output: &IDXGIOutput) -> bool {
    // SAFETY: plain query on a live object.
    output
        .cast::<IDXGIOutput6>()
        .and_then(|o| unsafe { o.GetDesc1() })
        .is_ok_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
}

pub fn is_rotated(output: &IDXGIOutput) -> bool {
    // SAFETY: plain query on a live object.
    unsafe { output.GetDesc() }
        .is_ok_and(|d| d.Rotation != DXGI_MODE_ROTATION_IDENTITY && d.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED)
}

impl Adapter {
    /// `driver_threads` lets the driver make threads of its own, as it normally does.
    pub fn open(&self, driver_threads: bool) -> WinResult<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut device, mut context) = (None, None);
        let mut flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        if !driver_threads {
            flags |= D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
        }
        // SAFETY: the out pointers are local variables.
        unsafe {
            D3D11CreateDevice(
                &self.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let (device, context) = (filled(device)?, filled(context)?);
        // The encoder uses the device from its own threads.
        // SAFETY: plain call on a live object.
        let _ = unsafe { device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true) };
        Ok((device, context))
    }
}

/// Asks Windows to run our work on the graphics card before the game's, or goes back to normal. A game without a limit
/// on its frames keeps the card always busy, and each of ours would wait its turn. Our work is short, so the game
/// hardly notices. Returns what Windows accepted, for the log: the second part may need an administrator.
pub fn go_first(device: &ID3D11Device, first: bool) -> &'static str {
    let (thread, class) =
        if first { (7, D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH) } else { (0, D3DKMT_SCHEDULINGPRIORITYCLASS_NORMAL) };
    // SAFETY: plain calls, on a live object and on our own process.
    let (thread, process) = unsafe {
        (
            device.cast::<IDXGIDevice>().and_then(|d| d.SetGPUThreadPriority(thread)).is_ok(),
            D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), class).is_ok(),
        )
    };
    match (thread, process) {
        (true, true) => "thread and process",
        (true, false) => "thread",
        (false, true) => "process",
        (false, false) => "refused",
    }
}

/// Text up to the first zero, as Windows stores it in fixed-size fields.
pub fn text(field: &[u16]) -> String {
    let end = field.iter().position(|c| *c == 0).unwrap_or(field.len());
    String::from_utf16_lossy(&field[..end])
}
