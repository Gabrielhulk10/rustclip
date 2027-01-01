//! The few things asked directly of Windows.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use clip_lang::t;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{BOOL, FILETIME, HANDLE, HWND, LPARAM, RECT, SIZE, SYSTEMTIME, TRUE};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat24bppRGB,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IStream, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalUnlock, HeapOptimizeResources, HeapSetInformation, GMEM_MOVEABLE,
};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, SHCreateMemStream, IFileOpenDialog, IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, ShellExecuteW,
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, MONITORINFOF_PRIMARY, SW_SHOWNORMAL};

use crate::format::Local;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Gives the empty parts of the heaps back to Windows. The player and the graphics driver leave some behind.
pub fn give_back() {
    // HEAP_OPTIMIZE_RESOURCES_INFORMATION, which the crate does not have: version 1, no flags.
    let info = [1u32, 0];
    // SAFETY: the structure is read before the call returns. Without a heap it applies to all of them, and only
    // touches blocks that are already free.
    let _ = unsafe {
        HeapSetInformation(None, HeapOptimizeResources, Some(info.as_ptr().cast()), std::mem::size_of_val(&info))
    };
}

/// Seconds since 1970 as local time, daylight saving included.
pub fn local_time(unix: i64) -> Option<Local> {
    let ticks = u64::try_from(unix.checked_add(11_644_473_600)?).ok()?.checked_mul(10_000_000)?;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: both structs outlive the calls.
    unsafe {
        FileTimeToSystemTime(&file, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(Local { year: local.wYear, month: local.wMonth, day: local.wDay, hour: local.wHour, minute: local.wMinute })
}

pub struct Monitor {
    /// Such as `\\.\DISPLAY2`.
    pub name: String,
    pub width: i32,
    pub height: i32,
    pub main: bool,
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, std::ptr::addr_of_mut!(info).cast()).as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let end = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
            // SAFETY: the list below, alive during the whole enumeration.
            (*(list.0 as *mut Vec<Monitor>)).push(Monitor {
                name: String::from_utf16_lossy(&info.szDevice[..end]),
                width: r.right - r.left,
                height: r.bottom - r.top,
                main: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        TRUE
    }
    let mut list = Vec::new();
    // SAFETY: `add` is only called before EnumDisplayMonitors returns.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(std::ptr::addr_of_mut!(list) as isize));
    }
    list
}

pub fn bring_to_front(window: isize) {
    // SAFETY: plain call; a stale handle only fails.
    unsafe {
        let _ = SetForegroundWindow(HWND(window as *mut _));
    }
}

/// COM for the calling thread. It is never closed: the threads that use it live as long as the window.
pub fn init_com() {
    // SAFETY: plain call. An error means that the thread already has COM.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

/// COM for a thread that ends.
pub struct Com(());

impl Com {
    pub fn new() -> Option<Self> {
        // SAFETY: plain call. Only a success is closed.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok().then_some(Self(())) }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: closes what `new` opened. Keep the value on its thread.
        unsafe { CoUninitialize() }
    }
}

/// Width, height and three bytes a pixel.
pub type Rgb = (u32, u32, Vec<u8>);

/// A picture that came from the network, no larger than `max`. Windows' own decoders do the work. Needs COM.
pub fn decode_picture(bytes: &[u8], max: (u32, u32)) -> Option<Rgb> {
    // SAFETY: the stream copies the bytes; the buffer has the size that is passed.
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = SHCreateMemStream(Some(bytes))?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) {
            return None;
        }
        let scale = (f64::from(max.0) / f64::from(w)).min(f64::from(max.1) / f64::from(h)).min(1.0);
        let fit = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
        let (w, h) = (fit(w), fit(h));
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, w, h, WICBitmapInterpolationModeFant).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        let format = &GUID_WICPixelFormat24bppRGB;
        converter
            .Initialize(&scaler, format, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .ok()?;
        let mut rgb = vec![0; w as usize * h as usize * 3];
        converter.CopyPixels(std::ptr::null(), w * 3, &mut rgb).ok()?;
        Some((w, h, rgb))
    }
}

/// The picture of a clip as a JPEG. Needs COM.
pub fn encode_jpeg((w, h, rgb): &Rgb) -> Option<Vec<u8>> {
    // The encoder wants blue first.
    let bgr: Vec<u8> = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0]]).collect();
    // SAFETY: every buffer outlives the call that uses it and has the size that is passed.
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream: IStream = SHCreateMemStream(None)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()).ok()?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut()).ok()?;
        let frame = frame?;
        frame.Initialize(None).ok()?;
        frame.SetSize(*w, *h).ok()?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format).ok()?;
        if format != GUID_WICPixelFormat24bppBGR {
            return None;
        }
        frame.WritePixels(*h, *w * 3, &bgr).ok()?;
        frame.Commit().ok()?;
        encoder.Commit().ok()?;
        let mut size = 0;
        stream.Seek(0, STREAM_SEEK_END, Some(&mut size)).ok()?;
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut jpeg = vec![0; usize::try_from(size).ok()?];
        let mut read = 0;
        stream.Read(jpeg.as_mut_ptr().cast(), jpeg.len() as u32, Some(&mut read)).ok().ok()?;
        (read as usize == jpeg.len()).then_some(jpeg)
    }
}

