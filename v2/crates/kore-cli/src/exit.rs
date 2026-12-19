//! Standard 5-level CLI exit code contract (aligned with Rex / Kore v2.1 draft).
//!
//! - `0`: success
//! - `1`: runtime / server error (including server 400/409/500, `wait --for` timeout,
//!        block closed mid-wait, or unknown child exit code)
//! - `2`: CLI usage / invalid command-line arguments
//! - `3`: target not found, ambiguous target, or already closed before `wait`
//! - `4`: server unreachable, connection timeout, mid-stream server drop, or HTTP 401/403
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
pub const EXIT_INTERRUPTED: i32 = 130;

/// Typed CLI error carrying an explicit exit code aligned with Rex / Q16.
#[derive(Debug)]
pub struct CliExitError {
    pub code: i32,
    pub message: String,
}

impl CliExitError {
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

    pub fn interrupted(msg: impl Into<String>) -> Self {
        Self { code: EXIT_INTERRUPTED, message: msg.into() }
    }
}

impl fmt::Display for CliExitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliExitError {}

/// Reject targets containing ASCII/Unicode control characters before sending
/// any request to the server (Rex Batch-E measured: exit 2).
pub fn validate_target(target: &str) -> anyhow::Result<()> {
    if target.chars().any(char::is_control) {
        return Err(
            CliExitError::usage(format!("invalid target {:?}: control characters are not allowed", target))
                .into(),
        );
    }
    Ok(())
}

/// Normalize a child process exit code for pass-through (`run --wait` / `wait`).
///
/// - Non-negative exit code: mapped modulo 256 into `0..=255`.
/// - Negative (signal-terminated `-WTERMSIG` or lost status `-1`) or `None`:
///   returns `1`, matching Rex (`exit_code: -1`, `wait` returns `1` when exit
///   status cannot be determined).
pub fn normalize_child_exit_code(code: Option<i32>) -> i32 {
    match code {
        Some(c) if c >= 0 => c.rem_euclid(256),
        _ => EXIT_RUNTIME,
    }
}

