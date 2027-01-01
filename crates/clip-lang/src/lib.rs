//! The languages of the app.
//!
//! The texts in the code are in Italian. [`t`] and [`say!`] give them in the language in use, from `po/`. A new language
//! is a new folder there and a line in [`LANGUAGES`]; `tests/complete.rs` says what is missing.

use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

/// The one the code is written in.
const SOURCE: &str = "it";

/// Code and own name of each language, in the order of the settings.
pub const LANGUAGES: &[(&str, &str)] = &[(SOURCE, "Italiano"), ("en", "English")];

/// Position in `TABLES`; anything else is Italian.
static CURRENT: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Uses the language with this code from now on. An empty or unknown one means the language of Windows.
/// Gives back the code of the language in use.
pub fn choose(code: &str) -> &'static str {
    let known = |code: &str| LANGUAGES.iter().map(|(c, _)| *c).find(|c| *c == code);
    // Who has Windows in a language that is not here is more likely to read English.
    let code = known(code).or_else(|| known(of_windows())).unwrap_or("en");
    CURRENT.store(TABLES.iter().position(|(c, _)| *c == code).unwrap_or(usize::MAX), Ordering::Relaxed);
    code
}

/// The code of the language that Windows itself shows.
#[cfg(windows)]
fn of_windows() -> &'static str {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: it takes nothing and only gives a number.
    let language = unsafe { GetUserDefaultUILanguage() };
    // The low ten bits are the language, the others the country.
    match language & 0x3ff {
        0x07 => "de",
        0x0a => "es",
        0x0c => "fr",
        0x10 => "it",
        0x16 => "pt",
        _ => "en",
    }
}

#[cfg(not(windows))]
fn of_windows() -> &'static str {
    SOURCE
}

/// An Italian text in the language in use.
pub fn t(text: &'static str) -> &'static str {
    let Some((_, table)) = TABLES.get(CURRENT.load(Ordering::Relaxed)) else { return text };
    look_up(table, text)
}

fn look_up(table: &[(&'static str, &'static str)], text: &'static str) -> &'static str {
    table.binary_search_by_key(&text, |(id, _)| id).map_or(text, |i| table[i].1)
}

/// Like `format!`, in the language in use: `say!("{n} clip", n)`, `say!("{n} clip", n = list.len())`.
/// The values are listed after the text, which has only their names in it.
#[macro_export]
macro_rules! say {
    ($text:literal $(, $name:ident $(= $value:expr)?)+ $(,)?) => {
        $crate::fill($crate::t($text), &[$((stringify!($name), &$crate::value!($name $(= $value)?))),+])
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! value {
    ($name:ident) => {
        $name
    };
    ($name:ident = $value:expr) => {
        $value
    };
}

/// Puts each value where its name is in braces.
#[doc(hidden)]
pub fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let named = after.split_once('}').and_then(|(name, after)| {
            let (_, value) = values.iter().find(|(n, _)| *n == name)?;
            Some((value, after))
        });
        match named {
            Some((value, after)) => {
                out.push_str(&value.to_string());
                rest = after;
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_go_where_their_names_are() {
        let n = 3;
        assert_eq!(say!("{n} di {all}", n, all = 2 + 3), "3 di 5");
        // A value is never read as a text of the app.
        assert_eq!(fill("{a} e {b}", &[("a", &"{b}"), ("b", &1)]), "{b} e 1");
        assert_eq!(fill("{x} { {a}", &[("a", &1)]), "{x} { 1");
    }

    /// The only test that changes the language: it holds for the whole program.
    #[test]
    fn the_language_can_change_and_go_back() {
        assert_eq!(t("Impostazioni"), "Impostazioni");
        assert_eq!(choose("en"), "en");
        assert_eq!(t("Impostazioni"), "Settings");
        assert_eq!(t("Non tradotto"), "Non tradotto");
        assert_eq!(choose("it"), "it");
        assert_eq!(t("Impostazioni"), "Impostazioni");
        assert!(!choose("").is_empty() && !choose("xx").is_empty());
        choose("it");
    }
}
