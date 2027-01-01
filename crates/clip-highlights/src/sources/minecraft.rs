//! Minecraft Java writes the chat in its log, and with it advancements and deaths.
//!
//! Reading that log started from Rewind (`src/auto_clip.rs`), GPL-3.0-only. Differences: only the player's own events
//! count, every language of the game works, and other launchers are found too.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::Deserializer;

use clip_lang::say;

use super::{Moment, Source};
use crate::places::entries;
use crate::tail::{newest, text, Tail};
use crate::Places;

/// The player's name is among the first lines.
const HEAD: u64 = 512 * 1024;

pub struct Minecraft {
    places: Places,
    found: Option<Found>,
}

struct Found {
    log: Tail,
    messages: Messages,
}

impl Minecraft {
    pub fn new(places: &Places) -> Self {
        Self { places: places.clone(), found: None }
    }

    fn find(&self) -> Option<Found> {
        let log = newest(game_dirs(&self.places).into_iter().map(|d| d.join("logs").join("latest.log")))?;
        let player = player(&log)?;
        let mut words: Vec<(String, String)> = ENGLISH.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
        if let Some(code) = language(&log, &self.places).filter(|l| !l.starts_with("en_")) {
            // Servers often write in English whatever the language of the game, so both count.
            words.extend(translations(&self.places, &code).unwrap_or_default());
        }
        Some(Found { log: Tail::open(log).ok()?, messages: Messages::new(&player, words) })
    }
}

impl Source for Minecraft {
    fn poll(&mut self, out: &mut Vec<Moment>) {
        if self.found.is_none() {
            self.found = self.find();
        }
        if let Some(Found { log, messages }) = &mut self.found {
            log.lines(|line| out.extend(chat(line).and_then(|c| messages.read(c))));
        }
    }
}

/// Folders where a launcher runs the game.
fn game_dirs(places: &Places) -> Vec<PathBuf> {
    let (roaming, home) = (&places.roaming, &places.home);
    let mut dirs = vec![roaming.join(".minecraft"), home.join(".lunarclient/offline/multiver")];
    for instance in
        [roaming, &home.join("scoop/persist")].iter().flat_map(|r| entries(&r.join("PrismLauncher/instances")))
    {
        dirs.extend([instance.join("minecraft"), instance.join(".minecraft")]);
    }
    dirs.extend(entries(&home.join("curseforge/minecraft/Instances")));
    dirs.extend(entries(&roaming.join("ModrinthApp/profiles")));
    // Seen on a real PC: `profiles/<profile>/logs`.
    dirs.extend(entries(&home.join(".lunarclient/profiles")));
    dirs.extend(entries(&home.join(".lunarclient/profiles/lunar")));
    dirs
}

fn asset_dirs(places: &Places) -> [PathBuf; 4] {
    [
        places.roaming.join(".minecraft/assets"),
        places.roaming.join("PrismLauncher/assets"),
        places.roaming.join("ModrinthApp/meta/assets"),
        places.home.join("curseforge/minecraft/Install/assets"),
    ]
}

/// `[12:00:00] [Render thread/INFO]: Setting user: Tizio`
fn player(log: &Path) -> Option<String> {
    let mut head = Vec::new();
    File::open(log).ok()?.take(HEAD).read_to_end(&mut head).ok()?;
    head.split(|b| *b == b'\n').find_map(|line| {
        let line = text(line);
        let name = line.split_once("Setting user: ")?.1.trim();
        (!name.is_empty()).then(|| name.to_owned())
    })
}

/// `lang:it_it` in the options of the game, two folders above the log. A launcher that keeps them elsewhere usually
/// shares those of the normal game.
fn language(log: &Path, places: &Places) -> Option<String> {
    let options = [log.parent()?.parent()?, &places.roaming.join(".minecraft")]
        .iter()
        .find_map(|dir| std::fs::read_to_string(dir.join("options.txt")).ok())?;
    let code = options.lines().find_map(|l| l.strip_prefix("lang:"))?.trim().to_lowercase();
    code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_').then_some(code)
}

