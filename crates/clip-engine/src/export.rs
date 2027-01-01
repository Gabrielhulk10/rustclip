//! Runs `clip-export.exe`, so the memory for decoding and encoding is free again as soon as the job is over.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use clip_lang::t;
use clip_shared::{ExportJob, ExportProgress};

use crate::log;

fn failure() -> String {
    t("Non riesco a preparare la clip").into()
}

/// Makes a smaller copy of a clip.
pub trait Exporter: Send + Sync {
    /// Returns when the file is ready. The error is a text for the player.
    fn run(&self, job: &ExportJob) -> Result<(), String>;
    /// Stops the job that is running and refuses new ones. The engine is closing.
    fn cancel(&self);
}

pub struct ExportProgram {
    exe: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    child: Option<Child>,
    cancelled: bool,
}

impl ExportProgram {
    pub fn new(exe: PathBuf) -> Self {
        Self { exe, state: Mutex::default() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Exporter for ExportProgram {
    fn run(&self, job: &ExportJob) -> Result<(), String> {
        let failed = |e: &dyn std::fmt::Display| {
            log::write(&format!("export: {e}"));
            failure()
        };
        let mut line = serde_json::to_string(job).map_err(|e| failed(&e))?;
        line.push('\n');
        let mut command = Command::new(&self.exe);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // The game comes first.
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
            command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
        let (stdin, stdout, stderr) = {
            let mut state = self.state();
            if state.cancelled {
                return Err(failure());
            }
            let mut child = command.spawn().map_err(|e| failed(&e))?;
            let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
            state.child = Some(child);
            pipes
        };
        if let Some(mut stdin) = stdin {
            // If this fails the program has ended, and what it says below tells why.
            let _ = stdin.write_all(line.as_bytes());
        }
        let mut answer = None;
        for line in stdout.into_iter().flat_map(|out| BufReader::new(out).lines()).map_while(Result::ok) {
            match serde_json::from_str(&line) {
                Ok(ExportProgress::Percent(_)) | Err(_) => {}
                Ok(ExportProgress::Done { .. }) => answer = Some(Ok(())),
                Ok(ExportProgress::Failed { reason }) => answer = Some(Err(reason)),
            }
        }
        let mut detail = String::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_string(&mut detail);
        }
        // Its output has ended, so it is ending too.
        let child = self.state().child.take();
        let status = child.map(|mut c| c.wait());
        let answer = answer.unwrap_or_else(|| Err(failure()));
        if answer.is_err() {
            log::write(&format!("export failed ({status:?}): {}", detail.trim()));
        }
        answer
    }

    fn cancel(&self) {
        let mut state = self.state();
        state.cancelled = true;
        if let Some(child) = &mut state.child {
            let _ = child.kill();
        }
    }
}
