//! Agent lifecycle hook management (`kore hooks [status|install|uninstall|run]`)
//! and runtime `kore __internal {session-start,hook-event}` emitters.
//!
//! Backed by the unified `kore_daemon::agent_inject` `AgentProfile` registry
//! (`claude`, `codex`, `agy`, `generic`).

#[cfg(test)]
use std::fs;
use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use kore_daemon::agent_inject::{
    build_hook_event_osc, build_kore_context_prompt_enriched, IntegrationReport,
};
use kore_daemon::osc7577::{read_process_cmdline, read_process_ppid};
use serde_json::{json, Value};

pub fn resolve_home(home: Option<&Path>) -> PathBuf {
    match home {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())),
    }
}

fn print_hooks_report(report: &IntegrationReport, json_out: bool, is_status: bool) {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": true, "hooks": report.hooks }))
                .unwrap_or_default()
        );
        return;
    }
    if is_status {
        println!("{:<6} {:<10} {:<11} PATH", "KIND", "AGENT", "STATUS");
        for row in &report.hooks {
            println!("{:<6} {:<10} {:<11} {}", row.kind, row.agent, row.status, row.path);
        }
    } else {
        for row in &report.hooks {
            println!("hook  {:<10} {:<34} -> {}", row.agent, row.status, row.path);
        }
    }
}

pub fn status(agent: Option<&str>, home: Option<&Path>, json_out: bool) -> Result<()> {
    let h = resolve_home(home);
    let opts = kore_daemon::agent_inject::InstallOpts {
        project: false,
        force: false,
        include_skills: false,
        include_hooks: true,
        session_naming: false,
        use_env_override: home.is_none(),
    };
    let report =
        kore_daemon::agent_inject::inspect_agent_integrations_opts(&h, agent, opts)?;
    print_hooks_report(&report, json_out, true);
    Ok(())
}

pub fn install(agent: Option<&str>, home: Option<&Path>, json_out: bool) -> Result<()> {
    let h = resolve_home(home);
    let opts = kore_daemon::agent_inject::InstallOpts {
        project: false,
        force: false,
        include_skills: false,
        include_hooks: true,
        session_naming: false,
        use_env_override: home.is_none(),
    };
    let report =
        kore_daemon::agent_inject::install_agent_integrations_opts(&h, agent, opts)?;
    print_hooks_report(&report, json_out, false);
    Ok(())
}

pub fn uninstall(agent: Option<&str>, home: Option<&Path>, json_out: bool) -> Result<()> {
    let h = resolve_home(home);
    let opts = kore_daemon::agent_inject::InstallOpts {
        project: false,
        force: false,
        include_skills: false,
        include_hooks: true,
        session_naming: false,
        use_env_override: home.is_none(),
    };
    let report =
        kore_daemon::agent_inject::uninstall_agent_integrations_opts(&h, agent, opts)?;
    print_hooks_report(&report, json_out, false);
    Ok(())
}

/// Detect whether the current process descends from a shared background agent pool
/// where `$KORE_BLOCK` may belong to another pane (`pane_known = false`).
fn is_shared_background_ancestor_cmdline(cmdline: &str) -> bool {
    cmdline.contains("codex app-server")
        || cmdline.contains("claude bg-spare")
        || cmdline.contains("--bg-pty-host")
}

fn detect_shared_background_host() -> bool {
    let mut pid = std::process::id();
    for _ in 0..16 {
        if pid <= 1 {
            break;
        }
        if let Some(argv) = read_process_cmdline(pid) {
            let cmd = argv.join(" ");
            if is_shared_background_ancestor_cmdline(&cmd) {
                return true;
            }
        }
        let Some(ppid) = read_process_ppid(pid) else {
            break;
        };
        if ppid <= 1 || ppid == pid {
            break;
        }
        pid = ppid;
    }
    false
}

