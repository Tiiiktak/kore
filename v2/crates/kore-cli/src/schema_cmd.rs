//! `kore schema` — machine-readable contract schema and drift checks.
//!
//! The registry in `kore_proto::registry` is the single source of truth for the
//! CLI/API contract. `kore schema json --format ...` renders it (combined with
//! the live clap command tree and MCP tool schemas) into deterministic JSON,
//! TypeScript, Markdown, or skill-index text. `kore schema check` verifies that
//! the registry, clap subcommands, and MCP tools have not drifted apart.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use anyhow::Result;
use clap::{CommandFactory, Subcommand};
use kore_proto::object_model::{
    KORE_API_MIN_REVISION, KORE_API_REVISION, METHODS, TERMINAL_METHODS,
};
use kore_proto::registry::{
    api_operations, cli_commands, group_label, group_order, ApiSurface, CliCommandSpec, RiskLevel,
    CONTRACT_SCHEMA_VERSION,
};
use kore_proto::{API_REVISION, APP_VERSION};
use serde_json::{json, Value};

/// `kore schema <json|check>`.
#[derive(Subcommand, Debug)]
pub enum SchemaAction {
    /// Emit contract schema (cli|api|mcp|ts|md|skill)
    Json {
        #[arg(long, default_value = "cli", value_parser = ["cli", "api", "mcp", "ts", "md", "skill"])]
        format: String,
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Verify registry/clap/MCP drift (exit 0 clean, 1 drift)
    Check {
        #[arg(long)]
        json: bool,
    },
}

pub async fn run(action: SchemaAction) -> Result<()> {
    match action {
        SchemaAction::Json { format, out } => {
            let text = render_schema(&format)?;
            match out {
                Some(path) => write_output(&path, &text)?,
                None => print!("{text}"),
            }
            Ok(())
        }
        SchemaAction::Check { json } => run_check(json),
    }
}

fn write_output(path: &std::path::Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, text.as_bytes())?;
    Ok(())
}

fn render_schema(format: &str) -> Result<String> {
    match format {
        "cli" => render_cli_json(),
        "api" => render_api_json(),
        "mcp" => render_mcp_json(),
        "ts" => Ok(render_ts()),
        "md" => Ok(render_md()),
        "skill" => Ok(render_skill()),
        other => anyhow::bail!(
            "unsupported schema format {other:?}; expected one of cli, api, mcp, ts, md, skill"
        ),
    }
}

fn clap_root() -> clap::Command {
    let mut root = crate::Cli::command();
    root.build();
    root
}

fn with_newline(mut s: String) -> String {
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

// ---------------------------------------------------------------------------
// JSON formats
// ---------------------------------------------------------------------------

fn render_cli_json() -> Result<String> {
    let root = clap_root();
    let mut groups: Vec<Value> = Vec::with_capacity(group_order().len());
    for &group in group_order() {
        let commands: Vec<Value> = cli_commands()
            .iter()
            .filter(|cmd| cmd.group == group)
            .map(|cmd| cli_command_json(cmd, &root))
            .collect();
        groups.push(json!({
            "group": serde_json::to_value(group)?,
            "label": group_label(group),
            "commands": commands,
        }));
    }
    let doc = json!({
        "schema_version": CONTRACT_SCHEMA_VERSION,
        "contract_version": APP_VERSION,
        "groups": groups,
    });
    Ok(with_newline(serde_json::to_string_pretty(&doc)?))
}

fn cli_command_json(cmd: &CliCommandSpec, root: &clap::Command) -> Value {
    let flags = root
        .find_subcommand(cmd.name)
        .map(cli_flags_for)
        .unwrap_or_default();
    json!({
        "name": cmd.name,
        "summary": cmd.summary,
        "aliases": cmd.aliases,
        "examples": cmd.examples,
        "flags": flags,
    })
}

fn cli_flags_for(cmd: &clap::Command) -> Vec<Value> {
    let mut flags: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    collect_long_flags(cmd, &mut flags);
    flags
        .into_iter()
        .map(|(long, (takes_value, required))| {
            json!({
                "long": long,
                "takes_value": takes_value,
                "required": required,
            })
        })
        .collect()
}

fn collect_long_flags(cmd: &clap::Command, out: &mut BTreeMap<String, (bool, bool)>) {
    for arg in cmd.get_arguments() {
        if arg.is_hide_set() || is_auto_help_arg(arg) {
            continue;
        }
        if let Some(long) = arg.get_long() {
            let takes_value = arg.get_action().takes_values();
            let required = arg.is_required_set();
            out.entry(long.to_string())
                .or_insert((takes_value, required));
        }
    }
    let mut subs: Vec<&clap::Command> = cmd
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .collect();
    subs.sort_by_key(|sub| sub.get_name().to_string());
    for sub in subs {
        collect_long_flags(sub, out);
    }
}

fn is_auto_help_arg(arg: &clap::Arg) -> bool {
    matches!(arg.get_id().as_str(), "help" | "version")
}

fn render_api_json() -> Result<String> {
    let doc = json!({
        "schema_version": CONTRACT_SCHEMA_VERSION,
        "contract_version": APP_VERSION,
        "control_revision": KORE_API_REVISION,
        "min_control_revision": KORE_API_MIN_REVISION,
        "rex_api_revision": API_REVISION,
        "operations": api_operations(),
    });
    Ok(with_newline(serde_json::to_string_pretty(&doc)?))
}

fn render_mcp_json() -> Result<String> {
    let tools: Vec<Value> = crate::mcp_cmd::tools()
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": (tool.schema)(),
            })
        })
        .collect();
    let doc = json!({
        "schema_version": CONTRACT_SCHEMA_VERSION,
        "contract_version": APP_VERSION,
        "tools": tools,
    });
    Ok(with_newline(serde_json::to_string_pretty(&doc)?))
}