/// The messages we look for, in the language of the player, from the files of the game itself.
fn translations(places: &Places, code: &str) -> Option<Vec<(String, String)>> {
    let lang = format!("minecraft/lang/{code}.json");
    asset_dirs(places).iter().find_map(|assets| {
        let index = newest_version(entries(&assets.join("indexes")))?;
        let open = |p: &Path| File::open(p).ok().map(|f| serde_json::Deserializer::from_reader(BufReader::new(f)));
        let hash = Pick(&|k| k == "objects", Pick(&|k| k == lang, Pick(&|k| k == "hash", Text)))
            .deserialize(&mut open(&index)?)
            .ok()?;
        let hash = hash.into_values().next()?.into_values().next()?.remove("hash")?;
        let file = assets.join("objects").join(hash.get(..2)?).join(&hash);
        let ours = |k: &str| k.starts_with("death.") || k.starts_with("chat.type.advancement.");
        Some(Pick(&ours, Text).deserialize(&mut open(&file)?).ok()?.into_iter().collect())
    })
}

/// Each version of the game has its index. The messages hardly change, so the newest is good for all.
fn newest_version(indexes: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    indexes.max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// Keeps the few keys that match, without loading the rest: these files have thousands.
struct Pick<'a, V>(&'a dyn Fn(&str) -> bool, V);

#[derive(Clone)]
struct Text;

impl<'de> DeserializeSeed<'de> for Text {
    type Value = String;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<String, D::Error> {
        serde::Deserialize::deserialize(d)
    }
}

impl<V: Clone> Clone for Pick<'_, V> {
    fn clone(&self) -> Self {
        Self(self.0, self.1.clone())
    }
}

impl<'de, V: DeserializeSeed<'de> + Clone> DeserializeSeed<'de> for Pick<'_, V> {
    type Value = HashMap<String, V::Value>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de, V: DeserializeSeed<'de> + Clone> Visitor<'de> for Pick<'_, V> {
    type Value = HashMap<String, V::Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = HashMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if (self.0)(&key) {
                found.insert(key, map.next_value_seed(self.1.clone())?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }
}

/// What the game said in the chat. What players write has their name first, as `<Tizio>`.
fn chat(line: &str) -> Option<&str> {
    let said = line.split_once("[CHAT] ")?.1;
    (!said.starts_with('<')).then_some(said)
}

#[derive(Clone, Copy)]
enum Kind {
    Kill,
    Death,
    Advancement,
    Challenge,
}

/// The game's sentences with the player's name in place. Each is a list of parts with anything in between.
struct Messages {
    player: String,
    sentences: Vec<(Kind, Vec<String>)>,
}

impl Messages {
    fn new(player: &str, words: Vec<(String, String)>) -> Self {
        let mut sentences = Vec::new();
        for (key, words) in words {
            if key.starts_with("death.") {
                // `%2$s` is who did it, also in "died while fighting %2$s".
                if words.contains("%2$s") {
                    sentences.push((Kind::Kill, parts(&words, "%2$s", player)));
                }
                sentences.push((Kind::Death, parts(&words, "%1$s", player)));
            } else {
                let kind = if key.ends_with(".challenge") { Kind::Challenge } else { Kind::Advancement };
                let numbered = words.replacen("%s", "%1$s", 1).replacen("%s", "%2$s", 1);
                sentences.push((kind, parts(&numbered, "%1$s", player)));
            }
        }
        // Without any words around the name, everything would match.
        sentences.retain(|(_, parts)| parts.iter().map(|p| p.trim().len()).sum::<usize>() > player.len());
        Self { player: player.to_owned(), sentences }
    }

