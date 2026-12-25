//! Puts a file on the clipboard, ready to paste in Discord or in a folder.
//!
//! Adapted from Rewind (`copy_file_to_clipboard` in `src/win_ffi.rs`), GPL-3.0-only.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use clip_core::{Error, Result};
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT_COPY};
use windows::Win32::UI::Shell::DROPFILES;

use crate::pump::failed;

/// Can wait up to half a second if another program is using the clipboard.
pub fn copy_file(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Err(Error::Io(format!("{} does not exist", path.display())));
    }
    // `canonicalize` would add `\\?\`, which many programs cannot paste.
    let path = std::path::absolute(path)?;
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    let mut files = unsafe {
        std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<DROPFILES>())
    }
    .to_vec();
    // The list of files ends with an empty name.
    for unit in path.as_os_str().encode_wide().chain([0, 0]) {
        files.extend_from_slice(&unit.to_le_bytes());
    }

    let _open = open()?;
    unsafe {
        EmptyClipboard().map_err(|e| failed("clipboard", e))?;
        put(CF_HDROP.0 as u32, &files)?;
        // Without this, pasting in a folder may move the clip away from the library.
        let effect = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        put(effect, &DROPEFFECT_COPY.0.to_le_bytes())
    }
}

struct Open;

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open() -> Result<Open> {
    let mut tries = 0;
    loop {
        match unsafe { OpenClipboard(HWND::default()) } {
            Ok(()) => return Ok(Open),
            Err(e) if tries == 25 => return Err(failed("clipboard busy", e)),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
        tries += 1;
    }
}

unsafe fn put(format: u32, data: &[u8]) -> Result<()> {
    let memory = GlobalAlloc(GMEM_MOVEABLE, data.len()).map_err(|e| failed("clipboard", e))?;
    let to = GlobalLock(memory).cast::<u8>();
    if to.is_null() {
        let _ = GlobalFree(memory);
        return Err(Error::Other("clipboard: no memory".into()));
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
    let _ = GlobalUnlock(memory);
    // From here the memory belongs to Windows, unless it refuses it.
    SetClipboardData(format, HANDLE(memory.0)).map_err(|e| {
        let _ = GlobalFree(memory);
        failed("clipboard", e)
    })?;
    Ok(())
}
