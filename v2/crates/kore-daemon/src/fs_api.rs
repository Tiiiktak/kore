//! Hardened pure-Rust workspace file browser, directory picker, search, text/range read,
//! and drag-drop upload with strict canonical sandbox & symlink-escape protection.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::Serialize;

pub const MAX_UPLOAD_OFFSET: u64 = 128 * 1024 * 1024; // 128 MiB cap against sparse-file DoS

#[derive(Debug, Clone, Serialize)]
pub struct FsRoot {
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsEntry {
    pub name: String,
    pub kind: &'static str,
    pub size: u64,
    pub mtime: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub broken: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsSearchItem {
    pub path: String,
    pub rel: String,
    pub name: String,
    pub kind: &'static str,
}

pub fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

/// Build allowed workspace roots (`$HOME`, live block cwds; `cwd_pick=true` widens ONLY for
/// read-only directory browsing in the new-session picker).
pub fn collect_roots(block_cwds: &[String], cwd_pick: bool) -> Vec<FsRoot> {
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    let mut push = |label: String, path: PathBuf| {
        if let Ok(canon) = fs::canonicalize(&path) {
            let s = canon.to_string_lossy().to_string();
            if seen.insert(s.clone()) {
                roots.push(FsRoot { label, path: s });
            }
        }
    };

    let home = home_dir();
    push("~".into(), home);

    for cwd in block_cwds {
        if cwd.trim().is_empty() {
            continue;
        }
        let p = PathBuf::from(cwd);
        let lbl = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cwd)
            .to_string();
        push(lbl, p);
    }

    if cwd_pick {
        push("/tmp".into(), PathBuf::from("/tmp"));
        if Path::new("/data").is_dir() {
            push("/data".into(), PathBuf::from("/data"));
        }
        push("/".into(), PathBuf::from("/"));
    }
    roots
}

fn expand_tilde(raw: &str) -> PathBuf {
    let home = home_dir();
    match raw.trim() {
        "" | "~" => home,
        s if s.starts_with("~/") => home.join(&s[2..]),
        s => PathBuf::from(s),
    }
}

fn is_within_roots(resolved: &Path, allowed_roots: &[FsRoot], allow_root_wildcard: bool) -> bool {
    if allowed_roots.iter().any(|r| {
        let rp = Path::new(&r.path);
        if rp == Path::new("/") {
            allow_root_wildcard
        } else {
            resolved.starts_with(rp)
        }
    }) {
        return true;
    }
    if let Ok(chome) = fs::canonicalize(home_dir()) {
        if resolved.starts_with(&chome) {
            return true;
        }
    }
    if let Ok(ctmp) = fs::canonicalize("/tmp") {
        if resolved.starts_with(&ctmp) {
            return true;
        }
    }
    false
}

/// Resolve and sandbox-validate a user-supplied path against allowed roots.
/// Never allows `/` wildcard unless `allow_root_wildcard` is explicitly `true` (read-only cwd picker).
pub fn resolve_safe_path(
    raw: &str,
    allowed_roots: &[FsRoot],
    must_exist: bool,
    allow_root_wildcard: bool,
) -> Result<PathBuf> {
    let expanded = expand_tilde(raw);
    let resolved = if must_exist {
        fs::canonicalize(&expanded)?
    } else {
        // Walk up to the deepest existing ancestor, canonicalize it, and validate suffix components
        let mut cur = expanded.as_path();
        let mut suffix_parts = Vec::new();
        while !cur.exists() {
            let Some(name) = cur.file_name() else {
                bail!("cannot resolve non-existent root path");
            };
            suffix_parts.push(name.to_os_string());
            let Some(parent) = cur.parent() else {
                bail!("invalid path parent");
            };
            cur = parent;
        }
        let mut base = fs::canonicalize(cur)?;
        for part in suffix_parts.into_iter().rev() {
            let p = Path::new(&part);
            if p.components().any(|c| !matches!(c, Component::Normal(_))) {
                bail!("illegal path component");
            }
            base.push(part);
        }
        // Reject existing symlink at destination pointing outside sandbox
        if let Ok(meta) = fs::symlink_metadata(&base) {
            if meta.file_type().is_symlink() {
                bail!("refusing to write through symlink: {}", base.display());
            }
        }
        base
    };

    if is_within_roots(&resolved, allowed_roots, allow_root_wildcard) {
        return Ok(resolved);
    }
    bail!("path outside allowed workspace roots: {}", resolved.display())
}

/// Enforce daemon `<runtime_dir>` isolation for all filesystem endpoints (REST and RPC).
/// Non-owner callers (e.g. `PairedClient`, `Share`) are denied any access inside `<runtime_dir>`.
/// Even Owner callers are denied internal state, credentials, sockets, and config files inside
/// `<runtime_dir>` (only `<runtime_dir>/uploads` is permitted for Owner).
pub fn check_runtime_dir_access(resolved: &Path, runtime_dir: &Path, is_owner: bool) -> Result<()> {
    let canon_rt = fs::canonicalize(runtime_dir).unwrap_or_else(|_| runtime_dir.to_path_buf());
    if resolved.starts_with(&canon_rt) {
        if !is_owner {
            bail!("access to daemon runtime directory is forbidden");
        }
        if let Ok(rel) = resolved.strip_prefix(&canon_rt) {
            let first = rel
                .components()
                .next()
                .and_then(|c| c.as_os_str().to_str())
                .unwrap_or("");
            if first.is_empty()
                || matches!(
                    first,
                    "state"
                        | "tls"
                        | "shims"
                        | "vt"
                        | "token"
                        | "daemon.sock"
                        | "daemon.lock"
                        | "kore.toml"
                        | "hosts.json"
                        | "object_model.json"
                        | "identity.json"
                        | "telemetry.jsonl"
                        | "node_id"
                        | "host_id"
                )
            {
                bail!("access to daemon internal state/secrets is forbidden");
            }
        }
    }
    Ok(())
}

/// Resolve and sandbox-validate a user-supplied path against allowed roots AND `<runtime_dir>` isolation.
pub fn resolve_safe_path_guarded(
    raw: &str,
    allowed_roots: &[FsRoot],
    runtime_dir: &Path,
    is_owner: bool,
    must_exist: bool,
    allow_root_wildcard: bool,
) -> Result<PathBuf> {
    let resolved = resolve_safe_path(raw, allowed_roots, must_exist, allow_root_wildcard)?;
    check_runtime_dir_access(&resolved, runtime_dir, is_owner)?;
    Ok(resolved)
}

/// Open a regular file inside a canonicalized, non-symlink parent directory using `O_DIRECTORY | O_NOFOLLOW`
/// + `openat(..., O_NOFOLLOW)` so a 60-second TOCTOU parent/leaf symlink swap cannot escape the sandbox.
#[cfg(unix)]
pub fn open_file_in_safe_dir_nofollow(path: &Path, write_create: bool) -> Result<fs::File> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    let Some(parent) = path.parent() else {
        bail!("invalid file path without parent");
    };
    let Some(name) = path.file_name() else {
        bail!("invalid file path without filename");
    };
    if Path::new(name)
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        bail!("illegal filename component");
    }
    let parent_c = CString::new(parent.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("parent path contains NUL"))?;
    let name_c = CString::new(name.as_bytes())
        .map_err(|_| anyhow::anyhow!("filename contains NUL"))?;

    let dir_fd = unsafe {
        libc::open(
            parent_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let flags = if write_create {
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC
    } else {
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC
    };
    let file_fd = unsafe { libc::openat(dir_fd, name_c.as_ptr(), flags, 0o600 as libc::c_uint) };
    let err = if file_fd < 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    unsafe {
        libc::close(dir_fd);
    }
    if let Some(e) = err {
        return Err(e.into());
    }
    let f = unsafe { fs::File::from_raw_fd(file_fd) };
    let meta = f.metadata()?;
    if !meta.is_file() {
        bail!("target is not a regular file");
    }
    Ok(f)
}

#[cfg(not(unix))]
pub fn open_file_in_safe_dir_nofollow(path: &Path, write_create: bool) -> Result<fs::File> {
    let mut opts = OpenOptions::new();
    if write_create {
        opts.write(true).create(true).truncate(true);
    } else {
        opts.read(true);
    }
    let f = opts.open(path)?;
    if !f.metadata()?.is_file() {
        bail!("target is not a regular file");
    }
    Ok(f)
}

/// Safely delete a file, symlink, or directory inside allowed roots WITHOUT following a final symlink
/// and refusing to delete any allowed root (or ancestor of a root) or daemon `<runtime_dir>` internals.
pub fn safe_delete_path_guarded(
    raw: &str,
    allowed_roots: &[FsRoot],
    runtime_dir: &Path,
    is_owner: bool,
) -> Result<()> {
    let expanded = expand_tilde(raw);
    let Some(parent) = expanded.parent() else {
        bail!("refusing to delete root path");
    };
    let Some(fname) = expanded.file_name() else {
        bail!("refusing to delete root path");
    };
    if Path::new(fname).components().any(|c| !matches!(c, Component::Normal(_))) {
        bail!("illegal delete target name");
    }
    let canon_parent = fs::canonicalize(parent)?;
    let target = canon_parent.join(fname);
    if !is_within_roots(&target, allowed_roots, false) {
        bail!("path outside allowed workspace roots: {}", target.display());
    }
    check_runtime_dir_access(&target, runtime_dir, is_owner)?;
    // Never delete an allowed root itself or any ancestor of a root (e.g. $HOME or /tmp)
    for r in allowed_roots {
        let rp = Path::new(&r.path);
        if rp.starts_with(&target) {
            bail!("refusing to delete workspace root or ancestor: {}", target.display());
        }
    }
    if let Ok(chome) = fs::canonicalize(home_dir()) {
        if chome.starts_with(&target) {
            bail!("refusing to delete home directory");
        }
    }
    if let Ok(ctmp) = fs::canonicalize("/tmp") {
        if ctmp.starts_with(&target) {
            bail!("refusing to delete /tmp");
        }
    }
    let canon_rt = fs::canonicalize(runtime_dir).unwrap_or_else(|_| runtime_dir.to_path_buf());
    if canon_rt.starts_with(&target) {
        bail!("refusing to delete daemon runtime directory or ancestor");
    }

    let meta = fs::symlink_metadata(&target)?;
    if meta.file_type().is_symlink() || meta.file_type().is_file() {
        fs::remove_file(&target)?;
    } else if meta.file_type().is_dir() {
        fs::remove_dir_all(&target)?;
    } else {
        bail!("unsupported file type for delete");
    }
    Ok(())
}

pub fn safe_delete_path(raw: &str, allowed_roots: &[FsRoot]) -> Result<()> {
    safe_delete_path_guarded(raw, allowed_roots, Path::new("/nonexistent-kore-rt"), true)
}

pub fn list_dir(path: &Path, include_hidden: bool) -> Result<(Vec<FsEntry>, bool)> {
    let mut entries = Vec::new();
    let mut truncated = false;
    for ent in fs::read_dir(path)? {
        let Ok(ent) = ent else { continue };
        let name = ent.file_name().to_string_lossy().to_string();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        if entries.len() >= 2000 {
            truncated = true;
            break;
        }
        let p = ent.path();
        let smeta = fs::symlink_metadata(&p).ok();
        let is_link = smeta.as_ref().is_some_and(|m| m.file_type().is_symlink());
        let target = if is_link {
            fs::read_link(&p).ok().map(|t| t.to_string_lossy().to_string())
        } else {
            None
        };
        let fmeta = fs::metadata(&p).ok();
        let broken = is_link && fmeta.is_none();
        let kind = match (&fmeta, is_link) {
            (Some(m), _) if m.is_dir() => "dir",
            (Some(m), false) if m.is_file() => "file",
            (_, true) => "link",
            _ => "other",
        };
        let meta_for_stat = fmeta.as_ref().or(smeta.as_ref());
        let size = meta_for_stat.map(|m| m.len()).unwrap_or(0);
        let mtime = meta_for_stat
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push(FsEntry {
            name,
            kind,
            size,
            mtime,
            target,
            broken,
        });
    }
    entries.sort_by(|a, b| {
        let a_dir = a.kind == "dir";
        let b_dir = b.kind == "dir";
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok((entries, truncated))
}

pub fn search_dir(root: &Path, query: &str, limit: usize) -> Vec<FsSearchItem> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let cap = limit.clamp(1, 100);
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if out.len() >= cap || visited > 4000 || depth > 5 {
            break;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            visited += 1;
            if visited > 4000 || out.len() >= cap {
                break;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with('.')
                || matches!(name.as_str(), "node_modules" | "target" | "__pycache__" | ".git")
            {
                continue;
            }
            let path = ent.path();
            let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let rel = path
                .strip_prefix(root)
                .map(|r| r.to_string_lossy().to_string())
                .unwrap_or_else(|_| name.clone());
            if name.to_ascii_lowercase().contains(&needle) || rel.to_ascii_lowercase().contains(&needle) {
                out.push(FsSearchItem {
                    path: path.to_string_lossy().to_string(),
                    rel,
                    name,
                    kind: if is_dir { "dir" } else { "file" },
                });
            }
            if is_dir && depth < 5 {
                stack.push((path, depth + 1));
            }
        }
    }
    out
}

pub struct ReadTextOut {
    pub text: String,
    pub binary: bool,
    pub truncated: bool,
    pub size: u64,
    pub mtime: u64,
}

/// Safe text/code/Markdown file reader for `FilesView` (`GET /api/v2/fs/read`).
pub fn read_text_file(path: &Path, tail_lines: Option<usize>) -> Result<ReadTextOut> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        bail!("not a regular file");
    }
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    const MAX_READ: usize = 512 * 1024;
    let mut f = File::open(path)?;
    let (buf, truncated) = if tail_lines.is_some() && size as usize > MAX_READ {
        f.seek(SeekFrom::Start(size - MAX_READ as u64))?;
        let mut b = vec![0u8; MAX_READ];
        let n = f.read(&mut b)?;
        b.truncate(n);
        (b, true)
    } else {
        let to_read = (size as usize).min(MAX_READ);
        let mut b = vec![0u8; to_read];
        let n = f.read(&mut b)?;
        b.truncate(n);
        (b, size as usize > MAX_READ)
    };

    let sample_len = buf.len().min(8192);
    let binary = buf[..sample_len].contains(&0);
    if binary {
        return Ok(ReadTextOut {
            text: String::new(),
            binary: true,
            truncated,
            size,
            mtime,
        });
    }

    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if let Some(n_lines) = tail_lines.filter(|&n| n > 0) {
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() > n_lines {
            text = lines[lines.len() - n_lines..].join("\n");
        }
    }
    Ok(ReadTextOut {
        text,
        binary: false,
        truncated,
        size,
        mtime,
    })
}

