//! The keys a keybind can use, and the names a `bind` cannot take in generated C++.
//!
//! `fixtures/menu/names.json` holds the same two lists for the menu builder.

/// Longest key name accepted. Every real one is far shorter.
pub const MAX_KEY_NAME: usize = 32;

/// One bindable key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuKey {
    /// The name templates and saved settings use.
    pub name: &'static str,
    /// The Windows virtual-key code.
    pub code: u8,
    /// Other spellings accepted in a template.
    pub aliases: &'static [&'static str],
}

const fn key(name: &'static str, code: u8, aliases: &'static [&'static str]) -> MenuKey {
    MenuKey {
        name,
        code,
        aliases,
    }
}

/// Every bindable key. The left and right modifiers come before the plain ones: Windows
/// reports both as down, and the overlay takes the first match when a key is captured.
#[rustfmt::skip]
pub const MENU_KEYS: &[MenuKey] = &[
    key("MOUSE1", 0x01, &["LBUTTON", "LMB"]),
    key("MOUSE2", 0x02, &["RBUTTON", "RMB"]),
    key("MOUSE3", 0x04, &["MBUTTON", "MMB"]),
    key("MOUSE4", 0x05, &["XBUTTON1"]),
    key("MOUSE5", 0x06, &["XBUTTON2"]),
    key("F1", 0x70, &[]),
    key("F2", 0x71, &[]),
    key("F3", 0x72, &[]),
    key("F4", 0x73, &[]),
    key("F5", 0x74, &[]),
    key("F6", 0x75, &[]),
    key("F7", 0x76, &[]),
    key("F8", 0x77, &[]),
    key("F9", 0x78, &[]),
    key("F10", 0x79, &[]),
    key("F11", 0x7A, &[]),
    key("F12", 0x7B, &[]),
    key("F13", 0x7C, &[]),
    key("F14", 0x7D, &[]),
    key("F15", 0x7E, &[]),
    key("F16", 0x7F, &[]),
    key("F17", 0x80, &[]),
    key("F18", 0x81, &[]),
    key("F19", 0x82, &[]),
    key("F20", 0x83, &[]),
    key("F21", 0x84, &[]),
    key("F22", 0x85, &[]),
    key("F23", 0x86, &[]),
    key("F24", 0x87, &[]),
    key("A", 0x41, &[]),
    key("B", 0x42, &[]),
    key("C", 0x43, &[]),
    key("D", 0x44, &[]),
    key("E", 0x45, &[]),
    key("F", 0x46, &[]),
    key("G", 0x47, &[]),
    key("H", 0x48, &[]),
    key("I", 0x49, &[]),
    key("J", 0x4A, &[]),
    key("K", 0x4B, &[]),
    key("L", 0x4C, &[]),
    key("M", 0x4D, &[]),
    key("N", 0x4E, &[]),
    key("O", 0x4F, &[]),
    key("P", 0x50, &[]),
    key("Q", 0x51, &[]),
    key("R", 0x52, &[]),
    key("S", 0x53, &[]),
    key("T", 0x54, &[]),
    key("U", 0x55, &[]),
    key("V", 0x56, &[]),
    key("W", 0x57, &[]),
    key("X", 0x58, &[]),
    key("Y", 0x59, &[]),
    key("Z", 0x5A, &[]),
    key("0", 0x30, &[]),
    key("1", 0x31, &[]),
    key("2", 0x32, &[]),
    key("3", 0x33, &[]),
    key("4", 0x34, &[]),
    key("5", 0x35, &[]),
    key("6", 0x36, &[]),
    key("7", 0x37, &[]),
    key("8", 0x38, &[]),
    key("9", 0x39, &[]),
    key("INSERT", 0x2D, &["INS"]),
    key("DELETE", 0x2E, &["DEL"]),
    key("HOME", 0x24, &[]),
    key("END", 0x23, &[]),
    key("PAGEUP", 0x21, &["PGUP", "PRIOR"]),
    key("PAGEDOWN", 0x22, &["PGDN", "NEXT"]),
    key("UP", 0x26, &["ARROWUP"]),
    key("DOWN", 0x28, &["ARROWDOWN"]),
    key("LEFT", 0x25, &["ARROWLEFT"]),
    key("RIGHT", 0x27, &["ARROWRIGHT"]),
    key("LSHIFT", 0xA0, &["LEFTSHIFT", "SHIFTLEFT"]),
    key("RSHIFT", 0xA1, &["RIGHTSHIFT", "SHIFTRIGHT"]),
    key("LCTRL", 0xA2, &["LEFTCTRL", "LCONTROL", "CONTROLLEFT"]),
    key("RCTRL", 0xA3, &["RIGHTCTRL", "RCONTROL", "CONTROLRIGHT"]),
    key("LALT", 0xA4, &["LEFTALT", "LMENU", "ALTLEFT"]),
    key("RALT", 0xA5, &["RIGHTALT", "RMENU", "ALTRIGHT"]),
    key("SHIFT", 0x10, &[]),
    key("CTRL", 0x11, &["CONTROL"]),
    key("ALT", 0x12, &[]),
    key("SPACE", 0x20, &["SPACEBAR"]),
    key("TAB", 0x09, &[]),
    key("ENTER", 0x0D, &["RETURN"]),
    key("BACKSPACE", 0x08, &["BACK"]),
    key("ESCAPE", 0x1B, &["ESC"]),
    key("CAPSLOCK", 0x14, &["CAPS", "CAPITAL"]),
    key("NUMLOCK", 0x90, &[]),
    key("SCROLLLOCK", 0x91, &["SCROLL"]),
    key("PAUSE", 0x13, &["BREAK"]),
    key("PRINTSCREEN", 0x2C, &["PRTSC", "SNAPSHOT"]),
    key("NUMPAD0", 0x60, &["NUM0"]),
    key("NUMPAD1", 0x61, &["NUM1"]),
    key("NUMPAD2", 0x62, &["NUM2"]),
    key("NUMPAD3", 0x63, &["NUM3"]),
    key("NUMPAD4", 0x64, &["NUM4"]),
    key("NUMPAD5", 0x65, &["NUM5"]),
    key("NUMPAD6", 0x66, &["NUM6"]),
    key("NUMPAD7", 0x67, &["NUM7"]),
    key("NUMPAD8", 0x68, &["NUM8"]),
    key("NUMPAD9", 0x69, &["NUM9"]),
    key("MULTIPLY", 0x6A, &["NUMPADMULTIPLY"]),
    key("ADD", 0x6B, &["NUMPADADD"]),
    key("SUBTRACT", 0x6D, &["NUMPADSUBTRACT"]),
    key("DECIMAL", 0x6E, &["NUMPADDECIMAL"]),
    key("DIVIDE", 0x6F, &["NUMPADDIVIDE"]),
    key("SEMICOLON", 0xBA, &[";"]),
    key("EQUALS", 0xBB, &["=", "EQUAL"]),
    key("COMMA", 0xBC, &[","]),
    key("MINUS", 0xBD, &["-"]),
    key("PERIOD", 0xBE, &["."]),
    key("SLASH", 0xBF, &["/"]),
    key("GRAVE", 0xC0, &["`", "TILDE", "BACKQUOTE"]),
    key("LBRACKET", 0xDB, &["[", "BRACKETLEFT"]),
    key("BACKSLASH", 0xDC, &["\\"]),
    key("RBRACKET", 0xDD, &["]", "BRACKETRIGHT"]),
    key("QUOTE", 0xDE, &["'", "APOSTROPHE"]),
];

/// Finds a key by name or alias, ignoring case and any spaces, `-` or `_` between words.
pub fn menu_key(text: &str) -> Option<&'static MenuKey> {
    let mut wanted = text.trim().to_ascii_uppercase();
    if wanted.chars().count() > 1 {
        wanted.retain(|c| !matches!(c, ' ' | '-' | '_'));
    }
    MENU_KEYS
        .iter()
        .find(|key| key.name == wanted || key.aliases.contains(&wanted.as_str()))
}

