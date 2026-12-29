use kore_proto::model::mode_bits;
use kore_proto::object_model::{ErrorCode, InputEvent, RpcError};
use serde_json::Value;

fn parse_mod_flags(p: &serde_json::Map<String, Value>) -> (bool, bool, bool, bool) {
    let mut shift = p.get("shift").and_then(Value::as_bool).unwrap_or(false);
    let mut alt = p.get("alt").and_then(Value::as_bool).unwrap_or(false);
    let mut ctrl = p.get("ctrl").and_then(Value::as_bool).unwrap_or(false);
    let mut meta = p
        .get("meta")
        .or_else(|| p.get("super"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut apply_mod = |part: &str| match part.trim().to_ascii_lowercase().as_str() {
        "shift" => shift = true,
        "alt" | "opt" | "option" => alt = true,
        "ctrl" | "control" => ctrl = true,
        "super" | "meta" | "cmd" | "command" => meta = true,
        _ => {}
    };
    if let Some(mods) = p.get("mods").and_then(Value::as_str) {
        for part in mods.split('+') {
            apply_mod(part);
        }
    } else if let Some(mods) = p.get("mods").and_then(Value::as_array) {
        for part in mods.iter().filter_map(Value::as_str) {
            apply_mod(part);
        }
    }
    (shift, alt, ctrl, meta)
}

pub(super) fn encode_key_with_mods(
    p: &serde_json::Map<String, Value>,
    vt_mode_bits: u32,
) -> Result<Vec<u8>, RpcError> {
    if let Some(data) = p.get("data").and_then(Value::as_str) {
        return Ok(data.as_bytes().to_vec());
    }
    let (shift, alt, ctrl, meta) = parse_mod_flags(p);
    let has_mod = shift || alt || ctrl || meta;
    let app_cursor = (vt_mode_bits & mode_bits::APP_CURSOR_KEYS) != 0;
    let xterm_mod = 1u8
        + u8::from(shift)
        + if alt { 2 } else { 0 }
        + if ctrl { 4 } else { 0 }
        + if meta { 8 } else { 0 };

    // If no non-shift modifiers and literal text is provided, prefer text directly.
    if !ctrl && !alt && !meta {
        if let Some(text) = p.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Ok(text.as_bytes().to_vec());
        }
    }

    let raw_key = p.get("key").and_then(Value::as_str).unwrap_or("");
    let text_fallback = p.get("text").and_then(Value::as_str).unwrap_or("");
    if raw_key.is_empty() && text_fallback.is_empty() {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "key event requires key, text, or data",
        ));
    }

    let norm = raw_key.to_ascii_lowercase();
    let csi_letter = |ch: char| -> Vec<u8> {
        if has_mod {
            format!("\x1b[1;{xterm_mod}{ch}").into_bytes()
        } else if app_cursor && matches!(ch, 'A' | 'B' | 'C' | 'D' | 'H' | 'F') {
            format!("\x1bO{ch}").into_bytes()
        } else {
            format!("\x1b[{ch}").into_bytes()
        }
    };
    let csi_tilde = |num: u8| -> Vec<u8> {
        if has_mod {
            format!("\x1b[{num};{xterm_mod}~").into_bytes()
        } else {
            format!("\x1b[{num}~").into_bytes()
        }
    };

    let bytes = match norm.as_str() {
        "enter" | "return" | "numpad_enter" => {
            if alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() }
        }
        "tab" => {
            if shift { b"\x1b[Z".to_vec() } else if alt { b"\x1b\t".to_vec() } else { b"\t".to_vec() }
        }
        "escape" | "esc" => b"\x1b".to_vec(),
        "backspace" | "numpad_backspace" => {
            if alt { b"\x1b\x7f".to_vec() } else if ctrl { b"\x08".to_vec() } else { b"\x7f".to_vec() }
        }
        "space" => {
            if ctrl { vec![0x00] } else if alt { b"\x1b ".to_vec() } else { b" ".to_vec() }
        }
        "up" | "arrowup" | "arrow_up" => csi_letter('A'),
        "down" | "arrowdown" | "arrow_down" => csi_letter('B'),
        "right" | "arrowright" | "arrow_right" => csi_letter('C'),
        "left" | "arrowleft" | "arrow_left" => csi_letter('D'),
        "home" => csi_letter('H'),
        "end" => csi_letter('F'),
        "insert" => csi_tilde(2),
        "delete" => csi_tilde(3),
        "pageup" | "page_up" => csi_tilde(5),
        "pagedown" | "page_down" => csi_tilde(6),
        "f1" => if has_mod { format!("\x1b[1;{xterm_mod}P").into_bytes() } else { b"\x1bOP".to_vec() },
        "f2" => if has_mod { format!("\x1b[1;{xterm_mod}Q").into_bytes() } else { b"\x1bOQ".to_vec() },
        "f3" => if has_mod { format!("\x1b[1;{xterm_mod}R").into_bytes() } else { b"\x1bOR".to_vec() },
        "f4" => if has_mod { format!("\x1b[1;{xterm_mod}S").into_bytes() } else { b"\x1bOS".to_vec() },
        "f5" => csi_tilde(15),
        "f6" => csi_tilde(17),
        "f7" => csi_tilde(18),
        "f8" => csi_tilde(19),
        "f9" => csi_tilde(20),
        "f10" => csi_tilde(21),
        "f11" => csi_tilde(23),
        "f12" => csi_tilde(24),
        _ => {
            // Map W3C `key_a`..`key_z` / `digit_0`..`digit_9` / single char
            let ch_opt: Option<char> = if let Some(rest) = norm.strip_prefix("key_") {
                rest.chars().next().filter(|_| rest.len() == 1)
            } else if let Some(rest) = norm.strip_prefix("digit_") {
                rest.chars().next().filter(|_| rest.len() == 1)
            } else if !text_fallback.is_empty() && text_fallback.chars().count() == 1 {
                text_fallback.chars().next()
            } else if raw_key.chars().count() == 1 {
                raw_key.chars().next()
            } else {
                None
            };
            if let Some(ch) = ch_opt {
                if ctrl {
                    let c_byte = match ch {
                        'a'..='z' => (ch as u8) - b'a' + 1,
                        'A'..='Z' => (ch as u8) - b'A' + 1,
                        '@' | ' ' | '2' => 0x00,
                        '[' | '3' => 0x1b,
                        '\\' | '4' => 0x1c,
                        ']' | '5' => 0x1d,
                        '^' | '6' => 0x1e,
                        '_' | '7' | '/' => 0x1f,
                        '?' | '8' => 0x7f,
                        other => other as u8,
                    };
                    if alt { vec![0x1b, c_byte] } else { vec![c_byte] }
                } else {
                    let effective = if shift && ch.is_ascii_lowercase() {
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    let mut out = Vec::new();
                    if alt {
                        out.push(0x1b);
                    }
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(effective.encode_utf8(&mut buf).as_bytes());
                    out
                }
            } else if !text_fallback.is_empty() {
                text_fallback.as_bytes().to_vec()
            } else {
                raw_key.as_bytes().to_vec()
            }
        }
    };
    Ok(bytes)
}

