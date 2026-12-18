//! Two-layer Rex-parity Agent skill guide & installer (`kore skill [show|status|setup|remove]`).
//!
//! Writes a compact ~90-token `SKILL.md` v2 thin stub carrying ownership metadata that
//! delegates to `kore __internal skill` so upgrading the binary automatically updates every
//! agent's guide with zero prompt drift and strict `foreign` file protection.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::json;

use crate::hooks::{
    candidate_hook_targets_in, has_dangling_symlink, inspect_hook_file, install_hook_file,
    remove_hook_file,
};

pub const OWNERSHIP_MARKER: &str = r#"<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->"#;

pub const KORE_SKILL_STUB_V2: &str = r#"---
name: kore
description: Use the kore CLI to manage multi-host sessions, tabs, split panes, commands, terminal output, file transfer, and port forwards.
metadata:
  kore-stub: "2"
---
<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->

Run `kore __internal skill` and follow the guide it prints. The guide comes from
the installed Kore CLI, so it describes the commands available in that version.

If the command fails, start with `kore whoami --json`, then use `kore --help`
and `kore COMMAND --help`.
"#;

pub const KORE_SKILL_GUIDE: &str = r#"# Kore v2 CLI Guide

When running inside a Kore terminal, `KORE_BLOCK`, `KORE_HOST`, and `KORE_SERVER` identify your active pane and daemon.
Without `-S/--server`, `kore` auto-discovers: `KORE_SERVER` -> local `<runtime_dir>/daemon.sock` (zero-token UDS) -> default host in `~/.config/kore/hosts.json` -> `http://127.0.0.1:8198`.
Passing `-S HOST` clears inherited local `KORE_BLOCK` so remote commands never target a local pane by mistake.

## Global Flags & 5-Level Exit Codes
- `-S, --server <alias|url>` — host alias from `hosts.json`, `http(s)://...`, or `unix:///path/to/daemon.sock`
- `-T, --token <TOKEN>` — Bearer auth token (optional over local `0600` UDS; env `KORE_TOKEN`)
- `--json` — machine-readable JSON output
- Exit codes: `0` ok | `1` runtime/server error | `2` usage/bad args | `3` target not found | `4` unreachable/auth/timeout (`run --wait` and `wait` pass through the child exit code)

## Terminal Multiplexer Commands
- `kore ls [--node IP] [--json]` — list terminal blocks (`list` alias)
- `kore new [--name NAME] [--cwd DIR] [--node IP] [--ephemeral] [-- CMD...]` — create a new terminal block
- `kore run [--name NAME] [--cwd DIR] [--node IP] [--wait] [--keep] [--ephemeral] -- CMD...` — run a command (`--wait` streams output, auto-removes temporary block on exit unless `--keep` is passed, and returns child exit code)
- `kore attach <target> [--node IP] [--relay-host HOST_ID]` — raw TTY attach over unified WS v2 (`Ctrl-]` to detach)
- `kore send <target> [text] [--enter|--submit] [--raw] [--node IP]` — send literal text (reads stdin if omitted)
- `kore send-key <target> <keys...> [--node IP]` — send named keys (`Enter`, `Tab`, `Esc`, `BSpace`, `Space`, `Up/Down/Left/Right`, `Home/End`, `PgUp/PgDn`, `C-a`..`C-z`, `M-x`)
- `kore capture <target> [--lines 200] [--ansi] [--screen] [--node IP]` — capture viewport or scrollback
- `kore wake <target> [--node IP]` — wake a dormant block restored from checkpoint
- `kore kill <target> [--node IP]` — terminate a terminal block
- `kore wait <target> [--timeout SECS] [--node IP]` — wait until block exits and return its exit code

## Layout & Split-Tree Commands
- `kore layout [--json]` — print the authoritative split layout tree
- `kore split [--dir right|down|left|up] [--ratio 0.5] [--target <block>] [--new-block <block>] [--cwd DIR] [--name NAME] [--node IP]`
- `kore focus <target>` — focus a `block_id` or direction (`left|right|up|down|next|prev`)
- `kore zoom [block]` — toggle zoom on a block (defaults to focused block)
- `kore move <block> <target> [--dir right|down|left|up]` — move a block relative to another
- `kore swap <block_a> <block_b>` — swap two blocks in-place
- `kore resize [block] [--dir right|down|left|up] [--delta 0.05] [--ratio 0.5]` — adjust split ratio

