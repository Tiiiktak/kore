//! Zero-subprocess native Linux `/proc` coding-agent, live `tpgid` foreground process,
//! transcript FD, and CWD detector (runs outside global locks).

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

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

    // Read live kernel `tpgid` from `/proc/{pid}/stat` so foreground detection is NEVER stale!
    let live_tpgid = read_proc_tpgid(pid).unwrap_or(fallback_fg_pgid);
    let root_pid = if live_tpgid > 1 && Path::new(&format!("/proc/{live_tpgid}")).exists() {
        live_tpgid
    } else {
        pid
    };

    // Collect candidate PIDs: live foreground group leader, shell pid, and descendants (depth <= 6)
    let mut candidates = Vec::with_capacity(24);
    candidates.push(root_pid);
    if pid != root_pid {
        candidates.push(pid);
    }
    collect_descendants(root_pid, 6, &mut candidates);
    if pid != root_pid {
        collect_descendants(pid, 4, &mut candidates);
    }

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
            let mut confidence = if !session_id.is_empty() { "cmdline" } else { "proc" };

            if let Some((fd_path, fd_sid)) = find_open_transcript_fd(cpid) {
                transcript_path = fd_path;
                if session_id.is_empty() && !fd_sid.is_empty() {
                    session_id = fd_sid;
                }
                confidence = "fd";
            }
            let first_prompt = if !transcript_path.is_empty() {
                if let Some((c_path, c_prompt)) = cached_transcript {
                    if c_path == transcript_path && !c_prompt.is_empty() {
                        c_prompt.to_string()
                    } else {
                        read_first_prompt_from_jsonl(&transcript_path).unwrap_or_default()
                    }
                } else {
                    read_first_prompt_from_jsonl(&transcript_path).unwrap_or_default()
                }
            } else {
                String::new()
            };
            detected_agent = Some(AgentBinding {
                provider: prov.to_string(),
                session_id,
                transcript_path,
                title: first_prompt.clone(),
                first_prompt,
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

/// Read live kernel `tpgid` (field 8 after comm `)`) from `/proc/{pid}/stat`.
fn read_proc_tpgid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    // Fields after ')': 0:state, 1:ppid, 2:pgrp, 3:session, 4:tty_nr, 5:tpgid
    let tpgid_str = after_comm.split_whitespace().nth(5)?;
    let val: i32 = tpgid_str.parse().ok()?;
    if val > 1 { Some(val as u32) } else { None }
}

fn collect_descendants(pid: u32, depth: usize, out: &mut Vec<u32>) {
    if depth == 0 || out.len() >= 64 {
        return;
    }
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

fn find_open_transcript_fd(pid: u32) -> Option<(String, String)> {
    let fd_dir = format!("/proc/{pid}/fd");
    let entries = fs::read_dir(&fd_dir).ok()?;
    for ent in entries.flatten().take(512) {
        if let Ok(target) = fs::read_link(ent.path()) {
            let s = target.to_string_lossy();
            if s.ends_with(".jsonl")
                && (s.contains("/.claude/")
                    || s.contains("/.codex/")
                    || s.contains("/.ducx/")
                    || s.contains("/.gemini/")
                    || s.contains("/antigravity"))
            {
                let stem = target
                    .file_stem()
                    .and_then(|x| x.to_str())
                    .unwrap_or("")
                    .to_string();
                return Some((s.into_owned(), stem));
            }
        }
    }
    None
}

fn read_first_prompt_from_jsonl(path: &str) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    // Cap total bytes inspected to 256 KiB so huge transcripts never stall probing
    let limited = file.take(256 * 1024);
    let reader = BufReader::new(limited);
    for line in reader.lines().take(80).flatten() {
        if line.len() > 65_536 {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let role = v
            .get("role")
            .or_else(|| v.get("type"))
            .or_else(|| v.pointer("/message/role"))
            .or_else(|| v.pointer("/payload/role"))
            .or_else(|| v.pointer("/payload/type"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        if !matches!(role, "user" | "human" | "user_message") {
            continue;
        }
        let raw_text = v
            .pointer("/message/content")
            .or_else(|| v.pointer("/payload/content"))
            .or_else(|| v.pointer("/payload/message"))
            .or_else(|| v.get("content"))
            .or_else(|| v.get("text"))
            .and_then(extract_text_value)?;
        let cleaned: String = raw_text.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.len() >= 2 && !cleaned.starts_with("<system") && !cleaned.starts_with("<command") {
            let mut trunc: String = cleaned.chars().take(96).collect();
            if cleaned.chars().count() > 96 {
                trunc.push('…');
            }
            return Some(trunc);
        }
    }
    None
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
    fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
}

fn read_proc_comm(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn read_proc_cmdline(pid: u32) -> Vec<String> {
    let Ok(bytes) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect()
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

fn read_proc_ppid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    // Fields after ')': 0:state, 1:ppid
    after_comm.split_whitespace().nth(1)?.parse::<u32>().ok()
}

/// Build a v2.1 `ProcessInfo` snapshot for `pid` from `/proc` (Linux).
pub fn read_process_info(pid: u32) -> Option<kore_proto::object_model::ProcessInfo> {
    if pid <= 1 || !Path::new(&format!("/proc/{pid}")).exists() {
        return None;
    }
    let comm = read_proc_comm(pid);
    if comm.is_empty() {
        return None;
    }
    let argv = read_proc_cmdline(pid);
    let argv0 = argv.first().cloned();
    let exe_path = fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.to_str().map(ToString::to_string));
    let cwd = read_proc_cwd(pid);
    let user_id = read_proc_uid(pid);
    Some(kore_proto::object_model::ProcessInfo {
        pid: i64::from(pid),
        user_id,
        name: comm,
        user: None,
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
