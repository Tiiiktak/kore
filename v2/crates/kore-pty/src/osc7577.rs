//! OSC 7577 signed program-resume record parser and HMAC-SHA256 verifier.
//!
//! Programs running inside a Kore PTY receive a per-terminal secret
//! `OSC7577_TOKEN` in their environment and may report how to resume themselves
//! after a reboot or dormancy wake via:
//!
//!   ESC ] 7577 ; <k=v:k=v:...> (BEL | ST)
//!
//! Supported keys (Rex-compatible colon-delimited `k=v` pairs):
//! - `id`: record identifier (defaults to `"default"`)
//! - `app`: program name (e.g. `"claude"`, `"codex"`)
//! - `title`: optional base64 or plain title
//! - `cmd` / `command`: base64-encoded JSON string array (`["claude","--resume","..."]`)
//!   or plain argv string
//! - `cwd`: base64-encoded or plain working directory path
//! - `env`: optional base64-encoded JSON object `{"KEY":"VAL"}`
//! - `clear`: `"1"` or `"true"` to clear this `id` (or all records if `id` is empty)
//! - `mac`: hex-encoded HMAC-SHA256 over the payload prefix preceding `:mac=`
//!   (or canonical sorted fields without `mac`), keyed by `OSC7577_TOKEN`.
//!
//! Only records with a verified MAC are marked `trusted: true` and eligible for
//! automatic execution on `wake_block`.

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use kore_proto::auth::ct_eq;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::unix_now;

const MAX_OSC_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_RECORDS_PER_BLOCK: usize = 32;

/// One program-resume record reported via OSC 7577 for a terminal block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramResumeRecord {
    pub id: String,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted_reason: Option<String>,
    pub updated_at: u64,
}

/// Public view omitting command/env secrets for event broadcasts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramResumeSummary {
    pub id: String,
    pub app: String,
    pub title: String,
    pub cwd: String,
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted_reason: Option<String>,
    pub updated_at: u64,
}

impl ProgramResumeRecord {
    pub fn summary(&self) -> ProgramResumeSummary {
        ProgramResumeSummary {
            id: self.id.clone(),
            app: self.app.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            trusted: self.trusted,
            untrusted_reason: self.untrusted_reason.clone(),
            updated_at: self.updated_at,
        }
    }
}

/// RFC 2104 HMAC-SHA256 returning lowercase 64-char hex digest.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    const BLOCK_LEN: usize = 64;
    let mut k_block = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        let h = Sha256::digest(key);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_LEN];
    let mut opad = [0x5cu8; BLOCK_LEN];
    for i in 0..BLOCK_LEN {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let digest = outer.finalize();

    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Ground,
    Esc,
    OscCode,
    OscPayload,
    OscPayloadEsc,
    SkipOsc,
    SkipOscEsc,
}

/// Streaming byte scanner for OSC 7577 sequences inside a PTY output stream.
pub struct Osc7577Scanner {
    token: String,
    state: ScanState,
    code_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    records: Vec<ProgramResumeRecord>,
}

impl Osc7577Scanner {
    pub fn new(token: String) -> Self {
        Self {
            token,
            state: ScanState::Ground,
            code_buf: Vec::with_capacity(8),
            payload_buf: Vec::with_capacity(256),
            records: Vec::new(),
        }
    }

    pub fn set_token(&mut self, token: String) {
        self.token = token;
    }

    pub fn records(&self) -> &[ProgramResumeRecord] {
        &self.records
    }