/// C++ keywords, then the lowercase macros that `windows.h` and the C runtime define, which
/// would rewrite a member of the same name.
#[rustfmt::skip]
pub const RESERVED_BINDS: &[&str] = &[
    "alignas", "alignof", "and", "and_eq", "asm", "auto", "bitand", "bitor", "bool", "break",
    "case", "catch", "char", "char16_t", "char32_t", "char8_t", "class", "co_await", "co_return",
    "co_yield", "compl", "concept", "const", "const_cast", "consteval", "constexpr", "constinit",
    "continue", "decltype", "default", "delete", "do", "double", "dynamic_cast", "else", "enum",
    "explicit", "export", "extern", "false", "float", "for", "friend", "goto", "if", "inline",
    "int", "long", "mutable", "namespace", "new", "noexcept", "not", "not_eq", "nullptr",
    "operator", "or", "or_eq", "private", "protected", "public", "register", "reinterpret_cast",
    "requires", "return", "short", "signed", "sizeof", "static", "static_assert", "static_cast",
    "struct", "switch", "template", "this", "thread_local", "throw", "true", "try", "typedef",
    "typeid", "typename", "union", "unsigned", "using", "virtual", "void", "volatile", "wchar_t",
    "while", "xor", "xor_eq",
    "abnormal_termination", "alloca", "cdecl", "clear87", "control87", "environ", "errno",
    "exception_code", "far", "h_addr", "h_errno", "hyper", "interface", "isascii", "iscsym",
    "iscsymf", "lstrcat", "lstrcmp", "lstrcmpi", "lstrcpy", "lstrcpyn", "lstrlen",
    "math_errhandling", "matherr", "midl_user_allocate", "midl_user_free", "near", "onexit_t",
    "pascal", "rpc_binding_handle_t", "rpc_binding_vector_t", "s_addr", "s_host", "s_imp",
    "s_impno", "s_lh", "s_net", "setjmp", "small", "status87", "stderr", "stdin", "stdout",
    "sys_errlist", "sys_nerr", "toascii", "ua_lstrcmp", "ua_lstrcmpi", "ua_lstrlen", "ua_tcscpy",
    "ua_tcscpy_s", "uuid_t", "uuid_vector_t", "wcswcs", "wsprintf", "wvsprintf",
];

