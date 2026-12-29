//! Key-chord parsing and CDP `Input.dispatchKeyEvent` / modifier bitmask mapping.

use crate::backend::{KeyModifier, MouseButton};

/// Parsed key chord consisting of deduplicated modifiers and an optional main key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChord {
    pub modifiers: Vec<KeyModifier>,
    pub key: String,
}

/// CDP `Input.dispatchKeyEvent` metadata for a single key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdpKeySpec {
    pub key: String,
    pub code: String,
    pub windows_virtual_key_code: u32,
    pub text: Option<String>,
}

/// Computes the CDP `modifiers` bitmask (`Alt=1, Ctrl=2, Meta=4, Shift=8`).
pub fn cdp_modifier_mask(modifiers: &[KeyModifier]) -> u32 {
    let mut mask = 0u32;
    for m in modifiers {
        mask |= match m {
            KeyModifier::Alt => 1,
            KeyModifier::Control => 2,
            KeyModifier::Meta => 4,
            KeyModifier::Shift => 8,
        };
    }
    mask
}

/// Computes the CDP `buttons` bitmask (`Left=1, Right=2, Middle=4`).
pub fn cdp_buttons_mask(buttons: &[MouseButton]) -> u32 {
    let mut mask = 0u32;
    for b in buttons {
        mask |= match b {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
    }
    mask
}

/// Parses a key or `+`-joined chord such as `"Enter"`, `"Control+a"`,
/// `"Ctrl+Shift+Tab"`, or `"Control++"` (plus extra explicit modifiers).
pub fn parse_key_chord(raw: &str, extra_modifiers: &[KeyModifier]) -> Result<ParsedChord, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("key must not be empty".into());
    }
    if trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
        return Err("invalid key specification".into());
    }

    let mut modifiers = Vec::new();
    for &m in extra_modifiers {
        if !modifiers.contains(&m) {
            modifiers.push(m);
        }
    }

    let tokens = split_chord_tokens(trimmed)?;
    let (last, prefix) = tokens
        .split_last()
        .ok_or_else(|| "key must not be empty".to_string())?;
    for tok in prefix {
        let m = KeyModifier::parse(tok)
            .ok_or_else(|| format!("unknown modifier '{tok}' in key chord '{trimmed}'"))?;
        if !modifiers.contains(&m) {
            modifiers.push(m);
        }
    }
    let spec = cdp_key_spec(last)?;
    Ok(ParsedChord {
        modifiers,
        key: spec.key,
    })
}

fn split_chord_tokens(raw: &str) -> Result<Vec<&str>, String> {
    if raw == "+" {
        return Ok(vec!["+"]);
    }
    if let Some(prefix) = raw.strip_suffix("++") {
        let mut out: Vec<&str> = prefix.split('+').map(str::trim).collect();
        if out.iter().any(|s| s.is_empty()) {
            return Err(format!("malformed key chord '{raw}'"));
        }
        out.push("+");
        return Ok(out);
    }
    let out: Vec<&str> = raw.split('+').map(str::trim).collect();
    if out.iter().any(|s| s.is_empty()) {
        return Err(format!("malformed key chord '{raw}'"));
    }
    Ok(out)
}