// ---------------------------------------------------------------------------
// Text formats
// ---------------------------------------------------------------------------

fn render_ts() -> String {
    let mut out = String::new();
    out.push_str("// Generated by `kore schema json --format ts`; do not edit.\n\n");
    let _ = writeln!(
        out,
        "export const KORE_CONTRACT_SCHEMA_VERSION = {CONTRACT_SCHEMA_VERSION};"
    );
    let _ = writeln!(out, "export const KORE_API_REVISION = {API_REVISION};");
    let _ = writeln!(
        out,
        "export const KORE_CONTROL_API_REVISION = {KORE_API_REVISION};\n"
    );

    let cli_names: Vec<String> = cli_commands()
        .iter()
        .map(|cmd| cmd.name.to_string())
        .collect();
    write_ts_const(&mut out, "KORE_CLI_COMMANDS", &cli_names);
    out.push('\n');

    let api_names: Vec<String> = api_operations()
        .iter()
        .map(|op| op.name.to_string())
        .collect();
    write_ts_const(&mut out, "KORE_API_METHODS", &api_names);
    out.push('\n');

    let tool_names: Vec<String> = crate::mcp_cmd::tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    write_ts_const(&mut out, "KORE_MCP_TOOLS", &tool_names);
    out
}

fn write_ts_const(out: &mut String, name: &str, items: &[String]) {
    if items.is_empty() {
        let _ = writeln!(out, "export const {name} = [] as const;");
        return;
    }
    let _ = writeln!(out, "export const {name} = [");
    for item in items {
        let quoted = serde_json::to_string(item).unwrap_or_else(|_| "\"\"".to_string());
        let _ = writeln!(out, "  {quoted},");
    }
    let _ = writeln!(out, "] as const;");
}

fn render_md() -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Kore command reference\n");
    let _ = writeln!(
        out,
        "Generated by `kore schema json --format md` from contract schema v{CONTRACT_SCHEMA_VERSION} (kore {APP_VERSION}).\n"
    );

    for &group in group_order() {
        let commands: Vec<&CliCommandSpec> = cli_commands()
            .iter()
            .filter(|cmd| cmd.group == group)
            .collect();
        if commands.is_empty() {
            continue;
        }
        let _ = writeln!(out, "## {}\n", group_label(group));
        for cmd in commands {
            let _ = writeln!(out, "### `kore {}`\n", cmd.name);
            let _ = writeln!(out, "{}\n", cmd.summary);
            if !cmd.aliases.is_empty() {
                let aliases: Vec<String> = cmd
                    .aliases
                    .iter()
                    .map(|alias| format!("`{alias}`"))
                    .collect();
                let _ = writeln!(out, "Aliases: {}\n", aliases.join(", "));
            }
            let _ = writeln!(out, "Examples:\n");
            for example in cmd.examples {
                let _ = writeln!(out, "- `{example}`");
            }
            let _ = writeln!(out);
        }
    }

    let ops = api_operations();
    let _ = writeln!(out, "## API operations\n");
    let _ = writeln!(
        out,
        "{} operations (control API revision {KORE_API_REVISION}, min {KORE_API_MIN_REVISION}; rex API revision {API_REVISION}).\n",
        ops.len()
    );
    for op in &ops {
        let idempotent = if op.idempotent {
            "idempotent"
        } else {
            "non-idempotent"
        };
        let _ = writeln!(
            out,
            "- `{}` ({}, {}, {}) — {}",
            op.name,
            surface_label(op.surface),
            risk_label(op.risk),
            idempotent,
            op.summary
        );
    }
    out
}

