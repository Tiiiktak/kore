//! Zero-subprocess native Linux `/proc` coding-agent, foreground process, transcript & CWD detector.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

use kore_proto::model::{AgentActivity, AgentBinding};

#[derive(Debug, Clone, Default)]
pub struct LiveProcProbe {
    pub cwd: Option<String>,
    pub fg_process: String,
    pub fg_pid: Option<u32>,
    pub agent: Option<AgentBinding>,
}

/// Inspect shell PID + foreground process group + descendant tree via `/proc` in microseconds.
pub fn probe_live_process(pid: u32, fg_pgid: u32, is_busy: bool) -> LiveProcProbe {
    let root_pid = if fg_pgid > 1 { fg_pgid } else { pid };
    if root_pid <= 1 {
        return LiveProcProbe::default();
    }

    // Collect candidate PIDs: fg_pgid, shell pid, and direct/grandchild descendants (depth <= 3)
    let mut candidates = Vec::with_capacity(12);
    candidates.push(root_pid);
    if pid > 1 && pid != root_pid {
        candidates.push(pid);
    }
    collect_descendants(root_pid, 3, &mut candidates);
    if pid != root_pid {
        collect_descendants(pid, 2, &mut candidates);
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
                read_first_prompt_from_jsonl(&transcript_path).unwrap_or_default()
            } else {
                String::new()
            };
            detected_agent = Some(AgentBinding {
                provider: prov.to_string(),
                session_id,
                transcript_path,
                title: first_prompt.clone(),
                first_prompt,
                activity: if is_busy { AgentActivity::Working } else { AgentActivity::Idle },
                fg_process: comm,
                fg_pid: Some(cpid),
                binding_confidence: confidence.to_string(),
            });
            break;
        }
    }

    // If no agent detected, prefer deepest non-shell foreground child if available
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
        agent: detected_agent,
    }
}

/// Backward-compatible helper retained for startup recovery.
pub fn probe_agent_binding(pid: u32, fg_pgid: u32) -> (Option<String>, Option<AgentBinding>) {
    let p = probe_live_process(pid, fg_pgid, false);
    (p.cwd, p.agent)
}

fn collect_descendants(pid: u32, depth: usize, out: &mut Vec<u32>) {
    if depth == 0 || out.len() >= 24 {
        return;
    }
    let task_dir = format!("/proc/{pid}/task");
    let Ok(entries) = fs::read_dir(&task_dir) else {
        return;
    };
    for ent in entries.flatten() {
        let ch_path = ent.path().join("children");
        if let Ok(txt) = fs::read_to_string(&ch_path) {
            for tok in txt.split_whitespace() {
                if let Ok(child) = tok.parse::<u32>() {
                    if child > 1 && !out.contains(&child) {
                        out.push(child);
                        collect_descendants(child, depth - 1, out);
                    }
                }
            }
        }
    }
}

fn find_open_transcript_fd(pid: u32) -> Option<(String, String)> {
    let fd_dir = format!("/proc/{pid}/fd");
    let entries = fs::read_dir(&fd_dir).ok()?;
    for ent in entries.flatten().take(96) {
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
    let reader = BufReader::new(file);
    for line in reader.lines().take(60).flatten() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let role = v
            .get("role")
            .or_else(|| v.get("type"))
            .or_else(|| v.pointer("/message/role"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        if !matches!(role, "user" | "human") {
            continue;
        }
        let raw_text = v
            .pointer("/message/content")
            .or_else(|| v.get("content"))
            .or_else(|| v.get("text"))
            .and_then(extract_text_value)?;
        let cleaned: String = raw_text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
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
            if let Some(s) = item.get("text").and_then(|t| t.as_str()) {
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

fn detect_provider(comm: &str, argv: &[String]) -> Option<&'static str> {
    let joined = argv.join(" ").to_ascii_lowercase();
    let base = Path::new(comm)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(comm)
        .to_ascii_lowercase();

    if base == "claude" || joined.contains("claude-code") || joined.contains("@anthropic-ai/claude") {
        return Some("claude");
    }
    if base.starts_with("ducx") || joined.contains("/.ducx/") || joined.contains("codex-du") {
        return Some("codex");
    }
    if base == "codex" || joined.contains("@openai/codex") {
        return Some("codex");
    }
    if base == "agy" || joined.contains("antigravity") {
        return Some("agy");
    }
    if base == "gemini" || joined.contains("gemini-cli") {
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
