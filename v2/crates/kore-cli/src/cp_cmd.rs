//! Rex-parity `kore cp` (`-r/--recursive`, `--progress`, `-s/--session`, `-b/--block`,
//! multiple sources, `HOSTLABEL:path` / `:path`, local↔block cwd resolution, remote globs,
//! atomic download staging, silent stdout on success).

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use clap::Args;
use serde_json::json;

use crate::client::{pct_encode, HttpStatusError, KoreClient};
use crate::exit::CliExitError;
use crate::hosts::HostsConfig;
use crate::v21_rpc::V21Client;

const READ_CHUNK_SIZE: usize = 65_536;
const UPLOAD_CHUNK_SIZE: usize = 262_144;

#[derive(Args, Debug, Clone)]
pub struct CpArgs {
    /// Copy directories and everything in them recursively
    #[arg(short = 'r', long = "recursive")]
    pub recursive: bool,
    /// Show transfer progress on stderr
    #[arg(long)]
    pub progress: bool,
    /// Use session SESSION when resolving block cwd
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Resolve relative remote paths against BLOCK's working directory
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// `SOURCE... DEST` (exactly one side must be remote, `:path` or `HOSTLABEL:path`)
    #[arg(required = true, num_args = 2..)]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteSpec {
    host_label: Option<String>,
    path: String,
}

fn parse_remote_spec(raw: &str, hosts: &HostsConfig) -> Option<RemoteSpec> {
    if let Some(rest) = raw.strip_prefix(':') {
        return Some(RemoteSpec {
            host_label: None,
            path: rest.to_string(),
        });
    }
    if let Some((prefix, rest)) = raw.split_once(':') {
        if !prefix.is_empty()
            && !prefix.contains('/')
            && !prefix.contains('\\')
            && hosts.find(prefix).is_some()
        {
            return Some(RemoteSpec {
                host_label: Some(prefix.to_string()),
                path: rest.to_string(),
            });
        }
    }
    None
}

fn has_glob_meta(path: &str) -> bool {
    path.contains('*') || path.contains('?') || path.contains('[')
}

/// Standard glob matcher supporting `*`, `?`, and `[abc]` / `[a-z]` / `[!a-z]`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_rec(&p, &t)
}