fn render_skill() -> String {
    let mut out = String::new();
    let ops = api_operations();
    let control = ops
        .iter()
        .filter(|op| op.surface == ApiSurface::Control)
        .count();
    let terminal = ops.len() - control;
    let tool_count = crate::mcp_cmd::tools().len();
    let _ = writeln!(out, "# Kore command index\n");
    let _ = writeln!(
        out,
        "Generated by `kore schema json --format skill` (contract schema v{CONTRACT_SCHEMA_VERSION}, kore {APP_VERSION}).\n"
    );
    let _ = writeln!(
        out,
        "{} CLI commands, {} API methods ({} control, {} terminal), {} MCP tools.\n",
        cli_commands().len(),
        ops.len(),
        control,
        terminal,
        tool_count
    );

    for &group in group_order() {
        let commands: Vec<&CliCommandSpec> = cli_commands()
            .iter()
            .filter(|cmd| cmd.group == group)
            .collect();
        if commands.is_empty() {
            continue;
        }
        let _ = writeln!(out, "## {}\n", group_label(group));
        for cmd in commands {
            if cmd.aliases.is_empty() {
                let _ = writeln!(out, "- `{}` — {}", cmd.name, cmd.summary);
            } else {
                let aliases: Vec<String> = cmd
                    .aliases
                    .iter()
                    .map(|alias| format!("`{alias}`"))
                    .collect();
                let _ = writeln!(
                    out,
                    "- `{}` (aliases: {}) — {}",
                    cmd.name,
                    aliases.join(", "),
                    cmd.summary
                );
            }
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## API methods\n");
    let _ = writeln!(
        out,
        "{} methods across {} control and {} terminal surfaces; run `kore api list --json` or `kore schema json --format api` for details.",
        ops.len(),
        control,
        terminal
    );
    out
}

fn surface_label(surface: ApiSurface) -> &'static str {
    match surface {
        ApiSurface::Control => "control",
        ApiSurface::Terminal => "terminal",
    }
}

fn risk_label(risk: RiskLevel) -> &'static str {
    match risk {
        RiskLevel::R0 => "R0",
        RiskLevel::R1 => "R1",
        RiskLevel::R2 => "R2",
        RiskLevel::R3 => "R3",
    }
}

// ---------------------------------------------------------------------------
// `kore schema check`
// ---------------------------------------------------------------------------

fn run_check(as_json: bool) -> Result<()> {
    let errors = check_contract();
    if errors.is_empty() {
        let cli_count = cli_commands().len();
        let api_count = api_operations().len();
        let mcp_count = crate::mcp_cmd::tools().len();
        if as_json {
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "ok": true,
                    "schema_version": CONTRACT_SCHEMA_VERSION,
                    "cli_commands": cli_count,
                    "api_methods": api_count,
                    "mcp_tools": mcp_count,
                }))?
            );
        } else {
            println!(
                "contract check ok: {cli_count} CLI commands, {api_count} API methods, {mcp_count} MCP tools"
            );
        }
        return Ok(());
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": false,
                "errors": &errors,
            }))?
        );
    } else {
        for error in &errors {
            println!("- {error}");
        }
    }
    anyhow::bail!(
        "contract check failed: {} drift problem(s) detected",
        errors.len()
    )
}

/// Return every contract drift problem found between the registry, the clap
/// command tree, and the MCP tool schemas. An empty list means the contract is
/// consistent.
pub fn check_contract() -> Vec<String> {
    let mut errors = Vec::new();
    check_api_registry(&mut errors);
    let root = clap_root();
    check_cli_registry(&root, &mut errors);
    check_mcp_registry(&root, &mut errors);
    errors
}

