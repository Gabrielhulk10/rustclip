//! Which clips of this PC have a copy online. One small file for each, so that the window and
//! `clip-upload.exe` never write the same one. The library can show it without a network.

use std::io;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Clip, Visibility};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shared {
    /// The original.
    pub path: PathBuf,
    pub clip: String,
    pub visibility: Visibility,
    pub expires_at: Option<i64>,
    pub share_url: Option<String>,
}

impl Shared {
    pub fn new(path: &Path, clip: &Clip) -> Self {
        Self {
            path: path.to_owned(),
            clip: clip.id.clone(),
            visibility: clip.visibility,
            expires_at: clip.expires_at,
            share_url: clip.share_url.clone(),
        }
    }
}

/// The ones of one account.
#[derive(Debug, Clone)]
pub struct SharedClips(PathBuf);

impl SharedClips {
    /// `folder` is the app's, `account` is [`crate::Account::id`].
    pub fn open(folder: &Path, account: &str) -> Option<Self> {
        crate::http::part(account).ok().map(|account| Self(folder.join("online").join(account)))
    }

    fn file(&self, path: &Path) -> PathBuf {
        // Windows takes both cases for the same file.
        let name = Sha256::digest(path.to_string_lossy().to_lowercase().as_bytes());
        self.0.join(format!("{}.json", URL_SAFE_NO_PAD.encode(name)))
    }

    pub fn put(&self, shared: &Shared) -> io::Result<()> {
        std::fs::create_dir_all(&self.0)?;
        let file = self.file(&shared.path);
        // Never half a file, also if the PC turns off.
        let new = file.with_extension(std::process::id().to_string());
        std::fs::write(&new, serde_json::to_vec(shared)?)?;
        std::fs::rename(new, file)
    }

    pub fn remove(&self, path: &Path) -> io::Result<()> {
        match std::fs::remove_file(self.file(path)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Files that cannot be read are skipped.
    pub fn all(&self) -> Vec<Shared> {
        let Ok(files) = std::fs::read_dir(&self.0) else { return Vec::new() };
        let files = files.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "json"));
        files.filter_map(|p| serde_json::from_slice(&std::fs::read(p).ok()?).ok()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_for_each_clip() {
        let folder = std::env::temp_dir().join(format!("clip-online-shared-{}", std::process::id()));
        let list = SharedClips::open(&folder, "a1").unwrap();
        assert!(list.all().is_empty());
        let shared = |path: &str, clip: &str| Shared {
            path: path.into(),
            clip: clip.into(),
            visibility: Visibility::Friends,
            expires_at: Some(5),
            share_url: None,
        };
        list.put(&shared("C:/a.mp4", "x")).unwrap();
        list.put(&shared("c:/A.mp4", "y")).unwrap();
        list.put(&shared("C:/b.mp4", "z")).unwrap();
        let mut clips: Vec<_> = list.all().into_iter().map(|s| s.clip).collect();
        clips.sort();
        assert_eq!(clips, ["y", "z"]);
        assert!(SharedClips::open(&folder, "a2").unwrap().all().is_empty());
        list.remove(Path::new("C:/a.mp4")).unwrap();
        list.remove(Path::new("C:/never.mp4")).unwrap();
        assert_eq!(list.all().len(), 1);
        assert!(SharedClips::open(&folder, "../x").is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
