//! Universal 3-layer Rex-parity Agent skill & hook manager
//! (`kore skill [show|status|setup|remove]`).
//!
//! Backed by the unified `kore_daemon::agent_inject` `AgentProfile` registry:
//! - Layer 1 (Universal): shared `~/.agents/skills/kore/SKILL.md` (with automatic
//!   fallback install even when no specific agent directory is present).
//! - Layer 3 (Native Adapters): `claude` (`$CLAUDE_CONFIG_DIR`), `codex` (`$CODEX_HOME`
//!   + `hooks.json` + `config.toml`), `opencode` (`$OPENCODE_CONFIG_DIR`),
//!   `pi` (`$PI_CODING_AGENT_DIR`), `agy` (`~/.agents/skills/kore`),
//!   and `gemini` (`$GEMINI_CONFIG_DIR` + `BeforeTool`/`AfterTool`/`AfterAgent`).

use std::path::Path;

use anyhow::Result;
use kore_daemon::agent_inject::{
    inspect_agent_integrations_opts, install_agent_integrations_opts, render_skill_guide,
    uninstall_agent_integrations_opts, InstallOpts, IntegrationReport,
};
use serde_json::json;

use crate::hooks::resolve_home;

pub fn show_with_opts(session_naming: bool) {
    print!("{}", render_skill_guide(session_naming));
}

#[allow(dead_code)]
pub fn show() {
    show_with_opts(false);
}

fn print_report(
    report: &IntegrationReport,
    json_out: bool,
    is_status: bool,
    project: bool,
    dry_run: bool,
) {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "scope": if project { "project" } else { "user" },
                "dry_run": dry_run,
                "skills": report.skills,
                "hooks": report.hooks,
            }))
            .unwrap_or_default()
        );
        return;
    }
    if is_status {
        println!("{:<6} {:<10} {:<11} PATH", "KIND", "AGENT", "STATUS");
        for row in &report.skills {
            println!("{:<6} {:<10} {:<11} {}", row.kind, row.agent, row.status, row.path);
        }
        for row in &report.hooks {
            println!("{:<6} {:<10} {:<11} {}", row.kind, row.agent, row.status, row.path);
        }
    } else {
        for row in &report.hooks {
            println!("hook  {:<10} {:<34} -> {}", row.agent, row.status, row.path);
        }
        for row in &report.skills {
            println!("skill {:<10} {:<34} -> {}", row.agent, row.status, row.path);
        }
    }
}