fn check_api_registry(errors: &mut Vec<String>) {
    let ops = api_operations();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for op in &ops {
        if !seen.insert(op.name) {
            errors.push(format!(
                "duplicate API operation {:?} in registry::api_operations()",
                op.name
            ));
        }
        if op.summary.trim().is_empty() {
            errors.push(format!("API operation {:?} has an empty summary", op.name));
        }
    }

    let mut object_model: BTreeSet<&str> = BTreeSet::new();
    for spec in METHODS {
        if !object_model.insert(spec.name) {
            errors.push(format!(
                "duplicate control method {:?} in object_model::METHODS",
                spec.name
            ));
        }
    }
    for name in TERMINAL_METHODS {
        if !object_model.insert(name) {
            errors.push(format!(
                "duplicate terminal method {name:?} in object_model::TERMINAL_METHODS (or overlaps METHODS)"
            ));
        }
    }

    for missing in object_model.difference(&seen) {
        errors.push(format!(
            "API operation {missing:?} exists in object_model but is missing from registry::api_operations()"
        ));
    }
    for extra in seen.difference(&object_model) {
        errors.push(format!(
            "registry API operation {extra:?} does not exist in object_model::METHODS or TERMINAL_METHODS"
        ));
    }

    for spec in METHODS {
        if let Some(op) = ops.iter().find(|op| op.name == spec.name) {
            if op.surface != ApiSurface::Control {
                errors.push(format!(
                    "API operation {:?} must have surface \"control\"",
                    op.name
                ));
            }
        }
    }
    for name in TERMINAL_METHODS {
        if let Some(op) = ops.iter().find(|op| op.name == *name) {
            if op.surface != ApiSurface::Terminal {
                errors.push(format!(
                    "API operation {name:?} must have surface \"terminal\""
                ));
            }
        }
    }
}

fn check_cli_registry(root: &clap::Command, errors: &mut Vec<String>) {
    let commands = cli_commands();
    let mut registry_names: BTreeSet<&str> = BTreeSet::new();
    for cmd in commands {
        if !registry_names.insert(cmd.name) {
            errors.push(format!(
                "duplicate CLI command {:?} in registry::cli_commands()",
                cmd.name
            ));
        }
    }

    let clap_commands: BTreeMap<&str, &clap::Command> = root
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .map(|sub| (sub.get_name(), sub))
        .collect();

    for name in clap_commands.keys() {
        if !registry_names.contains(*name) {
            errors.push(format!(
                "clap top-level command {name:?} is missing from registry::cli_commands()"
            ));
        }
    }
    for name in &registry_names {
        if !clap_commands.contains_key(*name) {
            errors.push(format!(
                "registry CLI command {name:?} is not a visible top-level clap subcommand"
            ));
        }
    }

    let order = group_order();
    let mut seen_groups: BTreeSet<String> = BTreeSet::new();
    for group in order {
        let label = serde_json::to_value(group)
            .ok()
            .and_then(|value| value.as_str().map(ToString::to_string))
            .unwrap_or_else(|| format!("{group:?}"));
        if !seen_groups.insert(label.clone()) {
            errors.push(format!(
                "group {label:?} appears more than once in registry::group_order()"
            ));
        }
        if group_label(*group).trim().is_empty() {
            errors.push(format!("group {label:?} has an empty label"));
        }
        if !commands.iter().any(|cmd| cmd.group == *group) {
            errors.push(format!(
                "group {label:?} in registry::group_order() has no CLI commands"
            ));
        }
    }

    for cmd in commands {
        if cmd.summary.trim().is_empty() {
            errors.push(format!("CLI command {:?} has an empty summary", cmd.name));
        }
        if cmd.examples.is_empty() {
            errors.push(format!("CLI command {:?} has no examples", cmd.name));
        }
        for example in cmd.examples {
            if example.trim().is_empty() {
                errors.push(format!("CLI command {:?} has an empty example", cmd.name));
            }
        }
        if !order.contains(&cmd.group) {
            errors.push(format!(
                "CLI command {:?} uses group {:?} which is not in registry::group_order()",
                cmd.name, cmd.group
            ));
        }

        if let Some(sub) = clap_commands.get(cmd.name) {
            let clap_aliases: BTreeSet<String> =
                sub.get_visible_aliases().map(ToString::to_string).collect();
            let registry_aliases: BTreeSet<String> = cmd
                .aliases
                .iter()
                .map(|alias| (*alias).to_string())
                .collect();
            for alias in clap_aliases.difference(&registry_aliases) {
                errors.push(format!(
                    "CLI command {:?}: clap visible alias {alias:?} is missing from the registry",
                    cmd.name
                ));
            }
            for alias in registry_aliases.difference(&clap_aliases) {
                errors.push(format!(
                    "CLI command {:?}: registry alias {alias:?} is not a visible clap alias",
                    cmd.name
                ));
            }
        }
    }
}

