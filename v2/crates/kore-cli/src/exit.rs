//! Standard 5-level CLI exit code contract (aligned with Rex / Kore v2.1 draft).
//!
//! - `0`: success
//! - `1`: runtime / server error
//! - `2`: usage / invalid arguments
//! - `3`: target not found or destroyed
//! - `4`: server unreachable, timeout, or authentication failure

use std::fmt;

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
    pub fn usage(msg: impl Into<String>) -> Self {
        Self { code: EXIT_USAGE, message: msg.into() }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self { code: EXIT_NOT_FOUND, message: msg.into() }
    }

    #[cfg(test)]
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

/// Classify any `anyhow::Error` into the standard 5-level exit code.
pub fn classify_error(err: &anyhow::Error) -> i32 {
    for cause in err.chain() {
        if let Some(ce) = cause.downcast_ref::<CliExitError>() {
            return ce.code;
        }
        if let Some(he) = cause.downcast_ref::<HttpStatusError>() {
            return match he.status {
                401 | 403 | 408 | 504 => EXIT_UNREACHABLE,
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
                ConnectionRefused | ConnectionReset | ConnectionAborted | TimedOut | AddrNotAvailable
            ) {
                return EXIT_UNREACHABLE;
            }
        }
    }
    let msg = format!("{err:#}").to_ascii_lowercase();
    if msg.contains("unauthorized") || msg.contains("timed out") || msg.contains("connection refused") {
        return EXIT_UNREACHABLE;
    }
    if msg.contains("not found") || msg.contains("no such block") {
        return EXIT_NOT_FOUND;
    }
    EXIT_RUNTIME
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_status_maps_to_five_level_exit_codes() {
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
    }
}