    fn read(&self, said: &str) -> Option<Moment> {
        // Nearly every line stops here.
        if !said.contains(&self.player) {
            return None;
        }
        let said = without_colors(said);
        let (kind, rest) = self.sentences.iter().find_map(|(kind, parts)| Some((*kind, matches(&said, parts)?)))?;
        let title = rest.trim_matches(|c: char| c.is_whitespace() || c == '[' || c == ']');
        Some(match kind {
            Kind::Kill => Moment::Kill,
            Kind::Death => Moment::Death,
            Kind::Advancement => Moment::Special(say!("Progresso: {title}", title)),
            Kind::Challenge => Moment::Special(say!("Sfida completata: {title}", title)),
        })
    }
}

/// `%1$s was slain by %2$s` with the player as `%2$s` gives `["", " was slain by Tizio"]`.
fn parts(words: &str, me: &str, player: &str) -> Vec<String> {
    let mut words = words.replace(me, player);
    for other in ["%1$s", "%2$s", "%3$s"] {
        words = words.replace(other, "\0");
    }
    words.split('\0').map(str::to_owned).collect()
}

/// The text in place of the last gap, if `said` has all the parts in order and nothing outside them.
fn matches<'a>(said: &'a str, parts: &[String]) -> Option<&'a str> {
    let (first, others) = parts.split_first()?;
    let Some((last, middle)) = others.split_last() else { return (said == first).then_some("") };
    let mut rest = said.strip_prefix(first.as_str())?;
    for part in middle {
        rest = rest.split_once(part.as_str())?.1;
    }
    rest.strip_suffix(last.as_str()).filter(|gap| !gap.is_empty())
}

