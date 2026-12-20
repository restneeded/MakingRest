//! Key names and combinations, such as `enter`, `ctrl+s`, or `shift+tab`.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Ctrl,
    Shift,
    Alt,
    /// The Windows key. The guard refuses combinations that use it.
    Meta,
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Space,
    /// F1 to F24.
    F(u8),
    /// The context menu key.
    Menu,
    /// A printable character, such as `a`, `7`, or `/`.
    Char(char),
}

impl Key {
    pub fn is_modifier(&self) -> bool {
        matches!(self, Key::Ctrl | Key::Shift | Key::Alt | Key::Meta)
    }

    fn parse(name: &str) -> Option<Key> {
        // `{ENTER}` and `<enter>`, as SendKeys and some models write keys.
        let name = name.trim();
        let name = name
            .strip_prefix('{')
            .and_then(|n| n.strip_suffix('}'))
            .or_else(|| name.strip_prefix('<').and_then(|n| n.strip_suffix('>')))
            .filter(|n| n.chars().count() > 1)
            .unwrap_or(name);
        let lower = name.trim().to_ascii_lowercase().replace(' ', "_");
        let key = match lower.as_str() {
            "ctrl" | "control" | "ctl" | "control_l" | "control_r" | "ctrl_l" | "ctrl_r"
            | "lctrl" | "rctrl" | "lcontrol" | "rcontrol" => Key::Ctrl,
            "shift" | "shift_l" | "shift_r" | "lshift" | "rshift" => Key::Shift,
            "alt" | "option" | "alt_l" | "alt_r" | "lalt" | "ralt" | "altgr" => Key::Alt,
            "win" | "windows" | "meta" | "super" | "cmd" | "command" | "super_l" | "super_r"
            | "meta_l" | "meta_r" | "lwin" | "rwin" | "win_l" | "win_r" => Key::Meta,
            "enter" | "return" | "kp_enter" | "numpad_enter" | "linefeed" => Key::Enter,
            "tab" | "iso_left_tab" => Key::Tab,
            "esc" | "escape" => Key::Escape,
            "backspace" | "back" | "back_space" | "bksp" | "bs" => Key::Backspace,
            "delete" | "del" | "kp_delete" => Key::Delete,
            "insert" | "ins" | "kp_insert" => Key::Insert,
            "home" | "kp_home" => Key::Home,
            "end" | "kp_end" => Key::End,
            "pageup" | "page_up" | "pgup" | "prior" | "kp_prior" | "kp_page_up" => Key::PageUp,
            "pagedown" | "page_down" | "pgdn" | "next" | "kp_next" | "kp_page_down" => {
                Key::PageDown
            }
            "up" | "arrowup" | "arrow_up" | "up_arrow" | "uparrow" | "kp_up" => Key::Up,
            "down" | "arrowdown" | "arrow_down" | "down_arrow" | "downarrow" | "kp_down" => {
                Key::Down
            }
            "left" | "arrowleft" | "arrow_left" | "left_arrow" | "leftarrow" | "kp_left" => {
                Key::Left
            }
            "right" | "arrowright" | "arrow_right" | "right_arrow" | "rightarrow" | "kp_right" => {
                Key::Right
            }
            "space" | "spacebar" | "space_bar" => Key::Space,
            "menu" | "apps" | "contextmenu" | "context_menu" => Key::Menu,
            "plus" => Key::Char('+'),
            "minus" => Key::Char('-'),
            _ => {
                if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
                    && (1..=24).contains(&n)
                {
                    return Some(Key::F(n));
                }
                let mut chars = name.trim().chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if !c.is_whitespace() => Key::Char(c.to_ascii_lowercase()),
                    _ => return None,
                }
            }
        };
        Some(key)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::F(n) => write!(f, "f{n}"),
            Key::Char(c) => write!(f, "{c}"),
            Key::Meta => write!(f, "win"),
            other => write!(f, "{}", format!("{other:?}").to_lowercase()),
        }
    }
}

/// Modifiers held down while one key is pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCombo {
    pub modifiers: Vec<Key>,
    pub key: Key,
}

impl KeyCombo {
    pub fn has(&self, key: Key) -> bool {
        self.modifiers.contains(&key) || self.key == key
    }

    /// Combinations that switch away from the current window or open system UI. The guard
    /// refuses these, because the next keystroke would land somewhere nobody approved.
    pub fn leaves_window(&self) -> bool {
        self.has(Key::Meta)
            || (self.has(Key::Alt) && matches!(self.key, Key::Tab | Key::Escape))
            || (self.has(Key::Ctrl) && self.key == Key::Escape)
            || (self.has(Key::Ctrl) && self.has(Key::Shift) && self.key == Key::Escape)
            || (self.has(Key::Ctrl) && self.has(Key::Alt) && self.key == Key::Delete)
    }
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for m in &self.modifiers {
            write!(f, "{m}+")?;
        }
        write!(f, "{}", self.key)
    }
}

