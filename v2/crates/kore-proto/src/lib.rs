//! Single source of truth for Kore v2 domain models, binary wire framing,
//! viewport-first snapshots, and constant-time token authentication.

pub mod auth;
pub mod endpoint;
pub mod fs_sec;
pub mod model;
pub mod object_model;
pub mod pairing;
pub mod qr;
pub mod registry;
pub mod terminal_event;
pub mod snapshot;
pub mod wire;

pub const PROTOCOL_VERSION: u32 = 2;
pub const API_REVISION: u32 = 31;
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BUILD_COMMIT: &str = env!("KORE_BUILD_COMMIT");
pub const BUILD_TIME: &str = env!("KORE_BUILD_TIME");
pub const BUILD_DIRTY: bool = matches!(env!("KORE_BUILD_DIRTY").as_bytes(), b"true");

/// Return Rex/Go-compatible `<os>_<arch>` platform string (e.g. `linux_amd64`, `darwin_arm64`).
pub fn platform_string() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    };
    format!("{os}_{arch}")
}

/// Format a Unix timestamp (seconds since 1970-01-01T00:00:00Z) as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn rfc3339_from_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod proto_tests {
    use super::*;

    #[test]
    fn rfc3339_formats_epoch_and_known_timestamps() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_700_000_000), "2023-11-14T22:13:20Z");
        // Leap day 2024-02-29T12:34:56Z
        assert_eq!(rfc3339_from_unix(1_709_210_096), "2024-02-29T12:34:56Z");
    }

    #[test]
    fn platform_string_uses_go_style_os_arch() {
        let p = platform_string();
        assert!(p.contains('_'), "expected os_arch, got {p}");
        assert!(!p.contains("x86_64") && !p.contains("aarch64") && !p.contains("macos"));
    }
}
