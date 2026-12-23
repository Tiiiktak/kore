//! Hardened Unix filesystem helpers for private runtime directories, `0600`
//! secret files, executable integrity, and single-instance `flock` locks.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

/// Create `path` with mode `0700` (without altering permissions of any
/// pre-existing ancestor directory such as `/tmp` or `$HOME`), or if `path`
/// already exists verify via `lstat` that it is a real directory (never a
/// symlink) owned by the current EUID with no group/world permissions
/// (`mode & 0o077 == 0`).
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent)?;
            }
        }
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {
                // Enforce 0700 even if process umask was unusual; chmod failure is fatal.
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
                verify_private_dir_lstat(path)
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => verify_private_dir_lstat(path),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

/// Verify via `lstat` that `path` is a real directory owned by EUID with `mode & 0o077 == 0`.
pub fn verify_private_dir_lstat(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(path)?;
        let ft = meta.file_type();
        if ft.is_symlink() || !ft.is_dir() {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing unsafe runtime directory {} (must be a real directory, not a symlink)",
                    path.display()
                ),
            ));
        }
        let my_uid = unsafe { libc::geteuid() };
        if meta.uid() != my_uid {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing runtime directory {} owned by uid {} (expected uid {my_uid})",
                    path.display(),
                    meta.uid()
                ),
            ));
        }
        let mode = meta.mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing runtime directory {} with unsafe mode {:04o} (must have no group/world access, e.g. 0700)",
                    path.display(),
                    mode
                ),
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Verify via `lstat` that `path` is a regular file (not a symlink) owned by
/// EUID with no group/world permissions (`mode & 0o077 == 0`).
pub fn verify_private_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(path)?;
        let ft = meta.file_type();
        if ft.is_symlink() || !ft.is_file() {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing unsafe secret file {} (must be a regular file, not a symlink)",
                    path.display()
                ),
            ));
        }
        let my_uid = unsafe { libc::geteuid() };
        if meta.uid() != my_uid {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing secret file {} owned by uid {} (expected uid {my_uid})",
                    path.display(),
                    meta.uid()
                ),
            ));
        }
        let mode = meta.mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing secret file {} with unsafe mode {:04o} (must be 0600)",
                    path.display(),
                    mode
                ),
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Verify via `lstat` that `path` is a regular file (not a symlink) owned by
/// EUID and not writable by group or others (`mode & 0o022 == 0`).
pub fn verify_owned_executable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(path)?;
        let ft = meta.file_type();
        if ft.is_symlink() || !ft.is_file() {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing unsafe executable {} (must be a regular file, not a symlink)",
                    path.display()
                ),
            ));
        }
        let my_uid = unsafe { libc::geteuid() };
        if meta.uid() != my_uid {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing executable {} owned by uid {} (expected uid {my_uid})",
                    path.display(),
                    meta.uid()
                ),
            ));
        }
        let mode = meta.mode() & 0o777;
        if (mode & 0o022) != 0 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "refusing group/world-writable executable {} (mode {:04o})",
                    path.display(),
                    mode
                ),
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Atomically write `content` to `path` with explicit Unix `mode` (e.g. `0o600`
/// for secret files or `0o644` for config files):
/// - If `path` is a symlink (e.g. GPFS-backed `~/.gemini/config/hooks.json`),
///   follows the symlink to its real target so the symlink itself is preserved.
/// - Creates a unique sibling temp file with `O_CREAT | O_EXCL` at exact `mode`
///   (never a `0644` exposure window for `0600` files, safe under concurrent
///   multi-node GPFS writers), calls `sync_data()`, then atomically `rename`s.
pub fn atomic_write_private(path: &Path, content: &[u8], mode: u32) -> io::Result<()> {
    // Follow up to 8 symlink hops so GPFS/dshok-hot symlinks (even dangling multi-hop
    // chains) are preserved rather than replaced by a regular file.
    let mut real_target = path.to_path_buf();
    for _ in 0..8 {
        match fs::symlink_metadata(&real_target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(canon) = fs::canonicalize(&real_target) {
                    real_target = canon;
                    break;
                }
                let link = fs::read_link(&real_target)?;
                real_target = if link.is_absolute() {
                    link
                } else {
                    real_target
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link)
                };
            }
            _ => break,
        }
    }
    let parent = real_target.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() && !parent.exists() {
        if (mode & 0o077) == 0 {
            ensure_private_dir(parent)?;
        } else {
            fs::create_dir_all(parent)?;
        }
    }
    let fname = real_target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("kore");
    let pid = std::process::id();
    let host_tag: String = fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| {
            s.trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(16)
                .collect()
        })
        .filter(|s: &String| !s.is_empty())
        .unwrap_or_else(|| "host".into());
    let mut last_err = None;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    for attempt in 0..8u32 {
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let tmp = parent.join(format!(
            ".{fname}.kore-{host_tag}-{pid}-{nanos:x}-{seq}-{attempt}.tmp"
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(mode);
        }
        match opts.open(&tmp) {
            Ok(mut f) => {
                #[cfg(unix)]
                {
                    if let Err(e) = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)) {
                        let _ = fs::remove_file(&tmp);
                        return Err(e);
                    }
                }
                if let Err(e) = f.write_all(content).and_then(|_| f.sync_data()) {
                    let _ = fs::remove_file(&tmp);
                    return Err(e);
                }
                drop(f);
                if let Err(e) = fs::rename(&tmp, &real_target) {
                    let _ = fs::remove_file(&tmp);
                    return Err(e);
                }
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(ErrorKind::AlreadyExists, "temp file collision")))
}

