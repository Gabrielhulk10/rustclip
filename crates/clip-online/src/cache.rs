//! Temporary copies of friends' clips. The oldest go when room is needed.

use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// One folder. The program that uses it is the only one that writes there.
pub struct Cache {
    folder: PathBuf,
    max: AtomicU64,
}

/// Clip ids are UUIDs. Anything else could be a path that leads out of the folder.
fn is_id(clip: &str) -> bool {
    clip.len() == 36 && clip.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

impl Cache {
    pub fn open(folder: PathBuf, max: u64) -> io::Result<Self> {
        std::fs::create_dir_all(&folder)?;
        Ok(Self { folder, max: AtomicU64::new(max) })
    }

    /// Takes effect with the next download.
    pub fn set_max(&self, max: u64) {
        self.max.store(max, Ordering::Relaxed);
    }

    pub fn finished(&self, clip: &str) -> Option<PathBuf> {
        is_id(clip).then(|| self.folder.join(format!("{clip}.mp4")))
    }

    pub fn partial(&self, clip: &str) -> Option<PathBuf> {
        is_id(clip).then(|| self.folder.join(format!("{clip}.part")))
    }

    pub fn find(&self, clip: &str) -> Option<PathBuf> {
        self.finished(clip).filter(|p| p.is_file())
    }

    pub fn used(&self) -> io::Result<u64> {
        std::fs::read_dir(&self.folder)?.map(|f| Ok(f?.metadata()?.len())).sum()
    }

    pub fn clear(&self, keep: &HashSet<String>) -> io::Result<()> {
        for file in std::fs::read_dir(&self.folder)? {
            let path = file?.path();
            if path.file_stem().is_some_and(|id| !keep.contains(id.to_string_lossy().as_ref())) {
                // Open in the player: it goes the next time.
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(())
    }

    /// Makes room for `bytes`, without touching the copies of `keep`. False if it can never fit.
    pub fn make_room(&self, bytes: u64, keep: &str) -> io::Result<bool> {
        let max = self.max.load(Ordering::Relaxed);
        if bytes > max {
            return Ok(false);
        }
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for file in std::fs::read_dir(&self.folder)? {
            let file = file?;
            let about = file.metadata()?;
            if about.is_file() && !file.file_name().to_string_lossy().starts_with(keep) {
                files.push((about.modified()?, about.len(), file.path()));
            }
        }
        files.sort();
        let mut used: u64 = files.iter().map(|f| f.1).sum();
        for (_, size, path) in files {
            if used + bytes <= max {
                break;
            }
            // Open in the player: it goes the next time.
            if std::fs::remove_file(path).is_ok() {
                used -= size;
            }
        }
        Ok(used + bytes <= max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_the_oldest_and_stays_in_its_folder() {
        let folder = std::env::temp_dir().join(format!("clip-online-cache-{}", std::process::id()));
        let cache = Cache::open(folder.clone(), 100).unwrap();
        let id = |n: u8| format!("00000000-0000-0000-0000-0000000000{n:02}");
        for n in 1..=3 {
            std::fs::write(cache.finished(&id(n)).unwrap(), [0; 30]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(cache.make_room(40, &id(4)).unwrap());
        assert!(cache.find(&id(1)).is_none() && cache.find(&id(2)).is_some());
        assert!(!cache.make_room(101, &id(4)).unwrap());
        assert!(cache.find(&id(3)).is_some());
        assert_eq!(cache.used().unwrap(), 60);
        cache.clear(&HashSet::from([id(3)])).unwrap();
        assert!(cache.find(&id(2)).is_none() && cache.find(&id(3)).is_some());
        for bad in ["..", "../../../../../../../../../../windows", "", "a/b"] {
            assert!(cache.finished(bad).is_none());
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
