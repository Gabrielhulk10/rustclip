use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::Agent;

use crate::{Description, Result, Version};

const MAX_DESCRIPTION: u64 = 64 << 10;
/// An installer that does not manage to replace this version is not started for ever.
const MAX_TRIES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// An installer is in the folder, checked.
    Ready,
}

/// Where new versions come from, and the folder where the next one waits.
pub struct Updates {
    /// The page of the releases, without a trailing slash.
    pub address: String,
    pub key: String,
    pub this_version: String,
    pub dir: PathBuf,
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Updates {
    fn description(&self) -> PathBuf {
        clip_shared::paths::update_description(&self.dir)
    }

    fn setup(&self) -> PathBuf {
        self.dir.join("setup.exe")
    }

    fn tries(&self) -> PathBuf {
        self.dir.join("tries")
    }

    fn tried(&self) -> usize {
        fs::read(self.tries()).map_or(0, |t| t.len())
    }

    fn is_newer(&self, d: &Description) -> Result<bool> {
        Ok(Version::read(&d.version)? > Version::read(&self.this_version)?)
    }

    /// Looks for a new version, and downloads it unless it is already here.
    pub fn check(&self) -> Result<Found> {
        if self.key.trim().is_empty() {
            return Ok(Found::Nothing);
        }
        let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
        let agent = Agent::config_builder()
            .tls_config(tls)
            .https_only(self.address.starts_with("https://"))
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_global(Some(Duration::from_secs(1200)))
            .user_agent(concat!("clip-update/", env!("CARGO_PKG_VERSION")))
            .build()
            .new_agent();

        let answer = agent.get(format!("{}/latest/download/update.txt", self.address)).call().map_err(text)?;
        // Nothing published yet.
        if answer.status() == 404 {
            return Ok(Found::Nothing);
        }
        if !answer.status().is_success() {
            return Err(format!("description: status {}", answer.status()));
        }
        let mut signed = String::new();
        answer.into_body().into_reader().take(MAX_DESCRIPTION).read_to_string(&mut signed).map_err(text)?;
        let new = Description::read(&signed, &self.key)?;
        if !self.is_newer(&new)? {
            self.forget();
            return Ok(Found::Nothing);
        }
        if fs::read_to_string(self.description()).is_ok_and(|old| old == signed) {
            if self.tried() >= MAX_TRIES {
                return Ok(Found::Nothing);
            }
            if File::open(self.setup()).is_ok_and(|f| is_whole(f, &new)) {
                return Ok(Found::Ready);
            }
        }

        self.forget();
        fs::create_dir_all(&self.dir).map_err(text)?;
        let answer = agent.get(format!("{}/download/v{}/{}", self.address, new.version, new.file)).call();
        let answer = answer.map_err(text)?;
        if !answer.status().is_success() {
            return Err(format!("installer: status {}", answer.status()));
        }
        let mut file = File::create(self.setup()).map_err(text)?;
        // One byte more is enough to see that it is another file.
        std::io::copy(&mut answer.into_body().into_reader().take(new.bytes + 1), &mut file).map_err(text)?;
        file.sync_all().map_err(text)?;
        drop(file);
        if !File::open(self.setup()).is_ok_and(|f| is_whole(f, &new)) {
            self.forget();
            return Err("the installer is not the one that was signed".into());
        }
        // Last, and in one step: while it is there, so is the installer.
        let half = self.dir.join("update.tmp");
        fs::write(&half, &signed).map_err(text)?;
        fs::rename(half, self.description()).map_err(text)?;
        Ok(Found::Ready)
    }

    /// Checks the installer that waits in the folder again, then gives it to `start`.
    pub fn install(&self, start: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<()> {
        let signed = fs::read_to_string(self.description()).map_err(text)?;
        let new = Description::read(&signed, &self.key).and_then(|d| Ok((self.is_newer(&d)?, d)));
        let new = match new {
            Ok((true, d)) => d,
            Ok((false, _)) => {
                self.forget();
                return Err("already installed".into());
            }
            Err(e) => {
                self.forget();
                return Err(e);
            }
        };
        if self.tried() >= MAX_TRIES {
            return Err(format!("version {} failed {MAX_TRIES} times", new.version));
        }
        // Held until it runs, so that nobody changes it after the check.
        let file = open_locked(&self.setup()).map_err(text)?;
        if !is_whole(&file, &new) {
            drop(file);
            self.forget();
            return Err("the installer changed".into());
        }
        // Before the start: the installer may end this program and the engine at any time.
        let tries = File::options().create(true).append(true).open(self.tries());
        tries.and_then(|mut f| f.write_all(b".")).map_err(text)?;
        start(&self.setup()).map_err(text)
    }

    /// An installer that is still closing cannot be deleted. The next check does it.
    fn forget(&self) {
        // First, so that half a folder never looks ready.
        let _ = fs::remove_file(self.description());
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn open_locked(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

fn is_whole(mut file: impl Read, d: &Description) -> bool {
    let mut hash = Sha256::new();
    let read = std::io::copy(&mut file, &mut hash);
    let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    read.is_ok_and(|n| n == d.bytes) && hash == d.sha256
}