## Files, Tunnels, Events, Hosts & Raw API
- `kore cp :remote/path local/path [--node IP]` / `kore cp local/path :remote/path [--node IP]`
- `kore forward [list | add <listen_port> <target_host:port> | rm <id>] [--node IP]` (`fwd` alias)
- `kore open <url>` — broadcast `open_url` to connected browser/workbench clients
- `kore events` — stream live WS v2 `events_sub` NDJSON lines until Ctrl-C
- `kore hosts [list | add <alias> <url> [--token T] [--node-ip IP] [--default] | rm <alias> | default <alias>]`
- `kore api <METHOD> <PATH> [--data JSON]` — call any `/api/v2/*` endpoint directly
- `kore whoami [--json]` — show resolved server, transport source, `KORE_BLOCK`, and host info
- `kore skill [show | status | setup [--force] | remove [--force]]` — inspect/install/remove skill stubs & `SessionStart` hooks
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillFileState {
    Current,
    Outdated,
    Missing,
    Foreign,
    Unreadable,
    Dangling,
}

impl SkillFileState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Missing => "missing",
            Self::Foreign => "foreign",
            Self::Unreadable => "unreadable",
            Self::Dangling => "dangling",
        }
    }
}

pub struct SkillTarget {
    pub agent: &'static str,
    pub path: PathBuf,
    pub detect_dir: PathBuf,
    pub always_create: bool,
}

pub fn show() {
    print!("{KORE_SKILL_GUIDE}");
}

