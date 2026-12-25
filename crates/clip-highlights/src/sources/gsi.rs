//! Counter-Strike 2 and Dota 2 send their state to a local address: Valve's Game State Integration.
//!
//! The use of the fields started from Rewind (`src/auto_clip.rs`), GPL-3.0-only. Differences: messages need our token,
//! kills of a player being watched after death do not count, and a win is the match, not every round.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use clip_core::Result;
use serde_json::Value;

use super::{Moment, Source};
use crate::{setup, Game, Places};

const MAX_BODY: usize = 256 * 1024;
/// A message comes from this same PC, so it is all there at once.
const PATIENCE: Duration = Duration::from_millis(300);

pub trait Reader: Send {
    fn read(&mut self, state: &Value, out: &mut Vec<Moment>);
}

pub struct Gsi {
    listener: TcpListener,
    tokens: Vec<String>,
    reader: Box<dyn Reader>,
}

impl Gsi {
    pub fn open(places: &Places, game: Game, reader: Box<dyn Reader>) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, setup::GSI_PORT))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, tokens: setup::gsi_tokens(places, game), reader })
    }
}

impl Source for Gsi {
    fn poll(&mut self, out: &mut Vec<Moment>) {
        // The game sends two messages a second at most.
        for _ in 0..8 {
            let Ok((stream, _)) = self.listener.accept() else { return };
            let Some(state) = receive(stream).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
            let token = state.pointer("/auth/token").and_then(Value::as_str);
            if token.is_some_and(|t| self.tokens.iter().any(|ours| ours == t)) {
                self.reader.read(&state, out);
            }
        }
    }

    fn every(&self) -> Duration {
        Duration::from_millis(500)
    }
}

/// The body of one HTTP request, answered with 200.
fn receive(mut stream: TcpStream) -> Option<Vec<u8>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(PATIENCE)).ok()?;
    stream.set_write_timeout(Some(PATIENCE)).ok()?;
    let started = Instant::now();
    let (mut data, mut chunk) = (Vec::new(), [0; 4096]);
    let mut body: Option<(usize, usize)> = None;
    while started.elapsed() < PATIENCE {
        let read = stream.read(&mut chunk).ok()?;
        data.extend_from_slice(&chunk[..read]);
        if body.is_none() {
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let length = content_length(&data[..end]).filter(|l| *l <= MAX_BODY)?;
                body = Some((end + 4, length));
            }
        }
        if let Some((start, length)) = body.filter(|(start, length)| data.len() >= start + length) {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            data.truncate(start + length);
            data.drain(..start);
            return Some(data);
        }
        if read == 0 || data.len() > MAX_BODY + 8192 {
            return None;
        }
    }
    None
}

fn content_length(headers: &[u8]) -> Option<usize> {
    let headers = std::str::from_utf8(headers).ok()?;
    let line =
        headers.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")))?;
    line.1.trim().parse().ok()
}

fn number(state: &Value, path: &str) -> Option<u32> {
    u32::try_from(state.pointer(path)?.as_u64()?).ok()
}

fn word<'a>(state: &'a Value, path: &str) -> Option<&'a str> {
    state.pointer(path).and_then(Value::as_str)
}

/// How much a counter grew. The first value is only a starting point, and a lower one is a new round or match.
fn grown(old: &mut Option<u32>, new: Option<u32>) -> u32 {
    let Some(new) = new else { return 0 };
    match old.replace(new) {
        Some(old) if new >= old => new - old,
        Some(_) => new,
        None => 0,
    }
}

#[derive(Default)]
pub struct CounterStrike {
    round_kills: Option<u32>,
    deaths: Option<u32>,
    team: Option<String>,
    over: bool,
}

