//! Reads key combinations such as `Alt+C`.
//!
//! Adapted from Rewind (`parse_hotkey_combo` and `parse_vk` in `src/win_ffi.rs`), GPL-3.0-only.
#![cfg_attr(not(windows), allow(dead_code))]

pub const ALT: u32 = 1;
pub const CTRL: u32 = 2;
pub const SHIFT: u32 = 4;
pub const WIN: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Combo {
    /// The `MOD_*` bits of `RegisterHotKey`.
    pub mods: u32,
    pub vk: u32,
}

/// `None` if a part is unknown, if there is not exactly one key, or if the combination would take a normal typing
/// key away from every program (`C`, `Shift+C`).
pub fn parse(text: &str) -> Option<Combo> {
    let mut mods = 0;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        match part.to_ascii_uppercase().as_str() {
            "CTRL" | "CONTROL" => mods |= CTRL,
            "ALT" => mods |= ALT,
            "SHIFT" => mods |= SHIFT,
            "WIN" | "SUPER" => mods |= WIN,
            name => {
                if key.replace(virtual_key(name)?).is_some() {
                    return None;
                }
            }
        }
    }
    let vk = key?;
    if mods & !SHIFT == 0 && types_or_edits(vk) {
        return None;
    }
    Some(Combo { mods, vk })
}

fn types_or_edits(vk: u32) -> bool {
    matches!(vk, 0x08 | 0x09 | 0x0D | 0x20..=0x28 | 0x2E | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xE2)
}

fn virtual_key(name: &str) -> Option<u32> {
    if let &[b] = name.as_bytes() {
        return b.is_ascii_alphanumeric().then_some(b as u32);
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then(|| 0x6F + n);
    }
    // Keys whose character depends on the keyboard are stored by code, for example VK_0xBC.
    if let Some(hex) = name.strip_prefix("VK_0X") {
        let vk = u32::from_str_radix(hex, 16).ok()?;
        let modifier = matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5);
        return ((0x08..=0xFE).contains(&vk) && !modifier).then_some(vk);
    }
    Some(match name {
        "SPACE" => 0x20,
        "TAB" => 0x09,
        "ENTER" => 0x0D,
        "BACKSPACE" => 0x08,
        "INSERT" => 0x2D,
        "DELETE" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        "UP" => 0x26,
        "DOWN" => 0x28,
        "LEFT" => 0x25,
        "RIGHT" => 0x27,
        "NUMPAD0" => 0x60,
        "NUMPAD1" => 0x61,
        "NUMPAD2" => 0x62,
        "NUMPAD3" => 0x63,
        "NUMPAD4" => 0x64,
        "NUMPAD5" => 0x65,
        "NUMPAD6" => 0x66,
        "NUMPAD7" => 0x67,
        "NUMPAD8" => 0x68,
        "NUMPAD9" => 0x69,
        "NUMPADMULTIPLY" => 0x6A,
        "NUMPADADD" => 0x6B,
        "NUMPADSUBTRACT" => 0x6D,
        "NUMPADDECIMAL" => 0x6E,
        "NUMPADDIVIDE" => 0x6F,
        "PRINTSCREEN" => 0x2C,
        "PAUSE" => 0x13,
        "SCROLLLOCK" => 0x91,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keys_are_valid_and_different() {
        use crate::default_keys::*;
        let all = [
            SAVE_REPLAY,
            COPY_LAST_CLIP,
            TOGGLE_RECORDING,
            TOGGLE_MICROPHONE,
            ADD_BOOKMARK,
        ]
        .map(|k| parse(k).unwrap());
        for (i, a) in all.iter().enumerate() {
            assert!(!all[..i].contains(a));
        }
        assert_eq!(
            all[0],
            Combo {
                mods: ALT,
                vk: 'C' as u32
            }
        );
    }

    #[test]
    fn spelling() {
        assert_eq!(parse(" ctrl + shift+f9 "), parse("Shift+Ctrl+F9"));
        assert_eq!(parse("F1").unwrap().vk, 0x70);
        assert_eq!(parse("F24").unwrap().vk, 0x87);
        assert_eq!(parse("Alt+VK_0xBC").unwrap().vk, 0xBC);
    }

    #[test]
    fn refused() {
        for bad in [
            "",
            "Alt",
            "Alt+",
            "Alt+C+D",
            "Alt+Boh",
            "F25",
            "Alt+VK_0x10",
            "Alt+È",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        // These would stop people from typing.
        for bad in ["C", "Shift+C", "Space", "5", "Shift+Enter"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
