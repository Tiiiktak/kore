//! Agent skill & SessionStart hook guide (`kore skill [show|status|install]`).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

pub const KORE_SKILL_GUIDE: &str = r#"---
name: kore
description: Use the kore CLI to manage multi-host terminals, run commands, inspect terminal output, and connect across hosts via Kore v2 daemon/relay.
---

# Kore v2 CLI Guide

You are running inside a Kore terminal (`KORE_BLOCK`, `KORE_HOST` environment variables).

## Common Commands
- `kore ls [--json]` — list all terminal blocks on the target host
- `kore new [--name NAME] [--cwd DIR] [-- CMD...]` — start a new persistent terminal block
- `kore attach <block>` — attach interactively (`Ctrl-]` to detach cleanly)
- `kore send <block> <text> [--enter]` — send input to a terminal block
- `kore capture <block> [--lines 200] [--ansi] [--screen]` — read terminal screen/scrollback
- `kore wake <block>` — wake a dormant block restored from VtStore checkpoint
- `kore kill <block>` — terminate a terminal block
- `kore hosts` — list online hosts connected to the Relay server
- `kore whoami` — show current host, block, and server endpoint
"#;

pub fn show() {
    println!("{KORE_SKILL_GUIDE}");
}

fn candidate_skill_paths() -> Vec<(&'static str, PathBuf)> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    let h = Path::new(&home);
    vec![
        ("claude", h.join(".claude/skills/kore/SKILL.md")),
        ("codex", h.join(".codex/skills/kore/SKILL.md")),
        ("gemini", h.join(".gemini/skills/kore/SKILL.md")),
    ]
}

pub fn status() {
    for (agent, path) in candidate_skill_paths() {
        let state = if path.exists() { "installed" } else { "missing" };
        println!("{agent:<8} {state:<10} {}", path.display());
    }
}

pub fn install() -> Result<()> {
    for (agent, path) in candidate_skill_paths() {
        if let Some(parent) = path.parent() {
            // Skip dangling symlink targets cleanly without crashing
            if parent.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) && !parent.exists() {
                eprintln!("skip {agent}: dangling symlink {}", parent.display());
                continue;
            }
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("md.tmp");
        fs::write(&tmp, KORE_SKILL_GUIDE)?;
        fs::rename(&tmp, &path)?;
        println!("installed {agent:<8} -> {}", path.display());
    }
    Ok(())
}
