//! Where files live, and how clips are named.

use std::path::{Path, PathBuf};

use crate::APP_NAME;

/// Settings, library and temporary replay data.
pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join(APP_NAME)
}

pub fn settings_file() -> PathBuf {
    data_dir().join("settings.toml")
}

pub fn library_file() -> PathBuf {
    data_dir().join("library.db")
}

/// Compressed replay data when the buffer is on disk.
pub fn replay_dir() -> PathBuf {
    data_dir().join("replay")
}

/// This file exists while the player has sharing turned on. `clip-share.exe` then starts with the engine.
pub fn sharing_switch() -> PathBuf {
    data_dir().join("share").join("on")
}

/// A new version of the app, until it is installed.
pub fn update_dir() -> PathBuf {
    data_dir().join("update")
}

/// What the last searches for a new version ended with, when they failed.
pub fn update_log() -> PathBuf {
    data_dir().join("update.log")
}

/// While this file is in `update_dir`, the installer next to it is complete.
pub fn update_description(update_dir: &Path) -> PathBuf {
    update_dir.join("update.txt")
}

/// Smaller copies of clips, made for the clipboard.
pub fn copies_dir() -> PathBuf {
    data_dir().join("copies")
}

/// The Videos folder of the user, which Windows or OneDrive may have moved.
pub fn default_clips_dir() -> PathBuf {
    videos_dir().unwrap_or_else(data_dir).join(APP_NAME)
}

#[cfg(windows)]
fn videos_dir() -> Option<PathBuf> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: Windows allocates the string; it is copied and then freed once.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, HANDLE::default()).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0.cast()));
        s.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn videos_dir() -> Option<PathBuf> {
    None
}

/// `2026-12-25 01.30.22` in local time.
pub fn local_timestamp() -> String {
    #[cfg(windows)]
    {
        // SAFETY: the call takes nothing and returns a plain struct.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        crate::library::unix_now().to_string()
    }
}

/// Turns a game's name into a folder name that Windows accepts.
pub fn safe_name(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c }).take(60).collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = cleaned.trim_end_matches('.').trim_end();
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    if cleaned.is_empty() {
        "Desktop".into()
    } else if ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) || numbered("COM") || numbered("LPT") {
        format!("_{cleaned}")
    } else {
        cleaned.into()
    }
}

/// `<clips>/<game>/<game> <time>.mp4`, with a number when that name is taken.
pub fn new_clip_path(clips_dir: &Path, game: &str, timestamp: &str) -> PathBuf {
    let name = safe_name(game);
    let dir = clips_dir.join(&name);
    let first = dir.join(format!("{name} {timestamp}.mp4"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{name} {timestamp} ({n}).mp4")))
        .find(|p| !p.exists())
        .expect("a free number exists")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_valid_on_windows() {
        assert_eq!(safe_name("Tom Clancy's: Siege / X"), "Tom Clancy's Siege X");
        assert_eq!(safe_name("  ... "), "Desktop");
        assert_eq!(safe_name("con"), "_con");
        assert_eq!(safe_name("COM1.exe"), "_COM1.exe");
        assert_eq!(safe_name("Company"), "Company");
        assert_eq!(safe_name("Game."), "Game");
    }

    #[test]
    fn taken_names_get_a_number() {
        let root = std::env::temp_dir().join(format!("ciak-paths-{}", std::process::id()));
        let a = new_clip_path(&root, "CS2", "t");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::write(&a, b"").unwrap();
        assert_eq!(new_clip_path(&root, "CS2", "t").file_name().unwrap(), "CS2 t (2).mp4");
        std::fs::remove_dir_all(root).unwrap();
    }
}