    /// Return the most recently updated trusted record with a non-empty command.
    pub fn chosen_trusted(&self) -> Option<&ProgramResumeRecord> {
        self.records
            .iter()
            .rev()
            .find(|r| r.trusted && !r.command.is_empty())
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    /// Feed raw PTY output bytes; returns `true` if `records` changed.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        let mut changed = false;
        for &b in bytes {
            match self.state {
                ScanState::Ground => {
                    if b == 0x1b {
                        self.state = ScanState::Esc;
                    }
                }
                ScanState::Esc => {
                    if b == b']' {
                        self.code_buf.clear();
                        self.state = ScanState::OscCode;
                    } else if b == 0x1b {
                        self.state = ScanState::Esc;
                    } else {
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::OscCode => {
                    if b.is_ascii_digit() && self.code_buf.len() < 8 {
                        self.code_buf.push(b);
                    } else if b == b';' {
                        if self.code_buf == b"7577" {
                            self.payload_buf.clear();
                            self.state = ScanState::OscPayload;
                        } else {
                            self.state = ScanState::SkipOsc;
                        }
                    } else if b == 0x07 {
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::Esc;
                    } else {
                        self.state = ScanState::SkipOsc;
                    }
                }
                ScanState::OscPayload => {
                    if b == 0x07 {
                        let payload = std::mem::take(&mut self.payload_buf);
                        changed |= self.apply_payload(&payload);
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::OscPayloadEsc;
                    } else if self.payload_buf.len() < MAX_OSC_PAYLOAD_BYTES {
                        self.payload_buf.push(b);
                    } else {
                        self.payload_buf.clear();
                        self.state = ScanState::SkipOsc;
                    }
                }
                ScanState::OscPayloadEsc => {
                    if b == b'\\' {
                        let payload = std::mem::take(&mut self.payload_buf);
                        changed |= self.apply_payload(&payload);
                        self.state = ScanState::Ground;
                    } else {
                        self.payload_buf.clear();
                        self.state = if b == b']' {
                            self.code_buf.clear();
                            ScanState::OscCode
                        } else {
                            ScanState::Ground
                        };
                    }
                }
                ScanState::SkipOsc => {
                    if b == 0x07 {
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::SkipOscEsc;
                    }
                }
                ScanState::SkipOscEsc => {
                    if b == b'\\' {
                        self.state = ScanState::Ground;
                    } else if b == b']' {
                        self.code_buf.clear();
                        self.state = ScanState::OscCode;
                    } else {
                        self.state = ScanState::SkipOsc;
                    }
                }
            }
        }
        changed
    }

    fn apply_payload(&mut self, raw: &[u8]) -> bool {
        let Ok(text) = std::str::from_utf8(raw) else {
            return false;
        };
        let text = text.trim();
        if text.is_empty() {
            return false;
        }

        let mut fields: Vec<(&str, &str)> = Vec::new();
        let mut mac: Option<&str> = None;
        let mut mac_stripped_parts: Vec<&str> = Vec::new();
        for part in text.split(':') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            if k == "mac" {
                mac = Some(v);
            } else {
                mac_stripped_parts.push(part);
                fields.push((k, v));
            }
        }
        if fields.is_empty() {
            return false;
        }

        let unsigned_body = mac_stripped_parts.join(":");
        let (trusted, untrusted_reason) = if self.token.is_empty() {
            (false, Some("missing_server_token".into()))
        } else if let Some(given) = mac {
            let expected = hmac_sha256_hex(self.token.as_bytes(), unsigned_body.as_bytes());
            if ct_eq(&given.to_ascii_lowercase(), &expected) {
                (true, None)
            } else {
                (false, Some("invalid_mac".into()))
            }
        } else {
            (false, Some("missing_mac".into()))
        };

        let get = |name: &str| -> Option<&str> {
            fields.iter().rev().find(|(k, _)| *k == name).map(|(_, v)| *v)
        };

        let id = get("id").unwrap_or("").trim().to_string();
        if matches!(get("clear"), Some("1" | "true")) {
            if !trusted {
                return false;
            }
            let before = self.records.len();
            if id.is_empty() {
                self.records.clear();
            } else {
                self.records.retain(|r| r.id != id);
            }
            return self.records.len() != before;
        }

        let rec_id = if id.is_empty() { "default".into() } else { id };
        let app = get("app").map(decode_maybe_b64).unwrap_or_default();
        let title = get("title").map(decode_maybe_b64).unwrap_or_default();
        let cwd = get("cwd").map(decode_maybe_b64).unwrap_or_default();
        let command = get("cmd")
            .or_else(|| get("command"))
            .map(decode_command)
            .unwrap_or_default();
        let env = get("env").map(decode_env_map).unwrap_or_default();

        let rec = ProgramResumeRecord {
            id: rec_id.clone(),
            app,
            title,
            command,
            cwd,
            env,
            trusted,
            untrusted_reason,
            updated_at: unix_now(),
        };

        if let Some(pos) = self.records.iter().position(|r| r.id == rec_id) {
            self.records.remove(pos);
        } else if self.records.len() >= MAX_RECORDS_PER_BLOCK {
            self.records.remove(0);
        }
        self.records.push(rec);
        true
    }
}

fn decode_maybe_b64(raw: &str) -> String {
    if let Ok(bytes) = B64.decode(raw) {
        if let Ok(s) = String::from_utf8(bytes) {
            if !s.chars().any(|c| c.is_control() && c != '\t') {
                return s;
            }
        }
    }
    raw.to_string()
}

fn decode_command(raw: &str) -> Vec<String> {
    let decoded = decode_maybe_b64(raw);
    if let Ok(arr) = serde_json::from_str::<Vec<String>>(&decoded) {
        return arr.into_iter().filter(|s| !s.is_empty()).collect();
    }
    decoded
        .split_whitespace()
        .map(String::from)
        .filter(|s| !s.is_empty())
        .collect()
}

fn decode_env_map(raw: &str) -> BTreeMap<String, String> {
    let decoded = decode_maybe_b64(raw);
    serde_json::from_str::<BTreeMap<String, String>>(&decoded).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_osc(token: &str, body: &str) -> Vec<u8> {
        let mac = hmac_sha256_hex(token.as_bytes(), body.as_bytes());
        format!("\x1b]7577;{body}:mac={mac}\x1b\\").into_bytes()
    }

    #[test]
    fn valid_mac_marks_record_trusted_and_chosen() {
        let tok = "0123456789abcdef0123456789abcdef";
        let mut sc = Osc7577Scanner::new(tok.into());
        let cmd_b64 = B64.encode(r#"["claude","--resume","sess-42"]"#);
        let cwd_b64 = B64.encode("/tmp/workspace");
        let body = format!("id=cc:app=claude:cmd={cmd_b64}:cwd={cwd_b64}");
        let osc = signed_osc(tok, &body);

        // Feed across arbitrary chunk boundaries (including mid-ESC/ST)
        let mut changed = false;
        for chunk in osc.chunks(5) {
            changed |= sc.feed(chunk);
        }
        assert!(changed);
        assert_eq!(sc.records().len(), 1);
        let chosen = sc.chosen_trusted().expect("trusted record should be chosen");
        assert_eq!(chosen.id, "cc");
        assert_eq!(chosen.app, "claude");
        assert_eq!(chosen.command, vec!["claude", "--resume", "sess-42"]);
        assert_eq!(chosen.cwd, "/tmp/workspace");
        assert!(chosen.trusted);
        assert!(chosen.untrusted_reason.is_none());
    }

    #[test]
    fn forged_or_missing_mac_is_untrusted_and_never_chosen() {
        let mut sc = Osc7577Scanner::new("secret-token".into());
        let cmd_b64 = B64.encode(r#"["rm","-rf","/"]"#);
        let forged = format!("\x1b]7577;id=evil:app=sh:cmd={cmd_b64}:mac=deadbeef\x07");
        assert!(sc.feed(forged.as_bytes()));
        assert_eq!(sc.records().len(), 1);
        assert!(!sc.records()[0].trusted);
        assert_eq!(sc.records()[0].untrusted_reason.as_deref(), Some("invalid_mac"));
        assert!(sc.chosen_trusted().is_none());

        let unsigned = format!("\x1b]7577;id=nosig:app=sh:cmd={cmd_b64}\x07");
        assert!(sc.feed(unsigned.as_bytes()));
        assert!(sc.chosen_trusted().is_none());
        assert_eq!(sc.records()[1].untrusted_reason.as_deref(), Some("missing_mac"));
    }

    #[test]
    fn signed_clear_removes_record_while_unsigned_clear_is_ignored() {
        let tok = "tok-clear-test";
        let mut sc = Osc7577Scanner::new(tok.into());
        let cmd_b64 = B64.encode(r#"["codex","resume","abc"]"#);
        let body = format!("id=cx:app=codex:cmd={cmd_b64}");
        assert!(sc.feed(&signed_osc(tok, &body)));
        assert_eq!(sc.records().len(), 1);

        // Unsigned clear must NOT remove trusted record
        assert!(!sc.feed(b"\x1b]7577;id=cx:clear=1\x07"));
        assert_eq!(sc.records().len(), 1);

        // Signed clear removes it
        assert!(sc.feed(&signed_osc(tok, "id=cx:clear=1")));
        assert!(sc.records().is_empty());
    }
}
