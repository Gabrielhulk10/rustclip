//! Whole matches, with small stand-ins for the games: they write the same files and use the same ports.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use clip_core::{GameInfo, WindowId, TICKS_PER_SEC};
use clip_highlights::{watch_in, Highlight, Options, Places, Watch};
use serde_json::{json, Value};

const GSI: &str = "127.0.0.1:43917";

struct Pc {
    root: PathBuf,
    watch: Watch,
    clips: Receiver<Highlight>,
}

impl Pc {
    fn new(name: &str, files: &[(&str, &str)], options: Options) -> Self {
        let root = std::env::temp_dir().join(format!("clip-highlights-{name}-{}", std::process::id()));
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let places = Places {
            steam: root.join("steam"),
            documents: root.join("documents"),
            program_data: root.join("programdata"),
            roaming: root.join("roaming"),
            local: root.join("local"),
            home: root.join("home"),
        };
        let (tx, clips) = channel();
        let on_clip = Box::new(move |h| drop(tx.send(h)));
        let watch = watch_in(places, on_clip, Box::new(|line| println!("{line}"))).unwrap();
        watch.set_options(options);
        Self { root, watch, clips }
    }

    fn play(&self, exe: &str, name: &str) {
        self.watch.set_game(Some(GameInfo { window: WindowId(7), pid: 7, exe: exe.into(), name: name.into() }));
    }

    /// Closing the game delivers what is pending.
    fn close_game(&self) -> Vec<String> {
        wait();
        self.watch.set_game(None);
        wait();
        self.clips.try_iter().map(|h| h.label).collect()
    }

