//! Every text of the app is in every language, with the same values in it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[path = "../src/po.rs"]
mod po;

/// Context and Italian text.
type Key = (String, String);

fn files(dir: &Path, ending: &str, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
        if entry.is_dir() {
            files(&entry, ending, found);
        } else if entry.extension().is_some_and(|e| e == ending) {
            found.push(entry);
        }
    }
}

/// The text in quotes at the start of `code`, and what follows it.
fn quoted(code: &str) -> Option<(String, &str)> {
    let inside = code.trim_start().strip_prefix('"')?;
    let mut escaped = false;
    let end = inside.find(|c| {
        let ends = c == '"' && !escaped;
        escaped = c == '\\' && !escaped;
        ends
    })?;
    Some((po::unquote(&inside[..end]), &inside[end + 1..]))
}

/// What comes right after each `call`, if it is a text in quotes.
fn texts(code: &str, call: &str, found: &mut BTreeSet<Key>) {
    for (at, _) in code.match_indices(call) {
        // `t(` is also the end of `print(`.
        if code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let Some((first, rest)) = quoted(&code[at + call.len()..]) else { continue };
        let second = rest.trim_start().strip_prefix("=>").and_then(quoted);
        found.insert(match second {
            Some((id, _)) => (first, id),
            None => (String::new(), first),
        });
    }
}

fn used(folder: &str, ending: &str, calls: &[&str]) -> BTreeSet<Key> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = Vec::new();
    for dir in std::fs::read_dir(crates).unwrap().map(|e| e.unwrap().path().join(folder)) {
        if dir.is_dir() && !dir.starts_with(crates.join("clip-lang")) {
            files(&dir, ending, &mut found);
        }
    }
    let mut keys = BTreeSet::new();
    for file in found {
        // Git on Windows may end the lines in its own way; the compiler reads them like the others.
        let code = std::fs::read_to_string(file).unwrap().replace("\r\n", "\n");
        for call in calls {
            texts(&code, call, &mut keys);
        }
    }
    assert!(keys.len() > 50, "the texts are written in another way: {}", keys.len());
    keys
}

/// What is in braces.
fn values(text: &str) -> BTreeSet<&str> {
    text.split('{').skip(1).filter_map(|t| t.split_once('}')).map(|(name, _)| name).collect()
}

fn check(file: &str, used: &BTreeSet<Key>) {
    let mut wrong = Vec::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("po")).unwrap() {
        let path = entry.unwrap().path().join("LC_MESSAGES").join(file);
        let mut known = BTreeMap::new();
        for e in po::read(&std::fs::read_to_string(&path).unwrap()) {
            if e.text.is_empty() || values(&e.id) != values(&e.text) {
                wrong.push(format!("{}: {:?} does not match {:?}", path.display(), e.text, e.id));
            }
            if known.insert((e.context, e.id.clone()), e.text).is_some() {
                wrong.push(format!("{}: twice {:?}", path.display(), e.id));
            }
        }
        let missing = used.iter().filter(|k| !known.contains_key(*k)).map(|k| ("missing", k));
        let extra = known.keys().filter(|k| !used.contains(*k)).map(|k| ("not used any more", k));
        wrong.extend(missing.chain(extra).map(|(what, (context, id))| {
            format!("{}: {what}: {context}{}{id:?}", path.display(), if context.is_empty() { "" } else { " => " })
        }));
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn the_window_is_translated() {
    check("clip-ui.po", &used("ui", "slint", &["@tr("]));
}

#[test]
fn the_programs_are_translated() {
    check("programs.po", &used("src", "rs", &["t(", "say!("]));
}

#[test]
fn every_language_can_be_chosen() {
    let mut folders: BTreeSet<String> = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("po"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    folders.insert("it".into());
    assert_eq!(clip_lang::LANGUAGES.iter().map(|(code, _)| code.to_string()).collect::<BTreeSet<_>>(), folders);
}
