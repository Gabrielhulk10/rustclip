//! Rocket League sends the events of a match on a local port: the official Stats API of Psyonix.
//! https://www.rocketleague.com/developer/stats-api

use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;

use clip_lang::t;

use super::{Moment, Source};
use crate::{setup, tail, Places};

const RETRY: Duration = Duration::from_secs(5);
/// Longer than any message.
const MAX_BUFFER: usize = 1 << 20;

pub struct Rocket {
    address: SocketAddr,
    stream: Option<TcpStream>,
    retry_at: Instant,
    buffer: Vec<u8>,
    game: Match,
}

impl Rocket {
    pub fn open(places: &Places) -> Self {
        Self {
            address: (Ipv4Addr::LOCALHOST, setup::rocket_port(places)).into(),
            stream: None,
            retry_at: Instant::now(),
            buffer: Vec::new(),
            game: Match::new(places.rocket_league_documents().join("Logs/Launch.log")),
        }
    }

    fn connect(&mut self) {
        if self.stream.is_some() || Instant::now() < self.retry_at {
            return;
        }
        self.retry_at = Instant::now() + RETRY;
        self.buffer.clear();
        let stream = TcpStream::connect_timeout(&self.address, Duration::from_millis(200)).ok();
        self.stream = stream.filter(|s| s.set_nonblocking(true).is_ok());
    }

    /// Everything that has arrived.
    fn receive(&mut self) {
        let Some(stream) = &mut self.stream else { return };
        let mut chunk = [0; 8192];
        while self.buffer.len() < MAX_BUFFER {
            match stream.read(&mut chunk) {
                Ok(n) if n > 0 => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                _ => {
                    self.stream = None;
                    return;
                }
            }
        }
    }
}

impl Source for Rocket {
    fn poll(&mut self, out: &mut Vec<Moment>) {
        self.connect();
        self.receive();
        // One JSON object after another, with nothing in between.
        let mut messages = serde_json::Deserializer::from_slice(&self.buffer).into_iter::<Value>();
        let mut damaged = false;
        for message in messages.by_ref() {
            match message {
                Ok(message) => self.game.read(&message, out),
                Err(e) => {
                    // Going on would skip a message that has only half arrived.
                    damaged = !e.is_eof();
                    break;
                }
            }
        }
        let used = messages.byte_offset();
        self.buffer.drain(..used);
        if damaged || self.buffer.len() >= MAX_BUFFER {
            // There is no way to find where the next message starts.
            self.stream = None;
        }
        self.buffer.shrink_to(16 * 1024);
    }

    fn every(&self) -> Duration {
        Duration::from_millis(500)
    }
}

/// The API does not say who is playing on this PC. The game's log does, and the player's team can also be told from
/// the boost, which is sent only for one's own team.
struct Match {
    log: PathBuf,
    /// `Steam|123|0`, from the log.
    id: Option<String>,
    /// Name in this match. The player may be missing when watching others.
    name: Option<String>,
    team: Option<i64>,
    /// How many times a player of each team had a boost value.
    boosts: [u32; 2],
    replaying: bool,
}

impl Match {
    fn new(log: PathBuf) -> Self {
        Self { log, id: None, name: None, team: None, boosts: [0; 2], replaying: false }
    }