pub fn status_with_opts(
    agent: Option<&str>,
    home: Option<&Path>,
    project: bool,
    json_out: bool,
) -> Result<()> {
    let base = resolve_home(home);
    let opts = InstallOpts {
        project,
        force: false,
        include_skills: true,
        include_hooks: true,
        session_naming: false,
        use_env_override: !project && home.is_none(),
    };
    let report = inspect_agent_integrations_opts(&base, agent, opts)?;
    print_report(&report, json_out, true, project, false);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn setup_with_opts(
    agent: Option<&str>,
    home: Option<&Path>,
    project: bool,
    dry_run: bool,
    force: bool,
    session_naming: bool,
    json_out: bool,
) -> Result<()> {
    let base = resolve_home(home);
    let opts = InstallOpts {
        project,
        force,
        include_skills: true,
        include_hooks: true,
        session_naming,
        use_env_override: !project && home.is_none(),
    };
    let report = if dry_run {
        inspect_agent_integrations_opts(&base, agent, opts)?
    } else {
        install_agent_integrations_opts(&base, agent, opts)?
    };
    print_report(&report, json_out, false, project, dry_run);
    Ok(())
}

pub fn remove_with_opts(
    agent: Option<&str>,
    home: Option<&Path>,
    project: bool,
    dry_run: bool,
    force: bool,
    json_out: bool,
) -> Result<()> {
    let base = resolve_home(home);
    let opts = InstallOpts {
        project,
        force,
        include_skills: true,
        include_hooks: true,
        session_naming: false,
        use_env_override: !project && home.is_none(),
    };
    let report = if dry_run {
        inspect_agent_integrations_opts(&base, agent, opts)?
    } else {
        uninstall_agent_integrations_opts(&base, agent, opts)?
    };
    print_report(&report, json_out, false, project, dry_run);
    Ok(())
}

#[allow(dead_code)]
pub fn status(agent: Option<&str>, home: Option<&Path>, json_out: bool) -> Result<()> {
    status_with_opts(agent, home, false, json_out)
}

#[allow(dead_code)]
pub fn setup(agent: Option<&str>, home: Option<&Path>, force: bool, json_out: bool) -> Result<()> {
    setup_with_opts(agent, home, false, false, force, false, json_out)
}

#[allow(dead_code)]
pub fn remove(agent: Option<&str>, home: Option<&Path>, force: bool, json_out: bool) -> Result<()> {
    remove_with_opts(agent, home, false, false, force, json_out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use kore_daemon::agent_inject::{
        inspect_agent_integrations, inspect_skill_file, install_skill_file, remove_skill_file,
        FileInstallState,
    };

    #[test]
    fn skill_stub_ownership_protects_foreign_files() {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-skill-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let p = dir.join("skills").join("kore").join("SKILL.md");

        assert_eq!(inspect_skill_file(&p), FileInstallState::Missing);
        assert_eq!(install_skill_file(&p, false).unwrap(), "installed");
        assert_eq!(inspect_skill_file(&p), FileInstallState::Current);
        assert_eq!(install_skill_file(&p, false).unwrap(), "current");

        // Legacy guide detected as outdated and upgraded cleanly
        fs::write(&p, "# Kore v2 CLI Guide\nold").unwrap();
        assert_eq!(inspect_skill_file(&p), FileInstallState::Outdated);
        assert_eq!(install_skill_file(&p, false).unwrap(), "installed");
        assert_eq!(inspect_skill_file(&p), FileInstallState::Current);

        // User-written foreign file is NEVER clobbered or removed without --force
        fs::write(&p, "---\nname: kore\n---\ncustom user skill\n").unwrap();
        assert_eq!(inspect_skill_file(&p), FileInstallState::Foreign);
        assert!(install_skill_file(&p, false).unwrap().starts_with("conflict (foreign"));
        assert!(remove_skill_file(&p, false).unwrap().starts_with("skipped (foreign"));
        assert!(fs::read_to_string(&p).unwrap().contains("custom user skill"));

        // With --force it installs and then cleanly removes
        assert_eq!(install_skill_file(&p, true).unwrap(), "installed");
        assert_eq!(remove_skill_file(&p, false).unwrap(), "removed");
        assert_eq!(inspect_skill_file(&p), FileInstallState::Missing);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_cli_functions_install_inspect_uninstall_all_core_agents() {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-skill-all-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        setup_with_opts(Some("all"), Some(&dir), false, false, false, true, true).unwrap();

        // Shared universal skill for codex/opencode/pi + dedicated claude, agy & gemini skills
        assert!(dir.join(".agents/skills/kore/SKILL.md").exists());
        assert!(dir.join(".claude/skills/kore/SKILL.md").exists());
        assert!(dir.join(".gemini/config/skills/kore/SKILL.md").exists());
        assert!(dir.join(".gemini/skills/kore/SKILL.md").exists());
        let stub = fs::read_to_string(dir.join(".agents/skills/kore/SKILL.md")).unwrap();
        assert!(stub.contains("--feature-session-naming=true"));

        // Codex hooks.json + config.toml features.codex_hooks = true
        assert!(dir.join(".codex/hooks.json").exists());
        let codex_cfg = fs::read_to_string(dir.join(".codex/config.toml")).unwrap();
        assert!(codex_cfg.contains("codex_hooks = true"));

        let st = inspect_agent_integrations(&dir, Some("all"), true, true).unwrap();
        assert_eq!(st.skills.len(), 6);
        assert_eq!(st.hooks.len(), 6);
        assert!(st.skills.iter().all(|s| s.status == "current"), "{:?}", st.skills);
        let supported_hooks: Vec<_> = st.hooks.iter().filter(|h| h.status != "unsupported").collect();
        assert_eq!(supported_hooks.len(), 4);
        assert!(supported_hooks.iter().all(|h| h.status == "current"));

        remove(Some("all"), Some(&dir), false, true).unwrap();
        let st2 = inspect_agent_integrations(&dir, Some("all"), true, true).unwrap();
        assert!(st2.skills.iter().all(|s| s.status == "missing"), "{:?}", st2.skills);
        assert!(
            st2.hooks
                .iter()
                .filter(|h| h.status != "unsupported")
                .all(|h| h.status == "missing"),
            "{:?}",
            st2.hooks
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_project_scope_writes_relative_to_project_root() {
        let proj = std::env::temp_dir().join(format!(
            "kore-cli-skill-proj-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&proj).unwrap();
        setup_with_opts(Some("agy"), Some(&proj), true, false, false, false, true).unwrap();
        assert!(proj.join(".agents/skills/kore/SKILL.md").exists());
        let _ = fs::remove_dir_all(&proj);
    }
}
