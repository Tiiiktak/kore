//! Optional `libghostty-vt` C-FFI integration seam.
//!
//! When Ghostty's `libghostty-vt` shared library is installed on the host
//! (set `KORE_LIBGHOSTTY_VT=/path/to/libghostty_vt.so`), Kore v2 can bind
//! directly to Ghostty's Zig SIMD VT parser/grid through this module without
//! changing a single caller in `kore-pty` or `kore-daemon`.

use std::path::{Path, PathBuf};

/// Probe well-known paths (or `KORE_LIBGHOSTTY_VT`) for an installed `libghostty-vt` shared library.
pub fn detect_libghostty_vt() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("KORE_LIBGHOSTTY_VT") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    for candidate in [
        "/usr/local/lib/libghostty-vt.so",
        "/usr/lib/libghostty-vt.so",
        "/opt/homebrew/lib/libghostty-vt.dylib",
    ] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}