    fn read(&mut self, message: &Value, out: &mut Vec<Moment>) {
        // The data is JSON inside a JSON string.
        let inner = message["Data"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
        let data = inner.as_ref().unwrap_or(&message["Data"]);
        match message["Event"].as_str().unwrap_or_default() {
            "MatchCreated" | "MatchInitialized" => {
                (self.name, self.team, self.boosts, self.replaying) = (None, None, [0; 2], false);
                self.id = local_player(&self.log).or(self.id.take());
            }
            "UpdateState" => self.state(data),
            "GoalReplayStart" => self.replaying = true,
            "GoalReplayEnd" | "CountdownBegin" | "RoundStarted" => self.replaying = false,
            "GoalScored" if !self.replaying => {
                if self.did(&data["Scorer"]) {
                    out.push(Moment::Goal);
                } else if self.name.is_some() && self.did(&data["Assister"]) {
                    out.push(Moment::Special("Assist".into()));
                }
            }
            "StatfeedEvent" if self.name.is_some() && self.did(&data["MainTarget"]) => {
                let name = data["EventName"].as_str().unwrap_or_default().replace(' ', "").to_lowercase();
                match name.as_str() {
                    "epicsave" => out.push(Moment::Special(t("Parata epica").into())),
                    "hattrick" => out.push(Moment::Special(t("Tripletta").into())),
                    _ => {}
                }
            }
            "MatchEnded" if self.my_team().is_some() && self.my_team() == data["WinnerTeamNum"].as_i64() => {
                out.push(Moment::Win);
            }
            _ => {}
        }
    }

    fn state(&mut self, data: &Value) {
        if self.id.is_none() && self.boosts == [0; 2] {
            // Followed from the middle of a match.
            self.id = local_player(&self.log);
        }
        for player in data["Players"].as_array().into_iter().flatten() {
            let team = player["TeamNum"].as_i64();
            if self.id.is_some() && player["PrimaryId"].as_str() == self.id.as_deref() {
                self.name = player["Name"].as_str().map(str::to_owned);
                self.team = team;
            }
            if player["Boost"].is_number() {
                if let Some(votes) = team.and_then(|t| self.boosts.get_mut(usize::try_from(t).ok()?)) {
                    *votes += 1;
                }
            }
        }
    }

    fn my_team(&self) -> Option<i64> {
        self.team.or(match self.boosts {
            // Of the others arrive only scraps. When watching a match both sides are complete.
            [a, b] if a > 2 * b => Some(0),
            [a, b] if b > 2 * a => Some(1),
            _ => None,
        })
    }

    /// Without the player's name, a goal of the team counts.
    fn did(&self, player: &Value) -> bool {
        let who = player["Name"].as_str().filter(|n| !n.is_empty());
        match &self.name {
            Some(name) => who == Some(name),
            None => who.is_some() && self.my_team().is_some() && player["TeamNum"].as_i64() == self.my_team(),
        }
    }
}

/// `HandleLocalPlayerLoginStatusChanged PlayerName=Tizio PlayerID=Steam|123|0 LoginStatus=LS_LoggedIn IsPrimary=True`
fn local_player(log: &std::path::Path) -> Option<String> {
    let mut reader = BufReader::new(std::fs::File::open(log).ok()?);
    let (mut line, mut id) = (Vec::new(), None);
    while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        if line.windows(35).any(|w| w == b"HandleLocalPlayerLoginStatusChanged") {
            let line = tail::text(&line);
            let found = line.split("PlayerID=").nth(1).and_then(|l| l.split_whitespace().next());
            if line.contains("LS_LoggedIn") && !line.contains("IsPrimary=False") {
                id = found.map(str::to_owned).or(id);
            }
        }
        line.clear();
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn player(name: &str, id: &str, team: i64, boost: bool) -> Value {
        let mut p = json!({ "Name": name, "PrimaryId": id, "TeamNum": team, "Shortcut": 1 });
        if boost {
            p["Boost"] = 33.into();
        }
        p
    }

    fn play(game: &mut Match, event: &str, data: Value) -> Vec<Moment> {
        let mut out = Vec::new();
        game.read(&json!({ "Event": event, "Data": data.to_string() }), &mut out);
        out
    }

    fn players() -> Value {
        json!({ "Players": [player("Io", "Steam|1|0", 1, true), player("Amico", "Epic|a|0", 1, true), player("Loro", "Epic|b|0", 0, false)] })
    }

    fn goal(name: &str, team: i64, assist: &str) -> Value {
        json!({ "GoalSpeed": 90.5, "Scorer": { "Name": name, "TeamNum": team }, "Assister": { "Name": assist, "TeamNum": team } })
    }

    #[test]
    fn with_the_name_from_the_log() {
        let log = std::env::temp_dir().join(format!("clip-rocket-{}.log", std::process::id()));
        std::fs::write(
            &log,
            "Log: x\r\n[0012.30] HandleLocalPlayerLoginStatusChanged PlayerName= PlayerID=Unknown|0|0 LoginStatus=LS_NotLoggedIn\r\n\
             [0014.30] HandleLocalPlayerLoginStatusChanged PlayerName=Io PlayerID=Steam|1|0 LoginStatus=LS_LoggedIn IsPrimary=True\r\n",
        )
        .unwrap();
        let mut game = Match::new(log.clone());
        play(&mut game, "MatchCreated", json!({}));
        play(&mut game, "UpdateState", players());
        assert_eq!(play(&mut game, "GoalScored", goal("Io", 1, "")), [Moment::Goal]);
        assert!(play(&mut game, "GoalScored", goal("Loro", 0, "")).is_empty());
        assert_eq!(play(&mut game, "GoalScored", goal("Amico", 1, "Io")), [Moment::Special("Assist".into())]);
        let save = json!({ "EventName": "EpicSave", "MainTarget": { "Name": "Io", "TeamNum": 1 } });
        assert_eq!(play(&mut game, "StatfeedEvent", save), [Moment::Special("Parata epica".into())]);
        play(&mut game, "GoalReplayStart", json!({}));
        assert!(play(&mut game, "GoalScored", goal("Io", 1, "")).is_empty());
        assert_eq!(play(&mut game, "MatchEnded", json!({ "WinnerTeamNum": 1 })), [Moment::Win]);
        std::fs::remove_file(log).unwrap();
    }

    #[test]
    fn with_the_team_only() {
        let mut game = Match::new(PathBuf::from("/nowhere"));
        assert!(play(&mut game, "GoalScored", goal("Io", 1, "")).is_empty());
        play(&mut game, "UpdateState", players());
        assert_eq!(play(&mut game, "GoalScored", goal("Amico", 1, "Io")), [Moment::Goal]);
        assert!(play(&mut game, "GoalScored", goal("Loro", 0, "")).is_empty());
        // The empty goal that the game sometimes sends.
        assert!(play(&mut game, "GoalScored", goal("", 1, "")).is_empty());
        assert!(play(&mut game, "MatchEnded", json!({ "WinnerTeamNum": 0 })).is_empty());
    }
}
