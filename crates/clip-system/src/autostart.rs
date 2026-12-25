//! Start with Windows, through the current user's `Run` key. Needs no administrator rights.

use clip_core::{Error, Result};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
    RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
};

use crate::APP_NAME;

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
/// Where Task Manager keeps the programs that the person switched off.
const APPROVED: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");

/// Registers the program that is running, so an app that was moved fixes its own entry.
pub fn set_autostart(on: bool) -> Result<()> {
    let name = HSTRING::from(APP_NAME);
    if !on {
        delete(RUN, &name)?;
        return delete(APPROVED, &name);
    }
    let exe = std::env::current_exe()?;
    let command: Vec<u16> = format!("\"{}\"", exe.display())
        .encode_utf16()
        .chain([0])
        .collect();
    check(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN,
            &name,
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            (command.len() * 2) as u32,
        )
    })?;
    // The person has just asked for it, so an older "off" in Task Manager no longer counts.
    delete(APPROVED, &name)
}

/// False also when the person switched it off in Task Manager.
pub fn autostart_enabled() -> bool {
    let name = HSTRING::from(APP_NAME);
    let mut state = [0u8; 12];
    let mut len = state.len() as u32;
    unsafe {
        let exists = RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            &name,
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        );
        let has_state = RegGetValueW(
            HKEY_CURRENT_USER,
            APPROVED,
            &name,
            RRF_RT_REG_BINARY,
            None,
            Some(state.as_mut_ptr().cast()),
            Some(&mut len),
        );
        // An odd first byte means switched off.
        let switched_off = has_state.is_ok() && state[0] % 2 == 1;
        exists.is_ok() && !switched_off
    }
}

fn delete(key: PCWSTR, name: &HSTRING) -> Result<()> {
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        other => check(other),
    }
}

fn check(code: WIN32_ERROR) -> Result<()> {
    code.ok()
        .map_err(|e| Error::Other(format!("start with Windows: {e}")))
}
