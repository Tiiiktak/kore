//! Two-layer Rex-parity Agent skill guide & installer (`kore skill [status|setup|remove|show]`).
//!
//! Writes a compact ~90-token `SKILL.md` v2 thin stub carrying ownership metadata that
//! delegates to `kore __internal skill` so upgrading the binary automatically updates every
//! agent's guide with zero prompt drift and strict `foreign` file protection.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::exit::{go_quote, CliExitError};
use crate::hooks::{
    has_dangling_symlink, inspect_hook_file, install_hook_file, remove_hook_file, HookState,
};

pub const OWNERSHIP_MARKER: &str = r#"<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->"#;

pub fn render_skill_stub(session_naming: bool) -> String {
    let flag = if session_naming { "true" } else { "false" };
    format!(
        r#"---
name: kore
description: Use the kore CLI to manage multi-host sessions, tabs, split panes, commands, terminal output, file transfer, and port forwards.
metadata:
  kore-stub: "2"
  session-naming: "{flag}"
---
<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->

Run `kore __internal skill --feature-session-naming={flag}` and follow the guide it prints. The guide comes from
the installed Kore CLI, so it describes the commands available in that version.

If the command fails, start with `kore whoami --json`, then use `kore --help`
and `kore COMMAND --help`.
"#
    )
}

pub const KORE_SKILL_STUB_V2: &str = r#"---
name: kore
description: Use the kore CLI to manage multi-host sessions, tabs, split panes, commands, terminal output, file transfer, and port forwards.
metadata:
  kore-stub: "2"
  session-naming: "false"
---
<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->

Run `kore __internal skill --feature-session-naming=false` and follow the guide it prints. The guide comes from
the installed Kore CLI, so it describes the commands available in that version.

If the command fails, start with `kore whoami --json`, then use `kore --help`
and `kore COMMAND --help`.
"#;

pub const KORE_SKILL_GUIDE: &str = r#"# Kore v2 CLI Guide

When running inside a Kore terminal, `KORE_BLOCK`, `KORE_HOST`, and `KORE_SERVER` identify your active pane and daemon.
Without `-S/--server`, `kore` auto-discovers: `KORE_SERVER` -> local `<runtime_dir>/daemon.sock` (zero-token UDS) -> default host in `~/.config/kore/hosts.json` -> `http://127.0.0.1:8198`.
Passing `-S HOST` clears inherited local `KORE_BLOCK` so remote commands never target a local pane by mistake.

## Global Options & 5-Level Exit Codes
- `-S, --server <SERVER>` — host label from `hosts list` or server address
- `-C, --client <CLIENT>` — target client label or ID
- `--autostart[=true|false]` — start a missing local server (default true)
- `--timeout <DURATION>` — connection and non-streaming request timeout (default 10s)
- `--color <auto|always|never>` — control colored CLI output
- `-v, --verbose` — increase diagnostic verbosity (repeatable)
- `-T, --token <TOKEN>` — `[Kore-only]` Bearer auth token (optional over local `0600` UDS; env `KORE_TOKEN`)
- Exit codes: `0` ok | `1` runtime/server error | `2` usage/bad args | `3` target not found/ambiguous | `4` unreachable/auth/timeout (`run --wait` and `wait` pass through the child exit code)

## Terminal Multiplexer Commands
- `kore ls [--json]` — list terminal blocks (`list` alias)
- `kore new [LABEL] [--cwd DIR] [--env KEY=VAL] [--json] [-- CMD...]` — create a new terminal block
- `kore run [--cwd DIR] [--env KEY=VAL] [--wait] [--json] -- CMD...` — run a command
- `kore attach <target>` — `[Kore-only]` raw TTY attach over unified WS v2 (`Ctrl-]` to detach)
- `kore send <target> [text]` — send literal text (reads stdin if omitted)
- `kore send-key [-b BLOCK] [--action press|release|repeat] <KEY...>` — send Rex keys (`ctrl+c`, `shift+left`, `[KeyQ]`, `enter`, `G`)
- `kore capture [-b BLOCK] [--format text|html|vt] [--trim] [--unwrap]` — capture full scrollback + viewport
- `kore wake <target>` — `[Kore-only]` wake a dormant block restored from checkpoint
- `kore kill <TARGET...>` — resolve all targets atomically, then terminate them
- `kore wait <TARGET> [--for DURATION] [--json]` — wait until target exits and return its exit code