/// MCP schema properties whose CLI flag name differs from the hyphenated
/// property name (`(tool, property, long_flag)`).
const MCP_FLAG_OVERRIDES: &[(&str, &str, &str)] = &[
    ("kore_wait", "timeout", "for"),
    ("kore_workspace_apply", "manifest", "file"),
];

fn check_mcp_registry(root: &clap::Command, errors: &mut Vec<String>) {
    let (longs, positionals) = collect_clap_arg_names(root);
    let tools = crate::mcp_cmd::tools();
    let mut seen: BTreeSet<&str> = BTreeSet::new();

    for tool in &tools {
        if !seen.insert(tool.name) {
            errors.push(format!("duplicate MCP tool name {:?}", tool.name));
        }
        if tool.description.trim().is_empty() {
            errors.push(format!("MCP tool {:?} has an empty description", tool.name));
        }
        let schema = (tool.schema)();
        let Some(obj) = schema.as_object() else {
            errors.push(format!(
                "MCP tool {:?} schema is not a JSON object",
                tool.name
            ));
            continue;
        };
        if obj.get("type").and_then(Value::as_str) != Some("object") {
            errors.push(format!(
                "MCP tool {:?} schema must declare \"type\": \"object\"",
                tool.name
            ));
        }
        let Some(props) = obj.get("properties").and_then(Value::as_object) else {
            errors.push(format!(
                "MCP tool {:?} schema is missing an object \"properties\" map",
                tool.name
            ));
            continue;
        };
        for prop in props.keys() {
            if mcp_property_matches(prop, tool.name, &longs, &positionals) {
                continue;
            }
            let flag = prop.replace('_', "-");
            errors.push(format!(
                "MCP tool {:?} property {:?} matches no clap long flag (--{flag}) or positional argument anywhere in the CLI tree",
                tool.name, prop
            ));
        }
    }
}

fn mcp_property_matches(
    prop: &str,
    tool: &str,
    longs: &BTreeSet<String>,
    positionals: &BTreeSet<String>,
) -> bool {
    if let Some((_, _, flag)) = MCP_FLAG_OVERRIDES
        .iter()
        .find(|(tool_name, prop_name, _)| *tool_name == tool && *prop_name == prop)
    {
        return longs.contains(*flag);
    }
    longs.contains(&prop.replace('_', "-")) || positionals.contains(prop)
}

fn collect_clap_arg_names(root: &clap::Command) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut longs = BTreeSet::new();
    let mut positionals = BTreeSet::new();
    walk_clap_args(root, &mut longs, &mut positionals);
    (longs, positionals)
}

fn walk_clap_args(
    cmd: &clap::Command,
    longs: &mut BTreeSet<String>,
    positionals: &mut BTreeSet<String>,
) {
    for arg in cmd.get_arguments() {
        if arg.is_hide_set() || is_auto_help_arg(arg) {
            continue;
        }
        if let Some(long) = arg.get_long() {
            longs.insert(long.to_string());
        }
        if let Some(aliases) = arg.get_all_aliases() {
            longs.extend(aliases.into_iter().map(ToString::to_string));
        }
        if arg.is_positional() {
            positionals.insert(arg.get_id().as_str().to_string());
        }
    }
    for sub in cmd.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        walk_clap_args(sub, longs, positionals);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_check_is_clean() {
        let errors = check_contract();
        assert!(
            errors.is_empty(),
            "contract drift detected:\n{}",
            errors.join("\n")
        );
    }

    #[test]
    fn every_format_renders_deterministically() {
        for format in ["cli", "api", "mcp", "ts", "md", "skill"] {
            let first = render_schema(format).unwrap_or_else(|e| panic!("{format}: {e}"));
            let second = render_schema(format).unwrap_or_else(|e| panic!("{format}: {e}"));
            assert_eq!(first, second, "{format} output must be deterministic");
            assert!(
                first.ends_with('\n'),
                "{format} output must end with newline"
            );
        }
    }
}