impl Reader for CounterStrike {
    fn read(&mut self, state: &Value, out: &mut Vec<Moment>) {
        // After death `player` is the one being watched.
        let me = word(state, "/provider/steamid");
        let mine = me.is_some() && me == word(state, "/player/steamid");
        let phase = word(state, "/map/phase");
        if mine && phase.is_some() {
            if let Some(team) = word(state, "/player/team") {
                self.team = Some(team.to_owned());
            }
            let kills = grown(&mut self.round_kills, number(state, "/player/state/round_kills"));
            let deaths = grown(&mut self.deaths, number(state, "/player/match_stats/deaths"));
            // Warm-up does not count, and in deathmatch there is a kill every few seconds.
            if phase != Some("warmup") && word(state, "/map/mode") != Some("deathmatch") {
                out.extend((0..kills).map(|_| Moment::Kill));
                let total = self.round_kills.unwrap_or(0);
                if total >= 5 && total - kills.min(total) < 5 {
                    out.push(Moment::Special("Ace".into()));
                }
                if deaths > 0 {
                    out.push(Moment::Death);
                }
            }
        }
        let over = phase == Some("gameover");
        if over && !self.over {
            let (ct, t) = (number(state, "/map/team_ct/score"), number(state, "/map/team_t/score"));
            let won = match self.team.as_deref() {
                Some("CT") => ct > t,
                Some("T") => t > ct,
                _ => false,
            };
            if won {
                out.push(Moment::Win);
            }
        }
        self.over = over;
    }
}

#[derive(Default)]
pub struct Dota {
    kills: Option<u32>,
    deaths: Option<u32>,
    over: bool,
}

impl Reader for Dota {
    fn read(&mut self, state: &Value, out: &mut Vec<Moment>) {
        // While watching others the players are lists, and these fields are missing.
        let kills = grown(&mut self.kills, number(state, "/player/kills"));
        out.extend((0..kills).map(|_| Moment::Kill));
        if grown(&mut self.deaths, number(state, "/player/deaths")) > 0 {
            out.push(Moment::Death);
        }
        let winner = word(state, "/map/win_team").filter(|w| !w.is_empty() && *w != "none");
        if winner.is_some() && !self.over && winner == word(state, "/player/team_name") {
            out.push(Moment::Win);
        }
        self.over = winner.is_some();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cs(kills: u32, phase: &str, watching: bool) -> Value {
        json!({
            "provider": { "appid": 730, "steamid": "1" },
            "map": { "mode": "competitive", "phase": phase, "team_ct": { "score": 13 }, "team_t": { "score": 7 } },
            "player": {
                "steamid": if watching { "2" } else { "1" }, "team": if watching { "T" } else { "CT" },
                "state": { "round_kills": kills }, "match_stats": { "deaths": 0 }
            }
        })
    }

    fn read(reader: &mut dyn Reader, states: &[Value]) -> Vec<Moment> {
        let mut out = Vec::new();
        states.iter().for_each(|s| reader.read(s, &mut out));
        out
    }

    #[test]
    fn counter_strike_match() {
        let mut r = CounterStrike::default();
        assert!(read(&mut r, &[json!({ "provider": { "steamid": "1" } }), cs(0, "live", false)]).is_empty());
        assert_eq!(read(&mut r, &[cs(2, "live", false), cs(2, "live", false)]), [Moment::Kill, Moment::Kill]);
        // Watching someone with four kills, then a new round.
        assert!(read(&mut r, &[cs(4, "live", true), cs(0, "live", false)]).is_empty());
        let ace = read(&mut r, &[cs(4, "live", false), cs(5, "live", false)]);
        assert_eq!(ace.last(), Some(&Moment::Special("Ace".into())));
        assert_eq!(ace.len(), 6);
        assert_eq!(read(&mut r, &[cs(5, "gameover", true), cs(5, "gameover", true)]), [Moment::Win]);
    }

    #[test]
    fn counter_strike_joined_halfway_and_deathmatch() {
        let mut r = CounterStrike::default();
        assert!(read(&mut r, &[cs(3, "live", false)]).is_empty());
        let mut deathmatch = cs(4, "live", false);
        deathmatch["map"]["mode"] = "deathmatch".into();
        assert!(read(&mut r, &[deathmatch, cs(5, "warmup", false)]).is_empty());
    }

    #[test]
    fn dota_match() {
        let state = |kills: u32, winner: &str| json!({ "map": { "win_team": winner }, "player": { "kills": kills, "deaths": 0, "team_name": "radiant" } });
        let mut r = Dota::default();
        assert_eq!(read(&mut r, &[state(0, "none"), state(2, "none")]), [Moment::Kill, Moment::Kill]);
        assert_eq!(read(&mut r, &[state(2, "radiant"), state(2, "radiant")]), [Moment::Win]);
        assert!(read(&mut r, &[state(0, "none"), state(0, "dire")]).is_empty());
    }
}
