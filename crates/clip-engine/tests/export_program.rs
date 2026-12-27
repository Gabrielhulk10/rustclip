//! Talks to a stand-in for `clip-export.exe`.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clip_engine::{ExportProgram, Exporter};
use clip_shared::{ExportJob, ExportSize};

/// One test at a time: a program that another test starts while the script is being written would keep it open, and
/// Linux does not run a file that is open for writing.
static TURN: Mutex<()> = Mutex::new(());

fn program(name: &str, script: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("ciak-export-{name}-{}", std::process::id()));
    std::fs::write(&path, format!("#!/bin/sh\nread job\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn job() -> ExportJob {
    ExportJob {
        source: "a.mp4".into(),
        start_ms: 0,
        end_ms: None,
        size: ExportSize::MaxBytes(1),
        volumes: Vec::new(),
        output: "b.mp4".into(),
        copy: false,
    }
}

#[test]
fn success_failure_and_silence() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let run = |name, script| {
        let exe = program(name, script);
        let result = ExportProgram::new(exe.clone()).run(&job());
        let _ = std::fs::remove_file(exe);
        result
    };
    let done = r#"echo '{"percent":50}'; echo '{"done":{"path":"b.mp4","bytes":1,"copied":false}}'"#;
    assert_eq!(run("done", done), Ok(()));
    let failed = r#"echo detail >&2; echo '{"failed":{"reason":"Troppo lunga"}}'; exit 1"#;
    assert_eq!(run("failed", failed), Err("Troppo lunga".into()));
    assert!(run("silent", "exit 3").is_err());
    assert!(ExportProgram::new("/missing".into()).run(&job()).is_err());
}

#[test]
fn cancel_ends_the_program() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let exe = program("hang", "exec sleep 60");
    let exporter = Arc::new(ExportProgram::new(exe.clone()));
    let e = exporter.clone();
    let thread = std::thread::spawn(move || e.run(&job()));
    std::thread::sleep(Duration::from_millis(300));
    let start = std::time::Instant::now();
    exporter.cancel();
    assert!(thread.join().unwrap().is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(exporter.run(&job()).is_err());
    let _ = std::fs::remove_file(exe);
}