/// Safely join an untrusted relative path/entry name onto `base`, rejecting
/// empty names, NUL bytes, absolute roots, Windows prefixes, `.`, and `..`
/// components so remote directory listings (`kore cp -r`) can never traverse
/// outside `base`.
pub fn safe_join_relative(base: &Path, untrusted_rel: &str) -> io::Result<PathBuf> {
    if untrusted_rel.is_empty() || untrusted_rel.contains('\0') {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing invalid relative path {untrusted_rel:?}"),
        ));
    }
    if untrusted_rel.starts_with('/') || untrusted_rel.starts_with('\\') {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing absolute path entry {untrusted_rel:?}"),
        ));
    }
    let mut out = base.to_path_buf();
    let mut pushed = 0usize;
    for comp in Path::new(untrusted_rel).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." || s.contains('\\') || s.contains('\0') {
                    return Err(io::Error::new(
                        ErrorKind::InvalidInput,
                        format!("refusing unsafe path segment {s:?}"),
                    ));
                }
                out.push(seg);
                pushed += 1;
            }
            Component::RootDir | Component::Prefix(_) | Component::ParentDir | Component::CurDir => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("refusing traversal path {untrusted_rel:?}"),
                ));
            }
        }
    }
    if pushed == 0 {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing empty relative path {untrusted_rel:?}"),
        ));
    }
    Ok(out)
}

/// Atomically create a new `0600` private file (`O_CREAT | O_EXCL`), failing if
/// it already exists so there is never a `0644` window or symlink clobber.
pub fn write_private_file_new(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(content)?;
    f.sync_data()?;
    Ok(())
}

/// Acquire a process-lifetime non-blocking exclusive `flock` on `lock_path`.
/// Caller must keep the returned `File` alive for the lifetime of the daemon.
pub fn acquire_exclusive_lock(lock_path: &Path) -> io::Result<File> {
    if let Some(parent) = lock_path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(lock_path)?;
    #[cfg(unix)]
    {
        let meta = file.metadata()?;
        let my_uid = unsafe { libc::geteuid() };
        if !meta.file_type().is_file() || meta.uid() != my_uid {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!("refusing lock file {} with invalid type or owner", lock_path.display()),
            ));
        }
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                return Err(io::Error::new(
                    ErrorKind::WouldBlock,
                    format!(
                        "daemon already running (lock held on {})",
                        lock_path.display()
                    ),
                ));
            }
            return Err(err);
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn rejects_permissive_and_symlink_runtime_dirs() {
        let base = std::env::temp_dir().join(format!("kore-fs-sec-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // 1. Clean dir created as 0700 succeeds
        let ok_dir = base.join("ok");
        ensure_private_dir(&ok_dir).unwrap();
        assert_eq!(fs::symlink_metadata(&ok_dir).unwrap().mode() & 0o777, 0o700);
        // Re-validating succeeds
        ensure_private_dir(&ok_dir).unwrap();

        // 2. Pre-existing 0777 dir is rejected (and NOT silently chmodded)
        let bad_dir = base.join("bad777");
        fs::create_dir(&bad_dir).unwrap();
        fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o777)).unwrap();
        let err = ensure_private_dir(&bad_dir).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::symlink_metadata(&bad_dir).unwrap().mode() & 0o777, 0o777);

        // 3. Symlink is rejected
        let link_dir = base.join("link");
        std::os::unix::fs::symlink(&ok_dir, &link_dir).unwrap();
        assert_eq!(
            ensure_private_dir(&link_dir).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );

        // 4. Token file 0600 passes; 0644 fails
        let tok = ok_dir.join("token");
        write_private_file_new(&tok, b"secret\n").unwrap();
        verify_private_file(&tok).unwrap();
        fs::set_permissions(&tok, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            verify_private_file(&tok).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );

        // 5. Exclusive flock rejects second holder
        let lock_path = ok_dir.join("daemon.lock");
        let guard = acquire_exclusive_lock(&lock_path).unwrap();
        assert_eq!(
            acquire_exclusive_lock(&lock_path).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        drop(guard);
        let _guard2 = acquire_exclusive_lock(&lock_path).unwrap();

        let _ = fs::remove_dir_all(&base);
    }
}
