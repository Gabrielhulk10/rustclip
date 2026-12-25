//! Follows one game and prints the clips it would save: `segui cs2.exe`. Changes no settings of the games unless
//! `--imposta` is added; `--togli` takes them away again.

use std::time::Duration;

use clip_core::{GameInfo, WindowId};
use clip_highlights::{watch, Options};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    let Some(exe) = args.iter().find(|a| !a.starts_with("--")) else {
        println!("Uso: segui <programma del gioco> [--imposta | --togli]");
        return;
    };
    let name = if exe.starts_with("java") { "Minecraft" } else { exe };
    let print =
        |h: clip_highlights::Highlight| println!("CLIP: {} ({} s)", h.label, h.length / clip_core::TICKS_PER_SEC);
    let watch = watch(Box::new(print), Box::new(|line| println!("{line}"))).expect("thread");
    let all = clip_highlights::Game::ALL.map(|g| g.id().to_owned());
    let set_up_games = if has("--imposta") { all.to_vec() } else { Vec::new() };
    watch.set_options(Options { set_up_games, on: !has("--togli"), ..Options::default() });
    watch.set_game(Some(GameInfo { window: WindowId(1), pid: 1, exe: exe.clone(), name: name.into() }));
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}
