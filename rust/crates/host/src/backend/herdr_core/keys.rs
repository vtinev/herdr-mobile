//! Maps Herdr key names to `herdr-core` `terminal.keys` key names.

/// Translates a Herdr key name (e.g. `"enter"`, `"escape"`, `"up"`, `"ctrl+c"`)
/// into `herdr-core`'s `terminal.keys` syntax.
#[must_use]
pub fn translate_key(herdr_key: &str) -> Option<String> {
    let k = herdr_key.trim();
    if k.is_empty() {
        return None;
    }
    let lower = k.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "escape" | "esc" => "esc",
        "enter" | "return" => "enter",
        "tab" => "tab",
        "backtab" | "shift+tab" => "shift+tab",
        "backspace" => "backspace",
        "delete" | "del" => "delete",
        "space" => "space",
        "up" | "arrow_up" => "up",
        "down" | "arrow_down" => "down",
        "left" | "arrow_left" => "left",
        "right" | "arrow_right" => "right",
        "home" => "home",
        "end" => "end",
        "pageup" | "page_up" => "pageup",
        "pagedown" | "page_down" => "pagedown",
        _ => return normalize_combo(k),
    };
    Some(mapped.to_string())
}

fn normalize_combo(raw: &str) -> Option<String> {
    if raw.chars().count() == 1 {
        return Some(raw.to_string());
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("f") {
        if rest.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) {
            return Some(lower);
        }
    }
    if lower.starts_with("ctrl+") || lower.starts_with("alt+") || lower.starts_with("shift+") {
        return Some(lower);
    }
    None
}

/// Translates a Herdr key name to raw VT/xterm bytes for instant delivery over
/// framed `terminal.attach` `DATA` (avoiding `terminal.keys`'s ~3s quiet wait).
#[must_use]
pub fn key_bytes(herdr_key: &str) -> Option<Vec<u8>> {
    let k = herdr_key.trim();
    if k.is_empty() {
        return None;
    }
    let lower = k.to_ascii_lowercase();
    let seq: &[u8] = match lower.as_str() {
        "escape" | "esc" => b"\x1b",
        "enter" | "return" => b"\r",
        "tab" => b"\t",
        "backtab" | "shift+tab" => b"\x1b[Z",
        "backspace" => b"\x7f",
        "delete" | "del" => b"\x1b[3~",
        "space" => b" ",
        "up" | "arrow_up" => b"\x1b[A",
        "down" | "arrow_down" => b"\x1b[B",
        "right" | "arrow_right" => b"\x1b[C",
        "left" | "arrow_left" => b"\x1b[D",
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
        "pageup" | "page_up" => b"\x1b[5~",
        "pagedown" | "page_down" => b"\x1b[6~",
        "f1" => b"\x1bOP",
        "f2" => b"\x1bOQ",
        "f3" => b"\x1bOR",
        "f4" => b"\x1bOS",
        "f5" => b"\x1b[15~",
        "f6" => b"\x1b[17~",
        "f7" => b"\x1b[18~",
        "f8" => b"\x1b[19~",
        "f9" => b"\x1b[20~",
        "f10" => b"\x1b[21~",
        "f11" => b"\x1b[23~",
        "f12" => b"\x1b[24~",
        _ => {
            if k.chars().count() == 1 {
                return Some(k.as_bytes().to_vec());
            }
            if let Some(rest) = lower.strip_prefix("ctrl+") {
                let mut chars = rest.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    if c.is_ascii_lowercase() {
                        return Some(vec![(c as u8) - b'a' + 1]);
                    }
                }
            }
            if let Some(rest) = lower.strip_prefix("alt+") {
                if rest.chars().count() == 1 {
                    let mut out = vec![0x1b];
                    out.extend_from_slice(rest.as_bytes());
                    return Some(out);
                }
            }
            return None;
        }
    };
    Some(seq.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_herdr_key_aliases_and_rejects_unknown_words() {
        assert_eq!(translate_key("escape").as_deref(), Some("esc"));
        assert_eq!(translate_key("Return").as_deref(), Some("enter"));
        assert_eq!(translate_key("ctrl+c").as_deref(), Some("ctrl+c"));
        assert_eq!(translate_key("f5").as_deref(), Some("f5"));
        assert_eq!(translate_key("y").as_deref(), Some("y"));
        assert_eq!(translate_key("not_a_real_key"), None);
    }

    #[test]
    fn key_bytes_encodes_navigation_control_and_printable_keys() {
        assert_eq!(key_bytes("enter").as_deref(), Some(b"\r".as_slice()));
        assert_eq!(key_bytes("escape").as_deref(), Some(b"\x1b".as_slice()));
        assert_eq!(key_bytes("down").as_deref(), Some(b"\x1b[B".as_slice()));
        assert_eq!(key_bytes("right").as_deref(), Some(b"\x1b[C".as_slice()));
        assert_eq!(key_bytes("ctrl+c").as_deref(), Some([0x03u8].as_slice()));
        assert_eq!(key_bytes("1").as_deref(), Some(b"1".as_slice()));
        assert_eq!(key_bytes("not_a_key"), None);
    }
}
