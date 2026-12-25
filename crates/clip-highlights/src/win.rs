//! The few things asked of Windows.

use std::ffi::{c_void, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use clip_core::{Error, Result};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID, SECURITY_FLAG_IGNORE_UNKNOWN_CA,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

const TIMEOUT_MS: i32 = 500;
const MAX_ANSWER: usize = 4 << 20;

/// Written by Steam each time it starts.
pub fn steam_dir() -> Option<PathBuf> {
    let mut value = [0u16; 512];
    let mut bytes = u32::try_from(size_of_val(&value)).ok()?;
    // SAFETY: `bytes` is the size of `value`, which outlives the call.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    result.ok().ok()?;
    let end = value.iter().position(|c| *c == 0)?;
    (end > 0).then(|| PathBuf::from(OsString::from_wide(&value[..end])))
}

/// The Documents folder, which Windows or OneDrive may have moved.
pub fn documents_dir() -> Option<PathBuf> {
    // SAFETY: Windows allocates the string; it is copied and then freed once.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Documents, KF_FLAG_DEFAULT, HANDLE::default()).ok()?;
        let path = PathBuf::from(OsString::from_wide(p.as_wide()));
        CoTaskMemFree(Some(p.0.cast()));
        Some(path)
    }
}

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() {
            return Err(Error::Other(windows::core::Error::from_win32().to_string()));
        }
        Ok(Self(handle))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and is closed once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

// SAFETY: WinHTTP handles can be used from any thread, one at a time.
unsafe impl Send for Handle {}

/// An HTTPS server of a game on this same PC. Its certificate is made by the game's company and Windows does not know
/// it. It is not checked: nothing secret is sent, and the answers only decide when to save a clip.
pub struct LocalServer {
    // Closed in this order.
    connection: Handle,
    _session: Handle,
}

impl LocalServer {
    pub fn open(port: u16) -> Result<Self> {
        // SAFETY: the strings outlive the calls, and `session` is closed after `connection`.
        unsafe {
            let session = WinHttpOpen(w!("Ciak"), WINHTTP_ACCESS_TYPE_NO_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
            let session = Handle::new(session)?;
            WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)
                .map_err(|e| Error::Other(e.to_string()))?;
            let connection = Handle::new(WinHttpConnect(session.0, w!("127.0.0.1"), port, 0))?;
            Ok(Self { connection, _session: session })
        }
    }

    /// The page, or `None` for anything but a 200.
    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        let path = HSTRING::from(path);
        // SAFETY: every buffer outlives its call and is passed with its own size.
        unsafe {
            let request = WinHttpOpenRequest(
                self.connection.0,
                w!("GET"),
                &path,
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            let request = Handle::new(request).ok()?;
            let ignore = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID;
            WinHttpSetOption(Some(request.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(&ignore.to_ne_bytes())).ok()?;
            WinHttpSendRequest(request.0, None, None, 0, 0, 0).ok()?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).ok()?;

            let (mut status, mut size) = (0u32, 4u32);
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status).cast()),
                &mut size,
                std::ptr::null_mut(),
            )
            .ok()?;
            if status != 200 {
                return None;
            }
            let (mut answer, mut chunk) = (Vec::new(), [0u8; 8192]);
            loop {
                let mut read = 0;
                WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read).ok()?;
                if read == 0 {
                    return Some(answer);
                }
                answer.extend_from_slice(&chunk[..read as usize]);
                if answer.len() > MAX_ANSWER {
                    return None;
                }
            }
        }
    }
}