## Layout & Split-Tree Commands
- `kore layout [--json]` — `[Kore-only]` print the authoritative split layout tree
- `kore split [--dir right|down|left|up] [--ratio PCT] [--target BLOCK] [--cwd DIR] [--json]`
- `kore focus <target>` — focus a block or direction (`left|right|up|down|next|prev`)
- `kore zoom [block]` — toggle zoom on a block (defaults to focused block)
- `kore move <block> <target> [--dir right|down|left|up]` — move a block relative to another
- `kore swap <block_a> <block_b>` — swap two blocks in-place
- `kore resize [block]` — adjust split ratio

## Files, Tunnels, Events, Hosts & API
- `kore cp [-r] [--progress] [-s SESSION] SOURCE... DEST` (`:path` or `LABEL:path`)
- `kore forward [ls | new | open | share | ssh-agent | close]` (`fwd` alias)
- `kore open URL|FILE...` (`kore-open` multicall alias)
- `kore events [--json]` — stream live events until Ctrl-C
- `kore hosts [list | add LABEL ENDPOINT... [--icon NAME] | edit LABEL ... | remove LABEL | check [LABEL...]]`
- `kore api [call METHOD [ARGS|@FILE|-] | list [-q] [--json] | describe METHOD [--json]]`
- `kore whoami [--json]` — show identity, server status, and live terminal location
- `kore version [--json]` — show CLI version, commit, build time, and API revision
- `kore skill [status | setup | remove | show]` — inspect/install/remove agent skills & hooks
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

    pub fn rex_state_str(self) -> &'static str {
        match self {
            Self::Dangling => "unreadable",
            other => other.as_str(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HarnessDef {
    pub id: &'static str,
    pub display_name: &'static str,
    pub detect_dir: PathBuf,
    pub skill_dir: PathBuf,
    pub legacy_skill_files: Vec<PathBuf>,
    pub hook_path: Option<PathBuf>,
    pub hook_mode_0600: bool,
}

impl HarnessDef {
    pub fn skill_file(&self) -> PathBuf {
        self.skill_dir.join("SKILL.md")
    }

    pub fn is_detected(&self) -> bool {
        self.detect_dir.exists()
    }
}

pub fn show(session_naming: bool) {
    print!("{KORE_SKILL_GUIDE}");
    if session_naming {
        println!("\n## Session Naming\nName new sessions concisely after the active task.");
    }
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

fn claude_dir_in(home: &Path, project_root: Option<&Path>, env_override: Option<&Path>) -> PathBuf {
    if let Some(proj) = project_root {
        return proj.join(".claude");
    }
    if let Some(p) = env_override {
        return p.to_path_buf();
    }
    home.join(".claude")
}

fn codex_dir_in(home: &Path, project_root: Option<&Path>, env_override: Option<&Path>) -> PathBuf {
    if let Some(proj) = project_root {
        return proj.join(".codex");
    }
    if let Some(p) = env_override {
        return p.to_path_buf();
    }
    home.join(".codex")
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn shared_agents_skill_dir(home: &Path, project_root: Option<&Path>) -> PathBuf {
    let base = project_root.unwrap_or(home);
    base.join(".agents").join("skills").join("kore")
}

/// Build Rex's 4 standard harnesses (`claude`, `codex`, `opencode`, `pi`) plus optional
/// `[Kore-only]` `gemini` when explicitly requested.
pub fn build_harnesses(
    home: &Path,
    project_root: Option<&Path>,
    include_gemini: bool,
) -> Vec<HarnessDef> {
    let claude_env = env_path("CLAUDE_CONFIG_DIR");
    let codex_env = env_path("CODEX_HOME");
    build_harnesses_with_env(
        home,
        project_root,
        include_gemini,
        claude_env.as_deref(),
        codex_env.as_deref(),
    )
}

pub fn build_harnesses_with_env(
    home: &Path,
    project_root: Option<&Path>,
    include_gemini: bool,
    claude_env: Option<&Path>,
    codex_env: Option<&Path>,
) -> Vec<HarnessDef> {
    let claude_dir = claude_dir_in(home, project_root, claude_env);
    let codex_dir = codex_dir_in(home, project_root, codex_env);
    let shared_skill = shared_agents_skill_dir(home, project_root);

    let opencode_detect = match project_root {
        Some(proj) => proj.join(".opencode"),
        None => home.join(".config").join("opencode"),
    };
    let pi_detect = match project_root {
        Some(proj) => proj.join(".pi"),
        None => home.join(".pi"),
    };

    let mut list = vec![
        HarnessDef {
            id: "claude",
            display_name: "Claude Code",
            detect_dir: claude_dir.clone(),
            skill_dir: claude_dir.join("skills").join("kore"),
            legacy_skill_files: Vec::new(),
            hook_path: Some(claude_dir.join("settings.json")),
            hook_mode_0600: false,
        },
        HarnessDef {
            id: "codex",
            display_name: "Codex",
            detect_dir: codex_dir.clone(),
            skill_dir: shared_skill.clone(),
            legacy_skill_files: Vec::new(),
            hook_path: Some(codex_dir.join("hooks.json")),
            hook_mode_0600: true,
        },
        HarnessDef {
            id: "opencode",
            display_name: "OpenCode",
            detect_dir: opencode_detect,
            skill_dir: shared_skill.clone(),
            legacy_skill_files: if project_root.is_none() {
                vec![home
                    .join(".config")
                    .join("opencode")
                    .join("skills")
                    .join("kore")
                    .join("SKILL.md")]
            } else {
                Vec::new()
            },
            hook_path: None,
            hook_mode_0600: false,
        },
        HarnessDef {
            id: "pi",
            display_name: "Pi",
            detect_dir: pi_detect,
            skill_dir: shared_skill,
            legacy_skill_files: if project_root.is_none() {
                vec![home
                    .join(".pi")
                    .join("agent")
                    .join("skills")
                    .join("kore")
                    .join("SKILL.md")]
            } else {
                Vec::new()
            },
            hook_path: None,
            hook_mode_0600: false,
        },
    ];

    if include_gemini {
        let gemini_dir = match project_root {
            Some(proj) => proj.join(".gemini"),
            None => home.join(".gemini"),
        };
        list.push(HarnessDef {
            id: "gemini",
            display_name: "Gemini",
            detect_dir: gemini_dir.clone(),
            skill_dir: gemini_dir.join("skills").join("kore"),
            legacy_skill_files: Vec::new(),
            hook_path: Some(gemini_dir.join("settings.json")),
            hook_mode_0600: false,
        });
    }

    list
}

fn validate_agents(agents: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(agents.len());
    for raw in agents {
        let norm = raw.trim().to_ascii_lowercase();
        if !matches!(
            norm.as_str(),
            "claude" | "codex" | "opencode" | "pi" | "gemini"
        ) {
            return Err(CliExitError::usage(format!(
                "invalid argument {} for \"--agent\" flag: unknown agent {} (want claude, codex, opencode, or pi)",
                go_quote(raw),
                go_quote(raw)
            ))
            .into());
        }
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
}

fn display_path_tilde(path: &Path, home: &Path, project_scope: bool) -> String {
    if !project_scope {
        if let Ok(rel) = path.strip_prefix(home) {
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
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
    if raw == KORE_SKILL_STUB_V2
        || raw == render_skill_stub(true)
        || raw == render_skill_stub(false)
    {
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

pub fn install_skill_file_with_content(
    path: &Path,
    content: &str,
    force: bool,
    dry_run: bool,
) -> Result<&'static str> {
    match inspect_skill_file(path) {
        SkillFileState::Dangling => return Ok("skipped (dangling symlink)"),
        SkillFileState::Current => {
            if fs::read_to_string(path).ok().as_deref() == Some(content) {
                return Ok("current");
            }
        }
        SkillFileState::Foreign if !force => return Ok("skipped (foreign file; use --force)"),
        SkillFileState::Unreadable if !force => return Ok("skipped (unreadable; use --force)"),
        _ => {}
    }
    if dry_run {
        return Ok("would install");
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create skill dir {}", parent.display()))?;
    }
    let tmp = path.with_extension("md.kore.tmp");
    fs::write(&tmp, content)
        .with_context(|| format!("write temp skill {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok("installed")
}

#[allow(dead_code)]
pub fn install_skill_file(path: &Path, force: bool) -> Result<&'static str> {
    install_skill_file_with_content(path, KORE_SKILL_STUB_V2, force, false)
}

pub fn remove_skill_file(path: &Path, dry_run: bool) -> Result<&'static str> {
    match inspect_skill_file(path) {
        SkillFileState::Missing | SkillFileState::Dangling => return Ok("absent"),
        SkillFileState::Foreign => return Ok("skipped (foreign file)"),
        SkillFileState::Unreadable => return Ok("skipped (unreadable)"),
        SkillFileState::Current | SkillFileState::Outdated => {}
    }
    if dry_run {
        return Ok("would remove");
    }
    fs::remove_file(path).with_context(|| format!("remove skill {}", path.display()))?;
    Ok("removed")
}

pub fn build_status_report(home: &Path, project_root: Option<&Path>) -> (Value, String) {
    let claude_env = env_path("CLAUDE_CONFIG_DIR");
    let codex_env = env_path("CODEX_HOME");
    build_status_report_with_env(home, project_root, claude_env.as_deref(), codex_env.as_deref())
}

pub fn build_status_report_with_env(
    home: &Path,
    project_root: Option<&Path>,
    claude_env: Option<&Path>,
    codex_env: Option<&Path>,
) -> (Value, String) {
    let project_scope = project_root.is_some();
    let harnesses = build_harnesses_with_env(home, project_root, false, claude_env, codex_env);
    let mut json_harnesses = Vec::with_capacity(harnesses.len());
    let mut human_blocks = Vec::with_capacity(harnesses.len());

    for h in &harnesses {
        let detected = h.is_detected();
        let skill_state = inspect_skill_file(&h.skill_file()).rex_state_str();
        let skill_abs = h.skill_dir.display().to_string();
        let skill_disp = display_path_tilde(&h.skill_dir, home, project_scope);

        let mut items = vec![json!({
            "kind": "skill",
            "path": skill_abs,
            "state": skill_state,
        })];

        let mut block = format!(
            "{} ({})\n  {:<6} {:<12} {}",
            h.display_name,
            if detected { "found" } else { "not found" },
            "skill",
            skill_state,
            skill_disp
        );

        match &h.hook_path {
            Some(hp) => {
                let hook_state = match inspect_hook_file(hp) {
                    HookState::DanglingSymlink => "unreadable",
                    other => other.as_str(),
                };
                let hook_abs = hp.display().to_string();
                let hook_disp = display_path_tilde(hp, home, project_scope);
                items.push(json!({
                    "kind": "hook",
                    "path": hook_abs,
                    "state": hook_state,
                }));
                block.push_str(&format!("\n  {:<6} {:<12} {}", "hook", hook_state, hook_disp));
            }
            None => {
                items.push(json!({
                    "kind": "hook",
                    "state": "unsupported",
                }));
                block.push_str(&format!("\n  {:<6} unsupported", "hook"));
            }
        }

        json_harnesses.push(json!({
            "id": h.id,
            "detected": detected,
            "items": items,
        }));
        human_blocks.push(block);
    }

    let report = json!({
        "scope": if project_scope { "project" } else { "user" },
        "harnesses": json_harnesses,
    });
    (report, human_blocks.join("\n\n"))
}

pub fn status(project: bool, json_out: bool) -> Result<()> {
    let home = home_dir();
    let cwd = if project {
        Some(std::env::current_dir().context("resolve current directory")?)
    } else {
        None
    };
    let (report, human) = build_status_report(&home, cwd.as_deref());
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{human}");
    }
    Ok(())
}

pub fn setup(
    agents: &[String],
    project: bool,
    dry_run: bool,
    force: bool,
    session_naming: Option<bool>,
    json_out: bool,
) -> Result<()> {
    let requested = validate_agents(agents)?;
    let include_gemini = requested.iter().any(|a| a == "gemini");
    let home = home_dir();
    let cwd = if project {
        Some(std::env::current_dir().context("resolve current directory")?)
    } else {
        None
    };
    let harnesses = build_harnesses(&home, cwd.as_deref(), include_gemini);

    let selected: Vec<&HarnessDef> = if !requested.is_empty() {
        harnesses
            .iter()
            .filter(|h| requested.iter().any(|r| r == h.id))
            .collect()
    } else {
        harnesses.iter().filter(|h| h.is_detected()).collect()
    };

    let stub_content = render_skill_stub(session_naming.unwrap_or(false));
    let mut written_skills: HashSet<PathBuf> = HashSet::new();
    let mut results: Vec<Value> = Vec::new();

    if selected.is_empty() {
        // Rex rule (§F.3.2): if no agent is detected, write the skill alone to shared ~/.agents/skills/kore
        let shared = shared_agents_skill_dir(&home, cwd.as_deref()).join("SKILL.md");
        let outcome = install_skill_file_with_content(&shared, &stub_content, force, dry_run)?;
        results.push(json!({
            "agent": "shared",
            "kind": "skill",
            "path": shared.display().to_string(),
            "action": outcome,
        }));
        if !json_out {
            println!("skill {:<10} {:<24} -> {}", "shared", outcome, shared.display());
        }
    } else {
        for h in selected {
            let sf = h.skill_file();
            if written_skills.insert(sf.clone()) {
                let outcome = install_skill_file_with_content(&sf, &stub_content, force, dry_run)?;
                results.push(json!({
                    "agent": h.id,
                    "kind": "skill",
                    "path": sf.display().to_string(),
                    "action": outcome,
                }));
                if !json_out {
                    println!("skill {:<10} {:<24} -> {}", h.id, outcome, sf.display());
                }
            }
            if let Some(ref hp) = h.hook_path {
                let outcome = if dry_run {
                    match inspect_hook_file(hp) {
                        HookState::Current => "current",
                        _ => "would install",
                    }
                } else {
                    install_hook_file(hp, h.id, true, h.hook_mode_0600)?
                };
                results.push(json!({
                    "agent": h.id,
                    "kind": "hook",
                    "path": hp.display().to_string(),
                    "action": outcome,
                }));
                if !json_out {
                    println!("hook  {:<10} {:<24} -> {}", h.id, outcome, hp.display());
                }
            }
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "scope": if project { "project" } else { "user" },
                "dry_run": dry_run,
                "results": results,
            }))?
        );
    }
    Ok(())
}

pub fn remove(agents: &[String], project: bool, dry_run: bool, json_out: bool) -> Result<()> {
    let requested = validate_agents(agents)?;
    let include_gemini = requested.is_empty() || requested.iter().any(|a| a == "gemini");
    let home = home_dir();
    let cwd = if project {
        Some(std::env::current_dir().context("resolve current directory")?)
    } else {
        None
    };
    let harnesses = build_harnesses(&home, cwd.as_deref(), include_gemini);
    let selected: Vec<&HarnessDef> = if !requested.is_empty() {
        harnesses
            .iter()
            .filter(|h| requested.iter().any(|r| r == h.id))
            .collect()
    } else {
        harnesses.iter().collect()
    };

    let mut seen_skills: HashSet<PathBuf> = HashSet::new();
    let mut results: Vec<Value> = Vec::new();

    for h in selected {
        if let Some(ref hp) = h.hook_path {
            let outcome = if dry_run {
                match inspect_hook_file(hp) {
                    HookState::Current | HookState::Outdated => "would remove",
                    _ => "absent",
                }
            } else {
                remove_hook_file(hp, h.hook_mode_0600)?
            };
            if outcome != "absent" {
                results.push(json!({
                    "agent": h.id,
                    "kind": "hook",
                    "path": hp.display().to_string(),
                    "action": outcome,
                }));
                if !json_out {
                    println!("hook  {:<10} {:<24} -> {}", h.id, outcome, hp.display());
                }
            }
        }

        let all_skill_files = std::iter::once(h.skill_file()).chain(h.legacy_skill_files.iter().cloned());
        for sf in all_skill_files {
            if !seen_skills.insert(sf.clone()) {
                continue;
            }
            if !sf.exists() {
                continue;
            }
            let outcome = remove_skill_file(&sf, dry_run)?;
            results.push(json!({
                "agent": h.id,
                "kind": "skill",
                "path": sf.display().to_string(),
                "action": outcome,
            }));
            if !json_out {
                println!("skill {:<10} {:<24} -> {}", h.id, outcome, sf.display());
            }
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "scope": if project { "project" } else { "user" },
                "dry_run": dry_run,
                "results": results,
            }))?
        );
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

        // User-written foreign file is NEVER clobbered without --force or removed by `skill remove`
        fs::write(&p, "---\nname: kore\n---\ncustom user skill\n").unwrap();
        assert_eq!(inspect_skill_file(&p), SkillFileState::Foreign);
        assert!(install_skill_file(&p, false).unwrap().starts_with("skipped (foreign"));
        assert!(remove_skill_file(&p, false).unwrap().starts_with("skipped (foreign"));
        assert!(fs::read_to_string(&p).unwrap().contains("custom user skill"));

        // With --force it installs, dry-run does not mutate, and remove deletes Kore-owned file
        assert_eq!(install_skill_file(&p, true).unwrap(), "installed");
        assert_eq!(remove_skill_file(&p, true).unwrap(), "would remove");
        assert_eq!(inspect_skill_file(&p), SkillFileState::Current);
        assert_eq!(remove_skill_file(&p, false).unwrap(), "removed");
        assert_eq!(inspect_skill_file(&p), SkillFileState::Missing);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_status_matches_rex_per_agent_layout_and_json_schema() {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-skill-status-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let home = dir.join("home");
        fs::create_dir_all(home.join(".claude")).unwrap();

        let (report, human) = build_status_report_with_env(&home, None, None, None);
        assert_eq!(report["scope"], "user");
        let harnesses = report["harnesses"].as_array().unwrap();
        assert_eq!(harnesses.len(), 4);
        assert_eq!(harnesses[0]["id"], "claude");
        assert_eq!(harnesses[0]["detected"], true);
        assert_eq!(harnesses[1]["id"], "codex");
        assert_eq!(harnesses[1]["detected"], false);
        assert_eq!(harnesses[2]["id"], "opencode");
        assert_eq!(harnesses[2]["items"][1]["state"], "unsupported");
        assert!(harnesses[2]["items"][1].get("path").is_none());
        assert_eq!(harnesses[3]["id"], "pi");
        assert_eq!(harnesses[3]["items"][1]["state"], "unsupported");

        assert!(human.contains("Claude Code (found)"));
        assert!(human.contains("Codex (not found)"));
        assert!(human.contains("OpenCode (not found)"));
        assert!(human.contains("Pi (not found)"));
        assert!(human.contains("hook   unsupported"));

        // Project scope reports `"scope": "project"`
        let (proj_report, _) = build_status_report_with_env(&home, Some(&dir), None, None);
        assert_eq!(proj_report["scope"], "project");

        let _ = fs::remove_dir_all(&dir);
    }
}
