//! The settings file on one side, the settings page on the other.

use std::path::PathBuf;

use clip_highlights::Game;
use clip_lang::{t, LANGUAGES};
use clip_shared::{AutoClips, Hotkeys, Quality, Settings, Source};
use slint::{Model, ModelRc, SharedString, VecModel};

use crate::windows_api::Monitor;
use crate::{GiocoAutomatico, Preferenze};

const HEIGHTS: [u32; 4] = [720, 1080, 1440, 2160];
const FPS: [u32; 3] = [30, 60, 120];
const MIN_KILLS: [u32; 5] = [1, 2, 3, 4, 5];

/// Position of the choice closest to `value`.
fn closest(options: &[u32], value: u32) -> i32 {
    let best = options.iter().enumerate().min_by_key(|(_, o)| o.abs_diff(value));
    best.map_or(0, |(i, _)| i as i32)
}

/// The page shows a few choices, the file can hold any value: keep it until the person picks another.
fn choose(options: &[u32], old: u32, position: i32) -> u32 {
    if closest(options, old) == position {
        return old;
    }
    usize::try_from(position).ok().and_then(|i| options.get(i)).copied().unwrap_or(old)
}

/// What the two drop-down lists stand for.
#[derive(Default)]
pub struct Choices {
    /// After "the game": `None` is the main monitor.
    monitors: Vec<Option<String>>,
    /// Endpoint ids; `None` is the default device.
    microphones: Vec<Option<String>>,
}

fn texts(list: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(list.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// Position in the list of languages: the first line is the language of Windows.
fn language_position(code: &str) -> i32 {
    LANGUAGES.iter().position(|(c, _)| *c == code).map_or(0, |i| i as i32 + 1)
}

fn language_code(position: i32) -> &'static str {
    usize::try_from(position - 1).ok().and_then(|i| LANGUAGES.get(i)).map_or("", |(code, _)| code)
}

/// Fills the page.
pub fn show(s: &Settings, monitors: &[Monitor], page: &Preferenze) -> Choices {
    let mut choices = Choices { monitors: vec![None], microphones: vec![None] };
    let main = monitors.iter().find(|m| m.main);
    let mut names = vec![
        t("Finestra del gioco").to_string(),
        main.map_or(t("Monitor principale").into(), |m| format!("{} ({}×{})", t("Monitor principale"), m.width, m.height)),
    ];
    for (i, m) in monitors.iter().filter(|m| !m.main).enumerate() {
        names.push(format!("Monitor {} ({}×{})", i + 2, m.width, m.height));
        choices.monitors.push(Some(m.name.clone()));
    }
    // The chosen monitor may be the main one now, or unplugged.
    let chosen = s.monitor.clone().filter(|name| main.is_none_or(|m| m.name != *name));
    if !choices.monitors.contains(&chosen) {
        names.push(t("Monitor non collegato").into());
        choices.monitors.push(chosen.clone());
    }
    let monitor = choices.monitors.iter().position(|m| *m == chosen).unwrap_or(0);
    page.set_sorgenti(texts(names));
    page.set_sorgente(if s.source == Source::Game { 0 } else { monitor as i32 + 1 });

    let mut devices = vec![t("Predefinito di sistema").to_string()];
    if s.microphone.is_some() {
        // Its name comes with the list, when the page opens.
        devices.push(t("Dispositivo scelto").into());
        choices.microphones.push(s.microphone.clone());
    }
    page.set_dispositivo(devices.len() as i32 - 1);
    page.set_dispositivi(texts(devices));

    page.set_durata(s.replay_secs as f32);
    page.set_posizione(i32::from(!s.replay_on_disk));
    page.set_risoluzione(closest(&HEIGHTS, if s.height == 0 { 1080 } else { s.height }));
    page.set_fps(closest(&FPS, s.fps));
    page.set_qualita(match s.quality {
        Quality::Low => 0,
        Quality::Medium => 1,
        Quality::High => 2,
    });
    page.set_limite_discord(s.discord_limit_mb as i32);
    page.set_microfono(s.microphone_on);
    page.set_volume_microfono(s.microphone_volume.into());
    page.set_amici(s.voice_on);
    page.set_volume_amici(s.voice_volume.into());
    page.set_tracce_separate(s.separate_tracks);
    let own_names = LANGUAGES.iter().map(|(_, name)| name.to_string());
    page.set_lingue(texts(std::iter::once(t("Come Windows").to_string()).chain(own_names).collect()));
    page.set_lingua(language_position(&s.language));
    page.set_avvio(s.start_with_windows);
    page.set_aggiornamenti(s.auto_update);
    page.set_versione(env!("CARGO_PKG_VERSION").into());
    page.set_notifica(s.notify);
    page.set_suono(s.sound);
    page.set_cartella(s.clips_dir.to_string_lossy().as_ref().into());
    show_storage(s, page);
    show_auto_clips(&s.auto_clips, page);
    let h = &s.hotkeys;
    page.set_tasti(texts([&h.save, &h.copy_last, &h.record, &h.microphone, &h.bookmark].map(Clone::clone).to_vec()));
    choices
}

/// The space for the clips, and whether old automatic ones are deleted to stay in it.
pub fn show_storage(s: &Settings, page: &Preferenze) {
    page.set_spazio_massimo(s.max_storage_gb as i32);
    page.set_elimina_vecchie(s.auto_clips.delete_old);
}

fn show_auto_clips(a: &AutoClips, page: &Preferenze) {
    page.set_automatiche(a.on);
    page.set_uccisioni(a.kills);
    page.set_uccisioni_minime(closest(&MIN_KILLS, a.min_kills));
    page.set_vittorie(a.wins);
    page.set_gol(a.goals);
    page.set_morti(a.deaths);
    page.set_speciali(a.special);
    show_games(a, page);
}

/// A new list every time, so that a switch turned by a click shows again what is true.
pub fn show_games(a: &AutoClips, page: &Preferenze) {
    let games = Game::ALL.map(|g| GiocoAutomatico {
        id: g.id().into(),
        nome: game_name(g).into(),
        acceso: game_on(a, g.id()),
        permesso: g.needs_setup(),
    });
    page.set_giochi_automatici(ModelRc::new(VecModel::from(games.to_vec())));
}

fn game_name(game: Game) -> &'static str {
    match game {
        Game::CounterStrike2 => "Counter-Strike 2",
        Game::Dota2 => "Dota 2",
        Game::LeagueOfLegends => "League of Legends",
        Game::RocketLeague => "Rocket League",
        Game::Minecraft => "Minecraft",
        Game::Roblox => "Roblox",
    }
}