fn candidate_skill_targets_in(home: &Path) -> Vec<SkillTarget> {
    vec![
        SkillTarget {
            agent: "claude",
            path: home.join(".claude").join("skills").join("kore").join("SKILL.md"),
            detect_dir: home.join(".claude"),
            always_create: true,
        },
        SkillTarget {
            agent: "agents",
            path: home.join(".agents").join("skills").join("kore").join("SKILL.md"),
            detect_dir: home.join(".codex"),
            always_create: false,
        },
        SkillTarget {
            agent: "gemini",
            path: home.join(".gemini").join("skills").join("kore").join("SKILL.md"),
            detect_dir: home.join(".gemini"),
            always_create: false,
        },
        SkillTarget {
            agent: "opencode",
            path: home.join(".config").join("opencode").join("skills").join("kore").join("SKILL.md"),
            detect_dir: home.join(".config").join("opencode"),
            always_create: false,
        },
        SkillTarget {
            agent: "pi",
            path: home.join(".pi").join("agent").join("skills").join("kore").join("SKILL.md"),
            detect_dir: home.join(".pi"),
            always_create: false,
        },
    ]
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

pub fn inspect_skill_file(path: &Path) -> SkillFileState {
    if has_dangling_symlink(path) {
        return SkillFileState::Dangling;
    }
    if !path.exists() {
        return SkillFileState::Missing;
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return SkillFileState::Unreadable;
    };
    if raw == KORE_SKILL_STUB_V2 {
        SkillFileState::Current
    } else if raw.contains(OWNERSHIP_MARKER)
        || raw.contains("kore-stub:")
        || raw.contains("# Kore v2 CLI Guide")
    {
        SkillFileState::Outdated
    } else {
        SkillFileState::Foreign
    }
}

pub fn install_skill_file(path: &Path, force: bool) -> Result<&'static str> {
    match inspect_skill_file(path) {
        SkillFileState::Dangling => return Ok("skipped (dangling symlink)"),
        SkillFileState::Current => return Ok("current"),
        SkillFileState::Foreign if !force => return Ok("skipped (foreign file; use --force)"),
        SkillFileState::Unreadable if !force => return Ok("skipped (unreadable; use --force)"),
        _ => {}
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create skill dir {}", parent.display()))?;
    }
    let tmp = path.with_extension("md.kore.tmp");
    fs::write(&tmp, KORE_SKILL_STUB_V2)
        .with_context(|| format!("write temp skill {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok("installed")
}

pub fn remove_skill_file(path: &Path, force: bool) -> Result<&'static str> {
    match inspect_skill_file(path) {
        SkillFileState::Missing | SkillFileState::Dangling => return Ok("absent"),
        SkillFileState::Foreign if !force => return Ok("skipped (foreign file; use --force)"),
        SkillFileState::Unreadable if !force => return Ok("skipped (unreadable; use --force)"),
        _ => {}
    }
    fs::remove_file(path).with_context(|| format!("remove skill {}", path.display()))?;
    Ok("removed")
}

pub fn status(json_out: bool) {
    let home = home_dir();
    let skills = candidate_skill_targets_in(&home);
    let hooks = candidate_hook_targets_in(&home);

    if json_out {
        let s_rows: Vec<_> = skills
            .iter()
            .map(|t| {
                json!({
                    "agent": t.agent,
                    "status": inspect_skill_file(&t.path).as_str(),
                    "path": t.path.display().to_string(),
                })
            })
            .collect();
        let h_rows: Vec<_> = hooks
            .iter()
            .map(|t| {
                json!({
                    "agent": t.agent,
                    "status": inspect_hook_file(&t.path).as_str(),
                    "path": t.path.display().to_string(),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": true, "skills": s_rows, "hooks": h_rows }))
                .unwrap_or_default()
        );
        return;
    }

    println!("{:<6} {:<10} {:<11} PATH", "KIND", "AGENT", "STATUS");
    for t in &skills {
        println!(
            "{:<6} {:<10} {:<11} {}",
            "skill",
            t.agent,
            inspect_skill_file(&t.path).as_str(),
            t.path.display()
        );
    }
    for t in &hooks {
        println!(
            "{:<6} {:<10} {:<11} {}",
            "hook",
            t.agent,
            inspect_hook_file(&t.path).as_str(),
            t.path.display()
        );
    }
}

pub fn setup(force: bool) -> Result<()> {
    let home = home_dir();

    for target in candidate_hook_targets_in(&home) {
        match install_hook_file(&target.path, target.agent, target.create_parent, target.mode_0600) {
            Ok(outcome) => println!("hook  {:<10} {:<34} -> {}", target.agent, outcome, target.path.display()),
            Err(e) => eprintln!("hook  {:<10} skipped ({e})", target.agent),
        }
    }

    for target in candidate_skill_targets_in(&home) {
        let should_write = target.always_create
            || target.detect_dir.exists()
            || target.path.exists()
            || (target.agent == "agents" && home.join(".agents").exists());
        if !should_write {
            continue;
        }
        match install_skill_file(&target.path, force) {
            Ok(outcome) => println!("skill {:<10} {:<34} -> {}", target.agent, outcome, target.path.display()),
            Err(e) => eprintln!("skill {:<10} skipped ({e})", target.agent),
        }
    }
    Ok(())
}

pub fn remove(force: bool) -> Result<()> {
    let home = home_dir();
    for target in candidate_hook_targets_in(&home) {
        match remove_hook_file(&target.path, target.mode_0600) {
            Ok(outcome) => println!("hook  {:<10} {:<34} -> {}", target.agent, outcome, target.path.display()),
            Err(e) => eprintln!("hook  {:<10} skipped ({e})", target.agent),
        }
    }
    for target in candidate_skill_targets_in(&home) {
        if !target.path.exists() {
            continue;
        }
        match remove_skill_file(&target.path, force) {
            Ok(outcome) => println!("skill {:<10} {:<34} -> {}", target.agent, outcome, target.path.display()),
            Err(e) => eprintln!("skill {:<10} skipped ({e})", target.agent),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_stub_ownership_protects_foreign_files() {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-skill-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let p = dir.join("skills").join("kore").join("SKILL.md");

        assert_eq!(inspect_skill_file(&p), SkillFileState::Missing);
        assert_eq!(install_skill_file(&p, false).unwrap(), "installed");
        assert_eq!(inspect_skill_file(&p), SkillFileState::Current);
        assert_eq!(install_skill_file(&p, false).unwrap(), "current");

        // Legacy guide detected as outdated and upgraded cleanly
        fs::write(&p, "# Kore v2 CLI Guide\nold").unwrap();
        assert_eq!(inspect_skill_file(&p), SkillFileState::Outdated);
        assert_eq!(install_skill_file(&p, false).unwrap(), "installed");
        assert_eq!(inspect_skill_file(&p), SkillFileState::Current);

        // User-written foreign file is NEVER clobbered or removed without --force
        fs::write(&p, "---\nname: kore\n---\ncustom user skill\n").unwrap();
        assert_eq!(inspect_skill_file(&p), SkillFileState::Foreign);
        assert!(install_skill_file(&p, false).unwrap().starts_with("skipped (foreign"));
        assert!(remove_skill_file(&p, false).unwrap().starts_with("skipped (foreign"));
        assert!(fs::read_to_string(&p).unwrap().contains("custom user skill"));

        // With --force it installs and then cleanly removes
        assert_eq!(install_skill_file(&p, true).unwrap(), "installed");
        assert_eq!(remove_skill_file(&p, false).unwrap(), "removed");
        assert_eq!(inspect_skill_file(&p), SkillFileState::Missing);
        let _ = fs::remove_dir_all(&dir);
    }
}
