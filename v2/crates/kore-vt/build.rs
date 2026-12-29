//! Build script locating and statically linking official `libghostty-vt` (1.1.0+).

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn has_lib(dir: &Path, dynamic: bool) -> bool {
    if dynamic {
        dir.join("libghostty-vt.so").exists() || dir.join("libghostty-vt.dylib").exists()
    } else {
        dir.join("libghostty-vt.a").exists()
    }
}

fn pkg_config_libdir() -> Option<PathBuf> {
    let out = Command::new("pkg-config")
        .args(["--variable=libdir", "libghostty-vt"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

fn find_lib_dir(target_env: &str, dynamic: bool) -> Option<PathBuf> {
    // Explicit overrides win. On musl, `LIBGHOSTTY_VT_MUSL_LIB_DIR` is checked
    // first so a host-side GNU install cannot shadow the static musl archive.
    let explicit_vars: &[&str] = if target_env == "musl" {
        &["LIBGHOSTTY_VT_MUSL_LIB_DIR", "LIBGHOSTTY_VT_LIB_DIR"]
    } else {
        &["LIBGHOSTTY_VT_LIB_DIR"]
    };
    for var in explicit_vars {
        if let Ok(explicit) = env::var(var) {
            let trimmed = explicit.trim();
            if trimmed.is_empty() {
                continue;
            }
            let p = PathBuf::from(trimmed);
            if has_lib(&p, dynamic) {
                return Some(p);
            }
            panic!(
                "{var}={explicit} does not contain {}",
                if dynamic { "libghostty-vt.{so,dylib}" } else { "libghostty-vt.a" }
            );
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if target_env == "musl" {
        if let Ok(home) = env::var("HOME") {
            candidates.push(PathBuf::from(&home).join(".local/lib/libghostty-vt-musl"));
            candidates.push(PathBuf::from(&home).join(".local/lib"));
        }
        candidates.push(PathBuf::from("/usr/local/lib"));
    } else {
        if let Ok(home) = env::var("HOME") {
            candidates.push(PathBuf::from(&home).join(".local/lib/libghostty-vt"));
            candidates.push(PathBuf::from(&home).join(".local/lib"));
        }
        candidates.push(PathBuf::from("/usr/local/lib"));
        candidates.push(PathBuf::from("/opt/homebrew/lib"));
    }
    if let Some(pc) = pkg_config_libdir() {
        candidates.push(pc);
    }

    candidates.into_iter().find(|p| has_lib(p, dynamic))
}

fn main() {
    println!("cargo:rerun-if-env-changed=LIBGHOSTTY_VT_LIB_DIR");
    println!("cargo:rerun-if-env-changed=LIBGHOSTTY_VT_MUSL_LIB_DIR");
    println!("cargo:rerun-if-env-changed=LIBGHOSTTY_VT_DYNAMIC");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let dynamic = env::var("LIBGHOSTTY_VT_DYNAMIC").map(|v| v == "1").unwrap_or(false);

    let Some(lib_dir) = find_lib_dir(&target_env, dynamic) else {
        panic!(
            "Could not locate libghostty-vt for target_env={target_env:?}. \
             Build it via `v2/scripts/build-libghostty-vt.sh` or set \
             LIBGHOSTTY_VT_LIB_DIR (or LIBGHOSTTY_VT_MUSL_LIB_DIR for musl)."
        );
    };

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    if dynamic {
        println!("cargo:rustc-link-lib=dylib=ghostty-vt");
    } else {
        println!("cargo:rustc-link-lib=static=ghostty-vt");
        if target_os == "linux" && target_env == "gnu" {
            println!("cargo:rustc-link-lib=m");
            println!("cargo:rustc-link-lib=rt");
        }
    }
}
