//! The settings that make three games talk to other programs. All of them are official and documented by the games:
//! a small file of ours for Counter-Strike 2 and Dota 2, one line of a settings file for Rocket League.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};

use crate::{Game, Places};

/// Where Counter-Strike 2 and Dota 2 send their news. Rewind uses 43821: both can run.
pub const GSI_PORT: u16 = 43917;
const GSI_FILE: &str = "gamestate_integration_ciak.cfg";
const ROCKET_PORT: u16 = 49123;
/// Says that the line below is ours, so that it can be undone.
const ROCKET_MARK: &str = "; Set by Ciak for automatic clips";
const ROCKET_SECTION: &str = "[TAGame.MatchStatsExporter_TA]";

/// Makes the settings match `wanted`. Writes only what is different. Returns the problems, for the log.
pub fn apply(places: &Places, wanted: impl Fn(Game) -> bool, running: Option<Game>) -> Vec<String> {
    let mut problems = Vec::new();
    let mut check = |path: &Path, result: std::io::Result<()>| {
        if let Err(e) = result {
            problems.push(format!("automatic clips: cannot change {}: {e}", path.display()));
        }
    };
    for game in [Game::CounterStrike2, Game::Dota2] {
        for path in gsi_files(places, game) {
            check(&path, if wanted(game) { add_gsi(&path) } else { remove(&path) });
        }
    }
    // Rocket League writes its settings when it closes, over any change made meanwhile.
    if running != Some(Game::RocketLeague) {
        if let Some(path) = rocket_file(places) {
            check(&path, change_rocket(&path, wanted(Game::RocketLeague)));
        }
    }
    problems
}

/// Where our file goes for each copy of the game on this PC.
fn gsi_files(places: &Places, game: Game) -> Vec<PathBuf> {
    let (folder, cfg, sub) = match game {
        Game::CounterStrike2 => ("Counter-Strike Global Offensive", "game/csgo/cfg", ""),
        _ => ("dota 2 beta", "game/dota/cfg", "gamestate_integration"),
    };
    let cfgs = places.steam_game(folder).into_iter().map(|g| g.join(cfg)).filter(|c| c.is_dir());
    cfgs.map(|c| c.join(sub).join(GSI_FILE)).collect()
}

/// The secret that the game repeats in every message. Without it, any web page could send us false kills.
pub fn gsi_tokens(places: &Places, game: Game) -> Vec<String> {
    gsi_files(places, game).iter().filter_map(|f| token_of(&std::fs::read_to_string(f).ok()?)).collect()
}

fn token_of(cfg: &str) -> Option<String> {
    let line = cfg.lines().find(|l| l.trim_start().starts_with("\"token\""))?;
    line.split('"').nth(3).filter(|t| !t.is_empty()).map(str::to_owned)
}

fn add_gsi(path: &Path) -> std::io::Result<()> {
    let old = std::fs::read_to_string(path).unwrap_or_default();
    let token = token_of(&old).unwrap_or_else(|| {
        // Each RandomState has random keys from the system.
        let random = || RandomState::new().build_hasher().finish();
        format!("{:016x}{:016x}", random(), random())
    });
    let new = gsi_cfg(&token);
    if old == new {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, new)
}

fn gsi_cfg(token: &str) -> String {
    format!(
        r#""Ciak, automatic clips"
{{
    "uri" "http://127.0.0.1:{GSI_PORT}/"
    "timeout" "2.0"
    "buffer" "0.1"
    "throttle" "0.5"
    "heartbeat" "60.0"
    "auth"
    {{
        "token" "{token}"
    }}
    "data"
    {{
        "provider" "1"
        "map" "1"
        "player_id" "1"
        "player_state" "1"
        "player_match_stats" "1"
        "player" "1"
    }}
}}
"#
    )
}

fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The player's own file if the game made one, else the default in the game's folder.
fn rocket_file(places: &Places) -> Option<PathBuf> {
    let mut configs = vec![places.rocket_league_documents().join("Config")];
    let games = places.steam_game("rocketleague").into_iter().chain(places.epic_games());
    configs.extend(games.map(|g| g.join("TAGame/Config")));
    let files = |name: &'static str| configs.iter().map(move |c| c.join(name));
    files("TAStatsAPI.ini").chain(files("DefaultStatsAPI.ini")).find(|f| f.is_file())
}

pub fn rocket_port(places: &Places) -> u16 {
    let text = rocket_file(places).and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    ini_value(&text, "Port").and_then(|(_, v)| v.parse().ok()).filter(|p| *p != 0).unwrap_or(ROCKET_PORT)
}

fn change_rocket(path: &Path, on: bool) -> std::io::Result<()> {
    let old = std::fs::read_to_string(path)?;
    match if on { rocket_on(&old) } else { rocket_off(&old) } {
        Some(new) => std::fs::write(path, new),
        None => Ok(()),
    }
}

/// Line number and value of a key in our section.
fn ini_value<'a>(text: &'a str, key: &str) -> Option<(usize, &'a str)> {
    let mut inside = false;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line.eq_ignore_ascii_case(ROCKET_SECTION);
        } else if let Some((k, v)) = line.split_once('=').filter(|_| inside) {
            if k.trim().eq_ignore_ascii_case(key) {
                return Some((i, v.trim()));
            }
        }
    }
    None
}

/// Turns the exporter on with one state a second, the least it can do. Events do not depend on the rate. `None` when
/// it is already on, for example for another program.
fn rocket_on(text: &str) -> Option<String> {
    let rate = ini_value(text, "PacketSendRate");
    if rate.is_some_and(|(_, v)| v.parse::<f32>().is_ok_and(|r| r > 0.0)) {
        return None;
    }
    let mut lines: Vec<&str> = text.lines().collect();
    let ours = [ROCKET_MARK, "PacketSendRate=1"];
    match (rate, lines.iter().position(|l| l.trim().eq_ignore_ascii_case(ROCKET_SECTION))) {
        (Some((i, _)), _) => drop(lines.splice(i..=i, ours)),
        (None, Some(section)) => drop(lines.splice(section + 1..section + 1, ours)),
        (None, None) => lines.extend([ROCKET_SECTION].into_iter().chain(ours)),
    }
    Some(lines.join("\r\n") + "\r\n")
}

fn rocket_off(text: &str) -> Option<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    let mark = lines.iter().position(|l| l.trim() == ROCKET_MARK)?;
    lines.remove(mark);
    if lines.get(mark).is_some_and(|l| l.trim() == "PacketSendRate=1") {
        lines[mark] = "PacketSendRate=0";
    }
    Some(lines.join("\r\n") + "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str =
        "[Other]\r\nPacketSendRate=9\r\n\r\n[TAGame.MatchStatsExporter_TA]\r\nPort=49123\r\nPacketSendRate=0\r\n";

    #[test]
    fn rocket_league_on_and_off() {
        let on = rocket_on(DEFAULT).unwrap();
        assert_eq!(ini_value(&on, "PacketSendRate").unwrap().1, "1");
        assert_eq!(rocket_on(&on), None);
        assert_eq!(rocket_off(&on).unwrap(), DEFAULT);
        assert_eq!(rocket_off(DEFAULT), None);
    }

    #[test]
    fn rocket_league_settings_of_others_stay() {
        let theirs = DEFAULT.replace("Rate=0", "Rate=30");
        assert_eq!(rocket_on(&theirs), None);
        assert_eq!(rocket_off(&theirs), None);
        // Without the key, or without the section.
        for text in ["[TAGame.MatchStatsExporter_TA]\nPort=5\n", ""] {
            assert_eq!(ini_value(&rocket_on(text).unwrap(), "packetsendrate").unwrap().1, "1");
        }
    }

    #[test]
    fn the_token_is_read_back() {
        assert_eq!(token_of(&gsi_cfg("abc")).as_deref(), Some("abc"));
        assert_eq!(token_of(""), None);
    }
}