fn cmdline_effective_program(argv: &[String]) -> Option<String> {
    let first = argv.first()?;
    let base = Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();
    let is_runtime = matches!(
        base.as_str(),
        "node" | "nodejs" | "bun" | "deno" | "env" | "python" | "npx" | "tsx"
    ) || base
        .strip_prefix("python")
        .map(|rest| rest.strip_suffix(".real").unwrap_or(rest))
        .is_some_and(|rest| {
            !rest.is_empty()
                && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
                && rest.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        });
    if is_runtime {
        if let Some(arg1) = argv.get(1) {
            let b1 = Path::new(arg1)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(arg1)
                .to_ascii_lowercase();
            if !b1.is_empty() && !b1.starts_with('-') {
                return Some(b1);
            }
        }
    }
    Some(base)
}

fn is_known_agent_program(prog: &str) -> bool {
    matches!(
        prog,
        "claude"
            | "codex"
            | "agy"
            | "gemini"
            | "opencode"
            | "pi"
            | "copilot"
            | "crush"
            | "vibe"
    ) || prog.starts_with("ducx")
        || prog.starts_with("codex-")
}

fn is_wrapper_or_shell(prog: &str) -> bool {
    let clean = prog.strip_prefix('-').unwrap_or(prog);
    matches!(
        clean,
        "sh" | "bash" | "zsh" | "fish" | "dash" | "csh" | "tcsh" | "ksh" | "kore"
    )
}

/// Walk ancestor PIDs starting from `start_ppid` (typically `getppid()`) to find the
/// long-lived parent coding agent process instead of signing OSC 7577 with the short-lived
/// `kore` hook helper PID.
fn resolve_reporting_agent_pid_from(
    start_ppid: u32,
    agent: &str,
    ppid_fn: impl Fn(u32) -> Option<u32>,
    cmdline_fn: impl Fn(u32) -> Option<Vec<String>>,
) -> u32 {
    if start_ppid <= 1 {
        return std::process::id();
    }
    let want_agent = agent.trim().to_ascii_lowercase();
    let mut ancestors: Vec<(u32, Option<String>)> = Vec::new();
    let mut cur = start_ppid;
    for _ in 0..16 {
        if cur <= 1 || ancestors.iter().any(|(p, _)| *p == cur) {
            break;
        }
        let prog = cmdline_fn(cur).and_then(|argv| cmdline_effective_program(&argv));
        ancestors.push((cur, prog));
        let Some(next) = ppid_fn(cur) else {
            break;
        };
        if next <= 1 || next == cur {
            break;
        }
        cur = next;
    }

    // 1. Exact match for requested agent slug (e.g. `claude`, `codex`, `agy`).
    if !want_agent.is_empty() && want_agent != "generic" {
        if let Some((pid, _)) = ancestors.iter().find(|(_, prog)| {
            prog.as_deref().is_some_and(|p| {
                p == want_agent || (want_agent == "codex" && p.starts_with("ducx"))
            })
        }) {
            return *pid;
        }
    }
    // 2. Any known coding-agent binary in the ancestor chain.
    if let Some((pid, _)) = ancestors
        .iter()
        .find(|(_, prog)| prog.as_deref().is_some_and(is_known_agent_program))
    {
        return *pid;
    }
    // 3. First non-shell / non-kore ancestor process.
    if let Some((pid, _)) = ancestors
        .iter()
        .find(|(_, prog)| prog.as_deref().is_some_and(|p| !is_wrapper_or_shell(p)))
    {
        return *pid;
    }
    // 4. Fallback to immediate parent PID.
    start_ppid
}

fn resolve_reporting_agent_pid(agent: &str) -> u32 {
    let ppid = unsafe { libc::getppid() };
    let start_ppid = u32::try_from(ppid).unwrap_or(0);
    resolve_reporting_agent_pid_from(start_ppid, agent, read_process_ppid, read_process_cmdline)
}

fn read_optional_stdin_json() -> Option<Value> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    let mut buf = String::new();
    let _ = stdin.take(64 * 1024).read_to_string(&mut buf);
    let trimmed = buf.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(trimmed).ok()
}