fn without_colors(said: &str) -> String {
    let mut chars = said.chars();
    let mut out = String::with_capacity(said.len());
    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

/// English is inside the program of the game and not among its files. These are the usual cases.
const ENGLISH: &[(&str, &str)] = &[
    ("chat.type.advancement.task", "%s has made the advancement %s"),
    ("chat.type.advancement.goal", "%s has reached the goal %s"),
    ("chat.type.advancement.challenge", "%s has completed the challenge %s"),
    ("death.attack.player.item", "%1$s was slain by %2$s using %3$s"),
    ("death.attack.player", "%1$s was slain by %2$s"),
    ("death.attack.arrow.item", "%1$s was shot by %2$s using %3$s"),
    ("death.attack.arrow", "%1$s was shot by %2$s"),
    ("death.attack.explosion.player.item", "%1$s was blown up by %2$s using %3$s"),
    ("death.attack.explosion.player", "%1$s was blown up by %2$s"),
    ("death.attack.trident.item", "%1$s was impaled by %2$s with %3$s"),
    ("death.attack.trident", "%1$s was impaled by %2$s"),
    ("death.attack.mace_smash.item", "%1$s was smashed by %2$s with %3$s"),
    ("death.attack.mace_smash", "%1$s was smashed by %2$s"),
    ("death.attack.indirectMagic.item", "%1$s was killed by %2$s using %3$s"),
    ("death.attack.indirectMagic", "%1$s was killed by %2$s using magic"),
    ("death.attack.thrown", "%1$s was pummeled by %2$s"),
    ("death.attack.fireball", "%1$s was fireballed by %2$s"),
    ("death.attack.thorns", "%1$s was killed while trying to hurt %2$s"),
    ("death.fell.assist", "%1$s was doomed to fall by %2$s"),
    ("death.attack.fall.player", "%1$s hit the ground too hard while trying to escape %2$s"),
    ("death.attack.lava.player", "%1$s tried to swim in lava to escape %2$s"),
    ("death.attack.outOfWorld.player", "%1$s didn't want to live in the same world as %2$s"),
    ("death.attack.onFire.player", "%1$s was burned to a crisp while fighting %2$s"),
    ("death.attack.explosion", "%1$s blew up"),
    ("death.attack.fall", "%1$s hit the ground too hard"),
    ("death.fell.accident.generic", "%1$s fell from a high place"),
    ("death.attack.lava", "%1$s tried to swim in lava"),
    ("death.attack.onFire", "%1$s burned to death"),
    ("death.attack.inFire", "%1$s went up in flames"),
    ("death.attack.drown", "%1$s drowned"),
    ("death.attack.outOfWorld", "%1$s fell out of the world"),
    ("death.attack.inWall", "%1$s suffocated in a wall"),
    ("death.attack.starve", "%1$s starved to death"),
    ("death.attack.wither", "%1$s withered away"),
    ("death.attack.generic", "%1$s died"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn read(messages: &Messages, line: &str) -> Option<Moment> {
        chat(line).and_then(|c| messages.read(c))
    }

    #[test]
    fn a_game_in_italian() {
        let root = std::env::temp_dir().join(format!("clip-minecraft-{}", std::process::id()));
        let game = root.join(".minecraft");
        let write = |path: &str, text: &str| {
            let path = game.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("options.txt", "version:4189\nlang:it_it\nfov:0.0\n");
        write(
            "logs/latest.log",
            "[12:00:00] [Datafixer Bootstrap/INFO]: x\n[12:00:01] [Render thread/INFO]: Setting user: Tizio\n",
        );
        write(
            "assets/indexes/19.json",
            r#"{"objects":{"icons/x.png":{"hash":"00aa","size":1},"minecraft/lang/it_it.json":{"hash":"ab12","size":2}}}"#,
        );
        write(
            "assets/objects/ab/ab12",
            r#"{"block.x":"Pietra","chat.type.advancement.task":"%s ha compiuto il progresso %s","death.attack.player":"%1$s è stato ucciso da %2$s","death.attack.player.item":"%1$s è stato ucciso da %2$s con %3$s"}"#,
        );
        let places = Places { roaming: root.clone(), ..Places::default() };
        let mut source = Minecraft::new(&places);
        let mut poll = |line: &str| {
            use std::io::Write;
            let log = File::options().append(true).open(game.join("logs/latest.log"));
            log.unwrap().write_all(format!("[12:00:02] [Render thread/INFO]: {line}\n").as_bytes()).unwrap();
            let mut out = Vec::new();
            source.poll(&mut out);
            out
        };
        assert!(poll("[System] [CHAT] Caio è stato ucciso da Tizio").is_empty(), "written before we looked");
        assert_eq!(poll("[System] [CHAT] Caio è stato ucciso da Tizio"), [Moment::Kill]);
        assert_eq!(poll("[System] [CHAT] Caio è stato ucciso da Tizio con [Spada]"), [Moment::Kill]);
        assert_eq!(poll("[System] [CHAT] Tizio è stato ucciso da Zombi"), [Moment::Death]);
        let advancement = Moment::Special("Progresso: Diamanti!".into());
        assert_eq!(poll("[System] [CHAT] Tizio ha compiuto il progresso [Diamanti!]"), [advancement]);
        assert!(poll("[System] [CHAT] Caio ha compiuto il progresso [Diamanti!]").is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lunar_client_writes_in_the_folder_of_each_profile() {
        let root = std::env::temp_dir().join(format!("clip-lunar-{}", std::process::id()));
        let logs = root.join(".lunarclient/profiles/1.21/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("latest.log"), "[12:00:01] [Render thread/INFO]: Setting user: Tizio\n").unwrap();
        let places = Places { home: root.clone(), roaming: root.join("roaming"), ..Places::default() };
        let found = Minecraft::new(&places).find();
        assert!(found.is_some());
        drop(found);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn english_and_things_that_are_not_events() {
        let words = ENGLISH.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
        let m = Messages::new("Steve", words);
        let line = |s: &str| read(&m, &format!("[12:00:01] [Client thread/INFO]: [CHAT] {s}"));
        assert_eq!(line("Alex was slain by Steve"), Some(Moment::Kill));
        assert_eq!(line("§cAlex §7was shot by §aSteve"), Some(Moment::Kill));
        assert_eq!(line("Steve fell from a high place"), Some(Moment::Death));
        assert_eq!(line("Steve was slain by Zombie"), Some(Moment::Death));
        let challenge = Moment::Special("Sfida completata: Uneasy Alliance".into());
        assert_eq!(line("Steve has completed the challenge [Uneasy Alliance]"), Some(challenge));
        assert_eq!(line("<Alex> Bob was slain by Steve"), None);
        assert_eq!(line("Steve joined the game"), None);
        assert_eq!(line("Alex was slain by Steve2"), None);
        assert_eq!(read(&m, "[12:00:01] [Server thread/INFO]: Steve has made the advancement [Stone Age]"), None);
    }
}
