//! Agent lifecycle hook management (`kore hooks [status|install|uninstall|run]`)
//! and runtime `kore __internal {session-start,hook-event}` emitters.
//!
//! Backed by the unified `kore_daemon::agent_inject` `AgentProfile` registry
//! (`claude`, `codex`, `agy`, `generic`).

#[cfg(any(target_os = "linux", test))]
use std::fs;
use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use kore_daemon::agent_inject::{
    build_hook_event_osc, inspect_agent_integrations, install_agent_integrations,
    uninstall_agent_integrations, IntegrationReport,
};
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
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_shared_background_ancestor_cmdline(cmdline: &str) -> bool {
    cmdline.contains("codex app-server")
        || cmdline.contains("claude bg-spare")
        || cmdline.contains("--bg-pty-host")
}

#[cfg(target_os = "linux")]
fn detect_shared_background_host() -> bool {
    let mut pid = std::process::id();
    for _ in 0..16 {
        if pid <= 1 {
            break;
        }
        if let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline")) {
            let cmd = String::from_utf8_lossy(&raw).replace('\0', " ");
            if is_shared_background_ancestor_cmdline(&cmd) {
                return true;
            }
        }
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            break;
        };
        let Some(rparen) = stat.rfind(')') else {
            break;
        };
        let fields: Vec<&str> = stat[rparen + 1..].split_whitespace().collect();
        let Some(ppid) = fields.get(1).and_then(|s| s.parse::<u32>().ok()) else {
            break;
        };
        if ppid == pid {
            break;
        }
        pid = ppid;
    }
    false
}

#[cfg(not(target_os = "linux"))]
fn detect_shared_background_host() -> bool {
    false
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

/// Hidden `kore __internal session-start` entrypoint invoked by agent `SessionStart` hooks.
/// Emits 0 bytes outside Kore; warns when running under a shared background process host.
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

    if let Some(payload) = read_optional_stdin_json() {
        let osc_tok = std::env::var("KORE_OSC7577_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("OSC7577_TOKEN").ok());
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|p| p.to_str().map(ToString::to_string));
        let osc = build_hook_event_osc(
            agent.unwrap_or("generic"),
            "session-start",
            Some(&payload),
            osc_tok.as_deref(),
            std::process::id(),
            cwd.as_deref(),
        );
        write_osc_bytes(&osc, false);
    }

    println!("You're running in a Kore terminal.");
    if !server.trim().is_empty() {
        println!("KORE_SERVER={}", server.trim());
    }
    if !host.trim().is_empty() {
        println!("KORE_HOST={}", host.trim());
    }
    if !session.trim().is_empty() {
        println!("KORE_SESSION={}", session.trim());
    }
    if !window.trim().is_empty() {
        println!("KORE_WINDOW={}", window.trim());
    }
    if pane_known {
        println!("KORE_BLOCK={block}");
    }
    println!();
    if pane_known {
        println!(
            "KORE_BLOCK identifies your terminal pane. Run `kore whoami --json` for full \
             host/session info, or pass `-S HOST` / `--node IP` to work on other machines."
        );
    } else {
        println!(
            "Note: running inside a shared background agent process; do not rely on $KORE_BLOCK \
             or `kore whoami` to locate your pane. Pass explicit block IDs from `kore ls`."
        );
    }
    println!(
        "Use `kore` to manage sessions/windows/blocks, run commands (`kore run --wait -- <cmd>`), \
         inspect output (`kore capture`), send keys (`kore send-key`), arrange splits \
         (`kore split/focus/zoom/move/swap/resize`), copy files (`kore cp`), and forward ports (`kore forward`)."
    );
    println!("The kore skill (/kore) has full examples; or run `kore skill show`.");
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
    let osc = build_hook_event_osc(
        &eff_agent,
        event,
        payload.as_ref(),
        osc_tok.as_deref(),
        std::process::id(),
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
        let agy = profile_by_kind(AgentKind::Agy);
        let claude_path = claude.hook_path(&dir).unwrap();
        let codex_path = codex.hook_path(&dir).unwrap();
        let agy_path = agy.hook_path(&dir).unwrap();

        assert!(install_hook_file(&codex_path, codex, false).unwrap().starts_with("skipped"));
        assert_eq!(install_hook_file(&claude_path, claude, true).unwrap(), "installed");
        assert_eq!(inspect_hook_file(&claude_path, claude), FileInstallState::Current);
        assert_eq!(remove_hook_file(&claude_path, false).unwrap(), "removed");
        assert_eq!(inspect_hook_file(&claude_path, claude), FileInstallState::Missing);

        fs::create_dir_all(agy_path.parent().unwrap()).unwrap();
        fs::write(&agy_path, "{ not valid json").unwrap();
        assert!(install_hook_file(&agy_path, agy, false).is_err());
        assert_eq!(inspect_hook_file(&agy_path, agy), FileInstallState::Unreadable);

        assert!(is_shared_background_ancestor_cmdline("/usr/bin/codex app-server --stdio"));
        assert!(!is_shared_background_ancestor_cmdline("/bin/bash -l"));
        let _ = fs::remove_dir_all(&dir);
    }
}
