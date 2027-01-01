//! `clip-upload.exe`: reads one [`Job`] from standard input, does it and ends. A second line,
//! `cancel`, stops it. For development it takes the address of another server as its argument.

use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use clip_online::upload::{self, Job, Place, Progress};
use clip_online::{Error, Online, Result};

fn send(message: Progress) {
    if let Ok(line) = serde_json::to_string(&message) {
        let mut out = io::stdout().lock();
        // The window may be closed: the work still ends well.
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(done) => {
            send(done);
            ExitCode::SUCCESS
        }
        Err(e) => {
            // The whole reason is for the log of whoever started us.
            eprintln!("{e}");
            send(Progress::Failed { reason: e.code().to_owned() });
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<Progress> {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let job: Job = serde_json::from_str(&line).map_err(|e| Error::Local(e.into()))?;

    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = cancelled.clone();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(io::Result::ok) {
            if line == "cancel" {
                stop.store(true, Ordering::Relaxed);
            }
        }
    });

    let server = std::env::args().nth(1).unwrap_or_else(|| clip_online::SERVER.to_owned());
    let online = Online::open(clip_shared::APP_NAME, &server)?;
    let place = Place {
        exporter: std::env::current_exe()?.with_file_name(format!("clip-export{}", std::env::consts::EXE_SUFFIX)),
        folder: clip_shared::paths::data_dir().join("uploads"),
        data: clip_shared::paths::data_dir(),
        engine: clip_shared::APP_NAME.to_owned(),
    };
    upload::run(&online, &place, &job, &cancelled, &send)
}
