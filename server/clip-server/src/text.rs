//! Text written by people.

use crate::error::{Error, Result};

/// Trims, and refuses control characters and the invisible ones used to fake or
/// reverse names. Line breaks are allowed only where `lines` is true.
pub fn clean(text: &str, min: usize, max: usize, lines: bool, code: &'static str) -> Result<String> {
    let text = text.trim();
    let length = text.chars().count();
    let bad = |c: char| {
        (c.is_control() && !(lines && c == '\n'))
            || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    if length < min || length > max || text.chars().any(bad) {
        return Err(Error::Bad(code));
    }
    Ok(text.to_owned())
}

/// A name that comes from Discord: fixed up instead of refused.
pub fn display_name(name: &str) -> String {
    let kept: String = name.chars().filter(|c| clean(&c.to_string(), 0, 1, false, "").is_ok()).take(32).collect();
    let kept = kept.trim();
    if kept.is_empty() { "Giocatore".into() } else { kept.into() }
}

const RESERVED: [&str; 12] = [
    "admin",
    "administrator",
    "amministratore",
    "moderator",
    "moderatore",
    "staff",
    "support",
    "supporto",
    "system",
    "official",
    "ufficiale",
    "security",
];

pub fn handle(text: &str) -> Result<String> {
    let handle = text.trim().to_ascii_lowercase();
    let valid = (3..=20).contains(&handle.len())
        && handle.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !valid || RESERVED.contains(&handle.as_str()) { Err(Error::Bad("bad_handle")) } else { Ok(handle) }
}

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_hidden_and_reversed_text() {
        assert_eq!(clean("  ciao 🎮 ", 1, 10, false, "x").unwrap(), "ciao 🎮");
        for bad in ["", "a\u{202e}b", "a\u{0}b", "a\nb", "\u{200b}", "12345678901"] {
            assert!(clean(bad, 1, 10, false, "x").is_err(), "{bad:?}");
        }
        assert!(clean("a\nb", 1, 10, true, "x").is_ok());
        assert_eq!(display_name("\u{202e}\u{0}"), "Giocatore");
        assert_eq!(display_name("Lu\u{202e}ca"), "Luca");
    }

    #[test]
    fn handles() {
        assert_eq!(handle("Player_01").unwrap(), "player_01");
        for bad in ["ab", "admin", "pla yer", "plàyer", "a'--", "aaaaaaaaaaaaaaaaaaaaa"] {
            assert!(handle(bad).is_err(), "{bad}");
        }
    }
}