/// Parses `ctrl+shift+s`, `Enter`, or `alt+f4`. Parts are split on `+`, so the plus key
/// itself is written `plus`, as in `ctrl+plus`.
pub fn parse_combo(text: &str) -> Result<KeyCombo, String> {
    // `ctrl-s` and `Ctrl-Shift-S`, as editors write combinations: dashes are read as
    // pluses when what comes before the first one is a modifier.
    let dashed;
    let text = match text.split_once('-') {
        Some((first, _))
            if !text.contains('+')
                && Key::parse(first).is_some_and(|k| k.is_modifier())
                && text.split('-').all(|p| !p.trim().is_empty()) =>
        {
            dashed = text.replace('-', "+");
            dashed.as_str()
        }
        _ => text,
    };
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    if text.trim().is_empty() || parts.iter().any(|p| p.is_empty()) {
        return Err(format!(
            "`{text}` is not a key. Use names like enter, tab, ctrl+s, or shift+tab"
        ));
    }
    let mut keys = Vec::new();
    for part in &parts {
        let key = Key::parse(part).ok_or_else(|| {
            format!("unknown key `{part}` in `{text}`. Use names like enter, esc, f5, ctrl, shift, alt, or one character")
        })?;
        keys.push(key);
    }
    let key = keys.pop().expect("at least one part");
    if let Some(bad) = keys.iter().find(|k| !k.is_modifier()) {
        return Err(format!(
            "`{bad}` in `{text}` is not a modifier. Only ctrl, shift, alt, and win can be held with another key"
        ));
    }
    // One order and no repeats, so `alt+ctrl+x` and `ctrl+alt+x` are the same combination
    // to the guard, which compares them against the keys it refuses.
    let modifiers = [Key::Ctrl, Key::Shift, Key::Alt, Key::Meta]
        .into_iter()
        .filter(|m| keys.contains(m) && *m != key)
        .collect();
    Ok(KeyCombo { modifiers, key })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_parse() {
        let c = parse_combo("Ctrl+Shift+S").unwrap();
        assert_eq!(c.modifiers, vec![Key::Ctrl, Key::Shift]);
        assert_eq!(c.key, Key::Char('s'));
        assert_eq!(c.to_string(), "ctrl+shift+s");
        assert_eq!(parse_combo("enter").unwrap().key, Key::Enter);
        assert_eq!(parse_combo("alt+F4").unwrap().key, Key::F(4));
        assert_eq!(parse_combo("ctrl+plus").unwrap().key, Key::Char('+'));
        assert_eq!(parse_combo("shift").unwrap().key, Key::Shift);
        assert!(parse_combo("").is_err());
        assert!(parse_combo("ctrl+").is_err());
        assert!(parse_combo("a+b").is_err());
        assert!(parse_combo("ctrl+banana").is_err());
        assert!(parse_combo("f25").is_err());
        // Names other tools use for the same keys.
        assert_eq!(parse_combo("Return").unwrap().key, Key::Enter);
        assert_eq!(parse_combo("KP_Enter").unwrap().key, Key::Enter);
        assert_eq!(parse_combo("{ENTER}").unwrap().key, Key::Enter);
        assert_eq!(parse_combo("<esc>").unwrap().key, Key::Escape);
        assert_eq!(parse_combo("Prior").unwrap().key, Key::PageUp);
        assert_eq!(parse_combo("BackSpace").unwrap().key, Key::Backspace);
        assert_eq!(
            parse_combo("Control_L+c").unwrap(),
            parse_combo("ctrl+c").unwrap()
        );
        assert_eq!(
            parse_combo("Ctrl-Shift-S").unwrap(),
            parse_combo("ctrl+shift+s").unwrap()
        );
        assert_eq!(parse_combo("-").unwrap().key, Key::Char('-'));
        assert_eq!(parse_combo("{").unwrap().key, Key::Char('{'));
        // Order and repeats do not matter.
        assert_eq!(
            parse_combo("alt+ctrl+ctrl+backspace").unwrap(),
            parse_combo("ctrl+alt+backspace").unwrap()
        );
    }

    #[test]
    fn window_switching_combos_are_flagged() {
        for bad in [
            "win+r",
            "alt+tab",
            "alt+shift+tab",
            "ctrl+esc",
            "ctrl+shift+esc",
            "ctrl+alt+del",
            "win",
        ] {
            assert!(parse_combo(bad).unwrap().leaves_window(), "{bad}");
        }
        for ok in ["ctrl+s", "alt+f4", "enter", "ctrl+a", "shift+tab", "esc"] {
            assert!(!parse_combo(ok).unwrap().leaves_window(), "{ok}");
        }
    }
}