/// Parse a Go `time.ParseDuration` / Rex-style positive duration string
/// (`100ns`, `500us`, `500µs`, `250ms`, `1.5s`, `1m30s`, `2h`).
/// Bare non-zero integers without units (e.g. `30`) are rejected, matching Go.
/// Returns `CliExitError::usage` on invalid or non-positive input.
pub fn parse_duration(raw: &str) -> anyhow::Result<Duration> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(CliExitError::usage("duration must not be empty").into());
    }
    if s.starts_with('-') {
        return Err(CliExitError::usage(format!("duration must be positive: '{raw}'")).into());
    }
    if s == "0" {
        return Err(CliExitError::usage(format!("duration must be positive: '{raw}'")).into());
    }

    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut idx = 0usize;
    let mut total_ns: u128 = 0;

    while idx < chars.len() {
        // Parse integer and optional fractional digits: (\d+(\.\d*)?|\.\d+)
        let num_start_byte = chars[idx].0;
        let mut saw_digit = false;
        while idx < chars.len() && chars[idx].1.is_ascii_digit() {
            saw_digit = true;
            idx += 1;
        }
        let mut frac_start_byte: Option<usize> = None;
        if idx < chars.len() && chars[idx].1 == '.' {
            idx += 1;
            frac_start_byte = Some(if idx < chars.len() { chars[idx].0 } else { s.len() });
            while idx < chars.len() && chars[idx].1.is_ascii_digit() {
                saw_digit = true;
                idx += 1;
            }
        }
        if !saw_digit {
            return Err(CliExitError::usage(format!("invalid duration '{raw}'")).into());
        }
        let num_end_byte = if idx < chars.len() { chars[idx].0 } else { s.len() };
        let int_str = match frac_start_byte {
            Some(fb) => &s[num_start_byte..(fb - 1)],
            None => &s[num_start_byte..num_end_byte],
        };
        let frac_str = match frac_start_byte {
            Some(fb) => &s[fb..num_end_byte],
            None => "",
        };
        let int_val: u128 = if int_str.is_empty() {
            0
        } else {
            int_str
                .parse()
                .map_err(|_| CliExitError::usage(format!("invalid duration '{raw}'")))?
        };

        // Parse unit (must be non-empty; Go rejects bare non-zero integers).
        if idx >= chars.len() {
            return Err(
                CliExitError::usage(format!("missing unit in duration '{raw}'")).into(),
            );
        }
        let unit_start_byte = chars[idx].0;
        while idx < chars.len() && !chars[idx].1.is_ascii_digit() && chars[idx].1 != '.' {
            idx += 1;
        }
        let unit_end_byte = if idx < chars.len() { chars[idx].0 } else { s.len() };
        let unit = &s[unit_start_byte..unit_end_byte];
        let mult_ns: u128 = match unit {
            "ns" => 1,
            "us" | "µs" | "μs" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60 * 1_000_000_000,
            "h" => 3_600 * 1_000_000_000,
            _ => {
                return Err(
                    CliExitError::usage(format!("invalid duration unit '{unit}' in '{raw}'"))
                        .into(),
                );
            }
        };

        let int_ns = int_val
            .checked_mul(mult_ns)
            .ok_or_else(|| CliExitError::usage(format!("duration overflow '{raw}'")))?;

        // Convert fractional digits cleanly with exact integer scaling up to 9 decimals.
        let mut frac_ns: u128 = 0;
        if !frac_str.is_empty() {
            let mut scale: u128 = 1;
            let mut num: u128 = 0;
            for ch in frac_str.chars().take(12) {
                let d = u128::from(ch as u32 - '0' as u32);
                if let (Some(n2), Some(s2)) = (num.checked_mul(10).and_then(|v| v.checked_add(d)), scale.checked_mul(10)) {
                    num = n2;
                    scale = s2;
                } else {
                    break;
                }
            }
            frac_ns = num
                .checked_mul(mult_ns)
                .map(|v| v / scale)
                .ok_or_else(|| CliExitError::usage(format!("duration overflow '{raw}'")))?;
        }

        total_ns = total_ns
            .checked_add(int_ns)
            .and_then(|v| v.checked_add(frac_ns))
            .ok_or_else(|| CliExitError::usage(format!("duration overflow '{raw}'")))?;
    }

    if total_ns == 0 {
        return Err(CliExitError::usage(format!("duration must be positive: '{raw}'")).into());
    }
    let secs = u64::try_from(total_ns / 1_000_000_000)
        .map_err(|_| CliExitError::usage(format!("duration overflow '{raw}'")))?;
    let nanos = (total_ns % 1_000_000_000) as u32;
    Ok(Duration::new(secs, nanos))
}

/// Map a machine-readable API `error.code` to its CLI exit code (Q16 / Rex 1.0.1 measured).
///
/// Server errors NEVER exit 2 (exit 2 is reserved strictly for CLI command-line usage errors).
pub fn classify_error_code(code: &str) -> i32 {
    match code {
        "not_found" | "session_not_found" | "method_not_found" | "ambiguous" => EXIT_NOT_FOUND,
        "unauthorized" | "host_unreachable" => EXIT_UNREACHABLE,
        // bad_request, conflict, not_supported, revision_too_low, refused,
        // client_unavailable, too_large, timeout, internal, and unknown codes.
        _ => EXIT_RUNTIME,
    }
}

/// Fallback HTTP status classification when the response body carries no `error.code`
/// (e.g. proxy error page or legacy v2.0 string error).
pub fn classify_http_status(status: u16) -> i32 {
    match status {
        401 | 403 | 408 | 502 | 503 | 504 => EXIT_UNREACHABLE,
        404 | 410 => EXIT_NOT_FOUND,
        _ => EXIT_RUNTIME,
    }
}

