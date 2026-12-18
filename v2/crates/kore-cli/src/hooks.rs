//! Agent `SessionStart` hook management & runtime `kore __internal session-start` emitter.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

pub const LEGACY_HOOK_MARKER: &str = "kore skill hook-env";
pub const V2_HOOK_MARKER: &str = "kore __internal session-start";

pub fn hook_command_for(agent: &str) -> String {
    format!("/bin/sh -c 'kore __internal session-start --agent {agent} 2>/dev/null || true'")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookState {
    Current,
    Outdated,
    Missing,
    Unreadable,
    DanglingSymlink,
}

impl HookState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Missing => "missing",
            Self::Unreadable => "unreadable",
            Self::DanglingSymlink => "dangling",
        }
    }
}

pub struct AgentHookTarget {
    pub agent: &'static str,
    pub path: PathBuf,
    pub create_parent: bool,
    pub mode_0600: bool,
}

pub fn candidate_hook_targets_in(home: &Path) -> Vec<AgentHookTarget> {
    vec![
        AgentHookTarget {
            agent: "claude",
            path: home.join(".claude").join("settings.json"),
            create_parent: true,
            mode_0600: false,
        },
        AgentHookTarget {
            agent: "codex",
            path: home.join(".codex").join("hooks.json"),
            create_parent: false,
            mode_0600: true,
        },
        AgentHookTarget {
            agent: "gemini",
            path: home.join(".gemini").join("settings.json"),
            create_parent: false,
            mode_0600: false,
        },
    ]
}

pub fn is_dangling_symlink(path: &Path) -> bool {
    path.symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
        && !path.exists()
}

pub fn has_dangling_symlink(path: &Path) -> bool {
    path.ancestors().take(4).any(is_dangling_symlink)
}

fn entry_kore_hook_kind(entry: &Value) -> Option<HookState> {
    let check = |cmd: &str| -> Option<HookState> {
        if cmd.contains(V2_HOOK_MARKER) {
            Some(HookState::Current)
        } else if cmd.contains(LEGACY_HOOK_MARKER) {
            Some(HookState::Outdated)
        } else {
            None
        }
    };
    if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
        if let Some(st) = check(cmd) {
            return Some(st);
        }
    }
    if let Some(arr) = entry.get("hooks").and_then(Value::as_array) {
        for h in arr {
            if let Some(cmd) = h.get("command").and_then(Value::as_str) {
                if let Some(st) = check(cmd) {
                    return Some(st);
                }
            }
        }
    }
    None
}

pub fn classify_session_start_hook(doc: &Value) -> HookState {
    let Some(arr) = doc
        .get("hooks")
        .and_then(|h| h.get("SessionStart"))
        .and_then(Value::as_array)
    else {
        return HookState::Missing;
    };
    let mut found_outdated = false;
    for entry in arr {
        match entry_kore_hook_kind(entry) {
            Some(HookState::Current) => return HookState::Current,
            Some(HookState::Outdated) => found_outdated = true,
            _ => {}
        }
    }
    if found_outdated { HookState::Outdated } else { HookState::Missing }
}

/// Pure, idempotent JSON merger for `hooks.SessionStart`.
/// Upgrades legacy `kore skill hook-env` in-place while preserving all user hooks.
pub fn merge_session_start_hook(doc: &mut Value, agent: &str) -> Result<bool> {
    let root = doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("settings JSON root must be an object"))?;

    if !root.contains_key("hooks") {
        root.insert("hooks".into(), json!({}));
    }
    let hooks_obj = root
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("existing 'hooks' field is not a JSON object"))?;

    if !hooks_obj.contains_key("SessionStart") {
        hooks_obj.insert("SessionStart".into(), json!([]));
    }
    let list = hooks_obj
        .get_mut("SessionStart")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("existing 'hooks.SessionStart' field is not a JSON array"))?;

    if list.iter().any(|e| entry_kore_hook_kind(e) == Some(HookState::Current)) {
        return Ok(false);
    }
    // Remove legacy Kore entries before adding v2 entry (keeps user entries intact).
    list.retain(|e| entry_kore_hook_kind(e).is_none());

    let cmd = hook_command_for(agent);
    let hook_item = if agent == "codex" {
        json!({
            "hooks": [{
                "type": "command",
                "command": cmd,
                "timeout": 5,
                "statusMessage": "Loading Kore terminal context",
            }]
        })
    } else {
        json!({
            "hooks": [{
                "type": "command",
                "command": cmd,
                "timeout": 5,
            }]
        })
    };

    list.push(hook_item);
    Ok(true)
}

/// Remove only Kore-owned entries from `hooks.SessionStart`, preserving all user entries.
pub fn remove_session_start_hook(doc: &mut Value) -> Result<bool> {
    let Some(list) = doc
        .get_mut("hooks")
        .and_then(|h| h.get_mut("SessionStart"))
        .and_then(Value::as_array_mut)
    else {
        return Ok(false);
    };
    let before = list.len();
    list.retain(|e| entry_kore_hook_kind(e).is_none());
    Ok(list.len() < before)
}

pub fn inspect_hook_file(path: &Path) -> HookState {
    if has_dangling_symlink(path) {
        return HookState::DanglingSymlink;
    }
    if !path.exists() {
        return HookState::Missing;
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return HookState::Unreadable;
    };
    if raw.trim().is_empty() {
        return HookState::Missing;
    }
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return HookState::Unreadable;
    };
    classify_session_start_hook(&doc)
}

