//! Reads what a game adds to its log file.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Most that is read at once. What a log adds beyond this in one second is not worth following.
const MAX_READ: u64 = 1 << 20;
/// A log untouched for this long belongs to an earlier game.
const FRESH: Duration = Duration::from_secs(600);

pub struct Tail {
    path: PathBuf,
    offset: u64,
    /// The beginning of a line that is still being written.
    rest: Vec<u8>,
}

impl Tail {
    /// Starts from the end: what is already there is old.
    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        let offset = File::open(&path)?.metadata()?.len();
        Ok(Self { path, offset, rest: Vec::new() })
    }

    pub fn lines(&mut self, mut on_line: impl FnMut(&str)) {
        let Ok(mut file) = File::open(&self.path) else { return };
        let Ok(len) = file.metadata().map(|m| m.len()) else { return };
        if len < self.offset {
            // A new file with the same name.
            self.offset = 0;
            self.rest.clear();
        }
        if len - self.offset > MAX_READ {
            self.offset = len - MAX_READ;
            self.rest.clear();
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let Ok(read) = file.take(MAX_READ).read_to_end(&mut self.rest) else { return };
        self.offset += read as u64;
        let end = self.rest.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        for line in self.rest[..end].split(|b| *b == b'\n') {
            if !line.is_empty() {
                on_line(text(line).trim_end());
            }
        }
        self.rest.drain(..end);
        if self.rest.len() as u64 > MAX_READ {
            self.rest.clear();
        }
        self.rest.shrink_to(4096);
    }
}

/// Java before 18 writes its log in the Windows code page, newer versions in UTF-8.
pub fn text(line: &[u8]) -> String {
    match std::str::from_utf8(line) {
        Ok(s) => s.to_owned(),
        Err(_) => line.iter().map(|b| char::from(*b)).collect(),
    }
}

/// The file written last, if a running game can be the one writing it.
pub fn newest(files: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    // Not the time from the folder listing: Windows leaves it behind while the file is open.
    let changed = |p: &PathBuf| File::open(p).and_then(|f| f.metadata()?.modified()).ok();
    let (time, path) = files.into_iter().filter_map(|p| Some((changed(&p)?, p))).max()?;
    let old = SystemTime::now().duration_since(time).is_ok_and(|age| age > FRESH);
    (!old).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn follows_whole_lines_and_new_files() {
        let path = std::env::temp_dir().join(format!("clip-tail-{}.log", std::process::id()));
        std::fs::write(&path, "old\n").unwrap();
        let mut tail = Tail::open(path.clone()).unwrap();
        let mut read = |more: &[u8]| {
            File::options().append(true).open(&path).unwrap().write_all(more).unwrap();
            let mut out = Vec::new();
            tail.lines(|l| out.push(l.to_owned()));
            out
        };
        assert_eq!(read(b"one\r\ntw"), ["one"]);
        assert_eq!(read(b"o\n\xE8 stato\n"), ["two", "è stato"]);
        assert!(read(b"").is_empty());
        std::fs::write(&path, "new\n").unwrap();
        let mut out = Vec::new();
        tail.lines(|l| out.push(l.to_owned()));
        assert_eq!(out, ["new"]);
        assert_eq!(newest([path.clone()]), Some(path.clone()));
        std::fs::remove_file(path).unwrap();
    }
}
