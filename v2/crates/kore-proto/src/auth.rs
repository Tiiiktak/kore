//! Constant-time token generation and verification for Kore v2.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Generate a 256-bit cryptographically random URL-safe Bearer token.
pub fn generate_token() -> String {
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

/// Verify two secret strings in constant time (via SHA-256 fixed-length comparison
/// so token lengths never leak through timing).
pub fn ct_eq(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    da.as_slice().ct_eq(db.as_slice()).into()
}

/// Extract a Bearer token from an `Authorization` header value (RFC 9110 case-insensitive).
pub fn parse_bearer(header_value: &str) -> Option<&str> {
    let trimmed = header_value.trim();
    let (scheme, rest) = trimmed.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let tok = rest.trim();
    if tok.is_empty() {
        None
    } else {
        Some(tok)
    }
}

/// Validate a session/block/host identifier (strict safe ASCII charset).
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ct_eq_rejects_empty_and_mismatch() {
        assert!(!ct_eq("", ""));
        assert!(!ct_eq("abc", "abd"));
        assert!(ct_eq("secret-token-1234", "secret-token-1234"));
    }

    #[test]
    fn parse_bearer_handles_case_and_whitespace() {
        assert_eq!(parse_bearer("Bearer abc123"), Some("abc123"));
        assert_eq!(parse_bearer("bearer  xyz  "), Some("xyz"));
        assert_eq!(parse_bearer("Basic foo"), None);
        assert_eq!(parse_bearer("Bearer "), None);
    }

    #[test]
    fn valid_id_rejects_path_traversal() {
        assert!(is_valid_id("block:01a2-bc_9.1"));
        assert!(!is_valid_id(""));
        assert!(!is_valid_id("../etc/passwd"));
        assert!(!is_valid_id("foo bar"));
    }
}
