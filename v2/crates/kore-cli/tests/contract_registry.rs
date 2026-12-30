//! Contract registry integration tests: `kore schema check|json`, `kore help
//! --json`, and `kore guide --json`.
//!
//! Every invocation runs offline with an isolated `HOME`/`KORE_RUNTIME_DIR` and
//! all inherited `KORE_*` variables cleared; no daemon or network is used.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use kore_proto::object_model::{
    KORE_API_MIN_REVISION, KORE_API_REVISION, METHODS, TERMINAL_METHODS,
};
use kore_proto::registry::{api_operations, cli_commands, group_order, CONTRACT_SCHEMA_VERSION};
use kore_proto::{API_REVISION, APP_VERSION};
use serde_json::Value;

fn kore_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kore")
}

struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    rdir: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "kore-contract-registry-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let home = root.join("home");
        let rdir = root.join("rt");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&rdir).unwrap();
        Self { root, home, rdir }
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(kore_bin());
        for (key, _) in std::env::vars() {
            if key.starts_with("KORE_")
                || matches!(
                    key.as_str(),
                    "XDG_RUNTIME_DIR"
                        | "XDG_CONFIG_HOME"
                        | "XDG_DATA_HOME"
                        | "XDG_STATE_HOME"
                        | "XDG_CACHE_HOME"
                        | "NO_COLOR"
                        | "CLICOLOR"
                        | "CLICOLOR_FORCE"
                        | "COLUMNS"
                        | "LINES"
                        | "RUST_LOG"
                )
            {
                cmd.env_remove(key);
            }
        }
        cmd.env("HOME", &self.home)
            .env("KORE_RUNTIME_DIR", &self.rdir)
            .current_dir(&self.home);
        cmd
    }

    fn run(&self, argv: &[&str]) -> (i32, String, String) {
        let out = self.cmd().args(argv).output().unwrap_or_else(|e| {
            panic!("failed to execute {} {argv:?}: {e}", kore_bin());
        });
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn registry_command_names() -> BTreeSet<String> {
    cli_commands()
        .iter()
        .map(|cmd| cmd.name.to_string())
        .collect()
}

#[test]
fn schema_check_json_reports_ok_and_registry_counts() {
    let env = TestEnv::new("check-json");
    let (code, out, err) = env.run(&["schema", "check", "--json"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let v: Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("schema check --json is not valid JSON: {e}\n{out}"));
    assert_eq!(v["ok"], true);
    assert_eq!(v["schema_version"], CONTRACT_SCHEMA_VERSION);

    let cli_count = v["cli_commands"].as_u64().expect("cli_commands") as usize;
    let api_count = v["api_methods"].as_u64().expect("api_methods") as usize;
    let mcp_count = v["mcp_tools"].as_u64().expect("mcp_tools") as usize;

    assert!(
        cli_count >= 50,
        "expected >= 50 CLI commands, got {cli_count}"
    );
    assert_eq!(cli_count, cli_commands().len());
    assert_eq!(api_count, 104);
    assert_eq!(api_count, api_operations().len());
    assert_eq!(api_count, METHODS.len() + TERMINAL_METHODS.len());
    assert!(mcp_count >= 13, "expected >= 13 MCP tools, got {mcp_count}");

    // Human-readable form agrees with the JSON counts.
    let (code, out, err) = env.run(&["schema", "check"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    assert!(out.starts_with("contract check ok:"), "out={out}");
    assert!(
        out.contains(&format!("{cli_count} CLI commands")),
        "out={out}"
    );
    assert!(
        out.contains(&format!("{api_count} API methods")),
        "out={out}"
    );
    assert!(out.contains(&format!("{mcp_count} MCP tools")), "out={out}");
}

#[test]
fn schema_json_cli_api_mcp_are_valid_and_complete() {
    let env = TestEnv::new("json-surfaces");

    // --- cli ---
    let (code, out, err) = env.run(&["schema", "json", "--format", "cli"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let cli_schema: Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("cli schema invalid JSON: {e}\n{out}"));
    assert_eq!(cli_schema["schema_version"], CONTRACT_SCHEMA_VERSION);
    assert_eq!(cli_schema["contract_version"], APP_VERSION);
    let groups = cli_schema["groups"]
        .as_array()
        .expect("cli schema groups must be an array");
    assert_eq!(groups.len(), group_order().len());

    let mut seen_names = BTreeSet::new();
    for group in groups {
        assert!(group["group"].as_str().is_some_and(|g| !g.is_empty()));
        assert!(group["label"].as_str().is_some_and(|l| !l.is_empty()));
        for cmd in group["commands"].as_array().expect("commands array") {
            let name = cmd["name"].as_str().expect("command name").to_string();
            assert!(seen_names.insert(name), "duplicate command in cli schema");
            assert!(cmd["summary"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(cmd["aliases"].is_array());
            assert!(cmd["examples"].as_array().is_some_and(|e| !e.is_empty()));
            assert!(cmd["flags"].is_array());
        }
    }
    assert_eq!(seen_names, registry_command_names());
    for needle in ["\"guide\"", "\"schema\"", "\"session\"", "\"block\""] {
        assert!(out.contains(needle), "cli schema missing {needle}");
    }

    // The `schema` command's own flags are flattened from its subcommands.
    let schema_cmd = groups
        .iter()
        .flat_map(|g| g["commands"].as_array().unwrap())
        .find(|c| c["name"] == "schema")
        .expect("schema command present");
    let flags = schema_cmd["flags"].as_array().unwrap();
    assert!(
        flags
            .iter()
            .any(|f| f["long"] == "format" && f["takes_value"] == true),
        "schema command flags missing --format: {flags:?}"
    );
    assert!(
        flags
            .iter()
            .any(|f| f["long"] == "json" && f["takes_value"] == false),
        "schema command flags missing boolean --json: {flags:?}"
    );
    let sorted: Vec<&str> = flags.iter().map(|f| f["long"].as_str().unwrap()).collect();
    let mut deduped = sorted.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(sorted, deduped, "flags must be sorted and unique");

    // --- api ---
    let (code, out, err) = env.run(&["schema", "json", "--format", "api"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let api_schema: Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("api schema invalid JSON: {e}\n{out}"));
    assert_eq!(api_schema["schema_version"], CONTRACT_SCHEMA_VERSION);
    assert_eq!(api_schema["contract_version"], APP_VERSION);
    assert_eq!(api_schema["control_revision"], KORE_API_REVISION);
    assert_eq!(api_schema["min_control_revision"], KORE_API_MIN_REVISION);
    assert_eq!(api_schema["rex_api_revision"], API_REVISION);
    let ops = api_schema["operations"]
        .as_array()
        .expect("operations array");
    assert_eq!(ops.len(), api_operations().len());
    assert_eq!(ops.len(), 104);
    let op_names: BTreeSet<&str> = ops
        .iter()
        .map(|op| op["name"].as_str().expect("operation name"))
        .collect();
    assert!(
        op_names.contains("block.close"),
        "api schema missing block.close"
    );
    assert!(op_names.contains("session.list"));
    let block_close = ops
        .iter()
        .find(|op| op["name"] == "block.close")
        .expect("block.close operation");
    assert_eq!(block_close["surface"], "control");
    assert_eq!(block_close["risk"], "r3");
    assert_eq!(block_close["idempotent"], false);

    // --- mcp ---
    let (code, out, err) = env.run(&["schema", "json", "--format", "mcp"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let mcp_schema: Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("mcp schema invalid JSON: {e}\n{out}"));
    assert_eq!(mcp_schema["schema_version"], CONTRACT_SCHEMA_VERSION);
    assert_eq!(mcp_schema["contract_version"], APP_VERSION);
    let tools = mcp_schema["tools"].as_array().expect("tools array");
    assert!(
        tools.len() >= 13,
        "expected >= 13 MCP tools, got {}",
        tools.len()
    );
    let tool_names: BTreeSet<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(
        tool_names.len(),
        tools.len(),
        "MCP tool names must be unique"
    );
    assert!(tool_names.contains("kore_run"));
    assert!(tool_names.contains("kore_ls"));
    for tool in tools {
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert!(tool["inputSchema"]["properties"].is_object());
    }
}

#[test]
fn schema_json_text_formats_and_determinism() {
    let env = TestEnv::new("json-text");

    for format in ["cli", "api", "mcp", "md", "skill", "ts"] {
        let (code, first, err) = env.run(&["schema", "json", "--format", format]);
        assert_eq!(code, 0, "{format}: stderr={err}");
        let (code, second, err) = env.run(&["schema", "json", "--format", format]);
        assert_eq!(code, 0, "{format}: stderr={err}");
        assert_eq!(first, second, "{format} output must be deterministic");
    }

    // Markdown reference.
    let (code, md, err) = env.run(&["schema", "json", "--format", "md"]);
    assert_eq!(code, 0, "stderr={err}");
    for needle in [
        "# Kore command reference",
        "## Workbench",
        "### `kore session`",
        "### `kore guide`",
        "### `kore schema`",
        "## API operations",
        "block.close",
    ] {
        assert!(md.contains(needle), "md schema missing {needle:?}");
    }

    // Skill index.
    let (code, skill, err) = env.run(&["schema", "json", "--format", "skill"]);
    assert_eq!(code, 0, "stderr={err}");
    for needle in [
        "# Kore command index",
        "`session`",
        "`guide`",
        "`schema`",
        "## API methods",
        "MCP tools",
        "104 API methods",
    ] {
        assert!(skill.contains(needle), "skill schema missing {needle:?}");
    }

    // TypeScript constants.
    let (code, ts, err) = env.run(&["schema", "json", "--format", "ts"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        ts.starts_with("// Generated by `kore schema json --format ts`; do not edit."),
        "ts header missing:\n{ts}"
    );
    let expected_consts = vec![
        "export const KORE_CONTRACT_SCHEMA_VERSION = 1;".to_string(),
        format!("export const KORE_API_REVISION = {API_REVISION};"),
        format!("export const KORE_CONTROL_API_REVISION = {KORE_API_REVISION};"),
        "export const KORE_CLI_COMMANDS = [".to_string(),
        "export const KORE_API_METHODS = [".to_string(),
        "export const KORE_MCP_TOOLS = [".to_string(),
        "\"guide\"".to_string(),
        "\"schema\"".to_string(),
        "\"block.close\"".to_string(),
        "\"kore_run\"".to_string(),
    ];
    for needle in &expected_consts {
        assert!(ts.contains(needle), "ts schema missing {needle:?}");
    }
    // Every registry command, API method, and MCP tool appears in its const list.
    for cmd in cli_commands() {
        assert!(
            ts.contains(&format!("\"{}\"", cmd.name)),
            "ts CLI list missing {}",
            cmd.name
        );
    }
    for op in api_operations() {
        assert!(
            ts.contains(&format!("\"{}\"", op.name)),
            "ts API list missing {}",
            op.name
        );
    }
}

#[test]
fn schema_json_out_writes_the_file_and_leaves_stdout_clean() {
    let env = TestEnv::new("json-out");
    let out_file = env.root.join("nested").join("contract.json");
    let out_path = out_file.to_string_lossy().to_string();

    let (code, stdout, err) = env.run(&[
        "schema",
        "json",
        "--format",
        "api",
        "--out",
        out_path.as_str(),
    ]);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={err}");
    assert!(
        stdout.is_empty(),
        "--out must not also print to stdout: {stdout:?}"
    );

    let written = fs::read_to_string(&out_file).expect("--out file must be created");
    let (code, direct, err) = env.run(&["schema", "json", "--format", "api"]);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(written, direct, "--out content must match stdout output");

    let v: Value = serde_json::from_str(&written).expect("--out file must contain valid JSON");
    assert_eq!(v["schema_version"], CONTRACT_SCHEMA_VERSION);
}

#[test]
fn help_json_lists_every_registry_command_in_groups() {
    let env = TestEnv::new("help-json");
    let (code, out, err) = env.run(&["help", "--json"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let v: Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("help --json is not valid JSON: {e}\n{out}"));
    assert_eq!(v["schema_version"], CONTRACT_SCHEMA_VERSION);

    let groups = v["groups"]
        .as_array()
        .expect("help --json must contain a groups array");
    assert!(!groups.is_empty(), "help --json groups must not be empty");
    let mut names = BTreeSet::new();
    for group in groups {
        assert!(group["group"].as_str().is_some_and(|g| !g.is_empty()));
        assert!(group["label"].as_str().is_some_and(|l| !l.is_empty()));
        for cmd in group["commands"].as_array().expect("commands array") {
            let name = cmd["name"].as_str().expect("command name").to_string();
            assert!(
                names.insert(name.clone()),
                "duplicate command {name} in help --json"
            );
            assert!(
                cmd["summary"].as_str().is_some_and(|s| !s.is_empty()),
                "help --json command {name} missing summary"
            );
            assert!(
                cmd["aliases"].is_array(),
                "help --json command {name} aliases"
            );
            assert!(
                cmd["examples"].is_array(),
                "help --json command {name} examples"
            );
        }
    }

    let expected = registry_command_names();
    assert_eq!(names, expected);
    assert!(names.contains("guide"));
    assert!(names.contains("schema"));
    assert!(!names.contains("__internal"));
}

#[test]
fn guide_json_lists_topics() {
    let env = TestEnv::new("guide-json");
    let (code, out, err) = env.run(&["guide", "--json"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let v: Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("guide --json is not valid JSON: {e}\n{out}"));
    let topics = v["topics"]
        .as_array()
        .expect("guide --json must contain a topics array");
    assert!(!topics.is_empty(), "guide --json topics must not be empty");
    let mut names = BTreeSet::new();
    for topic in topics {
        let name = topic["name"].as_str().expect("topic name").to_string();
        assert!(names.insert(name.clone()), "duplicate guide topic {name}");
        assert!(topic["summary"].as_str().is_some_and(|s| !s.is_empty()));
    }
    assert!(names.contains("browser"), "guide topics missing browser");
    assert!(
        names.contains("workspace"),
        "guide topics missing workspace"
    );

    let (code, out, err) = env.run(&["guide", "browser", "--json"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let v: Value = serde_json::from_str(&out).expect("guide browser --json valid JSON");
    assert_eq!(v["topic"], "browser");
    assert!(v["markdown"]
        .as_str()
        .is_some_and(|markdown| markdown.starts_with("# ")));
}

#[test]
fn schema_unknown_format_is_a_usage_error() {
    let env = TestEnv::new("schema-bad-format");
    let (code, out, err) = env.run(&["schema", "json", "--format", "yaml"]);
    assert_eq!(code, 2, "expected usage exit 2; stdout={out}\nstderr={err}");
    assert!(
        err.contains("yaml") || err.to_lowercase().contains("invalid value"),
        "expected a clear clap error naming the invalid format; stderr={err}"
    );
}

#[test]
fn shell_init_lists_shells_emits_scripts_and_rejects_unknown_shells() {
    let env = TestEnv::new("shell-init");

    // Bare `kore shell init` lists supported shells and exits 0.
    let (code, out, err) = env.run(&["shell", "init"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    assert!(out.contains("Supported shells:"), "out={out}");
    for shell in ["sh", "bash", "zsh", "fish"] {
        assert!(out.contains(shell), "shell list missing {shell}: {out}");
    }

    let (code, out, err) = env.run(&["shell", "init", "--json"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let listed: Value = serde_json::from_str(&out).expect("shell init --json valid JSON");
    assert_eq!(listed["shells"], serde_json::json!(["sh", "bash", "zsh", "fish"]));

    // Text and JSON forms of a concrete shell agree.
    let (code, text, err) = env.run(&["shell", "init", "bash"]);
    assert_eq!(code, 0, "stdout={text}\nstderr={err}");
    for needle in ["133;A", "133;B", "133;C", "133;D", "PROMPT_COMMAND", "PS0"] {
        assert!(text.contains(needle), "bash snippet missing {needle}");
    }
    let (code, out, err) = env.run(&["shell", "init", "bash", "--json"]);
    assert_eq!(code, 0, "stdout={out}\nstderr={err}");
    let parsed: Value = serde_json::from_str(&out).expect("shell init bash --json valid JSON");
    assert_eq!(parsed["shell"], "bash");
    assert_eq!(parsed["script"].as_str(), Some(text.as_str()));

    // KORE_OUTPUT=json applies to shell init like every other command.
    let out = env
        .cmd()
        .env("KORE_OUTPUT", "json")
        .args(["shell", "init", "fish"])
        .output()
        .expect("run shell init fish");
    assert_eq!(out.status.code(), Some(0));
    let parsed: Value =
        serde_json::from_slice(&out.stdout).expect("KORE_OUTPUT=json shell init fish valid JSON");
    assert_eq!(parsed["shell"], "fish");
    assert!(parsed["script"]
        .as_str()
        .is_some_and(|s| s.contains("fish_prompt") && s.contains("fish_preexec")));

    // Unknown shells are usage errors (exit 2).
    let (code, _out, err) = env.run(&["shell", "init", "tcsh"]);
    assert_eq!(code, 2, "unknown shell must exit 2; stderr={err}");
    assert!(err.contains("unknown shell"), "stderr={err}");
}