    fn append(&self, path: &str, line: &str) {
        let mut file = fs::File::options().append(true).open(self.root.join(path)).unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.join(path)).ok()
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Longer than one look at the game.
fn wait() {
    std::thread::sleep(Duration::from_millis(1300));
}

fn allowed() -> Options {
    Options { set_up_games: vec!["cs2".into(), "dota2".into(), "rocket_league".into()], ..Options::default() }
}

fn post(body: &Value) -> bool {
    let body = body.to_string();
    let mut s = TcpStream::connect(GSI).unwrap();
    // In two pieces, as the game may do.
    write!(s, "POST / HTTP/1.1\r\nHost: x\r\ncontent-length: {}\r\n\r\n", body.len()).unwrap();
    s.write_all(body.as_bytes()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut answer = String::new();
    let _ = s.read_to_string(&mut answer);
    answer.starts_with("HTTP/1.1 200")
}

const CS2_CFG: &str = "steam/steamapps/common/Counter-Strike Global Offensive/game/csgo/cfg";
const DOTA_CFG: &str = "steam/steamapps/common/dota 2 beta/game/dota/cfg";
const OURS: &str = "gamestate_integration_ciak.cfg";

/// One test, because both games use the same port.
#[test]
fn valve_games() {
    let files = [(&*format!("{CS2_CFG}/x.cfg"), ""), (&*format!("{DOTA_CFG}/x.cfg"), "")];
    let pc = Pc::new("valve", &files, allowed());
    pc.play("cs2.exe", "Counter-Strike 2");
    wait();
    let cfg = pc.read(&format!("{CS2_CFG}/{OURS}")).expect("our file");
    let token = cfg.split("\"token\" \"").nth(1).unwrap().split('"').next().unwrap();
    let state = |token: &str, kills: u32, phase: &str| {
        json!({
            "auth": { "token": token }, "provider": { "appid": 730, "steamid": "1" },
            "map": { "mode": "competitive", "phase": phase, "team_ct": { "score": 13 }, "team_t": { "score": 2 } },
            "player": { "steamid": "1", "team": "CT", "state": { "round_kills": kills }, "match_stats": { "deaths": 0 } }
        })
    };
    assert!(post(&state(token, 0, "live")));
    post(&state("falso", 9, "live"));
    post(&state(token, 1, "live"));
    post(&state(token, 3, "live"));
    // Left to end by itself once: the length is what came before, the fight, and what came after.
    let clip = pc.clips.recv_timeout(Duration::from_secs(12)).unwrap();
    assert_eq!(clip.label, "Tripla uccisione");
    assert!((23..=26).contains(&(clip.length / TICKS_PER_SEC)), "{}", clip.length);
    post(&state(token, 3, "gameover"));
    assert_eq!(pc.close_game(), ["Vittoria"]);
    assert!(TcpStream::connect(GSI).is_err(), "the port is closed when no game needs it");

    pc.play("dota2.exe", "Dota 2");
    wait();
    let cfg = pc.read(&format!("{DOTA_CFG}/gamestate_integration/{OURS}")).expect("our file");
    let token = cfg.split("\"token\" \"").nth(1).unwrap().split('"').next().unwrap();
    for kills in [0, 1, 2] {
        post(
            &json!({ "auth": { "token": token }, "map": { "win_team": "none" }, "player": { "kills": kills, "team_name": "dire" } }),
        );
    }
    assert_eq!(pc.close_game(), ["Doppia uccisione"]);

    // One game at a time.
    pc.watch.set_options(Options { set_up_games: vec!["cs2".into()], ..Options::default() });
    wait();
    assert!(pc.read(&format!("{CS2_CFG}/{OURS}")).is_some());
    assert_eq!(pc.read(&format!("{DOTA_CFG}/gamestate_integration/{OURS}")), None);

    // Taking the agreement back leaves nothing behind.
    pc.watch.set_options(Options::default());
    wait();
    assert_eq!(pc.read(&format!("{CS2_CFG}/{OURS}")), None);
    assert_eq!(pc.read(&format!("{DOTA_CFG}/gamestate_integration/{OURS}")), None);
    assert!(pc.read(&format!("{CS2_CFG}/x.cfg")).is_some());
}

#[test]
fn rocket_league() {
    const INI: &str = "documents/My Games/Rocket League/TAGame/Config/TAStatsAPI.ini";
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let before = format!(
        "[TAGame.MatchStatsExporter_TA]\r\nPort={}\r\nPacketSendRate=0\r\n",
        server.local_addr().unwrap().port()
    );
    let log = "HandleLocalPlayerLoginStatusChanged PlayerName=Io PlayerID=Epic|abc|0 LoginStatus=LS_LoggedIn IsPrimary=True\r\n";
    let files = [(INI, &*before), ("documents/My Games/Rocket League/TAGame/Logs/Launch.log", log)];

    // Without the agreement the game's settings stay as they are.
    let pc = Pc::new("rocket", &files, Options::default());
    wait();
    assert_eq!(pc.read(INI).unwrap(), before);
    pc.watch.set_options(allowed());
    wait();
    assert!(pc.read(INI).unwrap().contains("PacketSendRate=1\r\n"));

    pc.play("RocketLeague.exe", "Rocket League");
    let (mut game, _) = server.accept().unwrap();
    let mut send = |event: &str, data: Value| {
        write!(game, "{}", json!({ "Event": event, "Data": data.to_string() })).unwrap();
    };
    send("MatchCreated", json!({}));
    send(
        "UpdateState",
        json!({ "Players": [{ "Name": "Io", "PrimaryId": "Epic|abc|0", "TeamNum": 0 }, { "Name": "Lui", "PrimaryId": "Epic|x|0", "TeamNum": 1 }] }),
    );
    send("GoalScored", json!({ "Scorer": { "Name": "Lui", "TeamNum": 1 } }));
    send("GoalScored", json!({ "Scorer": { "Name": "Io", "TeamNum": 0 } }));
    // One message cut in half.
    let last = json!({ "Event": "MatchEnded", "Data": "{\"WinnerTeamNum\":0}" }).to_string();
    game.write_all(&last.as_bytes()[..20]).unwrap();
    wait();
    game.write_all(&last.as_bytes()[20..]).unwrap();
    assert_eq!(pc.close_game(), ["Gol e vittoria"]);
    pc.watch.set_options(Options::default());
    wait();
    assert_eq!(pc.read(INI).unwrap(), before);
}

#[test]
fn minecraft_and_roblox() {
    let files = [
        ("roaming/.minecraft/logs/latest.log", "[1] [Render thread/INFO]: Setting user: Tizio\n"),
        ("local/Roblox/logs/0.1_20261225T120000Z_Player_ab_last.log", "vecchio\n"),
    ];
    let pc = Pc::new("logs", &files, Options::default());
    pc.play("javaw.exe", "Minecraft");
    wait();
    pc.append(
        files[0].0,
        "[2] [Render thread/INFO]: [System] [CHAT] Tizio has completed the challenge [Subspace Bubble]",
    );
    assert_eq!(pc.close_game(), ["Sfida completata: Subspace Bubble"]);
    pc.append(files[0].0, "[2] [Render thread/INFO]: [System] [CHAT] Caio was slain by Tizio");
    assert!(pc.close_game().is_empty());

    pc.play("RobloxPlayerBeta.exe", "Roblox");
    wait();
    pc.append(files[1].0, "2026-12-25T12:00:00Z,1.2,ab,6 [FLog::CreatorOutput] [CiakClip] Obby finito");
    pc.append(files[1].0, "2026-12-25T12:00:01Z,1.3,ab,6 [FLog::CreatorOutput] [CiakClip] Ancora");
    assert_eq!(pc.close_game(), ["Obby finito"]);
}

#[test]
fn a_game_that_is_switched_off() {
    let file = "local/Roblox/logs/x_Player_y.log";
    let off = Options { off_games: vec!["roblox".into()], ..Options::default() };
    let pc = Pc::new("off", &[(file, "")], off);
    pc.play("RobloxPlayerBeta.exe", "Roblox");
    wait();
    pc.append(file, "2026 [FLog::CreatorOutput] [CiakClip] x");
    assert!(pc.close_game().is_empty());
    assert!(Path::new(&pc.root).exists());
}