/// Prefixes of the dialog control macros `windows.h` defines with a number, such as `rad1`.
pub const RESERVED_NUMBERED_BINDS: &[&str] = &[
    "chx", "cmb", "ctl", "edt", "frm", "grp", "ico", "lst", "psh", "rad", "rct", "scr", "stc",
];

/// Whether a well-formed bind name would clash with C++ or with other generated members.
pub fn is_reserved_bind(name: &str) -> bool {
    let word = name.trim_end_matches(|c: char| c.is_ascii_digit());
    RESERVED_BINDS.contains(&name)
        || (word != name && RESERVED_NUMBERED_BINDS.contains(&word))
        || name.starts_with("w_")
        || name.starts_with("consume_")
        || name.ends_with("_pressed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn keys_are_unique_and_found_by_every_spelling() {
        let mut names = HashSet::new();
        let mut codes = HashSet::new();
        for key in MENU_KEYS {
            assert!(codes.insert(key.code), "{}", key.name);
            for name in [key.name].iter().chain(key.aliases) {
                assert!(names.insert(*name), "{name}");
                assert!(name.len() <= MAX_KEY_NAME);
                assert_eq!(menu_key(name), Some(key), "{name}");
            }
        }
        for (text, name) in [
            (" f12 ", "F12"),
            ("Page Up", "PAGEUP"),
            ("left_shift", "LSHIFT"),
            ("Num-5", "NUMPAD5"),
            ("-", "MINUS"),
        ] {
            assert_eq!(menu_key(text).unwrap().name, name);
        }
        for text in ["", " ", "--", "F25", "HYPERSPACE"] {
            assert_eq!(menu_key(text), None, "{text}");
        }
    }

    #[test]
    fn the_builder_has_the_same_lists() {
        let shared: serde_json::Value =
            serde_json::from_str(include_str!("../../../../fixtures/menu/names.json")).unwrap();
        let keys: Vec<_> = MENU_KEYS
            .iter()
            .map(|key| {
                serde_json::json!({ "name": key.name, "vk": key.code, "aliases": key.aliases })
            })
            .collect();
        assert_eq!(shared["keys"], serde_json::json!(keys));
        assert_eq!(shared["reserved"], serde_json::json!(RESERVED_BINDS));
        assert_eq!(
            shared["reserved_numbered"],
            serde_json::json!(RESERVED_NUMBERED_BINDS)
        );
    }
}