/// Puts text in the clipboard.
pub fn copy_text(owner: isize, text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: the memory has room for the text, and belongs to Windows once SetClipboardData accepts it.
    unsafe {
        if OpenClipboard(HWND(owner as *mut _)).is_err() {
            return false;
        }
        let put = || {
            EmptyClipboard().ok()?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2).ok()?;
            let to = GlobalLock(memory).cast::<u16>();
            if to.is_null() {
                return None;
            }
            to.copy_from_nonoverlapping(text.as_ptr(), text.len());
            let _ = GlobalUnlock(memory);
            SetClipboardData(CF_UNICODETEXT, HANDLE(memory.0)).ok()
        };
        let done = put().is_some();
        let _ = CloseClipboard();
        done
    }
}

/// Asks for a folder. `None` when the person cancels.
pub fn pick_folder(owner: isize) -> Option<PathBuf> {
    pick(owner, t("Cartella delle clip"), true)
}

/// Asks for a song.
pub fn pick_song(owner: isize) -> Option<PathBuf> {
    pick(owner, t("Scegli la musica"), false)
}

fn pick(owner: isize, title: &str, folder: bool) -> Option<PathBuf> {
    // SAFETY: COM is ready on the window's thread; the returned string is copied and freed once.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let what = if folder { FOS_PICKFOLDERS } else { FOS_FILEMUSTEXIST };
        dialog.SetOptions(dialog.GetOptions().ok()? | what | FOS_FORCEFILESYSTEM).ok()?;
        if !folder {
            let music = HSTRING::from(t("Musica"));
            let songs = COMDLG_FILTERSPEC { pszName: PCWSTR(music.as_ptr()), pszSpec: w!("*.mp3;*.m4a;*.wav;*.flac;*.wma;*.aac") };
            dialog.SetFileTypes(&[songs]).ok()?;
        }
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.Show(HWND(owner as *mut _)).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0.cast()));
        path.map(PathBuf::from)
    }
}

/// Opens the file with the program the person uses for it.
pub fn open(path: &Path) -> bool {
    let path = wide(path);
    // SAFETY: the strings outlive the call. Above 32 means success.
    unsafe { ShellExecuteW(None, w!("open"), PCWSTR(path.as_ptr()), None, None, SW_SHOWNORMAL).0 as usize > 32 }
}

/// The picture Explorer shows for a video, as RGBA. Call `init_com` first on the same thread.
pub fn thumbnail(path: &Path, width: i32, height: i32) -> Option<(u32, u32, Vec<u8>)> {
    let path = wide(path);
    // SAFETY: the path outlives the call; the bitmap is freed once.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let size = SIZE { cx: width, cy: height };
        let bitmap = factory.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let pixels = pixels(bitmap);
        let _ = DeleteObject(bitmap);
        pixels
    }
}

unsafe fn pixels(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let header = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, ..Default::default() };
    let mut info = BITMAPINFO { bmiHeader: header, ..Default::default() };
    let screen = GetDC(None);
    let mut data = Vec::new();
    // The first call only fills in the size.
    let mut read = GetDIBits(screen, bitmap, 0, 0, None, &mut info, DIB_RGB_COLORS);
    let (w, h) = (info.bmiHeader.biWidth, info.bmiHeader.biHeight.abs());
    if read != 0 && w > 0 && h > 0 && w <= 4096 && h <= 4096 {
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: header.biSize,
            biWidth: w,
            biHeight: -h, // first row on top
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        data = vec![0; w as usize * h as usize * 4];
        read = GetDIBits(screen, bitmap, 0, h as u32, Some(data.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
    } else {
        read = 0;
    }
    ReleaseDC(None, screen);
    if read == 0 {
        return None;
    }
    // Clips are opaque: three bytes a pixel are enough.
    let count = data.len() / 4;
    for i in 0..count {
        let (b, g, r) = (data[i * 4], data[i * 4 + 1], data[i * 4 + 2]);
        data[i * 3..i * 3 + 3].copy_from_slice(&[r, g, b]);
    }
    data.truncate(count * 3);
    Some((w as u32, h as u32, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_survives_the_trip() {
        let _com = Com::new();
        let rgb: Vec<u8> = (0..64 * 36).flat_map(|_| [200, 40, 90]).collect();
        let jpeg = encode_jpeg(&(64, 36, rgb)).unwrap();
        assert!(jpeg.starts_with(&[0xff, 0xd8]));
        let (w, h, back) = decode_picture(&jpeg, (32, 32)).unwrap();
        assert_eq!((w, h, back.len()), (32, 18, 32 * 18 * 3));
        assert!([200i32, 40, 90].iter().zip(&back[300..303]).all(|(a, b)| (a - i32::from(*b)).abs() < 12), "{:?}", &back[300..303]);
        assert!(decode_picture(b"not a picture", (32, 32)).is_none());
    }

    #[test]
    fn there_is_one_main_monitor() {
        assert_eq!(monitors().iter().filter(|m| m.main).count(), 1);
    }

    #[test]
    fn local_time_is_within_a_day_of_utc() {
        // 2026-12-25 12:00 UTC
        let t = local_time(1_798_200_000).unwrap();
        assert_eq!((t.year, t.month), (2026, 12));
        assert!((24..=26).contains(&t.day));
        assert!(local_time(i64::MAX).is_none());
    }
}
