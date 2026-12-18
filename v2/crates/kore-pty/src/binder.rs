//! Zero-subprocess native Linux `/proc` coding-agent & CWD detector.

use std::fs;
use std::path::Path;

use kore_proto::model::{AgentActivity, AgentBinding};

/// Inspect foreground process group or child PID via `/proc` in microseconds.
pub fn probe_agent_binding(pid: u32, fg_pgid: u32) -> (Option<String>, Option<AgentBinding>) {
    let target_pid = if fg_pgid > 1 { fg_pgid } else { pid };
    if target_pid <= 1 {
        return (None, None);
    }
    let cwd = read_proc_cwd(target_pid).or_else(|| read_proc_cwd(pid));
    let cmdline = read_proc_cmdline(target_pid);
    let comm = read_proc_comm(target_pid);
    let provider = detect_provider(&comm, &cmdline);

    let binding = provider.map(|prov| {
        let session_id = extract_resume_id(&cmdline);
        AgentBinding {
            provider: prov.to_string(),
            session_id,
            transcript_path: String::new(),
            title: String::new(),
            activity: AgentActivity::Idle,
            fg_process: comm.clone(),
        }
    });
    (cwd, binding)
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
        return Some("ducx");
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
