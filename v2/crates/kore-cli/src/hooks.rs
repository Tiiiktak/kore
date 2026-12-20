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

use anyhow::Result;
use kore_daemon::agent_inject::{
    build_hook_event_osc, inspect_agent_integrations, install_agent_integrations,
    uninstall_agent_integrations, IntegrationReport,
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
    let report = inspect_agent_integrations(&h, agent, false, true)?;
    print_hooks_report(&report, json_out, true);
    Ok(())
}

pub fn install(agent: Option<&str>, home: Option<&Path>, json_out: bool) -> Result<()> {
    let h = resolve_home(home);
    let report = install_agent_integrations(&h, agent, false, false, true)?;
    print_hooks_report(&report, json_out, false);
    Ok(())
}

pub fn uninstall(agent: Option<&str>, home: Option<&Path>, json_out: bool) -> Result<()> {
    let h = resolve_home(home);
    let report = uninstall_agent_integrations(&h, agent, false, false, true)?;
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
    if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
        let _ = tty.write_all(osc.as_bytes());
        let _ = tty.flush();
    }
}

fn build_session_start_text(
    server: &str,
    host: &str,
    session: &str,
    window: &str,
    block: &str,
    pane_known: bool,
) -> String {
    let mut lines = vec!["You're running in a Kore terminal.".to_string()];
    if !server.trim().is_empty() {
        lines.push(format!("KORE_SERVER={}", server.trim()));
    }
    if !host.trim().is_empty() {
        lines.push(format!("KORE_HOST={}", host.trim()));
    }
    if !session.trim().is_empty() {
        lines.push(format!("KORE_SESSION={}", session.trim()));
    }
    if !window.trim().is_empty() {
        lines.push(format!("KORE_WINDOW={}", window.trim()));
    }
    if pane_known {
        lines.push(format!("KORE_BLOCK={block}"));
    }
    lines.push(String::new());
    if pane_known {
        lines.push(
            "KORE_BLOCK identifies your terminal pane. Run `kore whoami --json` for full \
             host/session info, or pass `-S HOST` / `--node IP` to work on other machines."
                .to_string(),
        );
    } else {
        lines.push(
            "Note: running inside a shared background agent process; do not rely on $KORE_BLOCK \
             or `kore whoami` to locate your pane. Pass explicit block IDs from `kore ls`."
                .to_string(),
        );
    }
    lines.push(
        "Use `kore` to manage sessions/windows/blocks, run commands (`kore run --wait -- <cmd>`), \
         inspect output (`kore capture -b`), send keys (`kore send-key -b`), arrange splits \
         (`kore split/focus/zoom/move/swap/resize`), copy files (`kore cp`), and forward ports (`kore forward`)."
            .to_string(),
    );
    lines.push("The kore skill (/kore) has full examples; or run `kore skill show`.".to_string());
    lines.join("\n")
}

/// Format `SessionStart` hook stdout payload:
/// - For Codex (`agent == "codex"`): emits Codex-compatible JSON `hookSpecificOutput`.
/// - For Claude Code & other agents: emits concise plain-text context.
pub(crate) fn format_session_start_output(
    eff_agent: &str,
    server: &str,
    host: &str,
    session: &str,
    window: &str,
    block: &str,
    pane_known: bool,
) -> String {
    let ctx = build_session_start_text(server, host, session, window, block, pane_known);
    if eff_agent.eq_ignore_ascii_case("codex") {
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

/// Hidden `kore __internal session-start` entrypoint invoked by agent `SessionStart` hooks.
/// Emits 0 bytes outside Kore; emits Codex-compatible JSON when `agent=codex` (or `KORE_AGENT=codex`);
/// warns when running under a shared background process host.
pub fn session_start(agent: Option<&str>) {
    let block = std::env::var("KORE_BLOCK").unwrap_or_default();
    let block = block.trim();
    if block.is_empty() {
        return;
    }
    let server = std::env::var("KORE_SERVER").unwrap_or_default();
    let host = std::env::var("KORE_HOST").unwrap_or_default();
    let session = std::env::var("KORE_SESSION").unwrap_or_default();
    let window = std::env::var("KORE_WINDOW").unwrap_or_default();
    let pane_known = !detect_shared_background_host();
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

    if let Some(payload) = read_optional_stdin_json() {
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
            Some(&payload),
            osc_tok.as_deref(),
            reporting_pid,
            cwd.as_deref(),
        );
        write_osc_bytes(&osc, false);
    }

    let out = format_session_start_output(
        &eff_agent, &server, &host, &session, &window, block, pane_known,
    );
    println!("{out}");
}

/// Runtime handler for `kore __internal hook-event --agent <agent> --event <slug>`
/// and `kore hooks run <event> --agent <agent>`.
///
/// Emits OSC 7501 Activity + signed OSC 7577 resume records + OSC 777 notifications
/// directly to `/dev/tty` (or stdout when `emit_stdout` is true). Silent outside Kore.
pub fn hook_event(agent: Option<&str>, event: &str, emit_stdout: bool) {
    let block = std::env::var("KORE_BLOCK").unwrap_or_default();
    if block.trim().is_empty() && !emit_stdout {
        return;
    }
    let payload = read_optional_stdin_json();
    let osc_tok = std::env::var("KORE_OSC7577_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("OSC7577_TOKEN").ok());
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| p.to_str().map(ToString::to_string));
    let eff_agent = agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| std::env::var("KORE_AGENT").ok())
        .unwrap_or_else(|| "generic".into());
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
        assert!(agy.hook_path(&dir).is_none());
        assert_eq!(agy.skill_path(&dir), Some(dir.join(".agents/skills/kore/SKILL.md")));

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
    fn session_start_output_emits_codex_json_and_claude_plaintext() {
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
        assert!(ctx.contains("kore run --wait"));

        let claude_out = format_session_start_output(
            "claude",
            "unix:///tmp/kore/daemon.sock",
            "h1",
            "session:s1",
            "window:w1",
            "block:b1",
            true,
        );
        assert!(claude_out.starts_with("You're running in a Kore terminal."));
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
                 open({:?}, 'w').write(str(p.pid))\n\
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
        let agent_pid = agent_proc.id();

        // Wait up to 3s for the child hook shell PID to be written.
        let mut child_hook_pid = 0u32;
        for _ in 0..60 {
            if let Ok(txt) = fs::read_to_string(&ready_file) {
                if let Ok(p) = txt.trim().parse::<u32>() {
                    child_hook_pid = p;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(child_hook_pid > 1, "child hook process did not start");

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
