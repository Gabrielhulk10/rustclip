//! Shortcuts recorded in the settings.

use slint::platform::Key;

/// Name of a pressed shortcut, empty when it cannot be one: it needs Ctrl or Alt, or an F key.
pub fn shortcut_name(text: &str, ctrl: bool, alt: bool, shift: bool) -> String {
    const F_KEYS: [Key; 12] = [
        Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6,
        Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
    ];
    let mut chars = text.chars();
    let (Some(pressed), None) = (chars.next(), chars.next()) else { return String::new() };
    let f_key = F_KEYS.iter().position(|k| char::from(*k) == pressed);
    let name = match f_key {
        // Alt+F4 closes the game.
        Some(3) if alt => return String::new(),
        Some(i) => format!("F{}", i + 1),
        None if pressed.is_ascii_alphanumeric() && (ctrl || alt) => pressed.to_ascii_uppercase().to_string(),
        None => return String::new(),
    };
    let mut keys = Vec::new();
    for (held, label) in [(ctrl, "Ctrl"), (alt, "Alt"), (shift, "Shift")] {
        if held {
            keys.push(label);
        }
    }
    keys.push(&name);
    keys.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_need_a_modifier_or_an_f_key() {
        let f = |k: Key| char::from(k).to_string();
        assert_eq!(shortcut_name("c", false, true, false), "Alt+C");
        assert_eq!(shortcut_name("X", true, true, true), "Ctrl+Alt+Shift+X");
        assert_eq!(shortcut_name(&f(Key::F9), false, false, false), "F9");
        assert_eq!(shortcut_name(&f(Key::F4), false, true, false), "");
        assert_eq!(shortcut_name("c", false, false, true), "");
        assert_eq!(shortcut_name(&f(Key::Tab), false, true, false), "");
        assert_eq!(shortcut_name(&f(Key::LeftArrow), true, false, false), "");
        assert_eq!(shortcut_name("", true, false, false), "");
    }
}
