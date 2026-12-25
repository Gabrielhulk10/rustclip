//! Which file belongs to which shared clip. Known to this PC only: friends and the
//! server never see a path, and nothing outside this list can be sent.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub bytes: u64,
    modified: u64,
}

impl Entry {
    pub fn new(path: &Path) -> io::Result<Self> {
        let about = std::fs::metadata(path)?;
        let modified = about.modified()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        Ok(Self { path: path.to_owned(), bytes: about.len(), modified })
    }
}

pub struct Catalog {
    file: PathBuf,
    entries: Mutex<HashMap<String, Entry>>,
}

impl Catalog {
    pub fn open(file: PathBuf) -> io::Result<Self> {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let entries = match std::fs::read(&file) {
            Ok(text) => serde_json::from_slice(&text)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { file, entries: Mutex::new(entries) })
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, entries: &HashMap<String, Entry>) -> io::Result<()> {
        let new = self.file.with_extension("new");
        std::fs::write(&new, serde_json::to_vec(entries)?)?;
        std::fs::rename(new, &self.file)
    }

    pub fn add(&self, clip: &str, entry: Entry) -> io::Result<()> {
        let mut entries = self.entries();
        entries.insert(clip.to_owned(), entry);
        self.write(&entries)
    }

    pub fn remove(&self, clip: &str) -> io::Result<()> {
        let mut entries = self.entries();
        if entries.remove(clip).is_some() {
            self.write(&entries)
        } else {
            Ok(())
        }
    }

    /// The file of a clip, if it is still the one that was shared.
    pub fn find(&self, clip: &str) -> Option<Entry> {
        let entry = self.entries().get(clip).cloned()?;
        (Entry::new(&entry.path).ok()? == entry).then_some(entry)
    }
}
