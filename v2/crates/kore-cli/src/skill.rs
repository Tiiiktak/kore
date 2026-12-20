//! Two-layer Rex-parity Agent skill guide & installer
//! (`kore skill [show|status|install/setup|uninstall/remove]`).
//!
//! Backed by the unified `kore_daemon::agent_inject` `AgentProfile` registry
//! (`claude`, `codex`, `agy`, `generic`, `opencode`, `pi`).

use std::path::Path;

use anyhow::Result;
use kore_daemon::agent_inject::{
    inspect_agent_integrations, install_agent_integrations, uninstall_agent_integrations,
    IntegrationReport, KORE_SKILL_GUIDE,
};
use serde_json::json;

use crate::hooks::resolve_home;

pub fn show() {
    print!("{KORE_SKILL_GUIDE}");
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
    let h = resolve_home(home);
    let report = inspect_agent_integrations(&h, agent, true, true)?;
    print_report(&report, json_out, true, project, false);
    Ok(())
}

pub fn setup_with_opts(
    agent: Option<&str>,
    home: Option<&Path>,
    project: bool,
    dry_run: bool,
    force: bool,
    json_out: bool,
) -> Result<()> {
    let h = resolve_home(home);
    let report = if dry_run {
        inspect_agent_integrations(&h, agent, true, true)?
    } else {
        install_agent_integrations(&h, agent, force, true, true)?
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
    let h = resolve_home(home);
    let report = if dry_run {
        inspect_agent_integrations(&h, agent, true, true)?
    } else {
        uninstall_agent_integrations(&h, agent, force, true, true)?
    };
    print_report(&report, json_out, false, project, dry_run);
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn status(agent: Option<&str>, home: Option<&Path>, json_out: bool) -> Result<()> {
    status_with_opts(agent, home, false, json_out)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn setup(agent: Option<&str>, home: Option<&Path>, force: bool, json_out: bool) -> Result<()> {
    setup_with_opts(agent, home, false, false, force, json_out)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn remove(agent: Option<&str>, home: Option<&Path>, force: bool, json_out: bool) -> Result<()> {
    remove_with_opts(agent, home, false, false, force, json_out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use kore_daemon::agent_inject::{
        inspect_skill_file, install_skill_file, remove_skill_file, FileInstallState,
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
        assert!(install_skill_file(&p, false).unwrap().starts_with("skipped (foreign"));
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
        setup(Some("all"), Some(&dir), false, true).unwrap();
        let st = inspect_agent_integrations(&dir, Some("all"), true, true).unwrap();
        assert_eq!(st.skills.len(), 3);
        assert_eq!(st.hooks.len(), 3);
        assert!(st.skills.iter().all(|s| s.status == "current"));
        assert!(st.hooks.iter().all(|h| h.status == "current"));

        remove(Some("all"), Some(&dir), false, true).unwrap();
        let st2 = inspect_agent_integrations(&dir, Some("all"), true, true).unwrap();
        assert!(st2.skills.iter().all(|s| s.status == "missing"));
        assert!(st2.hooks.iter().all(|h| h.status == "missing"));
        let _ = fs::remove_dir_all(&dir);
    }
}
