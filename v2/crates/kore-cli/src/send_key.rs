//! Rex-compatible key binding parser and VT/structured key-event encoder (`kore send-key`).
//!
//! Supports Rex's `+`-joined modifier syntax (`ctrl+c`, `shift+left`, `ctrl+[KeyQ]`,
//! `[Slash]`, case-insensitive logical letters where `G` types lowercase `g` and
//! `shift+g` types uppercase `G`) as well as legacy tmux key aliases (`C-c`, `M-x`, `BSpace`).

use anyhow::Result;
#[cfg(test)]
use serde_json::{json, Value};

use crate::exit::{go_quote, CliExitError};

/// Rex `--action` values for `send-key`.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Press,
    Release,
    Repeat,
}

#[allow(dead_code)]
impl KeyAction {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "press" => Ok(Self::Press),
            "release" => Ok(Self::Release),
            "repeat" => Ok(Self::Repeat),
            _ => Err(CliExitError::usage(format!(
                "invalid argument {} for \"--action\" flag: invalid action {} (want press, release, or repeat)",
                go_quote(raw),
                go_quote(raw)
            ))
            .into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Press => "press",
            Self::Release => "release",
            Self::Repeat => "repeat",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyMods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

impl KeyMods {
    #[cfg(test)]
    fn to_vec(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.shift {
            out.push("shift");
        }
        if self.ctrl {
            out.push("ctrl");
        }
        if self.alt {
            out.push("alt");
        }
        if self.super_key {
            out.push("super");
        }
        out
    }

    /// Xterm modifier parameter (`1 + shift(1) + alt(2) + ctrl(4) + super(8)`).
    fn xterm_param(self) -> Option<u8> {
        let bits = (u8::from(self.shift))
            | (u8::from(self.alt) << 1)
            | (u8::from(self.ctrl) << 2)
            | (u8::from(self.super_key) << 3);
        if bits == 0 {
            None
        } else {
            Some(1 + bits)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedKey {
    pub key: String,
    pub mods: KeyMods,
    pub physical: bool,
    pub text: Option<String>,
    pub unshifted_codepoint: Option<u32>,
    pub vt_bytes: Vec<u8>,
}

fn unknown_key_err(raw: &str, bad: &str) -> anyhow::Error {
    CliExitError::usage(format!(
        "invalid key {}: unknown key {}",
        go_quote(raw),
        go_quote(bad)
    ))
    .into()
}

fn shift_us_char(ch: char) -> char {
    match ch {
        'a'..='z' => ch.to_ascii_uppercase(),
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        '`' => '~',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        other => other,
    }
}

fn parse_physical_code(raw: &str, inner: &str) -> Result<(&'static str, Option<char>)> {
    if inner.is_empty() {
        return Err(unknown_key_err(raw, raw));
    }
    let key: (&'static str, Option<char>) = match inner {
        "KeyA" => ("a", Some('a')),
        "KeyB" => ("b", Some('b')),
        "KeyC" => ("c", Some('c')),
        "KeyD" => ("d", Some('d')),
        "KeyE" => ("e", Some('e')),
        "KeyF" => ("f", Some('f')),
        "KeyG" => ("g", Some('g')),
        "KeyH" => ("h", Some('h')),
        "KeyI" => ("i", Some('i')),
        "KeyJ" => ("j", Some('j')),
        "KeyK" => ("k", Some('k')),
        "KeyL" => ("l", Some('l')),
        "KeyM" => ("m", Some('m')),
        "KeyN" => ("n", Some('n')),
        "KeyO" => ("o", Some('o')),
        "KeyP" => ("p", Some('p')),
        "KeyQ" => ("q", Some('q')),
        "KeyR" => ("r", Some('r')),
        "KeyS" => ("s", Some('s')),
        "KeyT" => ("t", Some('t')),
        "KeyU" => ("u", Some('u')),
        "KeyV" => ("v", Some('v')),
        "KeyW" => ("w", Some('w')),
        "KeyX" => ("x", Some('x')),
        "KeyY" => ("y", Some('y')),
        "KeyZ" => ("z", Some('z')),
        "Digit0" | "Numpad0" => ("0", Some('0')),
        "Digit1" | "Numpad1" => ("1", Some('1')),
        "Digit2" | "Numpad2" => ("2", Some('2')),
        "Digit3" | "Numpad3" => ("3", Some('3')),
        "Digit4" | "Numpad4" => ("4", Some('4')),
        "Digit5" | "Numpad5" => ("5", Some('5')),
        "Digit6" | "Numpad6" => ("6", Some('6')),
        "Digit7" | "Numpad7" => ("7", Some('7')),
        "Digit8" | "Numpad8" => ("8", Some('8')),
        "Digit9" | "Numpad9" => ("9", Some('9')),
        "Minus" | "NumpadSubtract" => ("-", Some('-')),
        "Equal" | "NumpadEqual" => ("=", Some('=')),
        "NumpadAdd" => ("+", Some('+')),
        "NumpadMultiply" => ("*", Some('*')),
        "NumpadDivide" | "Slash" => ("/", Some('/')),
        "NumpadDecimal" | "Period" => (".", Some('.')),
        "BracketLeft" => ("[", Some('[')),
        "BracketRight" => ("]", Some(']')),
        "Backslash" => ("\\", Some('\\')),
        "Semicolon" => (";", Some(';')),
        "Quote" => ("'", Some('\'')),
        "Backquote" => ("`", Some('`')),
        "Comma" => (",", Some(',')),
        "Space" => ("space", Some(' ')),
        "Enter" | "NumpadEnter" => ("enter", None),
        "Tab" => ("tab", None),
        "Backspace" => ("backspace", None),
        "Escape" => ("escape", None),
        "Delete" => ("delete", None),
        "Insert" => ("insert", None),
        "Home" => ("home", None),
        "End" => ("end", None),
        "PageUp" => ("page_up", None),
        "PageDown" => ("page_down", None),
        "ArrowUp" => ("up", None),
        "ArrowDown" => ("down", None),
        "ArrowLeft" => ("left", None),
        "ArrowRight" => ("right", None),
        "F1" => ("f1", None),
        "F2" => ("f2", None),
        "F3" => ("f3", None),
        "F4" => ("f4", None),
        "F5" => ("f5", None),
        "F6" => ("f6", None),
        "F7" => ("f7", None),
        "F8" => ("f8", None),
        "F9" => ("f9", None),
        "F10" => ("f10", None),
        "F11" => ("f11", None),
        "F12" => ("f12", None),
        _ => return Err(unknown_key_err(raw, inner)),
    };
    Ok(key)
}

fn encode_named_key(canonical: &str, mods: KeyMods) -> Option<Vec<u8>> {
    let m = mods.xterm_param();
    match canonical {
        "enter" => Some(if mods.alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() }),
        "tab" => {
            if mods.shift && !mods.ctrl && !mods.alt && !mods.super_key {
                Some(b"\x1b[Z".to_vec())
            } else if mods.alt {
                Some(b"\x1b\t".to_vec())
            } else {
                Some(b"\t".to_vec())
            }
        }
        "escape" => Some(b"\x1b".to_vec()),
        "backspace" => {
            if mods.alt {
                Some(b"\x1b\x7f".to_vec())
            } else if mods.ctrl {
                Some(vec![0x08])
            } else {
                Some(vec![0x7f])
            }
        }
        "space" => {
            if mods.ctrl {
                Some(if mods.alt { vec![0x1b, 0x00] } else { vec![0x00] })
            } else if mods.alt {
                Some(b"\x1b ".to_vec())
            } else {
                Some(b" ".to_vec())
            }
        }
        "up" | "down" | "right" | "left" | "home" | "end" => {
            let final_ch = match canonical {
                "up" => 'A',
                "down" => 'B',
                "right" => 'C',
                "left" => 'D',
                "home" => 'H',
                "end" => 'F',
                _ => unreachable!(),
            };
            Some(match m {
                Some(mp) => format!("\x1b[1;{mp}{final_ch}").into_bytes(),
                None => format!("\x1b[{final_ch}").into_bytes(),
            })
        }
        "insert" | "delete" | "page_up" | "page_down" | "f5" | "f6" | "f7" | "f8" | "f9"
        | "f10" | "f11" | "f12" => {
            let code = match canonical {
                "insert" => 2,
                "delete" => 3,
                "page_up" => 5,
                "page_down" => 6,
                "f5" => 15,
                "f6" => 17,
                "f7" => 18,
                "f8" => 19,
                "f9" => 20,
                "f10" => 21,
                "f11" => 23,
                "f12" => 24,
                _ => unreachable!(),
            };
            Some(match m {
                Some(mp) => format!("\x1b[{code};{mp}~").into_bytes(),
                None => format!("\x1b[{code}~").into_bytes(),
            })
        }
        "f1" | "f2" | "f3" | "f4" => {
            let final_ch = match canonical {
                "f1" => 'P',
                "f2" => 'Q',
                "f3" => 'R',
                "f4" => 'S',
                _ => unreachable!(),
            };
            Some(match m {
                Some(mp) => format!("\x1b[1;{mp}{final_ch}").into_bytes(),
                None => format!("\x1bO{final_ch}").into_bytes(),
            })
        }
        _ => None,
    }
}

fn encode_char_key(ch: char, mods: KeyMods) -> (Vec<u8>, Option<String>) {
    let base = if ch.is_ascii_uppercase() {
        ch.to_ascii_lowercase()
    } else {
        ch
    };
    if mods.ctrl {
        let ctrl_byte: Option<u8> = match base {
            'a'..='z' => Some((base as u8) - b'a' + 1),
            '@' | ' ' => Some(0x00),
            '[' => Some(0x1b),
            '\\' => Some(0x1c),
            ']' => Some(0x1d),
            '^' => Some(0x1e),
            '_' | '/' => Some(0x1f),
            '?' => Some(0x7f),
            _ => None,
        };
        if let Some(b) = ctrl_byte {
            let bytes = if mods.alt { vec![0x1b, b] } else { vec![b] };
            return (bytes, None);
        }
    }
    let out_ch = if mods.shift { shift_us_char(base) } else { base };
    let mut bytes = Vec::with_capacity(5);
    if mods.alt {
        bytes.push(0x1b);
    }
    let mut buf = [0u8; 4];
    let s = out_ch.encode_utf8(&mut buf);
    bytes.extend_from_slice(s.as_bytes());
    let text = if !mods.ctrl && !mods.alt && !mods.super_key {
        Some(s.to_string())
    } else {
        None
    };
    (bytes, text)
}

/// Split a Rex `+`-joined key binding into modifier tokens and the base key token,
/// carefully preserving literal `+` (e.g. `"+"` or `"ctrl++"`).
fn split_rex_binding(raw: &str) -> Result<(Vec<&str>, &str)> {
    if raw == "+" {
        return Ok((Vec::new(), "+"));
    }
    if let Some(prefix) = raw.strip_suffix("++") {
        let mods: Vec<&str> = prefix.split('+').collect();
        if mods.iter().any(|m| m.is_empty()) {
            return Err(unknown_key_err(raw, raw));
        }
        return Ok((mods, "+"));
    }
    if !raw.contains('+') {
        return Ok((Vec::new(), raw));
    }
    let parts: Vec<&str> = raw.split('+').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(unknown_key_err(raw, raw));
    }
    let (key, mods) = parts.split_last().unwrap();
    Ok((mods.to_vec(), *key))
}

/// Parse a Rex key binding (`ctrl+c`, `shift+left`, `ctrl+[KeyQ]`, `[Slash]`, `G`, etc.)
/// or legacy tmux key alias (`C-c`, `M-x`, `S-Tab`, `BSpace`) into a structured `ParsedKey`.
pub fn parse_rex_key(raw: &str) -> Result<ParsedKey> {
    if raw.is_empty() {
        return Err(unknown_key_err(raw, raw));
    }

    // Legacy tmux compatibility prefixes (Kore extension): C-x, Ctrl-x, M-x, Alt-x, S-Tab.
    if !raw.contains('+') {
        if let Some(rest) = raw
            .strip_prefix("C-")
            .or_else(|| raw.strip_prefix("c-"))
            .or_else(|| raw.strip_prefix("Ctrl-"))
            .or_else(|| raw.strip_prefix("ctrl-"))
        {
            if !rest.is_empty() {
                return parse_rex_key(&format!("ctrl+{rest}"));
            }
        }
        if let Some(rest) = raw
            .strip_prefix("M-")
            .or_else(|| raw.strip_prefix("m-"))
            .or_else(|| raw.strip_prefix("Alt-"))
            .or_else(|| raw.strip_prefix("alt-"))
        {
            if !rest.is_empty() {
                return parse_rex_key(&format!("alt+{rest}"));
            }
        }
        if raw.eq_ignore_ascii_case("s-tab") || raw.eq_ignore_ascii_case("btab") {
            return parse_rex_key("shift+tab");
        }
    }

    let (mod_parts, key_part) = split_rex_binding(raw)?;
    let mut mods = KeyMods::default();
    for m in mod_parts {
        match m.to_ascii_lowercase().as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "meta" | "opt" | "option" => mods.alt = true,
            "super" | "cmd" | "command" => mods.super_key = true,
            _ => {
                return Err(CliExitError::usage(format!(
                    "invalid key {}: unknown modifier {}",
                    go_quote(raw),
                    go_quote(m)
                ))
                .into());
            }
        }
    }

    // Physical bracketed key (`[KeyQ]`, `[Slash]`, `[ArrowLeft]`, ...)
    if key_part.starts_with('[') && key_part.ends_with(']') && key_part.len() >= 2 {
        let inner = &key_part[1..key_part.len() - 1];
        let (canonical, ch_opt) = parse_physical_code(raw, inner)?;
        let (vt_bytes, text, unshifted_codepoint) = if let Some(bytes) = encode_named_key(canonical, mods) {
            let text = if canonical == "space" && !mods.ctrl && !mods.alt && !mods.super_key {
                Some(" ".to_string())
            } else {
                None
            };
            (bytes, text, ch_opt.map(u32::from))
        } else if let Some(ch) = ch_opt {
            let (b, t) = encode_char_key(ch, mods);
            (b, t, Some(u32::from(ch)))
        } else {
            return Err(unknown_key_err(raw, inner));
        };
        return Ok(ParsedKey {
            key: canonical.to_string(),
            mods,
            physical: true,
            text,
            unshifted_codepoint,
            vt_bytes,
        });
    }

    // Single-character logical key (Rex rule: ASCII letters are case-insensitive -> lowercase
    // unless `shift+` is specified, e.g. `G` types `g`, `shift+g` types `G`).
    if key_part.chars().count() == 1 {
        let ch = key_part.chars().next().unwrap();
        if ch.is_control() {
            return Err(unknown_key_err(raw, key_part));
        }
        let logical = if ch.is_ascii_uppercase() {
            ch.to_ascii_lowercase()
        } else {
            ch
        };
        let (vt_bytes, text) = encode_char_key(logical, mods);
        return Ok(ParsedKey {
            key: logical.to_string(),
            mods,
            physical: false,
            text,
            unshifted_codepoint: Some(u32::from(logical)),
            vt_bytes,
        });
    }

    // Named logical keys (case-insensitive)
    let lower = key_part.to_ascii_lowercase();
    let canonical_named: Option<(&'static str, Option<char>)> = match lower.as_str() {
        "enter" | "return" | "cr" => Some(("enter", None)),
        "tab" => Some(("tab", None)),
        "esc" | "escape" => Some(("escape", None)),
        "backspace" | "bspace" | "bs" => Some(("backspace", None)),
        "space" => Some(("space", Some(' '))),
        "up" => Some(("up", None)),
        "down" => Some(("down", None)),
        "right" => Some(("right", None)),
        "left" => Some(("left", None)),
        "home" => Some(("home", None)),
        "end" => Some(("end", None)),
        "pageup" | "page_up" | "pgup" | "ppage" => Some(("page_up", None)),
        "pagedown" | "page_down" | "pgdn" | "npage" => Some(("page_down", None)),
        "delete" | "del" | "dc" => Some(("delete", None)),
        "insert" | "ins" | "ic" => Some(("insert", None)),
        "f1" => Some(("f1", None)),
        "f2" => Some(("f2", None)),
        "f3" => Some(("f3", None)),
        "f4" => Some(("f4", None)),
        "f5" => Some(("f5", None)),
        "f6" => Some(("f6", None)),
        "f7" => Some(("f7", None)),
        "f8" => Some(("f8", None)),
        "f9" => Some(("f9", None)),
        "f10" => Some(("f10", None)),
        "f11" => Some(("f11", None)),
        "f12" => Some(("f12", None)),
        "plus" => Some(("+", Some('+'))),
        "minus" => Some(("-", Some('-'))),
        "slash" => Some(("/", Some('/'))),
        "backslash" => Some(("\\", Some('\\'))),
        "comma" => Some((",", Some(','))),
        "period" => Some((".", Some('.'))),
        "semicolon" => Some((";", Some(';'))),
        "quote" => Some(("'", Some('\''))),
        "backquote" => Some(("`", Some('`'))),
        "bracketleft" => Some(("[", Some('['))),
        "bracketright" => Some(("]", Some(']'))),
        "equal" => Some(("=", Some('='))),
        _ => None,
    };

    let Some((canonical, ch_opt)) = canonical_named else {
        return Err(unknown_key_err(raw, key_part));
    };

    let (vt_bytes, text, unshifted_codepoint) = if let Some(bytes) = encode_named_key(canonical, mods) {
        let text = if canonical == "space" && !mods.ctrl && !mods.alt && !mods.super_key {
            Some(" ".to_string())
        } else {
            None
        };
        (bytes, text, ch_opt.map(u32::from))
    } else if let Some(ch) = ch_opt {
        let (b, t) = encode_char_key(ch, mods);
        (b, t, Some(u32::from(ch)))
    } else {
        return Err(unknown_key_err(raw, key_part));
    };

    Ok(ParsedKey {
        key: canonical.to_string(),
        mods,
        physical: false,
        text,
        unshifted_codepoint,
        vt_bytes,
    })
}

/// Validate and encode a sequence of Rex keys with an optional `--action`.
/// Returns `(vt_bytes, structured_key_events)`.
#[cfg(test)]
pub fn encode_keys(keys: &[String], action: Option<KeyAction>) -> Result<(Vec<u8>, Vec<Value>)> {
    let mut parsed = Vec::with_capacity(keys.len());
    for raw in keys {
        parsed.push(parse_rex_key(raw)?);
    }
    let mut vt_bytes = Vec::new();
    let mut events = Vec::new();
    for pk in parsed {
        let actions: &[KeyAction] = match action {
            Some(a) => std::slice::from_ref(match a {
                KeyAction::Press => &KeyAction::Press,
                KeyAction::Release => &KeyAction::Release,
                KeyAction::Repeat => &KeyAction::Repeat,
            }),
            None => &[KeyAction::Press, KeyAction::Release],
        };
        for &act in actions {
            if act != KeyAction::Release {
                vt_bytes.extend_from_slice(&pk.vt_bytes);
            }
            events.push(json!({
                "type": "key",
                "payload": {
                    "key": pk.key,
                    "mods": pk.mods.to_vec(),
                    "action": act.as_str(),
                    "text": if act == KeyAction::Release { None } else { pk.text.clone() },
                    "unshifted_codepoint": pk.unshifted_codepoint,
                    "physical": pk.physical,
                    "composing": false,
                }
            }));
        }
    }
    Ok((vt_bytes, events))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{classify_error, EXIT_USAGE};

    #[test]
    fn rex_syntax_modifiers_physical_and_case_rules() {
        // Rex ctrl+c, shift+left, [KeyQ], ctrl+[KeyQ], [Slash]
        assert_eq!(parse_rex_key("ctrl+c").unwrap().vt_bytes, vec![0x03]);
        assert_eq!(parse_rex_key("Ctrl+C").unwrap().vt_bytes, vec![0x03]);
        assert_eq!(parse_rex_key("shift+left").unwrap().vt_bytes, b"\x1b[1;2D");
        assert_eq!(parse_rex_key("ctrl+right").unwrap().vt_bytes, b"\x1b[1;5C");
        assert_eq!(parse_rex_key("alt+up").unwrap().vt_bytes, b"\x1b[1;3A");
        assert_eq!(parse_rex_key("[KeyQ]").unwrap().vt_bytes, b"q");
        assert_eq!(parse_rex_key("shift+[KeyQ]").unwrap().vt_bytes, b"Q");
        assert_eq!(parse_rex_key("ctrl+[KeyQ]").unwrap().vt_bytes, vec![0x11]);
        assert_eq!(parse_rex_key("[Slash]").unwrap().vt_bytes, b"/");
        assert_eq!(parse_rex_key("shift+[Slash]").unwrap().vt_bytes, b"?");

        // Rex rule: bare uppercase G types lowercase g; shift+g types uppercase G.
        let g = parse_rex_key("G").unwrap();
        assert_eq!(g.vt_bytes, b"g");
        assert_eq!(g.text.as_deref(), Some("g"));
        let sg = parse_rex_key("shift+g").unwrap();
        assert_eq!(sg.vt_bytes, b"G");
        assert_eq!(sg.text.as_deref(), Some("G"));

        // Literal plus
        assert_eq!(parse_rex_key("+").unwrap().vt_bytes, b"+");
        assert_eq!(parse_rex_key("alt++").unwrap().vt_bytes, b"\x1b+");

        // Legacy tmux aliases still work
        assert_eq!(parse_rex_key("C-c").unwrap().vt_bytes, vec![0x03]);
        assert_eq!(parse_rex_key("M-x").unwrap().vt_bytes, b"\x1bx");
        assert_eq!(parse_rex_key("BSpace").unwrap().vt_bytes, vec![0x7f]);
        assert_eq!(parse_rex_key("S-Tab").unwrap().vt_bytes, b"\x1b[Z");
    }

    #[test]
    fn rex_golden_unknown_key_and_action_errors() {
        let err = parse_rex_key("NotARealKeyXYZ").unwrap_err();
        assert_eq!(classify_error(&err), EXIT_USAGE);
        assert_eq!(
            err.to_string(),
            r#"invalid key "NotARealKeyXYZ": unknown key "NotARealKeyXYZ""#
        );

        let act_err = KeyAction::parse("hold").unwrap_err();
        assert_eq!(classify_error(&act_err), EXIT_USAGE);
        assert_eq!(
            act_err.to_string(),
            r#"invalid argument "hold" for "--action" flag: invalid action "hold" (want press, release, or repeat)"#
        );

        // Release emits 0 legacy VT bytes, 1 release event; default emits press+release events.
        let (rel_bytes, rel_ev) = encode_keys(&["ctrl+c".into()], Some(KeyAction::Release)).unwrap();
        assert!(rel_bytes.is_empty());
        assert_eq!(rel_ev.len(), 1);
        assert_eq!(rel_ev[0]["payload"]["action"], "release");

        let (def_bytes, def_ev) = encode_keys(&["ctrl+c".into()], None).unwrap();
        assert_eq!(def_bytes, vec![0x03]);
        assert_eq!(def_ev.len(), 2);
        assert_eq!(def_ev[0]["payload"]["action"], "press");
        assert_eq!(def_ev[1]["payload"]["action"], "release");
    }
}
