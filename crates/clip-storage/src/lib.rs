//! Replay buffer on disk and MP4 writer. Implements ReplayStore and ClipWriter.
//!
//! - [`DiskReplay`] keeps the last N seconds in temporary files, with a small and fixed amount of memory.
//! - [`Mp4Writer`] writes a clip or a long recording one packet at a time.
//! - [`Mp4Reader`] reads such a file back, one packet at a time.
//! - [`save_clip`] joins the two.

mod disk_replay;
mod mp4;
mod scratch;

pub use disk_replay::DiskReplay;
pub use mp4::{index_space, Mp4Reader, Mp4Writer, Sample};

use std::fs;
use std::path::{Path, PathBuf};

use clip_core::{ClipSnapshot, ClipWriter, ReplayStore, Result, StreamInfo, Ticks};

/// The replay buffer on disk. `dir` holds its temporary files and nothing else.
pub fn disk_replay(dir: &Path) -> Result<Box<dyn ReplayStore>> {
    Ok(Box::new(DiskReplay::new(dir)?))
}

/// Writer for a recording of unknown length. Its index does not stay in memory, and [`recover`] can save the file if
/// the program never gets to `finish`.
pub fn mp4_writer(path: &Path, info: &StreamInfo) -> Result<Box<dyn ClipWriter>> {
    mp4_clip_writer(path, info, 0)
}

/// Writer for a clip of about `expected` length. Puts the index at the start of the file, so that a shared clip
/// starts to play before it is fully downloaded. If the clip turns out longer, the index goes at the end.
pub fn mp4_clip_writer(path: &Path, info: &StreamInfo, expected: Ticks) -> Result<Box<dyn ClipWriter>> {
    Ok(Box::new(Mp4Writer::create(path, info, expected)?))
}

/// Completes the recordings that a crash or a power cut interrupted, in `dir` and in the folders directly inside it.
/// Returns the new files. They miss the last seconds, normally two to four.
///
/// Call it when the program starts, before it records. Files that another program is writing are left alone, and so is
/// everything that is not a recording of ours.
pub fn recover(dir: &Path) -> Vec<PathBuf> {
    let list =
        |dir: &Path| -> Vec<PathBuf> { fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect() };
    let mut files = list(dir);
    let inside: Vec<PathBuf> = files.iter().filter(|p| p.is_dir()).flat_map(|p| list(p)).collect();
    files.extend(inside);
    let is_partial = |p: &PathBuf| p.to_string_lossy().ends_with(".mp4.part") && p.is_file();
    files.iter().filter(|p| is_partial(p)).filter_map(|p| mp4::recover_file(p).ok()).collect()
}

/// Copies a snapshot into a writer and completes the file. Run it on its own thread: it reads and writes the disk.
/// On error the partial file is removed.
pub fn save_clip(mut snapshot: Box<dyn ClipSnapshot>, mut writer: Box<dyn ClipWriter>) -> Result<()> {
    while let Some(packet) = snapshot.next_packet()? {
        writer.write(&packet)?;
    }
    writer.finish()
}
