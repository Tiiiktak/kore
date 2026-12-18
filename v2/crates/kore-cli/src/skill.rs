//! Agent skill guide & installer (`kore skill [show|status|install|hook-env]`).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::json;

use crate::hooks::{
    candidate_hook_targets_in, has_dangling_symlink, inspect_hook_file, install_hook_file,
};

pub const KORE_SKILL_GUIDE: &str = r#"---
name: kore
description: Use the kore v2 CLI to manage multi-host terminals, run commands, send keys, capture output, transfer files, forward ports, and stream live events across Kore v2 daemons and relays.
---

# Kore v2 CLI Guide

When running inside a Kore terminal, `KORE_BLOCK`, `KORE_HOST`, and `KORE_SERVER` identify your active pane and daemon.
Without `-S/--server`, `kore` auto-discovers: `KORE_SERVER` -> local `<runtime_dir>/daemon.sock` (zero-token UDS) -> default host in `~/.config/kore/hosts.json` -> `http://127.0.0.1:8198`.

## Global Flags
- `-S, --server <alias|url>` — host alias from `hosts.json`, `http(s)://...`, or `unix:///path/to/daemon.sock`
- `-T, --token <TOKEN>` — Bearer auth token (optional over local `0600` UDS; env `KORE_TOKEN`)
- `--json` — machine-readable JSON output

## Terminal Multiplexer Commands
- `kore ls [--node IP] [--json]` — list terminal blocks (`list` alias)
- `kore new [--name NAME] [--cwd DIR] [--node IP] [--ephemeral] [-- CMD...]` — create a new terminal block
- `kore run [--name NAME] [--cwd DIR] [--node IP] [--wait] [--ephemeral] -- CMD...` — spawn a block running a command (`--wait` streams output & exits with child exit code)
- `kore attach <target> [--node IP] [--relay-host HOST_ID]` — raw TTY attach over unified WS v2 (`Ctrl-]` to detach)
- `kore send <target> [text] [--enter|--submit] [--raw] [--node IP]` — send text (reads stdin if `text` omitted)
- `kore send-key <target> <keys...> [--node IP]` — send named keys (`Enter`, `Tab`, `Esc`, `BSpace`, `Space`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PgUp`, `PgDn`, `C-a`..`C-z`, `M-x`)
- `kore capture <target> [--lines 200] [--ansi] [--screen] [--node IP]` — capture viewport or scrollback
- `kore wake <target> [--node IP]` — wake a dormant block restored from checkpoint
- `kore kill <target> [--node IP]` — terminate a terminal block
- `kore wait <target> [--timeout SECS] [--node IP]` — wait until block exits and return its exit code

## Layout & Split-Tree Commands
- `kore layout [--json]` — print the authoritative split layout tree
- `kore split [--dir right|down|left|up] [--ratio 0.5] [--target <block>] [--new-block <block>] [--cwd DIR] [--name NAME] [--node IP]` — split a pane (auto-spawns a new block unless `--new-block` is set)
- `kore focus <target>` — focus a `block_id` or directional/cycle target (`left|right|up|down|next|prev`)
- `kore zoom [block]` — toggle zoom on a block (defaults to focused block)
- `kore move <block> <target> [--dir right|down|left|up]` — move a block relative to another block
- `kore swap <block_a> <block_b>` — swap two blocks in-place
- `kore resize [block] [--dir right|down|left|up] [--delta 0.05] [--ratio 0.5]` — adjust a split ratio

## Files, Tunnels, Events, Hosts & Raw API
- `kore cp :remote/path local/path [--node IP]` — download remote file via `/api/v2/fs/readb`
- `kore cp local/path :remote/path [--node IP]` — chunked upload via `/api/v2/fs/upload`
- `kore forward list [--node IP]` (`fwd` alias) — list active TCP tunnels
- `kore forward add <listen_port> <target_host:port> [--node IP]` — create TCP port forward
- `kore forward rm <id> [--node IP]` — remove TCP port forward
- `kore open <url>` — broadcast `open_url` to connected browser/workbench clients
- `kore events` — stream live WS v2 `events_sub` JSON lines until Ctrl-C
- `kore hosts [list | add <alias> <url> [--token T] [--node-ip IP] [--default] | rm <alias> | default <alias>]` — manage `~/.config/kore/hosts.json` and view cluster/relay hosts
- `kore api <METHOD> <PATH> [--data JSON]` — call any `/api/v2/*` endpoint directly
- `kore whoami` — show resolved server, transport source, `KORE_BLOCK`, and host info
- `kore skill [show | status | install]` — inspect or install Kore skill & `SessionStart` hooks
"#;

pub fn show() {
    print!("{KORE_SKILL_GUIDE}");
}

fn candidate_skill_paths_in(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("claude", home.join(".claude").join("skills").join("kore").join("SKILL.md")),
        ("codex", home.join(".codex").join("skills").join("kore").join("SKILL.md")),
        ("gemini", home.join(".gemini").join("skills").join("kore").join("SKILL.md")),
    ]
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

pub fn status(json_out: bool) {
    let home = home_dir();
    let skills = candidate_skill_paths_in(&home);
    let hooks = candidate_hook_targets_in(&home);

    if json_out {
        let mut rows = Vec::new();
        for ((agent, spath), htarget) in skills.iter().zip(hooks.iter()) {
            let s_state = if has_dangling_symlink(spath) {
                "dangling"
            } else if spath.exists() {
                "installed"
            } else {
                "missing"
            };
            let h_state = inspect_hook_file(&htarget.path);
            rows.push(json!({
                "agent": agent,
                "skill_status": s_state,
                "skill_path": spath.display().to_string(),
                "hook_status": h_state.as_str(),
                "hook_path": htarget.path.display().to_string(),
            }));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": true, "agents": rows }))
                .unwrap_or_default()
        );
        return;
    }

    println!("{:<8} {:<10} {:<10} PATHS", "AGENT", "SKILL", "HOOK");
    for ((agent, spath), htarget) in skills.iter().zip(hooks.iter()) {
        let s_state = if has_dangling_symlink(spath) {
            "dangling"
        } else if spath.exists() {
            "installed"
        } else {
            "missing"
        };
        let h_state = inspect_hook_file(&htarget.path);
        println!(
            "{agent:<8} {s_state:<10} {:<10} {} | {}",
            h_state.as_str(),
            spath.display(),
            htarget.path.display()
        );
    }
}

pub fn install() -> Result<()> {
    let home = home_dir();

    // Install SessionStart hooks FIRST so we know whether ~/.codex and ~/.gemini
    // already existed on the host before creating skill directories.
    for target in candidate_hook_targets_in(&home) {
        match install_hook_file(&target.path, target.agent, target.create_parent) {
            Ok(outcome) => {
                println!(
                    "hook  {:<8} {:<28} -> {}",
                    target.agent,
                    outcome,
                    target.path.display()
                );
            }
            Err(e) => {
                eprintln!("hook  {:<8} skipped ({e})", target.agent);
            }
        }
    }

    for (agent, path) in candidate_skill_paths_in(&home) {
        if has_dangling_symlink(&path) {
            eprintln!("skill {agent:<8} skipped (dangling symlink {})", path.display());
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create skill dir {}", parent.display()))?;
        }
        let tmp = path.with_extension("md.tmp");
        fs::write(&tmp, KORE_SKILL_GUIDE)
            .with_context(|| format!("write temp skill {}", tmp.display()))?;
        fs::rename(&tmp, &path)
            .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
        println!("skill {agent:<8} installed                    -> {}", path.display());
    }
    Ok(())
}
