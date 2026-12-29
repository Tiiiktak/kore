use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-env-changed=KORE_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=KORE_BUILD_TIME");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    println!("cargo:rerun-if-env-changed=KORE_BUILD_DIRTY");

    let commit = std::env::var("KORE_BUILD_COMMIT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());

    let dirty = std::env::var("KORE_BUILD_DIRTY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["status", "--porcelain"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| if o.stdout.is_empty() { "false" } else { "true" }.to_string())
        })
        .unwrap_or_else(|| "false".to_string());

    let built_at = std::env::var("KORE_BUILD_TIME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            // Reproducible-builds convention: when KORE_BUILD_TIME is unset,
            // derive the timestamp from SOURCE_DATE_EPOCH (seconds since epoch).
            let raw = std::env::var("SOURCE_DATE_EPOCH").ok()?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let secs: u64 = trimmed.parse().unwrap_or_else(|_| {
                panic!("SOURCE_DATE_EPOCH must be an integer number of seconds, got {raw:?}")
            });
            Some(rfc3339_from_unix(secs))
        })
        .unwrap_or_else(|| {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            rfc3339_from_unix(secs)
        });

    println!("cargo:rustc-env=KORE_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=KORE_BUILD_DIRTY={dirty}");
    println!("cargo:rustc-env=KORE_BUILD_TIME={built_at}");
}

fn rfc3339_from_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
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