fn glob_match_rec(p: &[char], t: &[char]) -> bool {
    let mut pi = 0;
    let mut ti = 0;
    while pi < p.len() {
        match p[pi] {
            '*' => {
                while pi < p.len() && p[pi] == '*' {
                    pi += 1;
                }
                if pi == p.len() {
                    return true;
                }
                for k in ti..=t.len() {
                    if glob_match_rec(&p[pi..], &t[k..]) {
                        return true;
                    }
                }
                return false;
            }
            '?' => {
                if ti >= t.len() {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
            '[' => {
                if ti >= t.len() {
                    return false;
                }
                if let Some((matched, next_pi)) = match_char_class(p, pi, t[ti]) {
                    if !matched {
                        return false;
                    }
                    pi = next_pi;
                    ti += 1;
                } else {
                    // Unclosed '[' treated literally.
                    if t[ti] != '[' {
                        return false;
                    }
                    pi += 1;
                    ti += 1;
                }
            }
            ch => {
                if ti >= t.len() || t[ti] != ch {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
        }
    }
    ti == t.len()
}

fn match_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negate = p[i] == '!' || p[i] == '^';
    if negate {
        i += 1;
    }
    let mut found = false;
    let first = i;
    while i < p.len() {
        if p[i] == ']' && i > first {
            return Some((if negate { !found } else { found }, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let lo = p[i];
            let hi = p[i + 2];
            if lo <= ch && ch <= hi {
                found = true;
            }
            i += 3;
        } else {
            if p[i] == ch {
                found = true;
            }
            i += 1;
        }
    }
    None
}

async fn fs_roots(client: &KoreClient, node: Option<&str>) -> Result<Vec<(String, String)>> {
    let path = match client.effective_node(node) {
        Some(n) => format!("/api/v2/fs/roots?node_ip={}", pct_encode(n)),
        None => "/api/v2/fs/roots".to_string(),
    };
    let resp = client.api("GET", &path, None).await?;
    let mut out = Vec::new();
    if let Some(arr) = resp["roots"].as_array() {
        for r in arr {
            let lbl = r["label"].as_str().unwrap_or("").to_string();
            let p = r["path"].as_str().unwrap_or("").to_string();
            if !p.is_empty() {
                out.push((lbl, p));
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct RemoteEntry {
    name: String,
    kind: String,
}

async fn fs_list(
    client: &KoreClient,
    remote_dir: &str,
    node: Option<&str>,
) -> Result<Option<(String, Vec<RemoteEntry>)>> {
    let mut path = format!("/api/v2/fs/list?path={}&hidden=1", pct_encode(remote_dir));
    if let Some(n) = client.effective_node(node) {
        path.push_str("&node_ip=");
        path.push_str(&pct_encode(n));
    }
    match client.api("GET", &path, None).await {
        Ok(resp) => {
            let resolved = resp["path"].as_str().unwrap_or(remote_dir).to_string();
            let entries = resp["entries"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|e| RemoteEntry {
                            name: e["name"].as_str().unwrap_or("").to_string(),
                            kind: e["kind"].as_str().unwrap_or("file").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(Some((resolved, entries)))
        }
        Err(err) => {
            if let Some(he) = err.downcast_ref::<HttpStatusError>() {
                if he.status == 400 || he.status == 404 {
                    return Ok(None);
                }
            }
            Err(err)
        }
    }
}

async fn fs_mkdir(client: &KoreClient, remote_dir: &str, node: Option<&str>) -> Result<()> {
    let mut body = json!({ "path": remote_dir });
    if let Some(n) = client.effective_node(node) {
        body["node_ip"] = json!(n);
    }
    let _ = client.api("POST", "/api/v2/fs/mkdir", Some(&body)).await?;
    Ok(())
}

async fn resolve_remote_base_dir(
    v21: &V21Client,
    args: &CpArgs,
    node: Option<&str>,
) -> Result<(String, String)> {
    let roots = fs_roots(v21.raw_client(), node).await?;
    let remote_home = roots
        .iter()
        .find(|(lbl, _)| lbl == "~")
        .or_else(|| roots.first())
        .map(|(_, p)| p.clone())
        .ok_or_else(|| CliExitError::runtime("remote server returned no filesystem roots"))?;

    // Prefer explicit `-b/--block` (or inherited `KORE_BLOCK`) cwd for relative paths.
    let block_cwd = if args.block.is_some() || v21.target_context().block_id.is_some() {
        match v21
            .resolve_block(args.session.as_deref(), None, args.block.as_deref())
            .await
        {
            Ok(bt) => {
                if let Some(bid) = bt.block_id {
                    v21.raw_client()
                        .get_block(bid.as_str(), node)
                        .await
                        .ok()
                        .and_then(|v| {
                            v["block"]["cwd"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                        })
                } else {
                    None
                }
            }
            Err(e) if args.block.is_some() => return Err(e),
            Err(_) => None,
        }
    } else {
        None
    };

    let rel_base = block_cwd.unwrap_or_else(|| remote_home.clone());
    Ok((remote_home, rel_base))
}

fn resolve_remote_path(raw: &str, remote_home: &str, rel_base: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return rel_base.to_string();
    }
    if trimmed == "~" {
        return remote_home.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return join_remote(remote_home, rest);
    }
    if trimmed.starts_with('/') {
        return trimmed.to_string();
    }
    join_remote(rel_base, trimmed)
}

fn join_remote(base: &str, child: &str) -> String {
    let b = base.trim_end_matches('/');
    let c = child.trim_start_matches('/');
    if b.is_empty() {
        format!("/{c}")
    } else if c.is_empty() {
        b.to_string()
    } else {
        format!("{b}/{c}")
    }
}

fn remote_parent_and_name(path: &str) -> (&str, &str) {
    let clean = path.trim_end_matches('/');
    match clean.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some((dir, name)) => (dir, name),
        None => (".", clean),
    }
}

async fn upload_single_file(
    client: &KoreClient,
    local_path: &Path,
    remote_path: &str,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    let mut file = File::open(local_path).map_err(|e| {
        CliExitError::runtime(format!("stat {}: {e}", local_path.display()))
    })?;
    let mut buf = vec![0u8; UPLOAD_CHUNK_SIZE];
    let mut offset: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            if offset == 0 {
                client.fs_upload(remote_path, "", 0, false, node).await?;
            }
            break;
        }
        let b64 = B64.encode(&buf[..n]);
        client
            .fs_upload(remote_path, &b64, offset, offset > 0, node)
            .await?;
        offset += n as u64;
    }
    if progress {
        eprintln!(
            "uploaded {} -> {} ({offset} bytes)",
            local_path.display(),
            remote_path
        );
    }
    Ok(())
}

fn collect_local_dir_entries(root: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        dirs.push(dir.clone());
        let read_dir = fs::read_dir(&dir)
            .with_context(|| format!("read directory {}", dir.display()))?;
        for ent in read_dir {
            let ent = ent?;
            let p = ent.path();
            let meta = fs::symlink_metadata(&p)?;
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() || meta.file_type().is_symlink() {
                if p.is_file() {
                    files.push(p);
                }
            }
        }
    }
    dirs.sort();
    files.sort();
    Ok((dirs, files))
}

async fn upload_local_dir(
    client: &KoreClient,
    local_dir: &Path,
    remote_dir: &str,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    let (dirs, files) = collect_local_dir_entries(local_dir)?;
    for d in &dirs {
        let rel = d.strip_prefix(local_dir).unwrap_or(Path::new(""));
        let target_dir = if rel.as_os_str().is_empty() {
            remote_dir.to_string()
        } else {
            join_remote(remote_dir, &rel.to_string_lossy())
        };
        fs_mkdir(client, &target_dir, node).await?;
    }
    for f in &files {
        let rel = f.strip_prefix(local_dir).unwrap_or(Path::new(""));
        let target_file = join_remote(remote_dir, &rel.to_string_lossy());
        upload_single_file(client, f, &target_file, node, progress).await?;
    }
    Ok(())
}

async fn download_single_file(
    client: &KoreClient,
    remote_path: &str,
    local_dst: &Path,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    let parent = local_dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("create parent dir {}", parent.display()))?;

    // Atomic staging: write to sibling temp file and rename on completion.
    let tmp_name = format!(
        ".kore-cp-{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    let mut file = File::create(&tmp_path)
        .with_context(|| format!("create staging file {}", tmp_path.display()))?;

    let mut offset: u64 = 0;
    let res: Result<()> = async {
        loop {
            let resp = match client.fs_readb(remote_path, offset, READ_CHUNK_SIZE, node).await {
                Ok(v) => v,
                Err(err) => {
                    if let Some(he) = err.downcast_ref::<HttpStatusError>() {
                        if he.status == 400 || he.status == 404 {
                            return Err(CliExitError::runtime(format!(
                                "not found: stat {remote_path}: no such file or directory"
                            ))
                            .into());
                        }
                    }
                    return Err(err);
                }
            };
            let b64 = resp["data"].as_str().unwrap_or("");
            let chunk = B64
                .decode(b64)
                .context("decode base64 chunk from fs/readb")?;
            if !chunk.is_empty() {
                file.write_all(&chunk)?;
                offset += chunk.len() as u64;
            }
            if resp["eof"].as_bool().unwrap_or(false) || chunk.is_empty() {
                break;
            }
        }
        file.flush()?;
        Ok(())
    }
    .await;

    if let Err(e) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp_path, local_dst) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e).with_context(|| {
            format!(
                "move staged file {} -> {}",
                tmp_path.display(),
                local_dst.display()
            )
        });
    }
    if progress {
        eprintln!(
            "downloaded {remote_path} -> {} ({offset} bytes)",
            local_dst.display()
        );
    }
    Ok(())
}

async fn download_remote_dir(
    client: &KoreClient,
    remote_dir: &str,
    local_dir: &Path,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    fs::create_dir_all(local_dir)
        .with_context(|| format!("create local dir {}", local_dir.display()))?;
    let mut visited = std::collections::HashSet::new();
    let mut queue: Vec<(String, PathBuf)> = vec![(remote_dir.to_string(), local_dir.to_path_buf())];
    while let Some((rdir, ldir)) = queue.pop() {
        let Some((resolved_rdir, entries)) = fs_list(client, &rdir, node).await? else {
            return Err(CliExitError::runtime(format!(
                "not found: stat {rdir}: no such file or directory"
            ))
            .into());
        };
        if !visited.insert(resolved_rdir.clone()) {
            continue;
        }
        fs::create_dir_all(&ldir)?;
        for ent in entries {
            let child_local = kore_proto::fs_sec::safe_join_relative(&ldir, &ent.name)
                .map_err(|e| CliExitError::runtime(format!("unsafe remote entry {:?}: {e}", ent.name)))?;
            let child_remote = join_remote(&resolved_rdir, &ent.name);
            if ent.kind == "dir" {
                queue.push((child_remote, child_local));
            } else {
                download_single_file(client, &child_remote, &child_local, node, progress).await?;
            }
        }
    }
    Ok(())
}

pub async fn cmd_cp(
    v21: &V21Client,
    hosts: &HostsConfig,
    args: CpArgs,
) -> Result<()> {
    let (dst_raw, src_raws) = args
        .paths
        .split_last()
        .ok_or_else(|| CliExitError::usage("expected SOURCE... DEST"))?;

    let dst_remote = parse_remote_spec(dst_raw, hosts);
    let src_remotes: Vec<Option<RemoteSpec>> = src_raws
        .iter()
        .map(|s| parse_remote_spec(s, hosts))
        .collect();

    let any_src_remote = src_remotes.iter().any(Option::is_some);
    let all_src_remote = src_remotes.iter().all(Option::is_some);
    if any_src_remote && !all_src_remote {
        return Err(CliExitError::usage("cannot mix local and remote sources").into());
    }
    if all_src_remote == dst_remote.is_some() {
        return Err(CliExitError::usage(
            "exactly one side must be remote (e.g. `kore cp :remote/f local/f` or `kore cp local/f :remote/f`)",
        )
        .into());
    }

    // Reject conflicting host labels across multiple remote sources (e.g. `hostA:f1 hostB:f2`).
    let mut distinct_labels: Vec<String> = Vec::new();
    for spec in src_remotes.iter().flatten() {
        if let Some(ref lbl) = spec.host_label {
            if !distinct_labels.iter().any(|d| d.eq_ignore_ascii_case(lbl)) {
                distinct_labels.push(lbl.clone());
            }
        }
    }
    if distinct_labels.len() > 1 {
        return Err(CliExitError::usage(format!(
            "cannot copy from multiple hosts in one command ({})",
            distinct_labels.join(", ")
        ))
        .into());
    }

    // If a HOSTLABEL:path was used, build a client targeting that host alias while
    // preserving TLS fingerprint pinning and primary endpoint selection.
    let host_label_opt = dst_remote
        .as_ref()
        .and_then(|r| r.host_label.clone())
        .or_else(|| distinct_labels.first().cloned());
    let global_node = v21.raw_client().default_node.clone();
    let effective_client: KoreClient = if let Some(ref lbl) = host_label_opt {
        let entry = hosts
            .find(lbl)
            .ok_or_else(|| CliExitError::runtime(format!("no host has that label: {lbl:?}")))?;
        KoreClient::with_transport(
            entry.primary_endpoint(),
            entry.token.clone(),
            global_node
                .clone()
                .or_else(|| (!entry.node_ip.is_empty()).then(|| entry.node_ip.clone())),
            v21.raw_client().client_target.clone(),
            entry.tls_fingerprint.as_deref(),
            v21.raw_client().timeout,
            v21.raw_client().autostart,
        )?
    } else {
        v21.raw_client().clone()
    };
    let eff_v21 = if host_label_opt.is_some() {
        V21Client::new(effective_client.clone(), true)
    } else {
        v21.clone()
    };
    let node = global_node.as_deref();
    let (remote_home, rel_base) = resolve_remote_base_dir(&eff_v21, &args, node).await?;

    if let Some(dst_spec) = dst_remote {
        // Upload: local SOURCE... -> remote DEST
        // Validate every local source upfront (Rex: directory without -r -> exit 2, missing -> exit 1).
        for src in src_raws {
            let p = Path::new(src);
            let meta = fs::metadata(p).map_err(|_| {
                CliExitError::runtime(format!("stat {src}: no such file or directory"))
            })?;
            if meta.is_dir() && !args.recursive {
                return Err(CliExitError::usage(format!(
                    "{src}: is a directory; copying one needs recursion"
                ))
                .into());
            }
        }

        let dst_trailing_slash = dst_spec.path.ends_with('/') || dst_spec.path.is_empty();
        let resolved_dst = resolve_remote_path(&dst_spec.path, &remote_home, &rel_base);
        let dst_is_existing_dir = fs_list(&effective_client, &resolved_dst, node)
            .await?
            .is_some();
        let dst_as_dir = dst_is_existing_dir || dst_trailing_slash || src_raws.len() > 1;
        if src_raws.len() > 1 && !dst_is_existing_dir {
            fs_mkdir(&effective_client, &resolved_dst, node).await?;
        } else if dst_trailing_slash && !dst_is_existing_dir {
            fs_mkdir(&effective_client, &resolved_dst, node).await?;
        }

        for src in src_raws {
            let p = Path::new(src);
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| src.clone());
            let target_remote = if dst_as_dir {
                join_remote(&resolved_dst, &name)
            } else {
                resolved_dst.clone()
            };
            if p.is_dir() {
                upload_local_dir(&effective_client, p, &target_remote, node, args.progress).await?;
            } else {
                upload_single_file(&effective_client, p, &target_remote, node, args.progress)
                    .await?;
            }
        }
        return Ok(());
    }

    // Download: remote SOURCE... -> local DEST
    let mut expanded_sources: Vec<(String, bool)> = Vec::new(); // (remote_path, is_dir)
    for spec in src_remotes.into_iter().flatten() {
        let resolved = resolve_remote_path(&spec.path, &remote_home, &rel_base);
        if has_glob_meta(&resolved) {
            let (parent, pat) = remote_parent_and_name(&resolved);
            let Some((parent_resolved, entries)) =
                fs_list(&effective_client, parent, node).await?
            else {
                return Err(CliExitError::runtime(format!(
                    "not found: {resolved} matches nothing"
                ))
                .into());
            };
            let mut matched: Vec<(String, bool)> = Vec::new();
            for e in entries {
                if !glob_match(pat, &e.name) {
                    continue;
                }
                kore_proto::fs_sec::safe_join_relative(Path::new("."), &e.name)
                    .map_err(|err| CliExitError::runtime(format!("unsafe remote entry {:?}: {err}", e.name)))?;
                matched.push((join_remote(&parent_resolved, &e.name), e.kind == "dir"));
            }
            matched.sort_by(|a, b| a.0.cmp(&b.0));
            if matched.is_empty() {
                return Err(CliExitError::runtime(format!(
                    "not found: {resolved} matches nothing"
                ))
                .into());
            }
            expanded_sources.extend(matched);
        } else if fs_list(&effective_client, &resolved, node).await?.is_some() {
            if !args.recursive {
                return Err(CliExitError::usage(format!(
                    "{resolved}: is a directory; copying one needs recursion"
                ))
                .into());
            }
            expanded_sources.push((resolved, true));
        } else {
            expanded_sources.push((resolved, false));
        }
    }

    let local_dst = PathBuf::from(dst_raw);
    let dst_trailing_slash = dst_raw.ends_with('/');
    let dst_as_dir = local_dst.is_dir() || dst_trailing_slash || expanded_sources.len() > 1;
    if dst_as_dir && !local_dst.exists() {
        fs::create_dir_all(&local_dst)?;
    }

    for (remote_src, is_dir) in expanded_sources {
        let (_, base_name) = remote_parent_and_name(&remote_src);
        let target_local = if dst_as_dir {
            kore_proto::fs_sec::safe_join_relative(&local_dst, base_name)
                .map_err(|e| CliExitError::runtime(format!("unsafe remote filename {base_name:?}: {e}")))?
        } else {
            local_dst.clone()
        };
        if is_dir {
            if !args.recursive {
                return Err(CliExitError::usage(format!(
                    "{remote_src}: is a directory; copying one needs recursion"
                ))
                .into());
            }
            download_remote_dir(
                &effective_client,
                &remote_src,
                &target_local,
                node,
                args.progress,
            )
            .await?;
        } else {
            download_single_file(
                &effective_client,
                &remote_src,
                &target_local,
                node,
                args.progress,
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matcher_handles_stars_questions_and_classes() {
        assert!(glob_match("*.txt", "a.txt"));
        assert!(glob_match("*.txt", "hello.txt"));
        assert!(!glob_match("*.txt", "a.rs"));
        assert!(glob_match("file?.log", "file1.log"));
        assert!(!glob_match("file?.log", "file10.log"));
        assert!(glob_match("img_[0-9].png", "img_4.png"));
        assert!(!glob_match("img_[0-9].png", "img_a.png"));
        assert!(glob_match("[!0-9]*.md", "readme.md"));
        assert!(!glob_match("[!0-9]*.md", "1readme.md"));
    }

    #[test]
    fn remote_spec_only_matches_colon_prefix_or_known_host_label() {
        let mut cfg = HostsConfig::default();
        cfg.add(crate::hosts::HostEntry {
            alias: "devbox".into(),
            url: "http://127.0.0.1:8198".into(),
            token: String::new(),
            node_ip: String::new(),
            default: false,
            ..Default::default()
        })
        .unwrap();

        assert_eq!(
            parse_remote_spec(":foo/bar", &cfg),
            Some(RemoteSpec {
                host_label: None,
                path: "foo/bar".into()
            })
        );
        assert_eq!(
            parse_remote_spec("devbox:dir/file.txt", &cfg),
            Some(RemoteSpec {
                host_label: Some("devbox".into()),
                path: "dir/file.txt".into()
            })
        );
        // Unknown label before `:` is treated as a local filename (matching Rex).
        assert_eq!(parse_remote_spec("unknown:file.txt", &cfg), None);
    }
}
