//! herdr's key-combo grammar, used to validate `keys` before they reach herdr.
//!
//! A port of herdr 0.9.5 `parse_key_combo` (`src/config/keybinds.rs`) and the API aliases in
//! `normalize_api_key_alias` (`src/app/api_helpers.rs`). See `docs/VERIFY.md` §1.5.

/// Whether herdr's `pane.send_keys` / `pane.send_input` accepts `key`.
///
/// Examples: `enter`, `esc`, `y`, `ctrl+c`, `C-c`, `shift+tab`, `alt+left`, `f5`, `+`.
pub fn is_valid_key(key: &str) -> bool {
    let key = match key.trim() {
        "C-c" | "c-c" => "ctrl+c",
        "+" => "plus",
        other => other,
    };
    is_valid_combo(key)
}

fn is_modifier(token: &str) -> bool {
    matches!(
        token.to_lowercase().as_str(),
        "ctrl"
            | "control"
            | "shift"
            | "alt"
            | "option"
            | "meta"
            | "cmd"
            | "command"
            | "super"
            | "hyper"
    )
}

fn is_valid_combo(s: &str) -> bool {
    let s = s.trim();
    if s == "+" {
        return true;
    }
    if let Some(modifiers) = s.strip_suffix("++") {
        return modifiers
            .split('+')
            .all(|m| !m.trim().is_empty() && is_modifier(m.trim()));
    }
    let mut key = None;
    for part in s.split('+') {
        let part = part.trim();
        if part.is_empty() {
            return false;
        }
        if is_modifier(part) {
            continue;
        }
        if key.replace(part).is_some() {
            return false;
        }
    }
    let Some(key) = key else {
        return false;
    };
    let mut chars = key.chars();
    let single_char = chars.next().is_some() && chars.next().is_none();
    let lower = key.to_lowercase();
    match lower.as_str() {
        "space" | "enter" | "return" | "esc" | "escape" | "tab" | "backspace" | "bs" | "left"
        | "right" | "up" | "down" | "minus" | "comma" | "period" | "slash" | "backslash"
        | "quote" | "double_quote" | "double-quote" | "semicolon" | "colon" | "percent"
        | "ampersand" | "backtick" | "plus" => true,
        _ if single_char => true,
        // herdr: `s[1..].parse::<u8>()` into `KeyCode::F`. `F(0)` is not a key (`f1`…`f255`).
        s => s
            .strip_prefix('f')
            .is_some_and(|n| n.parse::<u8>().is_ok_and(|number| number >= 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid_key;

    #[test]
    fn accepts_what_herdr_accepts() {
        for key in [
            "y",
            "n",
            "Y",
            "enter",
            "Return",
            "esc",
            "ctrl+c",
            "C-c",
            "c-c",
            "Ctrl + C",
            "up",
            "down",
            "shift+tab",
            "alt+left",
            "f1",
            "f5",
            "f12",
            "f255",
            "+",
            "ctrl++",
            "space",
            "é",
            "cmd+shift+k",
            "double-quote",
        ] {
            assert!(is_valid_key(key), "{key:?} should be valid");
        }
    }

    #[test]
    fn rejects_what_herdr_rejects() {
        for key in [
            "", " ", "ctrl", "ctrl+", "home", "end", "pageup", "delete", "ctrl+a+b", "enterr",
            "fx", "f0", "f00", "f256", "++", "a++",
        ] {
            assert!(!is_valid_key(key), "{key:?} should be invalid");
        }
    }
}
