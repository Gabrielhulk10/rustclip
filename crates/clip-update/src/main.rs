//! Runs for a moment, started by the engine while nobody plays.
//!
//! - `check`: answers 10 when a new version is ready to be installed, 0 when there is none.
//! - `install`: starts the installer that is ready and answers 0. The installer closes the engine, replaces the
//!   programs and starts the engine again. With `--open` it shows its progress, and then the window of the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::{Command, ExitCode};

use clip_update::{Found, Updates, ADDRESS, KEY, THIS_VERSION};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let is = |a: &str| arguments.iter().any(|x| x == a);
    // A copy that was not installed must not install another one somewhere else.
    let installed = std::env::current_exe().is_ok_and(|exe| exe.with_file_name("unins000.exe").exists());
    if !installed {
        return answer(if is("install") { Err("not installed by the installer".into()) } else { Ok(Found::Nothing) });
    }
    let updates = Updates {
        address: ADDRESS.into(),
        key: KEY.into(),
        this_version: THIS_VERSION.into(),
        dir: clip_shared::paths::update_dir(),
    };
    answer(if is("check") {
        updates.check()
    } else if is("install") {
        let started = updates.install(|setup| {
            let mut command = Command::new(setup);
            // Setup reads the second one: see installer/setup.iss.
            command.args(if is("--open") { ["/SILENT", "/UPDATE=open"] } else { ["/VERYSILENT", "/UPDATE=quiet"] });
            command.args(["/SUPPRESSMSGBOXES", "/NORESTART"]).spawn().map(drop)
        });
        started.map(|()| Found::Nothing)
    } else {
        Err("use check or install".into())
    })
}

fn answer(result: clip_update::Result<Found>) -> ExitCode {
    match result {
        Ok(Found::Nothing) => ExitCode::SUCCESS,
        Ok(Found::Ready) => ExitCode::from(10),
        Err(e) => {
            // Only the last one: a PC that is offline would fill it.
            let now = clip_shared::paths::local_timestamp();
            let _ = std::fs::write(clip_shared::paths::update_log(), format!("{now} {e}\n"));
            ExitCode::FAILURE
        }
    }
}