/// Maps a canonical DOM/named key or single printable ASCII/Unicode character
/// to its CDP `Input.dispatchKeyEvent` descriptor.
pub fn cdp_key_spec(raw: &str) -> Result<CdpKeySpec, String> {
    if raw == " " {
        return Ok(named(" ", "Space", 32, Some(" ")));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("invalid empty or control key".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(spec) = match lower.as_str() {
        "enter" | "return" => Some(named("Enter", "Enter", 13, Some("\r"))),
        "tab" => Some(named("Tab", "Tab", 9, None)),
        "escape" | "esc" => Some(named("Escape", "Escape", 27, None)),
        "backspace" => Some(named("Backspace", "Backspace", 8, None)),
        "delete" | "del" => Some(named("Delete", "Delete", 46, None)),
        "insert" => Some(named("Insert", "Insert", 45, None)),
        "space" | "spacebar" => Some(named(" ", "Space", 32, Some(" "))),
        "arrowup" | "up" => Some(named("ArrowUp", "ArrowUp", 38, None)),
        "arrowdown" | "down" => Some(named("ArrowDown", "ArrowDown", 40, None)),
        "arrowleft" | "left" => Some(named("ArrowLeft", "ArrowLeft", 37, None)),
        "arrowright" | "right" => Some(named("ArrowRight", "ArrowRight", 39, None)),
        "home" => Some(named("Home", "Home", 36, None)),
        "end" => Some(named("End", "End", 35, None)),
        "pageup" => Some(named("PageUp", "PageUp", 33, None)),
        "pagedown" => Some(named("PageDown", "PageDown", 34, None)),
        "shift" | "shiftleft" => Some(named("Shift", "ShiftLeft", 16, None)),
        "shiftright" => Some(named("Shift", "ShiftRight", 16, None)),
        "control" | "ctrl" | "controlleft" => Some(named("Control", "ControlLeft", 17, None)),
        "controlright" => Some(named("Control", "ControlRight", 17, None)),
        "alt" | "option" | "altleft" => Some(named("Alt", "AltLeft", 18, None)),
        "altright" => Some(named("Alt", "AltRight", 18, None)),
        "meta" | "cmd" | "command" | "super" | "metaleft" => {
            Some(named("Meta", "MetaLeft", 91, None))
        }
        "metaright" => Some(named("Meta", "MetaRight", 92, None)),
        "capslock" => Some(named("CapsLock", "CapsLock", 20, None)),
        "plus" => Some(named("+", "Equal", 187, Some("+"))),
        "minus" => Some(named("-", "Minus", 189, Some("-"))),
        "comma" => Some(named(",", "Comma", 188, Some(","))),
        "period" => Some(named(".", "Period", 190, Some("."))),
        "slash" => Some(named("/", "Slash", 191, Some("/"))),
        _ => None,
    } {
        return Ok(spec);
    }

    if let Some(num_str) = lower.strip_prefix('f') {
        if let Ok(n) = num_str.parse::<u32>() {
            if (1..=24).contains(&n) {
                let label = format!("F{n}");
                return Ok(CdpKeySpec {
                    key: label.clone(),
                    code: label,
                    windows_virtual_key_code: 111 + n,
                    text: None,
                });
            }
        }
    }

    let mut chars = trimmed.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        let s = ch.to_string();
        if ch.is_ascii_alphabetic() {
            let up = ch.to_ascii_uppercase();
            return Ok(CdpKeySpec {
                key: s.clone(),
                code: format!("Key{up}"),
                windows_virtual_key_code: up as u32,
                text: Some(s),
            });
        }
        if ch.is_ascii_digit() {
            return Ok(CdpKeySpec {
                key: s.clone(),
                code: format!("Digit{ch}"),
                windows_virtual_key_code: ch as u32,
                text: Some(s),
            });
        }
        let (code, vk) = match ch {
            '+' | '=' => ("Equal", 187),
            '-' | '_' => ("Minus", 189),
            ',' | '<' => ("Comma", 188),
            '.' | '>' => ("Period", 190),
            '/' | '?' => ("Slash", 191),
            ';' | ':' => ("Semicolon", 186),
            '\'' | '"' => ("Quote", 222),
            '[' | '{' => ("BracketLeft", 219),
            ']' | '}' => ("BracketRight", 221),
            '\\' | '|' => ("Backslash", 220),
            '`' | '~' => ("Backquote", 192),
            _ => ("", 0),
        };
        return Ok(CdpKeySpec {
            key: s.clone(),
            code: code.to_string(),
            windows_virtual_key_code: vk,
            text: Some(s),
        });
    }

    Err(format!("unsupported key '{trimmed}'"))
}

fn named(key: &str, code: &str, vk: u32, text: Option<&str>) -> CdpKeySpec {
    CdpKeySpec {
        key: key.to_string(),
        code: code.to_string(),
        windows_virtual_key_code: vk,
        text: text.map(str::to_string),
    }
}
