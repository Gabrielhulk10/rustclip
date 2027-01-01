//! League of Legends answers questions about the match in progress on this PC: Riot's Live Client Data API.
//!
//! The use of the fields started from Rewind (`src/auto_clip.rs`), GPL-3.0-only. Differences: only the player's own
//! kills count, Windows makes the calls instead of a `curl.exe` started every second, and only new events are asked for.

use clip_core::Result;
use clip_lang::t;
use serde::Deserialize;
use serde_json::Value;

use super::{Moment, Source};

/// Asks for a page of the game's local server. `None` while there is no match.
type Ask = Box<dyn FnMut(&str) -> Option<Vec<u8>> + Send>;

pub struct League {
    ask: Ask,
    /// Every name the game may use for the player: old summoner name and Riot ID can differ.
    names: Vec<String>,
    /// Number of the next event. `None` until the first answer, whose events are old.
    next: Option<i64>,
}

#[cfg(windows)]
pub fn open() -> Result<League> {
    let server = crate::win::LocalServer::open(2999)?;
    Ok(League::new(Box::new(move |path| server.get(path))))
}

#[cfg(not(windows))]
pub fn open() -> Result<League> {
    Err(clip_core::Error::Unsupported("League of Legends needs Windows".into()))
}

#[derive(Deserialize)]
struct Events {
    #[serde(rename = "Events")]
    events: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", default)]
#[derive(Default)]
struct Event {
    #[serde(rename = "EventID")]
    id: i64,
    #[serde(rename = "EventName")]
    name: String,
    killer_name: String,
    kill_streak: u32,
    victim_name: String,
    acer: String,
    result: String,
    stolen: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct Player {
    riot_id: String,
    riot_id_game_name: String,
    summoner_name: String,
}

/// `Nome#TAG` and `nome` are the same player.
fn plain(name: &str) -> String {
    name.split('#').next().unwrap_or_default().trim().to_lowercase()
}

impl League {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn new(ask: Ask) -> Self {
        Self { ask, names: Vec::new(), next: None }
    }

    /// False while there is no match, or while watching one.
    fn know_player(&mut self) -> bool {
        if !self.names.is_empty() {
            return true;
        }
        let answer = (self.ask)("/liveclientdata/activeplayername");
        let Some(Value::String(full)) = answer.and_then(|a| serde_json::from_slice(&a).ok()) else { return false };
        if plain(&full).is_empty() {
            return false;
        }
        let Some(players) = (self.ask)("/liveclientdata/playerlist") else { return false };
        let players: Vec<Player> = serde_json::from_slice(&players).unwrap_or_default();
        let me = players.iter().find(|p| p.riot_id.eq_ignore_ascii_case(&full) || p.summoner_name == full);
        self.names = me.iter().flat_map(|p| [plain(&p.riot_id_game_name), plain(&p.summoner_name)]).collect();
        self.names.push(plain(&full));
        self.names.retain(|n| !n.is_empty());
        true
    }

    fn is_me(&self, name: &str) -> bool {
        self.names.contains(&plain(name))
    }

    fn read(&self, event: &Event) -> Option<Moment> {
        let steal = |what: &'static str| {
            let mine = event.stolen.eq_ignore_ascii_case("true") && self.is_me(&event.killer_name);
            mine.then(|| Moment::Special(what.into()))
        };
        match event.name.as_str() {
            "ChampionKill" if self.is_me(&event.killer_name) => Some(Moment::Kill),
            "ChampionKill" if self.is_me(&event.victim_name) => Some(Moment::Death),
            "Multikill" if self.is_me(&event.killer_name) => Some(match event.kill_streak {
                5.. => Moment::Special("Pentakill".into()),
                n => Moment::Streak(n),
            }),
            "Ace" if self.is_me(&event.acer) => Some(Moment::Special("Ace".into())),
            "DragonKill" => steal(t("Drago rubato")),
            "HeraldKill" => steal(t("Araldo rubato")),
            "BaronKill" => steal(t("Barone rubato")),
            "GameEnd" if event.result == "Win" => Some(Moment::Win),
            _ => None,
        }
    }
}

impl Source for League {
    fn poll(&mut self, out: &mut Vec<Moment>) {
        if !self.know_player() {
            return;
        }
        let path = format!("/liveclientdata/eventdata?eventID={}", self.next.unwrap_or(0));
        let Some(answer) = (self.ask)(&path) else { return };
        let Ok(Events { events }) = serde_json::from_slice(&answer) else { return };
        let new = events.iter().filter(|e| self.next.is_some_and(|next| e.id >= next));
        out.extend(new.filter_map(|e| self.read(e)));
        let last = events.iter().map(|e| e.id + 1).max().unwrap_or(0);
        self.next = Some(last.max(self.next.unwrap_or(0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn event(id: i64, name: &str, more: Value) -> Value {
        let mut e = json!({ "EventID": id, "EventName": name, "EventTime": 1.5 });
        e.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        e
    }

    #[test]
    fn a_match() {
        let events = Arc::new(Mutex::new(vec![event(0, "GameStart", json!({}))]));
        let server = events.clone();
        let mut league = League::new(Box::new(move |path| {
            Some(
                match path {
                    "/liveclientdata/activeplayername" => json!("Nuovo Nome#EUW"),
                    "/liveclientdata/playerlist" => json!([
                        { "riotId": "Altro#1", "summonerName": "Altro", "riotIdGameName": "Altro" },
                        { "riotId": "Nuovo Nome#EUW", "summonerName": "VecchioNome", "riotIdGameName": "Nuovo Nome" }
                    ]),
                    _ => json!({ "Events": *server.lock().unwrap() }),
                }
                .to_string()
                .into_bytes(),
            )
        }));
        let mut poll = |new: Vec<Value>| {
            events.lock().unwrap().extend(new);
            let mut out = Vec::new();
            league.poll(&mut out);
            out
        };
        assert!(poll(vec![event(1, "ChampionKill", json!({ "KillerName": "VecchioNome" }))]).is_empty());
        let kills = poll(vec![
            event(2, "ChampionKill", json!({ "KillerName": "VecchioNome", "VictimName": "Altro", "Assisters": [] })),
            event(3, "ChampionKill", json!({ "KillerName": "Altro", "VictimName": "nuovo nome" })),
            event(4, "Multikill", json!({ "KillerName": "Nuovo Nome", "KillStreak": 2 })),
            event(5, "BaronKill", json!({ "KillerName": "Nuovo Nome#EUW", "Stolen": "True" })),
            event(6, "DragonKill", json!({ "KillerName": "Altro", "Stolen": "True", "DragonType": "Fire" })),
        ]);
        let steal = Moment::Special("Barone rubato".into());
        assert_eq!(kills, [Moment::Kill, Moment::Death, Moment::Streak(2), steal]);
        assert!(poll(vec![]).is_empty());
        let penta = event(7, "Multikill", json!({ "KillerName": "VecchioNome", "KillStreak": 5 }));
        let end = poll(vec![penta, event(8, "GameEnd", json!({ "Result": "Win" }))]);
        assert_eq!(end, [Moment::Special("Pentakill".into()), Moment::Win]);
    }

    #[test]
    fn no_match_yet() {
        let mut out = Vec::new();
        League::new(Box::new(|_| None)).poll(&mut out);
        League::new(Box::new(|_| Some(b"{\"errorCode\":\"RESOURCE_NOT_FOUND\"}".to_vec()))).poll(&mut out);
        assert!(out.is_empty());
    }
}
