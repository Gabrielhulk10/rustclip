//! Talks to the running engine: `ctl <seconds> [command...]`. Prints every event.
//! Commands: save, status, record, mic, copy, bookmark, replay-on, replay-off, quit.
//! `replay-off replay-on` makes the engine stop and start everything that records.
use std::time::Duration;

use clip_core::{Command, SaveOrigin};
use clip_shared::{Client, APP_NAME};

fn main() {
    let mut args = std::env::args().skip(1);
    let seconds = args.next().and_then(|s| s.parse().ok()).expect("usage: ctl <seconds> [command...]");
    let client = Client::connect(APP_NAME, |event| println!("{event:?}")).expect("the engine is not running");
    for name in args {
        let command = match name.as_str() {
            "save" => Command::SaveReplay { origin: SaveOrigin::Interface },
            "status" => Command::GetStatus,
            "record" => Command::ToggleRecording,
            "mic" => Command::ToggleMicrophone,
            "replay-on" => Command::SetReplay(true),
            "replay-off" => Command::SetReplay(false),
            "bookmark" => Command::AddBookmark { label: None },
            "copy" => Command::CopyLastClip,
            "quit" => Command::Quit,
            other => panic!("unknown command {other}"),
        };
        client.send(&command).expect("send");
    }
    std::thread::sleep(Duration::from_secs(seconds));
}
