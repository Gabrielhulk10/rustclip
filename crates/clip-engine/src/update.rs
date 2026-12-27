//! Runs `clip-update.exe`, so that this program never holds what it takes to talk to a server.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::log;

/// What `clip-update check` answers when a new version waits to be installed.
const READY: i32 = 10;

pub trait Updater: Send + Sync {
    /// True when a new version is ready to be installed.
    fn check(&self) -> bool;
    /// True when the installer started: it closes this program, and starts the new one. `open` shows the window then.
    fn install(&self, open: bool) -> bool;
}

pub struct UpdateProgram(PathBuf);

impl UpdateProgram {
    pub fn new(exe: PathBuf) -> Self {
        Self(exe)
    }

    fn run(&self, arguments: &[&str]) -> Option<i32> {
        let mut command = Command::new(&self.0);
        command.args(arguments).stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        // Nothing is read from it: the installer that it starts would keep the pipe open. It has a log of its own.
        match command.stdout(Stdio::null()).stderr(Stdio::null()).status() {
            Ok(status) => {
                log::write(&format!("update {}: {:?}", arguments.join(" "), status.code()));
                status.code()
            }
            Err(e) => {
                log::write(&format!("update {}: {e}", arguments.join(" ")));
                None
            }
        }
    }
}

impl Updater for UpdateProgram {
    fn check(&self) -> bool {
        self.run(&["check"]) == Some(READY)
    }

    fn install(&self, open: bool) -> bool {
        self.run(if open { &["install", "--open"] } else { &["install"] }) == Some(0)
    }
}