/// The name of a game whose settings the player must first agree to change.
pub fn needs_permission(id: &str) -> Option<&'static str> {
    Game::ALL.into_iter().find(|g| g.id() == id && g.needs_setup()).map(game_name)
}

fn game_on(a: &AutoClips, id: &str) -> bool {
    let is_in = |list: &[String]| list.iter().any(|g| g == id);
    !is_in(&a.off_games) && (needs_permission(id).is_none() || is_in(&a.set_up_games))
}

/// The player said yes or no to one game. A no also undoes the change made to the game.
pub fn turn_game(a: &mut AutoClips, id: &str, on: bool) {
    a.off_games.retain(|g| g != id);
    a.set_up_games.retain(|g| g != id);
    if !on {
        a.off_games.push(id.into());
    } else if needs_permission(id).is_some() {
        a.set_up_games.push(id.into());
    }
}

/// True if `new` lets the engine delete clips that `old` kept.
pub fn deletes_more(old: &Settings, new: &Settings) -> bool {
    new.storage_limit().is_some_and(|new| old.storage_limit().is_none_or(|old| new < old))
}

/// Puts the microphones, as id and name, in the page. The chosen one stays chosen, also when it is unplugged.
pub fn show_microphones(found: Vec<(String, String)>, page: &Preferenze, choices: &mut Choices) {
    let chosen = usize::try_from(page.get_dispositivo()).ok().and_then(|i| choices.microphones.get(i)).cloned().flatten();
    let (ids, names, position) = microphone_list(found, chosen);
    choices.microphones = ids;
    page.set_dispositivi(texts(names));
    page.set_dispositivo(position);
}

fn microphone_list(found: Vec<(String, String)>, chosen: Option<String>) -> (Vec<Option<String>>, Vec<String>, i32) {
    let (mut ids, mut names) = (vec![None], vec![t("Predefinito di sistema").to_string()]);
    for (id, name) in found {
        ids.push(Some(id));
        names.push(name);
    }
    if !ids.contains(&chosen) {
        ids.push(chosen.clone());
        names.push(t("Microfono non collegato").into());
    }
    let position = ids.iter().position(|id| *id == chosen).unwrap_or(0) as i32;
    (ids, names, position)
}

