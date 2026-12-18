//! Agent `SessionStart` hook management & runtime `kore skill hook-env` context emitter.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

pub const HOOK_COMMAND: &str = "kore skill hook-env";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookState {
    Installed,
    Missing,
    Unreadable,
    DanglingSymlink,
}

impl HookState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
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
}

pub fn candidate_hook_targets_in(home: &Path) -> Vec<AgentHookTarget> {
    vec![
        AgentHookTarget {
            agent: "claude",
            path: home.join(".claude").join("settings.json"),
            create_parent: true,
        },
        AgentHookTarget {
            agent: "codex",
            path: home.join(".codex").join("hooks.json"),
            create_parent: false,
        },
        AgentHookTarget {
            agent: "gemini",
            path: home.join(".gemini").join("settings.json"),
            create_parent: false,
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

fn entry_has_kore_hook(entry: &Value) -> bool {
    if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
        if cmd.contains(HOOK_COMMAND) {
            return true;
        }
    }
    if let Some(arr) = entry.get("hooks").and_then(Value::as_array) {
        for h in arr {
            if let Some(cmd) = h.get("command").and_then(Value::as_str) {
                if cmd.contains(HOOK_COMMAND) {
                    return true;
                }
            }
        }
    }
    false
}

/// Check if a parsed settings JSON value already contains our `SessionStart` hook.
pub fn has_session_start_hook(doc: &Value) -> bool {
    doc.get("hooks")
        .and_then(|h| h.get("SessionStart"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().any(entry_has_kore_hook))
        .unwrap_or(false)
}

/// Pure, idempotent JSON merger for `hooks.SessionStart`.
/// Preserves all existing top-level keys, other hook events, and existing user `SessionStart` hooks.
/// Returns `Ok(changed)` where `changed` is `false` if already present.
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

    if list.iter().any(entry_has_kore_hook) {
        return Ok(false);
    }

    let hook_item = if agent == "codex" {
        json!({
            "hooks": [{
                "type": "command",
                "command": HOOK_COMMAND,
                "timeout": 5,
                "statusMessage": "Loading Kore terminal context",
            }]
        })
    } else {
        json!({
            "hooks": [{
                "type": "command",
                "command": HOOK_COMMAND,
                "timeout": 5,
            }]
        })
    };

    list.push(hook_item);
    Ok(true)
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
    if has_session_start_hook(&doc) {
        HookState::Installed
    } else {
        HookState::Missing
    }
}

/// Atomically install/merge the `SessionStart` hook into `path`.
/// Never clobbers malformed JSON, unrelated user hooks, or dangling symlinks.
pub fn install_hook_file(path: &Path, agent: &str, create_parent: bool) -> Result<&'static str> {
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
        return Ok("already installed");
    }

    let tmp = path.with_extension("json.kore.tmp");
    let content = serde_json::to_string_pretty(&doc)? + "\n";
    fs::write(&tmp, content).with_context(|| format!("write temp hook {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok("installed")
}

/// Hidden `kore skill hook-env` subcommand invoked by agent `SessionStart` hooks.
/// Emits concise REX-style Kore terminal context when `KORE_BLOCK` is set; silent otherwise.
pub fn hook_env() {
    let block = std::env::var("KORE_BLOCK").unwrap_or_default();
    let block = block.trim();
    if block.is_empty() {
        return;
    }
    let server = std::env::var("KORE_SERVER").unwrap_or_default();
    let host = std::env::var("KORE_HOST").unwrap_or_default();
    let mut env_parts = Vec::new();
    if !server.trim().is_empty() {
        env_parts.push(format!("KORE_SERVER={}", server.trim()));
    }
    env_parts.push(format!("KORE_BLOCK={block}"));
    if !host.trim().is_empty() {
        env_parts.push(format!("KORE_HOST={}", host.trim()));
    }
    println!("You're running in a Kore terminal.");
    println!("{}", env_parts.join(" "));
    println!(
        "CLI: `kore ls`, `kore new`, `kore run --wait -- <cmd>`, `kore send <block> <text> --enter`, \
         `kore send-key <block> C-c`, `kore capture <block>`, \
         `kore split/focus/zoom/move/swap/resize/layout`, `kore cp :remote local`, \
         `kore forward add <port> <host:port>`, `kore open <url>`, `kore wait <block>`."
    );
    println!("Run `kore skill show` for full Kore v2 CLI reference.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_session_start_hook_preserves_user_hooks_and_is_idempotent() {
        let mut doc = json!({
            "theme": "dark",
            "hooks": {
                "PreToolUse": [{"hooks": [{"type": "command", "command": "echo pre"}]}],
                "SessionStart": [
                    {"hooks": [{"type": "command", "command": "echo user-init"}]}
                ]
            }
        });

        assert!(merge_session_start_hook(&mut doc, "claude").unwrap());
        assert!(has_session_start_hook(&doc));
        let ss = doc["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 2);
        assert_eq!(ss[0]["hooks"][0]["command"], "echo user-init");
        assert_eq!(ss[1]["hooks"][0]["command"], HOOK_COMMAND);
        assert_eq!(doc["theme"], "dark");
        assert_eq!(doc["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);

        // Second merge is a clean idempotent no-op
        assert!(!merge_session_start_hook(&mut doc, "claude").unwrap());
        assert_eq!(doc["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn install_hook_file_roundtrip_and_refuses_corrupt_json() {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-hooks-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let claude_path = dir.join(".claude").join("settings.json");
        let codex_path = dir.join(".codex").join("hooks.json");

        // Codex skipped when ~/.codex does not exist
        let res = install_hook_file(&codex_path, "codex", false).unwrap();
        assert!(res.starts_with("skipped"));
        assert!(!codex_path.exists());

        // Claude creates dir and installs hook
        assert_eq!(install_hook_file(&claude_path, "claude", true).unwrap(), "installed");
        assert_eq!(inspect_hook_file(&claude_path), HookState::Installed);
        assert_eq!(
            install_hook_file(&claude_path, "claude", true).unwrap(),
            "already installed"
        );

        // Corrupt JSON is never clobbered
        let bad_path = dir.join(".gemini").join("settings.json");
        fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
        fs::write(&bad_path, "{ not valid json").unwrap();
        assert!(install_hook_file(&bad_path, "gemini", false).is_err());
        assert_eq!(fs::read_to_string(&bad_path).unwrap(), "{ not valid json");
        assert_eq!(inspect_hook_file(&bad_path), HookState::Unreadable);

        let _ = fs::remove_dir_all(&dir);
    }
}
