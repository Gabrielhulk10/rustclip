//! `clip-export.exe`: reads one [`ExportJob`] or [`EditJob`] from standard input, does it and ends.

use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clip_core::Error;
use clip_lang::t;
use clip_shared::{EditJob, ExportJob, ExportProgress};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(untagged)]
enum Job {
    Export(ExportJob),
    Edit(EditJob),
}

fn send(message: &ExportProgress) {
    if let Ok(line) = serde_json::to_string(message) {
        let mut out = io::stdout().lock();
        // If nobody listens any more, the work still ends well.
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    }
}

fn main() -> ExitCode {
    clip_lang::choose(&clip_shared::Settings::load(&clip_shared::paths::settings_file()).language);
    let mut line = String::new();
    let job = io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string());
    let job = job.and_then(|_| serde_json::from_str::<Job>(&line).map_err(|e| e.to_string()));
    let job = match job {
        Ok(job) => job,
        Err(e) => {
            eprintln!("bad job: {e}");
            send(&ExportProgress::Failed { reason: t("Esportazione non riuscita: richiesta non valida.").into() });
            return ExitCode::FAILURE;
        }
    };

    // A second try starts over, but the bar does not go back.
    let mut last = -1;
    let steps = Arc::new(AtomicU64::new(0));
    watch(steps.clone());
    let mut progress = |percent: u8| {
        steps.fetch_add(1, Ordering::Relaxed);
        if i32::from(percent) > last {
            last = percent.into();
            send(&ExportProgress::Percent(percent));
        }
    };
    let (result, output, copy_it) = match job {
        Job::Export(job) => (clip_media::export(&job, &mut progress), job.output, job.copy),
        Job::Edit(job) => (clip_media::export_edit(&job, &mut progress), job.output, job.copy),
    };
    match result {
        Ok(bytes) => {
            let copied = copy_it && copy(&output);
            send(&ExportProgress::Done { path: output, bytes, copied });
            ExitCode::SUCCESS
        }
        Err(e) => {
            // The technical reason is for the log of whoever started us.
            eprintln!("{e}");
            send(&ExportProgress::Failed { reason: reason(&e).into() });
            ExitCode::FAILURE
        }
    }
}

/// Ends the program if nothing moves for two minutes: a video driver can hang, and nobody may be there to cancel.
fn watch(steps: Arc<AtomicU64>) {
    thread::spawn(move || {
        let mut last = u64::MAX;
        loop {
            let now = steps.load(Ordering::Relaxed);
            if now == last {
                eprintln!("no progress for two minutes");
                send(&ExportProgress::Failed { reason: reason(&Error::DeviceLost(String::new())).into() });
                std::process::exit(1);
            }
            last = now;
            thread::sleep(Duration::from_secs(120));
        }
    });
}

fn reason(e: &Error) -> &'static str {
    match e {
        Error::Io(_) => t("Non riesco a leggere o scrivere il file. Controlla che ci sia spazio sul disco."),
        Error::Unsupported(m) if m.contains("music") => {
            t("Non riesco ad aprire la musica. Prova con un file MP3, M4A o WAV.")
        }
        Error::Unsupported(m) if m.contains("too long") => {
            t("La clip è troppo lunga per questa dimensione. Accorciala o scegli un limite più alto.")
        }
        Error::Unsupported(m) if m.contains("too short") => t("La parte scelta è troppo corta."),
        Error::Unsupported(_) => t("Questo PC non riesce a convertire la clip."),
        Error::DeviceLost(_) => t("La scheda video ha smesso di rispondere. Riprova."),
        _ => t("Esportazione non riuscita. La clip originale è intatta."),
    }
}

#[cfg(windows)]
fn copy(path: &std::path::Path) -> bool {
    clip_system::copy_file(path).map_err(|e| eprintln!("clipboard: {e}")).is_ok()
}

#[cfg(not(windows))]
fn copy(_: &std::path::Path) -> bool {
    false
}