/// The settings as the page shows them now. What the page does not show comes from `old`.
pub fn read(page: &Preferenze, choices: &Choices, old: &Settings) -> Settings {
    let source = page.get_sorgente();
    let key = |i: usize, old: &String| page.get_tasti().row_data(i).map_or_else(|| old.clone(), String::from);
    let number = |v: i32, old: u32| u32::try_from(v).unwrap_or(old);
    let at = |list: &[Option<String>], i: i32, old: &Option<String>| {
        usize::try_from(i).ok().and_then(|i| list.get(i)).unwrap_or(old).clone()
    };
    let folder = page.get_cartella();
    Settings {
        language: language_code(page.get_lingua()).into(),
        replay_secs: page.get_durata() as u32,
        replay_on_disk: page.get_posizione() == 0,
        height: if old.height == 0 && page.get_risoluzione() == 1 {
            0
        } else {
            choose(&HEIGHTS, old.height, page.get_risoluzione())
        },
        fps: choose(&FPS, old.fps, page.get_fps()),
        quality: match page.get_qualita() {
            0 => Quality::Low,
            1 => Quality::Medium,
            _ => Quality::High,
        },
        discord_limit_mb: number(page.get_limite_discord(), old.discord_limit_mb),
        microphone_on: page.get_microfono(),
        microphone: at(&choices.microphones, page.get_dispositivo(), &old.microphone),
        microphone_volume: page.get_volume_microfono().clamp(0, 100) as u8,
        voice_on: page.get_amici(),
        voice_volume: page.get_volume_amici().clamp(0, 100) as u8,
        separate_tracks: page.get_tracce_separate(),
        start_with_windows: page.get_avvio(),
        auto_update: page.get_aggiornamenti(),
        notify: page.get_notifica(),
        sound: page.get_suono(),
        clips_dir: if folder.is_empty() { old.clips_dir.clone() } else { PathBuf::from(folder.as_str()) },
        max_storage_gb: number(page.get_spazio_massimo(), old.max_storage_gb),
        source: if source == 0 { Source::Game } else { Source::Monitor },
        monitor: if source == 0 { old.monitor.clone() } else { at(&choices.monitors, source - 1, &old.monitor) },
        hotkeys: Hotkeys {
            save: key(0, &old.hotkeys.save),
            copy_last: key(1, &old.hotkeys.copy_last),
            record: key(2, &old.hotkeys.record),
            microphone: key(3, &old.hotkeys.microphone),
            bookmark: key(4, &old.hotkeys.bookmark),
        },
        auto_clips: AutoClips {
            on: page.get_automatiche(),
            kills: page.get_uccisioni(),
            min_kills: choose(&MIN_KILLS, old.auto_clips.min_kills, page.get_uccisioni_minime()),
            wins: page.get_vittorie(),
            goals: page.get_gol(),
            deaths: page.get_morti(),
            special: page.get_speciali(),
            delete_old: page.get_elimina_vecchie(),
            ..old.auto_clips.clone()
        },
        ..old.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chosen_microphone_stays_chosen() {
        let found = || vec![("a".to_string(), "Cuffie".to_string()), ("b".to_string(), "USB".to_string())];
        assert_eq!(microphone_list(found(), None).2, 0);
        assert_eq!(microphone_list(found(), Some("b".into())).2, 2);
        let (ids, names, position) = microphone_list(found(), Some("c".into()));
        assert_eq!((ids[3].as_deref(), names[3].as_str(), position), (Some("c"), "Microfono non collegato", 3));
        assert_eq!(microphone_list(vec![], None).1.len(), 1);
    }

    #[test]
    fn a_language_keeps_its_place_in_the_list() {
        for (code, _) in LANGUAGES {
            assert_eq!(language_code(language_position(code)), *code);
        }
        assert_eq!((language_position(""), language_code(0), language_code(99)), (0, "", ""));
    }

    #[test]
    fn a_game_that_must_be_changed_starts_off_and_can_be_undone() {
        let mut a = AutoClips::default();
        assert!(!game_on(&a, "cs2"));
        assert!(game_on(&a, "minecraft"));
        turn_game(&mut a, "cs2", true);
        turn_game(&mut a, "cs2", true);
        assert!(game_on(&a, "cs2"));
        assert_eq!((a.set_up_games.len(), a.off_games.len()), (1, 0));
        turn_game(&mut a, "cs2", false);
        assert!(!game_on(&a, "cs2"));
        assert_eq!((a.set_up_games.len(), a.off_games.len()), (0, 1));
        turn_game(&mut a, "minecraft", false);
        turn_game(&mut a, "minecraft", true);
        assert!(game_on(&a, "minecraft"));
        assert!(a.set_up_games.is_empty());
    }

    #[test]
    fn only_a_lower_limit_deletes_more() {
        let with = |gb, delete_old| {
            let mut s = Settings { max_storage_gb: gb, ..Settings::default() };
            s.auto_clips.delete_old = delete_old;
            s
        };
        assert!(deletes_more(&with(50, false), &with(50, true)));
        assert!(deletes_more(&with(50, true), &with(40, true)));
        assert!(deletes_more(&with(0, true), &with(40, true)));
        assert!(!deletes_more(&with(50, true), &with(60, true)));
        assert!(!deletes_more(&with(50, true), &with(40, false)));
        assert!(!deletes_more(&with(50, true), &with(50, true)));
    }

    #[test]
    fn unusual_values_survive() {
        assert_eq!(closest(&HEIGHTS, 1200), 1);
        assert_eq!(choose(&HEIGHTS, 1200, 1), 1200);
        assert_eq!(choose(&HEIGHTS, 1200, 3), 2160);
        assert_eq!(choose(&FPS, 60, 0), 30);
        assert_eq!(choose(&FPS, 60, 9), 60);
    }
}
