//! `clip-share.exe`. The window starts it, and the engine too if the player shares clips.
//! For development it takes the address of another server as its only argument.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::sync::Arc;
use std::time::Duration;

use clip_online::{Online, Result};
use clip_share::program::{self, Place};

fn main() {
    let server = std::env::args().nth(1).unwrap_or_else(|| clip_online::SERVER.to_owned());
    if let Err(e) = run(&server) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn run(server: &str) -> Result<()> {
    let online = Arc::new(Online::open(clip_shared::APP_NAME, server)?);
    let place = Place {
        folder: clip_shared::paths::data_dir().join("share"),
        pipe: clip_online::sharing::PIPE.to_owned(),
        engine: clip_shared::APP_NAME.to_owned(),
        network: Box::new(clip_share::public_network),
        idle: Duration::from_secs(30),
    };
    // Moving data takes little work: one thread leaves the others to the game.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?
        .block_on(program::run(online, place))
}
