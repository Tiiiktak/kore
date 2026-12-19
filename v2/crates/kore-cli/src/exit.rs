//! Standard 5-level CLI exit code contract (aligned with Rex / Kore v2.1 draft).
//!
//! - `0`: success
//! - `1`: runtime / server error (or unknown child exit code)
//! - `2`: usage / invalid arguments
//! - `3`: target not found or already closed
//! - `4`: server unreachable, timeout, or authentication failure
//!
//! Error classification is strictly type-driven (`CliExitError`, `HttpStatusError`,
//! `reqwest::Error`, `std::io::Error`) with zero fragile message substring matching.

use std::fmt;
use std::time::Duration;

use crate::client::HttpStatusError;

pub const EXIT_RUNTIME: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_FOUND: i32 = 3;
pub const EXIT_UNREACHABLE: i32 = 4;

/// Typed CLI error carrying an explicit 5-level exit code.
#[derive(Debug)]
pub struct CliExitError {
    pub code: i32,
    pub message: String,
}

impl CliExitError {
    #[allow(dead_code)]
    pub fn runtime(msg: impl Into<String>) -> Self {
        Self { code: EXIT_RUNTIME, message: msg.into() }
    }

    pub fn usage(msg: impl Into<String>) -> Self {
        Self { code: EXIT_USAGE, message: msg.into() }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self { code: EXIT_NOT_FOUND, message: msg.into() }
    }

    pub fn unreachable(msg: impl Into<String>) -> Self {
        Self { code: EXIT_UNREACHABLE, message: msg.into() }
    }
}

impl fmt::Display for CliExitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliExitError {}

/// Normalize a child process exit code for pass-through (`run --wait` / `wait`).
///
/// - Known exit code: mapped modulo 256 into `0..=255`.
/// - Unknown exit code (`None`, e.g. signal-terminated without code): returns `1`.
pub fn normalize_child_exit_code(code: Option<i32>) -> i32 {
    match code {
        Some(c) => c.rem_euclid(256),
        None => EXIT_RUNTIME,
    }
}

/// Parse a Go/Rex-style duration string (`500ms`, `10s`, `2m`, `1m30s`, `1h`) or
/// bare integer seconds (`30`). Returns `CliExitError::usage` on invalid input.
pub fn parse_duration(raw: &str) -> anyhow::Result<Duration> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(CliExitError::usage("duration must not be empty").into());
    }
    if let Ok(secs) = s.parse::<u64>() {
        if secs == 0 {
            return Err(CliExitError::usage("duration must be positive").into());
        }
        return Ok(Duration::from_secs(secs));
    }

    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total_ms: u128 = 0;
    while i < bytes.len() {
        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start {
            return Err(CliExitError::usage(format!("invalid duration '{raw}'")).into());
        }
        let val: u128 = s[num_start..i]
            .parse()
            .map_err(|_| CliExitError::usage(format!("invalid duration '{raw}'")))?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let mult_ms: u128 = match &s[unit_start..i] {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            _ => return Err(CliExitError::usage(format!("invalid duration unit in '{raw}'")).into()),
        };
        total_ms = total_ms
            .checked_add(val.saturating_mul(mult_ms))
            .ok_or_else(|| CliExitError::usage(format!("duration overflow '{raw}'")))?;
    }
    if total_ms == 0 {
        return Err(CliExitError::usage(format!("duration must be positive: '{raw}'")).into());
    }
    let ms_u64 = u64::try_from(total_ms)
        .map_err(|_| CliExitError::usage(format!("duration overflow '{raw}'")))?;
    Ok(Duration::from_millis(ms_u64))
}

/// Classify any `anyhow::Error` into the standard 5-level exit code strictly by error type.
pub fn classify_error(err: &anyhow::Error) -> i32 {
    for cause in err.chain() {
        if let Some(ce) = cause.downcast_ref::<CliExitError>() {
            return ce.code;
        }
        if let Some(he) = cause.downcast_ref::<HttpStatusError>() {
            return match he.status {
                401 | 403 | 408 | 502 | 503 | 504 => EXIT_UNREACHABLE,
                404 | 410 => EXIT_NOT_FOUND,
                400 | 422 => EXIT_USAGE,
                _ => EXIT_RUNTIME,
            };
        }
        if cause.downcast_ref::<reqwest::Error>().is_some() {
            return EXIT_UNREACHABLE;
        }
        if let Some(ioe) = cause.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind::*;
            if matches!(
                ioe.kind(),
                ConnectionRefused
                    | ConnectionReset
                    | ConnectionAborted
                    | TimedOut
                    | AddrNotAvailable
                    | NotConnected
                    | BrokenPipe
            ) {
                return EXIT_UNREACHABLE;
            }
        }
    }
    EXIT_RUNTIME
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_status_and_typed_errors_map_to_five_level_exit_codes() {
        let e401: anyhow::Error = HttpStatusError::new(401, "GET", "/api/v2/blocks", "unauthorized").into();
        let e404: anyhow::Error = HttpStatusError::new(404, "POST", "/api/v2/blocks/kill", "missing").into();
        let e400: anyhow::Error = HttpStatusError::new(400, "POST", "/api/v2/blocks", "bad arg").into();
        let e500: anyhow::Error = HttpStatusError::new(500, "GET", "/api/v2/blocks", "boom").into();

        assert_eq!(classify_error(&e401), EXIT_UNREACHABLE);
        assert_eq!(classify_error(&e404), EXIT_NOT_FOUND);
        assert_eq!(classify_error(&e400), EXIT_USAGE);
        assert_eq!(classify_error(&e500), EXIT_RUNTIME);
        assert_eq!(classify_error(&CliExitError::usage("bad flag").into()), EXIT_USAGE);
        assert_eq!(classify_error(&CliExitError::not_found("gone").into()), EXIT_NOT_FOUND);
        assert_eq!(classify_error(&CliExitError::unreachable("down").into()), EXIT_UNREACHABLE);
        // Plain untyped errors with "not found" text must NOT trigger substring heuristics.
        let untyped = anyhow::anyhow!("arbitrary message mentioning not found");
        assert_eq!(classify_error(&untyped), EXIT_RUNTIME);
    }

    #[test]
    fn child_exit_codes_modulo_256_and_unknown_to_1() {
        assert_eq!(normalize_child_exit_code(Some(0)), 0);
        assert_eq!(normalize_child_exit_code(Some(42)), 42);
        assert_eq!(normalize_child_exit_code(Some(256)), 0);
        assert_eq!(normalize_child_exit_code(Some(258)), 2);
        assert_eq!(normalize_child_exit_code(Some(-1)), 255);
        assert_eq!(normalize_child_exit_code(None), 1);
    }

    #[test]
    fn parse_duration_supports_compound_units_and_rejects_invalid() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("1m30s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("2h").unwrap(), Duration::from_secs(7200));
        assert_eq!(parse_duration("15").unwrap(), Duration::from_secs(15));
        assert_eq!(classify_error(&parse_duration("0s").unwrap_err()), EXIT_USAGE);
        assert_eq!(classify_error(&parse_duration("abc").unwrap_err()), EXIT_USAGE);
    }
}
