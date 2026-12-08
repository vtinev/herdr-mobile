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
}