fn encode_mouse_bytes(cb: u8, col_1based: u32, row_1based: u32, release: bool, use_sgr: bool) -> Vec<u8> {
    let cx = col_1based.max(1);
    let cy = row_1based.max(1);
    if use_sgr {
        let suffix = if release { 'm' } else { 'M' };
        format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes()
    } else if cx <= 223 && cy <= 223 {
        let b = if release { (cb & !0x03) | 3 } else { cb };
        vec![0x1b, b'[', b'M', b.saturating_add(32), (cx as u8).saturating_add(32), (cy as u8).saturating_add(32)]
    } else {
        let suffix = if release { 'm' } else { 'M' };
        format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes()
    }
}

pub(super) fn encode_block_input_event(ev: &InputEvent, vt_mode_bits: u32) -> Result<Vec<u8>, RpcError> {
    if !InputEvent::CLIENT_TYPES.contains(&ev.kind.as_str()) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("unknown block.event type {:?}", ev.kind),
        ));
    }
    match ev.kind.as_str() {
        "paste" => {
            let text = ev
                .payload
                .as_ref()
                .and_then(|p| p.get("text"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    RpcError::new(ErrorCode::BadRequest, "paste event requires payload.text")
                })?;
            if (vt_mode_bits & mode_bits::BRACKETED_PASTE) != 0 {
                let mut out = Vec::with_capacity(text.len() + 12);
                out.extend_from_slice(b"\x1b[200~");
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(b"\x1b[201~");
                Ok(out)
            } else {
                Ok(text.as_bytes().to_vec())
            }
        }
        "key" => {
            let Some(p) = ev.payload.as_ref().and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "key event requires payload object",
                ));
            };
            if p.get("action").and_then(Value::as_str) == Some("release") {
                return Ok(Vec::new());
            }
            encode_key_with_mods(p, vt_mode_bits)
        }
        "focus" => {
            let action = ev
                .payload
                .as_ref()
                .and_then(|p| p.get("action"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    RpcError::new(ErrorCode::BadRequest, "focus event requires payload.action")
                })?;
            match action {
                "in" => Ok(b"\x1b[I".to_vec()),
                "out" => Ok(b"\x1b[O".to_vec()),
                _ => Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("invalid focus action {action:?}"),
                )),
            }
        }
        "mouse" => {
            let Some(p) = ev.payload.as_ref().and_then(Value::as_object) else {
                return Ok(Vec::new());
            };
            let action = p
                .get("action")
                .or_else(|| p.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("press");
            let col = p
                .get("col")
                .or_else(|| p.get("column"))
                .or_else(|| p.get("x"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let row = p
                .get("row")
                .or_else(|| p.get("y"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let btn_code: u8 = match p.get("button") {
                Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as u8,
                Some(Value::String(s)) => match s.to_ascii_lowercase().as_str() {
                    "left" | "primary" => 0,
                    "middle" | "auxiliary" => 1,
                    "right" | "secondary" => 2,
                    "none" => 3,
                    _ => 0,
                },
                _ => 0,
            };
            let (shift, alt, ctrl, meta) = parse_mod_flags(p);
            let mut cb = btn_code & 0x03;
            if shift { cb |= 4; }
            if alt || meta { cb |= 8; }
            if ctrl { cb |= 16; }
            if matches!(action, "move" | "drag" | "motion") {
                cb |= 32;
            }
            let release = matches!(action, "release" | "up");
            let use_sgr = (vt_mode_bits & mode_bits::MOUSE_SGR) != 0
                || (vt_mode_bits & mode_bits::MOUSE_ANY) == 0;
            Ok(encode_mouse_bytes(cb, col, row, release, use_sgr))
        }
        "wheel" => {
            let Some(p) = ev.payload.as_ref().and_then(Value::as_object) else {
                return Ok(Vec::new());
            };
            let col = p
                .get("col")
                .or_else(|| p.get("column"))
                .or_else(|| p.get("x"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let row = p
                .get("row")
                .or_else(|| p.get("y"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let dy = p
                .get("delta_y")
                .or_else(|| p.get("dy"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let dx = p
                .get("delta_x")
                .or_else(|| p.get("dx"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let dir = p.get("direction").and_then(Value::as_str).unwrap_or("");
            let base: u8 = if dir.eq_ignore_ascii_case("up") || dy < 0.0 {
                64
            } else if dir.eq_ignore_ascii_case("down") || dy > 0.0 {
                65
            } else if dir.eq_ignore_ascii_case("left") || dx < 0.0 {
                66
            } else if dir.eq_ignore_ascii_case("right") || dx > 0.0 {
                67
            } else {
                64
            };
            let (shift, alt, ctrl, meta) = parse_mod_flags(p);
            let mut cb = base;
            if shift { cb |= 4; }
            if alt || meta { cb |= 8; }
            if ctrl { cb |= 16; }
            let use_sgr = (vt_mode_bits & mode_bits::MOUSE_SGR) != 0
                || (vt_mode_bits & mode_bits::MOUSE_ANY) == 0;
            Ok(encode_mouse_bytes(cb, col, row, false, use_sgr))
        }
        _ => unreachable!(),
    }
}

pub(super) fn parse_reply_error_code(code: &str) -> ErrorCode {
    match code {
        "bad_request" => ErrorCode::BadRequest,
        "not_supported" => ErrorCode::NotSupported,
        "revision_too_low" => ErrorCode::RevisionTooLow,
        "unauthorized" => ErrorCode::Unauthorized,
        "refused" => ErrorCode::Refused,
        "not_found" => ErrorCode::NotFound,
        "method_not_found" => ErrorCode::MethodNotFound,
        "session_not_found" => ErrorCode::SessionNotFound,
        "conflict" => ErrorCode::Conflict,
        "client_unavailable" => ErrorCode::ClientUnavailable,
        "too_large" => ErrorCode::TooLarge,
        "host_unreachable" => ErrorCode::HostUnreachable,
        "timeout" => ErrorCode::Timeout,
        _ => ErrorCode::Internal,
    }
}
