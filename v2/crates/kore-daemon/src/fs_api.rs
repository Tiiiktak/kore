//! Pure-Rust workspace file browser, directory picker, search, chunked read, and drag-drop upload.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct FsRoot {
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsEntry {
    pub name: String,
    pub kind: &'static str,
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

/// Build allowed root directories (`$HOME`, live block cwds, plus `/` when picking cwd).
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
    push("~".into(), home.clone());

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

/// Resolve and sandbox-validate a user-supplied path against allowed roots.
pub fn resolve_safe_path(raw: &str, allowed_roots: &[FsRoot], must_exist: bool) -> Result<PathBuf> {
    let home = home_dir();
    let expanded = match raw.trim() {
        "" | "~" => home.clone(),
        s if s.starts_with("~/") => home.join(&s[2..]),
        s => PathBuf::from(s),
    };
    let resolved = if must_exist {
        fs::canonicalize(&expanded)?
    } else if let Some(parent) = expanded.parent() {
        let cp = fs::canonicalize(parent)?;
        match expanded.file_name() {
            Some(fname) => cp.join(fname),
            None => cp,
        }
    } else {
        expanded
    };

    if allowed_roots.iter().any(|r| {
        let rp = Path::new(&r.path);
        rp == Path::new("/") || resolved.starts_with(rp)
    }) {
        return Ok(resolved);
    }
    // Always allow /tmp and $HOME even if caller passed an empty block list
    if resolved.starts_with(&home) || resolved.starts_with("/tmp") {
        return Ok(resolved);
    }
    bail!("path outside allowed workspace roots: {}", resolved.display())
}

pub fn list_dir(path: &Path, include_hidden: bool) -> Result<Vec<FsEntry>> {
    let mut entries = Vec::new();
    for ent in fs::read_dir(path)? {
        let Ok(ent) = ent else { continue };
        let name = ent.file_name().to_string_lossy().to_string();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        let kind = match ent.file_type() {
            Ok(ft) if ft.is_dir() => "dir",
            Ok(ft) if ft.is_file() => "file",
            Ok(ft) if ft.is_symlink() => {
                if ent.path().is_dir() {
                    "dir"
                } else {
                    "link"
                }
            }
            _ => "other",
        };
        entries.push(FsEntry { name, kind });
    }
    entries.sort_by(|a, b| {
        let a_dir = a.kind == "dir";
        let b_dir = b.kind == "dir";
        b_dir.cmp(&a_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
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
            if name.starts_with('.') || matches!(name.as_str(), "node_modules" | "target" | "__pycache__" | ".git") {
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

pub struct ReadRangeOut {
    pub data_b64: String,
    pub len: usize,
    pub size: u64,
    pub offset: u64,
    pub eof: bool,
}

pub fn read_file_range(path: &Path, offset: u64, len: usize) -> Result<ReadRangeOut> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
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
            u > 0x1f && u != 0x7f && c != '/' && c != '\\' && !(0x202a..=0x202e).contains(&u)
        })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        format!("upload-{}.bin", crate::state_store::unix_now())
    } else {
        trimmed.to_string()
    }
}

pub fn shell_escape_posix(path: &str) -> String {
    if !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'-'))
    {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

pub fn save_uploaded_file(cwd: Option<&str>, filename: &str, bytes: &[u8]) -> Result<PathBuf> {
    let dir = cwd
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .map(|p| p.join(".kore-uploads"))
        .unwrap_or_else(|| PathBuf::from("/tmp/kore-uploads"));
    fs::create_dir_all(&dir)?;
    let safe_name = sanitize_filename(filename);
    let dst = dir.join(safe_name);
    let mut f = File::create(&dst)?;
    f.write_all(bytes)?;
    Ok(dst)
}
