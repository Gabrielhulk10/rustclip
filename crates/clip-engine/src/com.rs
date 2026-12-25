//! Keeps COM running for as long as the process.

use windows::Win32::System::Com::CoIncrementMTAUsage;

use crate::log;

/// Call it once at the start, before any module.
///
/// Each session starts and stops COM on its own threads. Without this, the end of a session would close COM for the
/// whole process, while the `windows` crate keeps the factories of the Windows Runtime classes in global variables:
/// the next session would use them after they are gone and crash.
pub fn keep_com() {
    // SAFETY: no conditions. The returned cookie only serves to undo it, which never happens.
    if let Err(e) = unsafe { CoIncrementMTAUsage() } {
        log::write(&format!("COM: {e}"));
    }
}
