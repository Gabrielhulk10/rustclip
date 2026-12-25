//! A small log file next to the settings, for finding problems on other people's PCs.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 1 << 20;
static FILE: Mutex<Option<File>> = Mutex::new(None);

/// Starts writing to `path`. The previous log is kept once it is full.
pub fn open(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("old.log"));
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    *FILE.lock().unwrap_or_else(PoisonError::into_inner) = OpenOptions::new().create(true).append(true).open(path).ok();
}

/// Not for the capture and audio threads: it writes to disk.
pub fn write(text: &str) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Some(f) = FILE.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        let _ = writeln!(f, "{now} {text}");
    }
}