fn write_json_atomic(path: &Path, doc: &Value, mode_0600: bool) -> Result<()> {
    let tmp = path.with_extension("json.kore.tmp");
    let content = serde_json::to_string_pretty(doc)? + "\n";
    fs::write(&tmp, content).with_context(|| format!("write temp hook {}", tmp.display()))?;
    #[cfg(unix)]
    if mode_0600 {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

/// Atomically install/upgrade the `SessionStart` hook into `path`.
pub fn install_hook_file(
    path: &Path,
    agent: &str,
    create_parent: bool,
    mode_0600: bool,
) -> Result<&'static str> {
    if has_dangling_symlink(path) {
        return Ok("skipped (dangling symlink)");
    }
    let Some(parent) = path.parent() else {
        return Err(anyhow!("invalid hook path {}", path.display()));
    };
    if !parent.exists() {
        if create_parent {
            fs::create_dir_all(parent)
                .with_context(|| format!("create hook dir {}", parent.display()))?;
        } else {
            return Ok("skipped (agent dir not present)");
        }
    }

    let mut doc: Value = if path.exists() {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("read hook file {}", path.display()))?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw)
                .with_context(|| format!("refusing to overwrite invalid JSON in {}", path.display()))?
        }
    } else {
        json!({})
    };

    let changed = merge_session_start_hook(&mut doc, agent)?;
    if !changed && path.exists() {
        return Ok("current");
    }
    write_json_atomic(path, &doc, mode_0600)?;
    Ok("installed")
}

/// Remove Kore-owned `SessionStart` hook entry from `path`, keeping all user settings intact.
pub fn remove_hook_file(path: &Path, mode_0600: bool) -> Result<&'static str> {
    if has_dangling_symlink(path) || !path.exists() {
        return Ok("absent");
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("read hook file {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok("absent");
    }
    let mut doc: Value = serde_json::from_str(&raw)
        .with_context(|| format!("refusing to modify invalid JSON in {}", path.display()))?;
    if !remove_session_start_hook(&mut doc)? {
        return Ok("absent");
    }
    write_json_atomic(path, &doc, mode_0600)?;
    Ok("removed")
}

/// Detect whether the current process descends from a shared background agent pool
/// where `$KORE_BLOCK` may belong to another pane (`pane_known = false`).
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

/// Hidden `kore __internal session-start` entrypoint invoked by agent `SessionStart` hooks.
/// Emits 0 bytes outside Kore; warns when running under a shared background process host.
pub fn session_start(_agent: Option<&str>) {
    let block = std::env::var("KORE_BLOCK").unwrap_or_default();
    let block = block.trim();
    if block.is_empty() {
        return;
    }
    let server = std::env::var("KORE_SERVER").unwrap_or_default();
    let host = std::env::var("KORE_HOST").unwrap_or_default();
    let pane_known = !detect_shared_background_host();

    println!("You're running in a Kore terminal.");
    if !server.trim().is_empty() {
        println!("KORE_SERVER={}", server.trim());
    }
    if pane_known {
        println!("KORE_BLOCK={block}");
    }
    if !host.trim().is_empty() {
        println!("KORE_HOST={}", host.trim());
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
        "Use `kore` to create panes, run commands (`kore run --wait -- <cmd>`), inspect output \
         (`kore capture`), arrange splits (`kore split/focus/zoom/move/swap/resize`), copy files \
         (`kore cp`), and forward ports (`kore forward`)."
    );
    println!("The kore skill (/kore) has full examples; or run `kore skill show`.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_upgrades_legacy_preserves_user_hooks_and_removes_cleanly() {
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

        assert_eq!(classify_session_start_hook(&doc), HookState::Outdated);
        assert!(merge_session_start_hook(&mut doc, "claude").unwrap());
        assert_eq!(classify_session_start_hook(&doc), HookState::Current);
        let ss = doc["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 2);
        assert_eq!(ss[0]["hooks"][0]["command"], "echo user-init");
        assert!(ss[1]["hooks"][0]["command"].as_str().unwrap().contains(V2_HOOK_MARKER));

        // Second merge is an idempotent no-op
        assert!(!merge_session_start_hook(&mut doc, "claude").unwrap());

        // Remove leaves user hook intact
        assert!(remove_session_start_hook(&mut doc).unwrap());
        assert_eq!(classify_session_start_hook(&doc), HookState::Missing);
        let ss_after = doc["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(ss_after.len(), 1);
        assert_eq!(ss_after[0]["hooks"][0]["command"], "echo user-init");
    }

    #[test]
    fn install_and_remove_hook_file_protect_corrupt_json() {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-hooks-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let claude_path = dir.join(".claude").join("settings.json");
        let codex_path = dir.join(".codex").join("hooks.json");

        assert!(install_hook_file(&codex_path, "codex", false, true).unwrap().starts_with("skipped"));
        assert_eq!(install_hook_file(&claude_path, "claude", true, false).unwrap(), "installed");
        assert_eq!(inspect_hook_file(&claude_path), HookState::Current);
        assert_eq!(remove_hook_file(&claude_path, false).unwrap(), "removed");
        assert_eq!(inspect_hook_file(&claude_path), HookState::Missing);

        let bad_path = dir.join(".gemini").join("settings.json");
        fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
        fs::write(&bad_path, "{ not valid json").unwrap();
        assert!(install_hook_file(&bad_path, "gemini", false, false).is_err());
        assert_eq!(inspect_hook_file(&bad_path), HookState::Unreadable);

        assert!(is_shared_background_ancestor_cmdline("/usr/bin/codex app-server --stdio"));
        assert!(!is_shared_background_ancestor_cmdline("/bin/bash -l"));
        let _ = fs::remove_dir_all(&dir);
    }
}