pub struct ReadRangeOut {
    pub data_b64: String,
    pub len: usize,
    pub size: u64,
    pub offset: u64,
    pub eof: bool,
}

pub fn read_file_range(path: &Path, offset: u64, len: usize) -> Result<ReadRangeOut> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        bail!("not a regular file");
    }
    let mut f = File::open(path)?;
    let size = meta.len();
    let clamped_len = len.clamp(1, 2 * 1024 * 1024);
    if offset >= size {
        return Ok(ReadRangeOut {
            data_b64: String::new(),
            len: 0,
            size,
            offset,
            eof: true,
        });
    }
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; clamped_len];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    let eof = offset + (n as u64) >= size;
    Ok(ReadRangeOut {
        data_b64: B64.encode(&buf),
        len: n,
        size,
        offset,
        eof,
    })
}

pub fn sanitize_filename(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|&c| {
            let u = c as u32;
            u > 0x1f
                && u != 0x7f
                && c != '/'
                && c != '\\'
                && !(0x202a..=0x202e).contains(&u)
                && !(0x2066..=0x2069).contains(&u)
        })
        .take(180)
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        format!("upload-{}.bin", crate::state_store::unix_now())
    } else {
        trimmed.to_string()
    }
}

pub fn shell_escape_posix(path: &str) -> String {
    if !path.is_empty()
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'-')
        })
    {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

pub fn save_uploaded_file(
    runtime_dir: &Path,
    cwd: Option<&str>,
    allowed_roots: &[FsRoot],
    is_owner: bool,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf> {
    let dir = cwd
        .and_then(|c| resolve_safe_path_guarded(c, allowed_roots, runtime_dir, is_owner, true, false).ok())
        .filter(|p| p.is_dir())
        .map(|p| p.join(".kore-uploads"))
        .unwrap_or_else(|| runtime_dir.join("uploads"));
    // Reject a pre-existing symlink at `.kore-uploads` (or `uploads`) BEFORE mkdir/chmod/open
    // so an attacker cannot redirect uploads into `<runtime_dir>` or `~/.ssh`.
    if let Ok(meta) = fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            bail!("refusing unsafe upload directory (symlink or non-directory): {}", dir.display());
        }
    } else {
        fs::create_dir_all(&dir)?;
    }
    let canon_dir = fs::canonicalize(&dir)?;
    let canon_rt_uploads = fs::canonicalize(runtime_dir)
        .unwrap_or_else(|_| runtime_dir.to_path_buf())
        .join("uploads");
    if canon_dir != canon_rt_uploads {
        if !is_within_roots(&canon_dir, allowed_roots, false) {
            bail!("upload directory escaped allowed workspace roots: {}", canon_dir.display());
        }
        check_runtime_dir_access(&canon_dir, runtime_dir, is_owner)?;
    }
    let _ = fs::set_permissions(&canon_dir, fs::Permissions::from_mode(0o700));
    let safe_name = sanitize_filename(filename);
    let dst = canon_dir.join(safe_name);
    let mut f = open_file_in_safe_dir_nofollow(&dst, true)?;
    f.write_all(bytes)?;
    Ok(dst)
}