/// Detect whether the current hook invocation is inside a non-interactive / subagent
/// execution (`claude -p`/`--print`, `codex exec`, `agy remote-control serve`,
/// `language_server`, or explicit subagent stdin payload) where terminal OSC / prompt
/// injection must be suppressed.
fn should_suppress_hook(payload: Option<&Value>) -> bool {
    if let Some(v) = payload {
        if v.get("is_subagent").and_then(Value::as_bool) == Some(true)
            || v.get("isSubagent").and_then(Value::as_bool) == Some(true)
            || v.get("subagent").and_then(Value::as_bool) == Some(true)
        {
            return true;
        }
        if v.get("parent_conversation_id")
            .or_else(|| v.get("parentConversationId"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    let mut pid = unsafe { libc::getppid() } as u32;
    for _ in 0..8 {
        if pid <= 1 {
            break;
        }
        if let Some(argv) = read_process_cmdline(pid) {
            if is_suppressed_ancestor_argv(&argv) {
                return true;
            }
        }
        let Some(ppid) = read_process_ppid(pid) else {
            break;
        };
        if ppid <= 1 || ppid == pid {
            break;
        }
        pid = ppid;
    }
    false
}

fn is_suppressed_ancestor_argv(argv: &[String]) -> bool {
    if argv.is_empty() {
        return false;
    }
    let prog = cmdline_effective_program(argv).unwrap_or_default();
    if prog.contains("language_server") {
        return true;
    }
    let flags_before_dd = argv.iter().skip(1).take_while(|a| a.as_str() != "--");
    if prog == "claude" && flags_before_dd.clone().any(|a| a == "-p" || a == "--print") {
        return true;
    }
    if (prog == "codex" || prog.starts_with("ducx"))
        && flags_before_dd.clone().any(|a| a == "exec")
    {
        return true;
    }
    if matches!(prog.as_str(), "agy" | "antigravity") {
        if flags_before_dd.clone().any(|a| a == "-p" || a == "--print") {
            return true;
        }
        if argv
            .windows(2)
            .any(|w| w[0] == "remote-control" && w[1] == "serve")
        {
            return true;
        }
        if argv
            .get(1)
            .is_some_and(|a| matches!(a.as_str(), "serve" | "daemon"))
        {
            return true;
        }
    }
    false
}

fn write_osc_bytes(osc: &str, emit_stdout: bool) {
    if osc.is_empty() {
        return;
    }
    if emit_stdout {
        let mut out = io::stdout();
        let _ = out.write_all(osc.as_bytes());
        let _ = out.flush();
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        // Ignore SIGTTOU so a backgrounded hook process never suspends on `/dev/tty`.
        unsafe {
            libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        }
        if let Ok(tty) = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open("/dev/tty")
        {
            // Single atomic write for short OSC payloads (<512B); if partial, retry briefly
            // (up to 5ms) so we never leave an unterminated OSC sequence in the terminal.
            let bytes = osc.as_bytes();
            let fd = tty.as_raw_fd();
            let mut off = 0usize;
            for _ in 0..5 {
                let n = unsafe {
                    libc::write(
                        fd,
                        bytes[off..].as_ptr().cast::<libc::c_void>(),
                        bytes.len() - off,
                    )
                };
                if n > 0 {
                    off += n as usize;
                    if off >= bytes.len() {
                        break;
                    }
                } else {
                    if off == 0 {
                        break; // Buffer full on first byte: drop cleanly without partial OSC.
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }
    #[cfg(not(unix))]
    if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
        let _ = tty.write_all(osc.as_bytes());
        let _ = tty.flush();
    }
}

/// Fast (shared 150ms hard deadline), zero-Tokio blocking HTTP/1.0 UDS GET probe for
/// `session-start` metadata (`GET /api/v2/host` and `GET /api/v2/peers`).
/// Uses HTTP/1.0 so responses are never chunked, validates `200`, and fails open cleanly.
#[cfg(unix)]
fn blocking_uds_get_json(
    sock_path: &str,
    http_path: &str,
    deadline: std::time::Instant,
) -> Option<Value> {
    use std::os::unix::net::UnixStream;
    let rem = deadline.checked_duration_since(std::time::Instant::now())?;
    if rem.is_zero() {
        return None;
    }
    let mut stream = UnixStream::connect(sock_path).ok()?;
    let _ = stream.set_read_timeout(Some(rem));
    let _ = stream.set_write_timeout(Some(rem));
    let req = format!(
        "GET {http_path} HTTP/1.0\r\nHost: localhost\r\nAccept: application/json\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::with_capacity(4096);
    let _ = stream.take(64 * 1024).read_to_end(&mut buf);
    let sep = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..sep]).ok()?;
    if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
        return None;
    }
    serde_json::from_slice::<Value>(&buf[sep + 4..]).ok()
}

fn probe_live_node_and_peers(server: &str) -> (Option<String>, Option<String>, Vec<String>) {
    let mut label = std::env::var("KORE_NODE_LABEL")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut ip = std::env::var("KORE_NODE_IP")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut peers = Vec::new();

    #[cfg(unix)]
    if let Some(sock) = server.trim().strip_prefix("unix://") {
        let deadline = std::time::Instant::now() + Duration::from_millis(150);
        let Some(h) = blocking_uds_get_json(sock, "/api/v2/host", deadline) else {
            return (label, ip, peers);
        };
        let obj = if h.get("host").is_some() { &h["host"] } else { &h };
        if label.is_none() {
            label = obj["label"]
                .as_str()
                .or_else(|| obj["hostname"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string);
        }
        if ip.is_none() {
            ip = obj["node_ip"]
                .as_str()
                .or_else(|| h["node_ip"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string);
        }
        if let Some(p) = blocking_uds_get_json(sock, "/api/v2/peers", deadline) {
            if let Some(arr) = p["peers"].as_array() {
                for item in arr {
                    if item["online"].as_bool() == Some(false) {
                        continue;
                    }
                    if let Some(lbl) = item["label"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| item["node_ip"].as_str().filter(|s| !s.trim().is_empty()))
                    {
                        peers.push(lbl.to_string());
                    }
                }
            }
        }
    }
    (label, ip, peers)
}

/// Probe sibling blocks in the same session (short id + status + telemetry
/// health) over the local UDS. Returns one compact line, e.g.
/// `siblings=160b0a:running,b22b55:exited,0190ab:file,0190ac:browser(load_state=error,http_status=404)`.
/// Fails open (returns None) on any error or non-UDS server.
fn probe_siblings_line(server: &str, session: &str, my_block: &str) -> Option<String> {
    #[cfg(unix)]
    {
        let sock = server.trim().strip_prefix("unix://")?;
        let deadline = std::time::Instant::now() + Duration::from_millis(200);
        let blocks = blocking_uds_get_json(sock, "/api/v2/blocks", deadline)?;
        let arr = blocks["blocks"].as_array()?;
        let mut parts: Vec<String> = Vec::new();
        for b in arr {
            let id = b["id"].as_str().unwrap_or("");
            if id.is_empty() || id == my_block {
                continue;
            }
            if !session.is_empty() && b["session_id"].as_str().unwrap_or("") != session {
                continue;
            }
            let short = id.strip_prefix("block:").unwrap_or(id);
            let short = short.get(..6).unwrap_or(short);
            let status = b["status"].as_str().unwrap_or("").to_ascii_lowercase();
            let mut entry = format!("{short}:{}", if status.is_empty() { "unknown" } else { &status });
            let tpath = format!("/api/v2/blocks/{}/telemetry", id);
            if let Some(t) = blocking_uds_get_json(sock, &tpath, deadline) {
                if let Some(tel) = t.get("telemetry").filter(|v| v.is_object()) {
                    let kind = tel["kind"].as_str().unwrap_or("");
                    let load = tel["load_state"].as_str().unwrap_or("");
                    let code = tel["http_status"].as_i64();
                    if !kind.is_empty() || !load.is_empty() {
                        let mut bits: Vec<String> = Vec::new();
                        if !kind.is_empty() {
                            bits.push(kind.to_string());
                        }
                        if !load.is_empty() {
                            bits.push(format!("load_state={load}"));
                        }
                        if let Some(c) = code {
                            bits.push(format!("http_status={c}"));
                        }
                        entry = format!("{short}:{}", bits.join(","));
                    }
                }
            }
            parts.push(entry);
            if parts.len() >= 8 {
                break;
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("siblings={}", parts.join(",")))
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (server, session, my_block);
        None
    }
}

/// Insert an extra metadata line into the `<kore_runtime_metadata>` block
/// produced by `build_kore_context_prompt_enriched`.
fn inject_runtime_meta_line(ctx: String, line: &str) -> String {
    let marker = "</kore_runtime_metadata>";
    if let Some(pos) = ctx.find(marker) {
        let mut out = String::with_capacity(ctx.len() + line.len() + 1);
        out.push_str(&ctx[..pos]);
        out.push_str(line);
        out.push('\n');
        out.push_str(&ctx[pos..]);
        out
    } else {
        ctx
    }
}

/// Format `SessionStart` hook stdout payload:
/// - For Antigravity (`agent == "agy"`): strict protojson `{"injectSteps":[{"systemMessage":{"systemMessage":...}}]}`.
/// - For Codex (`agent == "codex"`): Codex JSON `hookSpecificOutput`.
/// - For Claude Code & other agents: concise plain-text context.
#[allow(clippy::too_many_arguments)]
pub(crate) fn format_session_start_output_enriched(
    eff_agent: &str,
    server: &str,
    host: &str,
    node_label: Option<&str>,
    node_ip: Option<&str>,
    online_peers: &[String],
    session: &str,
    window: &str,
    block: &str,
    pane_known: bool,
) -> String {
    let ctx = build_kore_context_prompt_enriched(
        server,
        host,
        node_label,
        node_ip,
        online_peers,
        session,
        (!window.trim().is_empty()).then_some(window),
        block,
        pane_known,
    );
    if eff_agent.eq_ignore_ascii_case("agy") {
        json!({
            "injectSteps": [{
                "systemMessage": {
                    "systemMessage": ctx
                }
            }]
        })
        .to_string()
    } else if eff_agent.eq_ignore_ascii_case("codex") {
        json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": ctx,
            }
        })
        .to_string()
    } else {
        ctx
    }
}

#[cfg(test)]
pub(crate) fn format_session_start_output(
    eff_agent: &str,
    server: &str,
    host: &str,
    session: &str,
    window: &str,
    block: &str,
    pane_known: bool,
) -> String {
    format_session_start_output_enriched(
        eff_agent, server, host, None, None, &[], session, window, block, pane_known,
    )
}

fn emit_agy_hook_stdout(event: &str) {
    match event.trim().to_ascii_lowercase().as_str() {
        "pre-tool-use" | "pre_tool_use" | "stop" | "turn-complete" | "done" => {
            println!("{{\"decision\":\"allow\"}}");
        }
        _ => {
            println!("{{}}");
        }
    }
}

/// Hidden `kore __internal session-start` entrypoint invoked by agent `SessionStart` hooks.
/// Emits `{}` for AGY or 0 bytes for other agents outside Kore / when suppressed;
/// emits strict AGY protojson `injectSteps` for `agy`, Codex JSON for `codex`, and concise
/// plain text for `claude`/others.
pub fn session_start(agent: Option<&str>) {
    let eff_agent = agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("KORE_AGENT")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "generic".into());
    let is_agy = eff_agent.eq_ignore_ascii_case("agy");

    let payload = read_optional_stdin_json();
    let block = std::env::var("KORE_BLOCK").unwrap_or_default();
    let block = block.trim();
    if block.is_empty() || should_suppress_hook(payload.as_ref()) {
        if is_agy {
            println!("{{}}");
        }
        return;
    }
    let server = std::env::var("KORE_SERVER").unwrap_or_default();
    let host = std::env::var("KORE_HOST").unwrap_or_default();
    let session = std::env::var("KORE_SESSION").unwrap_or_default();
    let window = std::env::var("KORE_WINDOW").unwrap_or_default();
    let pane_known = !detect_shared_background_host();

    if let Some(ref payload) = payload {
        let osc_tok = std::env::var("KORE_OSC7577_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("OSC7577_TOKEN").ok());
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|p| p.to_str().map(ToString::to_string));
        let reporting_pid = resolve_reporting_agent_pid(&eff_agent);
        let osc = build_hook_event_osc(
            &eff_agent,
            "session-start",
            Some(payload),
            osc_tok.as_deref(),
            reporting_pid,
            cwd.as_deref(),
        );
        write_osc_bytes(&osc, false);
    }

    let (node_label, node_ip, online_peers) = probe_live_node_and_peers(&server);
    let out = format_session_start_output_enriched(
        &eff_agent,
        &server,
        &host,
        node_label.as_deref(),
        node_ip.as_deref(),
        &online_peers,
        &session,
        &window,
        block,
        pane_known,
    );
    let out = match probe_siblings_line(&server, &session, block) {
        Some(line) => inject_runtime_meta_line(out, &line),
        None => out,
    };
    println!("{out}");
}

/// Runtime handler for `kore __internal hook-event --agent <agent> --event <slug>`
/// and `kore hooks run <event> --agent <agent>`.
///
/// Emits OSC 7501 Activity + signed OSC 7577 resume records + OSC 777 notifications
/// directly to `/dev/tty` (non-blocking, `SIGTTOU`-safe), and emits strict protojson
/// on stdout when invoked by `agy`. Silent outside Kore (except AGY protojson).
pub fn hook_event(agent: Option<&str>, event: &str, emit_stdout: bool) {
    let eff_agent = agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| std::env::var("KORE_AGENT").ok())
        .unwrap_or_else(|| "generic".into());
    let is_agy = eff_agent.eq_ignore_ascii_case("agy");

    let payload = read_optional_stdin_json();
    let block = std::env::var("KORE_BLOCK").unwrap_or_default();
    if !emit_stdout && (block.trim().is_empty() || should_suppress_hook(payload.as_ref())) {
        if is_agy {
            emit_agy_hook_stdout(event);
        }
        return;
    }
    let osc_tok = std::env::var("KORE_OSC7577_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("OSC7577_TOKEN").ok());
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| p.to_str().map(ToString::to_string));
    let reporting_pid = resolve_reporting_agent_pid(&eff_agent);
    let osc = build_hook_event_osc(
        &eff_agent,
        event,
        payload.as_ref(),
        osc_tok.as_deref(),
        reporting_pid,
        cwd.as_deref(),
    );
    write_osc_bytes(&osc, emit_stdout);
    if is_agy && !emit_stdout {
        emit_agy_hook_stdout(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_daemon::agent_inject::{
        classify_profile_hooks, inspect_hook_file, install_hook_file, merge_profile_hooks,
        profile_by_kind, remove_hook_file, remove_profile_hooks, AgentKind, FileInstallState,
    };

    #[test]
    fn merge_upgrades_legacy_preserves_user_hooks_and_removes_cleanly() {
        let claude = profile_by_kind(AgentKind::Claude);
        let mut doc = json!({
            "theme": "dark",
            "hooks": {
                "PreToolUse": [{"hooks": [{"type": "command", "command": "echo pre"}]}],
                "SessionStart": [
                    {"hooks": [{"type": "command", "command": "echo user-init"}]},
                    {"hooks": [{"type": "command", "command": "kore skill hook-env"}]}
                ]
            }
        });

        assert_eq!(classify_profile_hooks(&doc, claude), FileInstallState::Outdated);
        assert!(merge_profile_hooks(&mut doc, claude).unwrap());
        assert_eq!(classify_profile_hooks(&doc, claude), FileInstallState::Current);
        let ss = doc["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 2);
        assert_eq!(ss[0]["hooks"][0]["command"], "echo user-init");
        let pre = doc["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["hooks"][0]["command"], "echo pre");

        // Second merge is an idempotent no-op
        assert!(!merge_profile_hooks(&mut doc, claude).unwrap());

        // Remove leaves all user hooks intact
        assert!(remove_profile_hooks(&mut doc).unwrap());
        assert_eq!(classify_profile_hooks(&doc, claude), FileInstallState::Missing);
        let ss_after = doc["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(ss_after.len(), 1);
        assert_eq!(ss_after[0]["hooks"][0]["command"], "echo user-init");
        let pre_after = doc["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_after.len(), 1);
        assert_eq!(pre_after[0]["hooks"][0]["command"], "echo pre");
    }

    #[test]
    fn install_and_remove_hook_file_protect_corrupt_json() {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-hooks-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let claude = profile_by_kind(AgentKind::Claude);
        let codex = profile_by_kind(AgentKind::Codex);
        let gemini = profile_by_kind(AgentKind::Gemini);
        let agy = profile_by_kind(AgentKind::Agy);
        let claude_path = claude.hook_path(&dir).unwrap();
        let codex_path = codex.hook_path(&dir).unwrap();
        let gemini_path = gemini.hook_path(&dir).unwrap();
        assert_eq!(
            agy.hook_path(&dir),
            Some(dir.join(".gemini/config/hooks.json"))
        );
        assert_eq!(
            agy.skill_path(&dir),
            Some(dir.join(".gemini/config/skills/kore/SKILL.md"))
        );

        assert!(install_hook_file(&codex_path, codex, false).unwrap().starts_with("skipped"));
        assert_eq!(install_hook_file(&claude_path, claude, true).unwrap(), "installed");
        assert_eq!(inspect_hook_file(&claude_path, claude), FileInstallState::Current);
        // Verify Claude PreToolUse/PostToolUse/Notification include explicit `"matcher": ""`
        let claude_doc: Value =
            serde_json::from_str(&fs::read_to_string(&claude_path).unwrap()).unwrap();
        for ev in ["PreToolUse", "PostToolUse", "Notification"] {
            assert_eq!(
                claude_doc["hooks"][ev][0]["matcher"], "",
                "Claude {ev} hook must include empty matcher"
            );
        }
        assert_eq!(remove_hook_file(&claude_path, false).unwrap(), "removed");
        assert_eq!(inspect_hook_file(&claude_path, claude), FileInstallState::Missing);

        fs::create_dir_all(gemini_path.parent().unwrap()).unwrap();
        fs::write(&gemini_path, "{ not valid json").unwrap();
        assert!(install_hook_file(&gemini_path, gemini, false).is_err());
        assert_eq!(inspect_hook_file(&gemini_path, gemini), FileInstallState::Unreadable);

        assert!(is_shared_background_ancestor_cmdline("/usr/bin/codex app-server --stdio"));
        assert!(!is_shared_background_ancestor_cmdline("/bin/bash -l"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_start_output_emits_agy_protojson_codex_json_and_claude_plaintext() {
        let agy_out = format_session_start_output(
            "agy",
            "unix:///tmp/kore/daemon.sock",
            "h1",
            "session:s1",
            "window:w1",
            "block:b1",
            true,
        );
        let agy_parsed: Value = serde_json::from_str(&agy_out).expect("agy must emit valid protojson");
        let agy_ctx = agy_parsed["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(agy_ctx.starts_with("[Kore Runtime]"));
        assert!(agy_ctx.contains("<kore_runtime_metadata untrusted=\"true\">"));
        assert!(agy_ctx.contains("KORE_BLOCK=block:b1"));
        assert!(!agy_ctx.contains("kore run --wait"), "prompt must have zero CLI examples");

        let codex_out = format_session_start_output(
            "codex",
            "unix:///tmp/kore/daemon.sock",
            "h1",
            "session:s1",
            "window:w1",
            "block:b1",
            true,
        );
        let parsed: Value = serde_json::from_str(&codex_out).expect("codex must emit valid JSON");
        assert_eq!(parsed["hookSpecificOutput"]["hookEventName"], "SessionStart");
        let ctx = parsed["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("KORE_BLOCK=block:b1"));
        assert!(ctx.contains("<kore_runtime_metadata untrusted=\"true\">"));

        let claude_out = format_session_start_output(
            "claude",
            "unix:///tmp/kore/daemon.sock",
            "h1",
            "session:s1",
            "window:w1",
            "block:b1",
            true,
        );
        assert!(claude_out.starts_with("[Kore Runtime]"));
        assert!(claude_out.contains("KORE_BLOCK=block:b1"));
    }

    #[test]
    fn resolve_reporting_agent_pid_walks_past_shell_to_parent_agent() {
        // Tree: 100 (zsh) -> 200 (node /usr/local/bin/claude) -> 300 (/bin/sh -c kore ...) -> self (kore)
        let ppid_of = |pid: u32| match pid {
            300 => Some(200),
            200 => Some(100),
            100 => Some(1),
            _ => None,
        };
        let cmd_of = |pid: u32| match pid {
            300 => Some(vec!["/bin/sh".into(), "-c".into(), "kore __internal hook-event".into()]),
            200 => Some(vec!["/usr/bin/node".into(), "/usr/local/bin/claude".into()]),
            100 => Some(vec!["-zsh".into()]),
            _ => None,
        };
        assert_eq!(
            resolve_reporting_agent_pid_from(300, "claude", ppid_of, cmd_of),
            200
        );
        // Generic agent still resolves known agent binary in ancestor chain.
        assert_eq!(
            resolve_reporting_agent_pid_from(300, "generic", ppid_of, cmd_of),
            200
        );
    }

    #[test]
    fn child_hook_osc7577_against_real_parent_agent_evaluates_trusted() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        let dir = std::env::temp_dir().join(format!(
            "kore-osc7577-hook-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();

        // Create a real executable script named `claude` that spawns a short-lived child
        // shell (modeling a hook subprocess) and waits while we verify OSC 7577 against
        // the live parent `claude` PID using real OS process inspection (macOS & Linux).
        let agent_script = dir.join("claude");
        let ready_file = dir.join("ready");
        fs::write(
            &agent_script,
            format!(
                "#!/usr/bin/env python3\nimport os, subprocess, time\n\
                 p = subprocess.Popen(['/bin/sh', '-c', 'sleep 30'])\n\
                 open({:?}, 'w').write(f'{{p.pid}} {{os.getpid()}}')\n\
                 time.sleep(30)\n",
                ready_file.to_string_lossy()
            ),
        )
        .unwrap();
        fs::set_permissions(&agent_script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut agent_proc = Command::new(&agent_script)
            .env("CLAUDE_CONFIG_DIR", "/tmp/kore-test-claude")
            .env("LD_PRELOAD", "/tmp/evil.so")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fake claude agent script");

        // Wait up to 3s for both child hook shell PID and actual Python interpreter PID
        // (note: `/usr/bin/env python3` may exec or wrap a child `python3.x.real`).
        let mut child_hook_pid = 0u32;
        let mut agent_pid = 0u32;
        for _ in 0..60 {
            if let Ok(txt) = fs::read_to_string(&ready_file) {
                let mut parts = txt.split_whitespace();
                if let (Some(c), Some(a)) = (parts.next(), parts.next()) {
                    if let (Ok(cp), Ok(ap)) = (c.parse::<u32>(), a.parse::<u32>()) {
                        child_hook_pid = cp;
                        agent_pid = ap;
                        break;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(child_hook_pid > 1 && agent_pid > 1, "child hook process did not start");

        // Starting from the child hook process (`sh`), walking ancestors via real OS
        // `read_process_ppid` + `read_process_cmdline` resolves the parent `claude` PID!
        let resolved_pid = resolve_reporting_agent_pid_from(
            child_hook_pid,
            "claude",
            read_process_ppid,
            read_process_cmdline,
        );
        assert_eq!(resolved_pid, agent_pid);

        // Emit signed OSC 7577 record using the resolved parent agent PID and verify it
        // with a real `Osc7577Scanner` (no mocked readers) rooted at our test PID.
        let token = "test-osc7577-secret-token";
        let payload = json!({ "session_id": "sess-hook-real-123" });
        let osc = build_hook_event_osc(
            "claude",
            "session-start",
            Some(&payload),
            Some(token),
            resolved_pid,
            Some(dir.to_string_lossy().as_ref()),
        );
        let mut scanner = kore_pty::osc7577::Osc7577Scanner::new(token.into());
        let changed = scanner.feed_with_context(osc.as_bytes(), Some(std::process::id()), None);
        assert!(changed, "scanner should accept hook OSC 7577 record");

        let rec = scanner
            .records()
            .last()
            .expect("expected one program resume record");
        assert!(
            rec.trusted,
            "expected trusted=true on real OS process check, got untrusted_reason={:?}, cmdline={:?}",
            rec.untrusted_reason,
            read_process_cmdline(agent_pid),
        );
        assert_eq!(rec.rule.as_deref(), Some("claude"));
        assert_eq!(rec.owner.as_ref().map(|o| o.pid), Some(agent_pid));
        assert_eq!(
            rec.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/tmp/kore-test-claude")
        );
        assert!(!rec.env.contains_key("LD_PRELOAD"));

        // Clean up child processes and temp dir.
        unsafe {
            libc::kill(child_hook_pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = agent_proc.kill();
        let _ = agent_proc.wait();
        let _ = fs::remove_dir_all(&dir);
    }
}
