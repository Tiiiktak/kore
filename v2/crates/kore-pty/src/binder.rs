//! Zero-subprocess native process inspection (`/proc` on Linux, `libproc` + `sysctl`
//! on macOS) for coding-agent detection, live foreground process probing, transcript FDs,
//! and CWD resolution (runs outside global locks).

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime};

use kore_proto::model::{AgentActivity, AgentBinding};

#[derive(Debug, Clone, Default)]
pub struct LiveProcProbe {
    pub cwd: Option<String>,
    pub fg_process: String,
    pub fg_pid: Option<u32>,
    pub fg_pgid: u32,
    pub agent: Option<AgentBinding>,
}

/// Inspect shell PID + live kernel `tpgid` foreground group + descendant tree via `/proc`.
pub fn probe_live_process(
    pid: u32,
    fallback_fg_pgid: u32,
    is_busy: bool,
    cached_transcript: Option<(&str, &str)>,
) -> LiveProcProbe {
    if pid <= 1 {
        return LiveProcProbe::default();
    }

    // Read live kernel `tpgid` from `/proc/{pid}/stat` on Linux, or use `fallback_fg_pgid`
    // (from `kore-pty-shim`'s live `tcgetpgrp`) on macOS.
    let live_tpgid = read_proc_tpgid(pid).unwrap_or(fallback_fg_pgid);
    let root_pid = if live_tpgid > 1 && pid_exists(live_tpgid) {
        live_tpgid
    } else {
        pid
    };

    // Collect candidate PIDs ordered from shallowest (shell pid) to deepest live
    // foreground descendant so `.rev()` always prefers the live foreground process
    // and its deepest non-shell child over the parent process.
    let mut candidates = Vec::with_capacity(24);
    candidates.push(pid);
    if pid != root_pid {
        collect_descendants(pid, 4, &mut candidates);
        if let Some(pos) = candidates.iter().position(|&p| p == root_pid) {
            candidates.remove(pos);
        }
        candidates.push(root_pid);
    }
    collect_descendants(root_pid, 6, &mut candidates);

    let mut fg_pid = root_pid;
    let mut fg_comm = read_proc_comm(root_pid);
    let mut best_cwd = read_proc_cwd(root_pid).or_else(|| read_proc_cwd(pid));
    let mut detected_agent: Option<AgentBinding> = None;

    for &cpid in &candidates {
        let comm = read_proc_comm(cpid);
        if comm.is_empty() {
            continue;
        }
        let cmdline = read_proc_cmdline(cpid);
        if let Some(prov) = detect_provider(&comm, &cmdline) {
            fg_pid = cpid;
            fg_comm = comm.clone();
            if let Some(c) = read_proc_cwd(cpid) {
                best_cwd = Some(c);
            }
            let mut session_id = extract_resume_id(&cmdline);
            let mut transcript_path = String::new();
            let mut agy_home = String::new();
            let mut confidence = if !session_id.is_empty() { "cmdline" } else { "proc" };

            if let Some(fd_hit) = find_open_transcript_fd(cpid) {
                transcript_path = fd_hit.transcript_path;
                if !fd_hit.agy_home.is_empty() {
                    agy_home = fd_hit.agy_home;
                }
                if session_id.is_empty() && !fd_hit.session_id.is_empty() {
                    session_id = fd_hit.session_id;
                }
                confidence = "fd";
            }
            if prov == "agy" && !session_id.is_empty() {
                if agy_home.is_empty() {
                    agy_home = infer_agy_home_for_pid(cpid);
                }
                if transcript_path.is_empty() && !agy_home.is_empty() {
                    transcript_path = resolve_agy_transcript_path(&agy_home, &session_id);
                }
            }
            let (native_title, resolved_prompt) = resolve_agent_title_and_prompt(
                prov,
                cpid,
                &session_id,
                &transcript_path,
                &agy_home,
                cached_transcript,
            );
            detected_agent = Some(AgentBinding {
                provider: prov.to_string(),
                session_id,
                transcript_path,
                title: native_title,
                first_prompt: resolved_prompt,
                activity: if is_busy {
                    AgentActivity::Working
                } else {
                    AgentActivity::Idle
                },
                fg_process: comm,
                fg_pid: Some(cpid),
                binding_confidence: confidence.to_string(),
            });
            break;
        }
    }

    // If no agent detected, prefer deepest non-shell foreground child in live tpgid
    if detected_agent.is_none() {
        for &cpid in candidates.iter().rev() {
            let comm = read_proc_comm(cpid);
            if !comm.is_empty() && !matches!(comm.as_str(), "bash" | "zsh" | "sh" | "fish" | "dash") {
                fg_pid = cpid;
                fg_comm = comm;
                if let Some(c) = read_proc_cwd(cpid) {
                    best_cwd = Some(c);
                }
                break;
            }
        }
    }

    LiveProcProbe {
        cwd: best_cwd,
        fg_process: fg_comm,
        fg_pid: Some(fg_pid),
        fg_pgid: live_tpgid,
        agent: detected_agent,
    }
}