/// Classify any `anyhow::Error` into the Rex-aligned exit code strictly by error type.
pub fn classify_error(err: &anyhow::Error) -> i32 {
    for cause in err.chain() {
        if let Some(ce) = cause.downcast_ref::<CliExitError>() {
            return ce.code;
        }
        if let Some(he) = cause.downcast_ref::<HttpStatusError>() {
            if let Some(code) = he.code.as_deref() {
                return classify_error_code(code);
            }
            return classify_http_status(he.status);
        }
        if let Some(re) = cause.downcast_ref::<reqwest::Error>() {
            if re.is_builder() {
                return EXIT_RUNTIME;
            }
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
    fn http_status_and_typed_errors_map_to_q16_rex_exit_codes() {
        // Code-less HTTP status fallbacks (proxy / v2.0 string errors)
        for status in [401, 403, 408, 502, 503, 504] {
            let e: anyhow::Error = HttpStatusError::new(status, "GET", "/api/v2/blocks", "err").into();
            assert_eq!(classify_error(&e), EXIT_UNREACHABLE, "status {status}");
        }
        for status in [404, 410] {
            let e: anyhow::Error = HttpStatusError::new(status, "POST", "/api/v2/blocks/kill", "missing").into();
            assert_eq!(classify_error(&e), EXIT_NOT_FOUND, "status {status}");
        }
        for status in [400, 409, 413, 422, 500] {
            let e: anyhow::Error = HttpStatusError::new(status, "POST", "/api/v2/call/x", "err").into();
            assert_eq!(classify_error(&e), EXIT_RUNTIME, "status {status}");
        }

        // Code-driven Q16 classification overrides HTTP status (e.g. 403+refused -> 1, 504+timeout -> 1)
        let code_cases: &[(&str, u16, i32)] = &[
            ("bad_request", 400, EXIT_RUNTIME),
            ("not_supported", 400, EXIT_RUNTIME),
            ("revision_too_low", 400, EXIT_RUNTIME),
            ("unauthorized", 401, EXIT_UNREACHABLE),
            ("refused", 403, EXIT_RUNTIME),
            ("not_found", 404, EXIT_NOT_FOUND),
            ("method_not_found", 404, EXIT_NOT_FOUND),
            ("session_not_found", 404, EXIT_NOT_FOUND),
            ("ambiguous", 409, EXIT_NOT_FOUND),
            ("conflict", 409, EXIT_RUNTIME),
            ("client_unavailable", 409, EXIT_RUNTIME),
            ("too_large", 413, EXIT_RUNTIME),
            ("host_unreachable", 502, EXIT_UNREACHABLE),
            ("timeout", 504, EXIT_RUNTIME),
            ("internal", 500, EXIT_RUNTIME),
            ("future_unknown_code", 403, EXIT_RUNTIME),
        ];
        for (code, status, want) in code_cases {
            let e: anyhow::Error = HttpStatusError::with_code(
                *status,
                "POST",
                "/api/v2/call/test",
                "msg",
                Some((*code).to_string()),
            )
            .into();
            assert_eq!(classify_error(&e), *want, "code={code} status={status}");
        }

        assert_eq!(classify_error(&CliExitError::usage("bad flag").into()), EXIT_USAGE);
        assert_eq!(classify_error(&CliExitError::not_found("gone").into()), EXIT_NOT_FOUND);
        assert_eq!(classify_error(&CliExitError::unreachable("down").into()), EXIT_UNREACHABLE);
        assert_eq!(classify_error(&CliExitError::interrupted("interrupted").into()), EXIT_INTERRUPTED);
        assert_eq!(classify_error(&validate_target("bad\x07target").unwrap_err()), EXIT_USAGE);
        assert_eq!(classify_error(&validate_target("bad\ntarget").unwrap_err()), EXIT_USAGE);
        assert!(validate_target("block:abcd1234").is_ok());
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
        assert_eq!(normalize_child_exit_code(Some(-1)), 1);
        assert_eq!(normalize_child_exit_code(Some(-9)), 1);
        assert_eq!(normalize_child_exit_code(Some(-15)), 1);
        assert_eq!(normalize_child_exit_code(None), 1);
    }

    #[test]
    fn parse_duration_matches_go_semantics() {
        assert_eq!(parse_duration("100ns").unwrap(), Duration::from_nanos(100));
        assert_eq!(parse_duration("500us").unwrap(), Duration::from_micros(500));
        assert_eq!(parse_duration("500µs").unwrap(), Duration::from_micros(500));
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("1.5s").unwrap(), Duration::from_millis(1500));
        assert_eq!(parse_duration(".5s").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("1m30s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("2h").unwrap(), Duration::from_secs(7200));
        // Bare non-zero integers are rejected, matching Go time.ParseDuration
        assert_eq!(classify_error(&parse_duration("30").unwrap_err()), EXIT_USAGE);
        assert_eq!(classify_error(&parse_duration("0").unwrap_err()), EXIT_USAGE);
        assert_eq!(classify_error(&parse_duration("0s").unwrap_err()), EXIT_USAGE);
        assert_eq!(classify_error(&parse_duration("abc").unwrap_err()), EXIT_USAGE);
    }
}