/// Backward-compatible helper retained for startup recovery.
pub fn probe_agent_binding(pid: u32, fg_pgid: u32) -> (Option<String>, Option<AgentBinding>) {
    let p = probe_live_process(pid, fg_pgid, false, None);
    (p.cwd, p.agent)
}

fn pid_exists(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_bsdinfo(pid).is_some()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// Read live kernel `tpgid` (field 8 after comm `)`) from `/proc/{pid}/stat` on Linux.
fn read_proc_tpgid(pid: u32) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_comm = stat.rsplit_once(')')?.1;
        // Fields after ')': 0:state, 1:ppid, 2:pgrp, 3:session, 4:tty_nr, 5:tpgid
        let tpgid_str = after_comm.split_whitespace().nth(5)?;
        let val: i32 = tpgid_str.parse().ok()?;
        if val > 1 { Some(val as u32) } else { None }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

fn collect_descendants(pid: u32, depth: usize, out: &mut Vec<u32>) {
    if depth == 0 || out.len() >= 64 {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let ch_path = format!("/proc/{pid}/task/{pid}/children");
        let txt = fs::read_to_string(&ch_path).or_else(|_| {
            // Fallback: scan first few tids if main tid file unavailable
            let mut combined = String::new();
            if let Ok(entries) = fs::read_dir(format!("/proc/{pid}/task")) {
                for ent in entries.flatten().take(8) {
                    if let Ok(t) = fs::read_to_string(ent.path().join("children")) {
                        combined.push(' ');
                        combined.push_str(&t);
                    }
                }
            }
            Ok::<String, std::io::Error>(combined)
        });
        if let Ok(txt) = txt {
            for tok in txt.split_whitespace() {
                if out.len() >= 64 {
                    break;
                }
                if let Ok(child) = tok.parse::<u32>() {
                    if child > 1 && !out.contains(&child) {
                        out.push(child);
                        collect_descendants(child, depth - 1, out);
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for child in crate::macos_proc::list_child_pids(pid) {
            if out.len() >= 64 {
                break;
            }
            if child > 1 && !out.contains(&child) {
                out.push(child);
                collect_descendants(child, depth - 1, out);
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (pid, depth, out);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct OpenTranscriptHit {
    transcript_path: String,
    session_id: String,
    agy_home: String,
}

fn is_safe_sid(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 96
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn resolve_agy_transcript_path(agy_home: &str, sid: &str) -> String {
    if agy_home.is_empty() || !is_safe_sid(sid) {
        return String::new();
    }
    let logs = Path::new(agy_home)
        .join("brain")
        .join(sid)
        .join(".system_generated")
        .join("logs");
    for fname in ["transcript.jsonl", "transcript_full.jsonl"] {
        let p = logs.join(fname);
        if p.is_file() {
            return p.to_string_lossy().into_owned();
        }
    }
    String::new()
}

/// Parse an open file path from `/proc/{pid}/fd` into `(transcript_path, session_id, agy_home)`.
fn parse_agent_fd_target(s: &str) -> Option<OpenTranscriptHit> {
    // 1. Antigravity CLI (AGY):
    //    - .../.gemini/antigravity-cli/presence/<uuid>.lock
    //    - .../.gemini/antigravity-cli/conversations/<uuid>.db(|-wal|-shm)
    //    - .../.gemini/antigravity-cli/brain/<uuid>/.system_generated/logs/transcript*.jsonl
    if let Some(idx) = s.find("/antigravity-cli/") {
        let agy_home = &s[..idx + "/antigravity-cli".len()];
        let rest = &s[idx + "/antigravity-cli/".len()..];
        if let Some(after) = rest.strip_prefix("presence/") {
            if let Some(sid) = after.strip_suffix(".lock") {
                if !sid.contains('/') && is_safe_sid(sid) {
                    return Some(OpenTranscriptHit {
                        transcript_path: resolve_agy_transcript_path(agy_home, sid),
                        session_id: sid.to_string(),
                        agy_home: agy_home.to_string(),
                    });
                }
            }
        }
        if let Some(after) = rest.strip_prefix("conversations/") {
            let sid = after
                .strip_suffix(".db-wal")
                .or_else(|| after.strip_suffix(".db-shm"))
                .or_else(|| after.strip_suffix(".db"));
            if let Some(sid) = sid {
                if !sid.contains('/') && is_safe_sid(sid) {
                    return Some(OpenTranscriptHit {
                        transcript_path: resolve_agy_transcript_path(agy_home, sid),
                        session_id: sid.to_string(),
                        agy_home: agy_home.to_string(),
                    });
                }
            }
        }
        if let Some(after) = rest.strip_prefix("brain/") {
            if let Some((sid, _)) = after.split_once('/') {
                if is_safe_sid(sid) && s.ends_with(".jsonl") {
                    return Some(OpenTranscriptHit {
                        transcript_path: s.to_string(),
                        session_id: sid.to_string(),
                        agy_home: agy_home.to_string(),
                    });
                }
            }
        }
    }

    // 2. Claude Code / Codex / DUCX / Gemini JSONL transcript FDs
    if s.ends_with(".jsonl")
        && (s.contains("/.claude/")
            || s.contains("/.codex/")
            || s.contains("/.ducx/")
            || s.contains("/.gemini/"))
    {
        let stem = Path::new(s)
            .file_stem()
            .and_then(|x| x.to_str())
            .unwrap_or("");
        // Codex rollout filenames look like `rollout-2026-12-20T10-00-00-<uuid>.jsonl`
        let sid = if let Some(rest) = stem.strip_prefix("rollout-") {
            rest.rsplit_once('T')
                .and_then(|(_, after_t)| after_t.get(9..))
                .filter(|x| is_safe_sid(x))
                .unwrap_or(stem)
        } else {
            stem
        };
        return Some(OpenTranscriptHit {
            transcript_path: s.to_string(),
            session_id: sid.to_string(),
            agy_home: String::new(),
        });
    }
    None
}

fn find_open_transcript_fd(pid: u32) -> Option<OpenTranscriptHit> {
    let fd_dir = format!("/proc/{pid}/fd");
    let entries = fs::read_dir(&fd_dir).ok()?;
    let mut fallback: Option<OpenTranscriptHit> = None;
    for ent in entries.flatten().take(512) {
        if let Ok(target) = fs::read_link(ent.path()) {
            let s = target.to_string_lossy();
            if let Some(hit) = parse_agent_fd_target(&s) {
                // Prefer hits that resolved an actual transcript file or presence lock
                if !hit.transcript_path.is_empty() {
                    return Some(hit);
                }
                if fallback.is_none() {
                    fallback = Some(hit);
                }
            }
        }
    }
    fallback
}

fn read_proc_env_var(pid: u32, key: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let bytes = fs::read(format!("/proc/{pid}/environ")).ok()?;
        let prefix = format!("{key}=");
        for part in bytes.split(|&b| b == 0) {
            if let Ok(s) = std::str::from_utf8(part) {
                if let Some(val) = s.strip_prefix(&prefix) {
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, key);
        None
    }
}

fn infer_home_for_pid(pid: u32) -> String {
    read_proc_env_var(pid, "HOME")
        .or_else(|| std::env::var("HOME").ok())
        .unwrap_or_default()
}

fn infer_agy_home_for_pid(pid: u32) -> String {
    let home = infer_home_for_pid(pid);
    if home.is_empty() {
        return String::new();
    }
    let cand = PathBuf::from(&home).join(".gemini").join("antigravity-cli");
    if cand.is_dir() {
        cand.to_string_lossy().into_owned()
    } else {
        String::new()
    }
}

struct AgySummaryCacheEntry {
    db_mtime: Option<SystemTime>,
    wal_mtime: Option<SystemTime>,
    checked_at: Instant,
    rows: HashMap<String, (String, String)>, // cid -> (title, preview)
}

static AGY_SUMMARY_CACHE: OnceLock<Mutex<HashMap<String, AgySummaryCacheEntry>>> = OnceLock::new();

fn file_mtime(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).ok()?.modified().ok()
}

/// O(1) mtime-cached lookup of `(title, preview)` from AGY's `conversation_summaries.db`.
/// Refreshes at most once per 3s when DB/WAL mtime actually changes.
fn lookup_agy_summary(agy_home: &str, cid: &str) -> Option<(String, String)> {
    if agy_home.is_empty() || !is_safe_sid(cid) {
        return None;
    }
    let db_path = PathBuf::from(agy_home).join("conversation_summaries.db");
    if !db_path.is_file() {
        return None;
    }
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let db_key = db_path.to_string_lossy().into_owned();
    let cur_db_mtime = file_mtime(&db_path);
    let cur_wal_mtime = file_mtime(&wal_path);
    let cache = AGY_SUMMARY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ent) = guard.get(&db_key) {
            let unchanged = ent.db_mtime == cur_db_mtime && ent.wal_mtime == cur_wal_mtime;
            let recent = ent.checked_at.elapsed().as_secs() < 3;
            if unchanged || recent {
                return ent.rows.get(cid).cloned();
            }
        }
    }

    // Refresh outside the cache lock using read-only SQLite URI (never touches WAL locks).
    let rows = load_agy_summary_table(&db_path).unwrap_or_default();
    let hit = rows.get(cid).cloned();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(
        db_key,
        AgySummaryCacheEntry {
            db_mtime: cur_db_mtime,
            wal_mtime: cur_wal_mtime,
            checked_at: Instant::now(),
            rows,
        },
    );
    hit
}

fn load_agy_summary_table(db_path: &Path) -> Option<HashMap<String, (String, String)>> {
    let py = r#"
import json, sqlite3, sys
uri = f"file:{sys.argv[1]}?mode=ro&immutable=0"
conn = sqlite3.connect(uri, uri=True, timeout=0.5)
try:
    out = {}
    for cid, title, preview in conn.execute("SELECT conversation_id, title, preview FROM conversation_summaries WHERE title != '' OR preview != ''"):
        if cid:
            out[str(cid)] = [str(title or ""), str(preview or "")]
    sys.stdout.write(json.dumps(out, ensure_ascii=False))
finally:
    conn.close()
"#;
    let out = Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(py)
        .arg(db_path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw: HashMap<String, Vec<String>> = serde_json::from_slice(&out.stdout).ok()?;
    let mut map = HashMap::with_capacity(raw.len());
    for (k, v) in raw {
        let title = v.first().map(|s| clean_title_text(s, 96)).unwrap_or_default();
        let preview = v.get(1).map(|s| clean_title_text(s, 96)).unwrap_or_default();
        if !title.is_empty() || !preview.is_empty() {
            map.insert(k, (title, preview));
        }
    }
    Some(map)
}

fn lookup_codex_session_title(pid: u32, sid: &str) -> Option<String> {
    if !is_safe_sid(sid) {
        return None;
    }
    let home = infer_home_for_pid(pid);
    if home.is_empty() {
        return None;
    }
    for rel in [".codex/session_index.jsonl", ".ducx/session_index.jsonl"] {
        let p = PathBuf::from(&home).join(rel);
        let Ok(file) = fs::File::open(&p) else {
            continue;
        };
        let mut last_match: Option<String> = None;
        for line in BufReader::new(file.take(512 * 1024)).lines().flatten() {
            if !line.contains(sid) {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if v.get("id").and_then(|x| x.as_str()) == Some(sid) {
                    if let Some(t) = v
                        .get("thread_name")
                        .or_else(|| v.get("title"))
                        .and_then(|x| x.as_str())
                    {
                        let cleaned = clean_title_text(t, 96);
                        if !cleaned.is_empty() {
                            last_match = Some(cleaned);
                        }
                    }
                }
            }
        }
        if last_match.is_some() {
            return last_match;
        }
    }
    None
}

fn clean_title_text(raw: &str, max_chars: usize) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("<USER_REQUEST>") {
        s = rest.trim();
        if let Some((before, _)) = s.split_once("</USER_REQUEST>") {
            s = before.trim();
        }
    }
    let cleaned: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.len() < 2
        || cleaned.starts_with("<system")
        || cleaned.starts_with("<command")
        || cleaned.starts_with("<CONTEXT_SUMMARY>")
    {
        return String::new();
    }
    let mut trunc: String = cleaned.chars().take(max_chars).collect();
    if cleaned.chars().count() > max_chars {
        trunc.push('…');
    }
    trunc
}

fn resolve_agent_title_and_prompt(
    provider: &str,
    cpid: u32,
    session_id: &str,
    transcript_path: &str,
    agy_home: &str,
    cached_transcript: Option<(&str, &str)>,
) -> (String, String) {
    let mut native_title = String::new();
    let mut summary_preview = String::new();

    if provider == "agy" && !session_id.is_empty() {
        let home = if agy_home.is_empty() {
            infer_agy_home_for_pid(cpid)
        } else {
            agy_home.to_string()
        };
        if let Some((t, prev)) = lookup_agy_summary(&home, session_id) {
            native_title = t;
            summary_preview = prev;
        }
    } else if provider == "codex" && !session_id.is_empty() {
        if let Some(t) = lookup_codex_session_title(cpid, session_id) {
            native_title = t;
        }
    }

    let (jsonl_title, jsonl_prompt) = if !transcript_path.is_empty() {
        let can_reuse = cached_transcript
            .is_some_and(|(c_path, c_prompt)| c_path == transcript_path && !c_prompt.is_empty())
            && (provider != "claude" || !native_title.is_empty());
        if can_reuse {
            (
                String::new(),
                cached_transcript.map(|(_, fp)| fp.to_string()).unwrap_or_default(),
            )
        } else {
            read_title_and_first_prompt_from_jsonl(transcript_path)
        }
    } else {
        (String::new(), String::new())
    };

    if native_title.is_empty() && !jsonl_title.is_empty() {
        native_title = jsonl_title;
    }
    let first_prompt = if !jsonl_prompt.is_empty() {
        jsonl_prompt
    } else {
        summary_preview
    };
    (native_title, first_prompt)
}

fn read_title_and_first_prompt_from_jsonl(path: &str) -> (String, String) {
    let Ok(mut file) = fs::File::open(path) else {
        return (String::new(), String::new());
    };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut native_title = String::new();
    let mut first_prompt = String::new();

    // Scan head (up to 256 KiB / 80 lines) for first user prompt and any early title record.
    let mut head_buf = vec![0u8; (file_len.min(256 * 1024)) as usize];
    if file.read_exact(&mut head_buf).is_ok() {
        for line in head_buf.split(|&b| b == b'\n').take(80) {
            if line.is_empty() || line.len() > 65_536 {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            extract_jsonl_title_and_prompt_record(&v, &mut native_title, &mut first_prompt);
        }
    }

    // For long Claude/structured sessions, also check the last 16 KiB so the latest custom-title/ai-title wins.
    if file_len > 256 * 1024 {
        let tail_start = file_len.saturating_sub(16 * 1024);
        if file.seek(SeekFrom::Start(tail_start)).is_ok() {
            let mut tail_buf = Vec::new();
            if file.take(16 * 1024).read_to_end(&mut tail_buf).is_ok() {
                let mut lines = tail_buf.split(|&b| b == b'\n');
                let _ = lines.next();
                for line in lines.rev() {
                    if line.is_empty() || line.len() > 65_536 {
                        continue;
                    }
                    let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
                        continue;
                    };
                    let mut dummy_fp = String::new();
                    let mut tail_title = String::new();
                    extract_jsonl_title_and_prompt_record(&v, &mut tail_title, &mut dummy_fp);
                    if !tail_title.is_empty() {
                        native_title = tail_title;
                        break;
                    }
                }
            }
        }
    }

    (native_title, first_prompt)
}

fn extract_jsonl_title_and_prompt_record(
    v: &serde_json::Value,
    native_title: &mut String,
    first_prompt: &mut String,
) {
    let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    if matches!(rtype, "custom-title" | "ai-title" | "session_info" | "title") {
        if let Some(t) = v
            .get("customTitle")
            .or_else(|| v.get("title"))
            .and_then(|x| x.as_str())
        {
            let cleaned = clean_title_text(t, 96);
            if !cleaned.is_empty() {
                *native_title = cleaned;
            }
        }
        return;
    }

    if !first_prompt.is_empty() {
        return;
    }
    if v.get("isMeta").and_then(|x| x.as_bool()) == Some(true)
        || v.get("isSidechain").and_then(|x| x.as_bool()) == Some(true)
    {
        return;
    }

    let role = v
        .get("role")
        .or_else(|| v.get("type"))
        .or_else(|| v.pointer("/message/role"))
        .or_else(|| v.pointer("/payload/role"))
        .or_else(|| v.pointer("/payload/type"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if !matches!(
        role,
        "user" | "human" | "user_message" | "USER_INPUT" | "user_input"
    ) {
        return;
    }
    let Some(raw_text) = v
        .pointer("/message/content")
        .or_else(|| v.pointer("/payload/content"))
        .or_else(|| v.pointer("/payload/message"))
        .or_else(|| v.get("content"))
        .or_else(|| v.get("text"))
        .and_then(extract_text_value)
    else {
        return;
    };
    let cleaned = clean_title_text(&raw_text, 96);
    if !cleaned.is_empty() {
        *first_prompt = cleaned;
    }
}

fn extract_text_value(val: &serde_json::Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(s) = item
                .get("text")
                .or_else(|| item.get("input_text"))
                .and_then(|t| t.as_str())
            {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn read_proc_cwd(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .and_then(|p| p.to_str().map(|s| s.to_string()))
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_cwd(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

fn read_proc_comm(pid: u32) -> String {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_comm(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        String::new()
    }
}

fn read_proc_cmdline(pid: u32) -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let Ok(bytes) = fs::read(format!("/proc/{pid}/cmdline")) else {
            return Vec::new();
        };
        bytes
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_procargs2(pid)
            .map(|(argv, _)| argv)
            .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        Vec::new()
    }
}

fn read_proc_exe(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .and_then(|p| p.to_str().map(ToString::to_string))
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_pidpath(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Strictly match executable (`comm`, `argv[0]`, and `argv[1]` only when `argv[0]` is a runtime/interpreter)
/// to avoid false-positives on commands like `vim claude-code.md` or `grep /.ducx/`.
fn detect_provider(comm: &str, argv: &[String]) -> Option<&'static str> {
    let base = Path::new(comm)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(comm)
        .to_ascii_lowercase();

    let argv0 = argv.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    let argv0_base = Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&argv0);
    let is_runtime = matches!(
        argv0_base,
        "node" | "nodejs" | "bun" | "deno" | "npx" | "tsx" | "python" | "python3" | "env"
    );
    let target = if is_runtime {
        argv.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default()
    } else {
        argv0.clone()
    };

    if base == "claude" || target.contains("claude-code") || target.contains("@anthropic-ai/claude") || target.ends_with("/claude") {
        return Some("claude");
    }
    if base.starts_with("ducx") || target.contains("/.ducx/") || target.contains("codex-du") || base == "codex" || target.contains("@openai/codex") || target.ends_with("/codex") {
        return Some("codex");
    }
    if base == "agy" || target.contains("antigravity") || target.ends_with("/agy") {
        return Some("agy");
    }
    if base == "gemini" || target.contains("gemini-cli") || target.ends_with("/gemini") {
        return Some("gemini");
    }
    None
}

fn extract_resume_id(argv: &[String]) -> String {
    for i in 0..argv.len() {
        if (argv[i] == "--resume" || argv[i] == "resume") && i + 1 < argv.len() {
            let next = &argv[i + 1];
            if !next.starts_with('-') && next.len() <= 96 {
                return next.clone();
            }
        }
    }
    String::new()
}

fn read_proc_uid(pid: u32) -> i64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Uid:") {
                    if let Some(uid) = rest.split_whitespace().next().and_then(|s| s.parse::<i64>().ok()) {
                        return uid;
                    }
                }
            }
        }
        0
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_uid(pid).map(i64::from).unwrap_or(0)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        0
    }
}

fn read_proc_user(uid: i64) -> Option<String> {
    let uid_u32 = u32::try_from(uid).ok()?;
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::username_for_uid(uid_u32)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0u8; 4096];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                uid_u32 as libc::uid_t,
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 && !result.is_null() && !pwd.pw_name.is_null() {
            let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }
                .to_string_lossy()
                .into_owned();
            if !name.is_empty() {
                return Some(name);
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = uid_u32;
        None
    }
}

fn read_proc_ppid(pid: u32) -> Option<u32> {
    crate::osc7577::read_process_ppid(pid)
}

/// Build a v2.1 `ProcessInfo` snapshot for `pid` (Linux `/proc` or macOS `libproc` + `sysctl`).
pub fn read_process_info(pid: u32) -> Option<kore_proto::object_model::ProcessInfo> {
    if !pid_exists(pid) {
        return None;
    }
    let comm = read_proc_comm(pid);
    if comm.is_empty() {
        return None;
    }
    let argv = read_proc_cmdline(pid);
    let argv0 = argv.first().cloned();
    let exe_path = read_proc_exe(pid);
    let cwd = read_proc_cwd(pid);
    let user_id = read_proc_uid(pid);
    let user = read_proc_user(user_id);
    Some(kore_proto::object_model::ProcessInfo {
        pid: i64::from(pid),
        user_id,
        name: comm,
        user,
        path: exe_path,
        invoked_path: argv0.clone(),
        argv0,
        cwd,
        script: argv.get(1).filter(|s| !s.starts_with('-')).cloned(),
    })
}

/// Probe `(foreground, child, ancestors)` for `kore.terminal.process` outside locks.
pub fn probe_terminal_process(
    child_pid: u32,
    fallback_fg_pgid: u32,
) -> (
    Option<kore_proto::object_model::ProcessInfo>,
    Option<kore_proto::object_model::ProcessInfo>,
    Vec<kore_proto::object_model::ProcessInfo>,
) {
    let probe = probe_live_process(child_pid, fallback_fg_pgid, false, None);
    let child = read_process_info(child_pid);
    let fg_pid = probe.fg_pid.unwrap_or(child_pid);
    let foreground = read_process_info(fg_pid).or_else(|| child.clone());
    let mut ancestors = Vec::new();
    if let (Some(ref fg), Some(ref ch)) = (&foreground, &child) {
        if fg.pid != ch.pid {
            let mut cur = fg_pid;
            for _ in 0..8 {
                let Some(ppid) = read_proc_ppid(cur) else {
                    break;
                };
                if ppid <= 1 || ppid == child_pid || ppid == cur {
                    break;
                }
                if let Some(info) = read_process_info(ppid) {
                    ancestors.push(info);
                }
                cur = ppid;
            }
        }
    }
    (foreground, child, ancestors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_process_info_and_descendant_probe_work_natively() {
        let my_pid = std::process::id();
        let info = read_process_info(my_pid).expect("read_process_info(self)");
        assert_eq!(info.pid, i64::from(my_pid));
        assert!(!info.name.is_empty(), "process name should be populated");
        assert!(
            info.path.as_deref().is_some_and(|p| !p.is_empty()),
            "executable path should be populated"
        );
        assert!(
            info.cwd.as_deref().is_some_and(|c| !c.is_empty()),
            "cwd should be populated"
        );
        assert!(
            info.user.as_deref().is_some_and(|u| !u.is_empty()),
            "username should be resolved via getpwuid_r"
        );

        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn /bin/sleep");
        let child_pid = child.id();
        // `spawn` returns after fork(), before execve() has replaced the image, so
        // `/proc/<pid>/comm` can still report the test binary for a few microseconds.
        let mut probed = None;
        for _ in 0..100 {
            let res = probe_terminal_process(my_pid, child_pid);
            if res.0.as_ref().is_some_and(|p| p.name == "sleep") {
                probed = Some(res);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let (fg, ch, _anc) = probed.expect("child should exec /bin/sleep promptly");
        assert_eq!(ch.as_ref().map(|p| p.pid), Some(i64::from(my_pid)));
        assert_eq!(fg.as_ref().map(|p| p.pid), Some(i64::from(child_pid)));
        assert_eq!(fg.as_ref().map(|p| p.name.as_str()), Some("sleep"));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn parses_agy_presence_and_conversation_db_fds_and_codex_rollout() {
        let h1 = parse_agent_fd_target(
            "/tmp/test-home/.gemini/antigravity-cli/presence/c25df770-f422-4de5-ace9-e3ec1277d8e2.lock",
        )
        .expect("presence lock");
        assert_eq!(h1.session_id, "c25df770-f422-4de5-ace9-e3ec1277d8e2");
        assert_eq!(h1.agy_home, "/tmp/test-home/.gemini/antigravity-cli");

        let h2 = parse_agent_fd_target(
            "/tmp/test-home/.gemini/antigravity-cli/conversations/ac0f3094-ba28-4e20-90b7-670e3f27b637.db-wal",
        )
        .expect("conv wal");
        assert_eq!(h2.session_id, "ac0f3094-ba28-4e20-90b7-670e3f27b637");

        let h3 = parse_agent_fd_target(
            "/tmp/test-home/.codex/sessions/2026/12/rollout-2026-12-20T10-00-00-019b1234-5678.jsonl",
        )
        .expect("codex rollout");
        assert_eq!(h3.session_id, "019b1234-5678");
    }

    #[test]
    fn extracts_agy_user_input_and_claude_custom_title_from_jsonl() {
        let dir = std::env::temp_dir().join(format!("kore-binder-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        let agy_path = dir.join("agy.jsonl");
        fs::write(
            &agy_path,
            "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"<USER_REQUEST>\\n理解一下这个项目在做的事情\\n</USER_REQUEST>\"}\n",
        )
        .unwrap();
        let (t1, p1) = read_title_and_first_prompt_from_jsonl(agy_path.to_str().unwrap());
        assert_eq!(t1, "");
        assert_eq!(p1, "理解一下这个项目在做的事情");

        let claude_path = dir.join("claude.jsonl");
        fs::write(
            &claude_path,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"fix the login flow\"}}\n{\"type\":\"custom-title\",\"customTitle\":\"Login Flow Fix\"}\n",
        )
        .unwrap();
        let (t2, p2) = read_title_and_first_prompt_from_jsonl(claude_path.to_str().unwrap());
        assert_eq!(t2, "Login Flow Fix");
        assert_eq!(p2, "fix the login flow");

        let _ = fs::remove_dir_all(&dir);
    }
}
