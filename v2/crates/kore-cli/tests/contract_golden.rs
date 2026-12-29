//! P0 golden snapshot harness for the `kore` CLI contract.
//!
//! Snapshots:
//! - `kore --help` and `--help` for every visible top-level command
//!   (`tests/golden/cli_help.json`).
//! - Deterministic local command outputs, exit codes, and text-vs-JSON error
//!   shapes (`tests/golden/cli_outputs.json`).
//! - Explicit assertions for the CLI 5-tier exit code contract and the JSON
//!   error envelope shape.
//!
//! Regenerate committed goldens after an intentional CLI change:
//!
//! ```text
//! KORE_UPDATE_GOLDEN=1 cargo test -p kore-cli --test contract_golden
//! ```
//!
//! Every invocation runs with an isolated `HOME`/`KORE_RUNTIME_DIR` and clears
//! inherited `KORE_*`/`XDG_RUNTIME_DIR` variables. Commands that could contact
//! a server are invoked with `--autostart=false`; no daemon or network is used.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

fn kore_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kore")
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn update_golden() -> bool {
    matches!(
        std::env::var("KORE_UPDATE_GOLDEN").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes")
    )
}

struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    rdir: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "kore-contract-golden-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let home = root.join("home");
        let rdir = root.join("rt");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&rdir).unwrap();
        Self { root, home, rdir }
    }

    /// Command with a clean, isolated environment: every inherited `KORE_*`
    /// variable and terminal/runtime noise is removed before setting the
    /// isolated `HOME` and `KORE_RUNTIME_DIR`.
    fn cmd(&self) -> Command {
        let mut c = Command::new(kore_bin());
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
                c.env_remove(key);
            }
        }
        c.env("HOME", &self.home)
            .env("KORE_RUNTIME_DIR", &self.rdir)
            .current_dir(&self.home);
        c
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run(env: &TestEnv, argv: &[&str]) -> (i32, String, String) {
    let out = env.cmd().args(argv).output().unwrap_or_else(|e| {
        panic!("failed to execute {} {argv:?}: {e}", kore_bin());
    });
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Replace ephemeral temp paths with stable placeholders. Longest paths are
/// replaced first (`home`/`rdir` live under `root`).
fn normalize_paths(mut s: String, env: &TestEnv) -> String {
    let replacements = [
        (env.home.as_path(), "<HOME>"),
        (env.rdir.as_path(), "<RUNTIME>"),
        (env.root.as_path(), "<ROOT>"),
    ];
    for (path, placeholder) in replacements {
        let needle = path.to_string_lossy();
        if !needle.is_empty() {
            s = s.replace(needle.as_ref(), placeholder);
        }
    }
    s
}

/// Normalize the build-dependent lines of `kore version` while preserving the
/// version and API revision lines verbatim.
fn normalize_version_text(s: String) -> String {
    let had_trailing_newline = s.ends_with('\n');
    let mut lines: Vec<String> = s
        .lines()
        .map(|line| {
            if line.starts_with("commit: ") {
                "commit: <commit>".to_string()
            } else if line.starts_with("built: ") {
                "built: <built_at>".to_string()
            } else {
                line.to_string()
            }
        })
        .collect();
    let mut out = lines.drain(..).collect::<Vec<_>>().join("\n");
    if had_trailing_newline {
        out.push('\n');
    }
    out
}

/// Normalize the build-dependent `commit`, `built_at`, and `dirty` fields of
/// `kore version --json`, then re-serialize deterministically (sorted keys).
fn normalize_version_json(s: &str) -> String {
    let mut v: Value = serde_json::from_str(s)
        .unwrap_or_else(|e| panic!("version --json is not valid JSON: {e}\nraw={s:?}"));
    if !v.is_object() {
        panic!("version --json must be an object: {v}");
    }
    let obj = v.as_object_mut().expect("version --json must be an object");
    obj.insert("commit".into(), json!("<commit>"));
    obj.insert("built_at".into(), json!("<built_at>"));
    obj.insert("dirty".into(), json!("<dirty>"));
    let mut pretty = serde_json::to_string_pretty(&v).unwrap();
    if s.ends_with('\n') {
        pretty.push('\n');
    }
    pretty
}

/// Split text into an array of lines so the committed golden is readable and
/// diffs point at the exact changed line. `split('\n')` intentionally keeps the
/// trailing empty element when the output ends with a newline.
fn text_lines(s: &str) -> Value {
    Value::Array(
        s.split('\n')
            .map(|line| Value::String(line.to_string()))
            .collect(),
    )
}

fn clip(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...<truncated>");
        out
    }
}

fn first_diff(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    match (expected, actual) {
        (Value::Object(eo), Value::Object(ao)) => {
            let keys: BTreeSet<&String> = eo.keys().chain(ao.keys()).collect();
            for key in keys {
                match (eo.get(key), ao.get(key)) {
                    (Some(ev), Some(av)) => {
                        if let Some(d) = first_diff(ev, av, &format!("{path}.{key}")) {
                            return Some(d);
                        }
                    }
                    (Some(_), None) => return Some(format!("{path}.{key}: missing in actual")),
                    (None, Some(_)) => return Some(format!("{path}.{key}: unexpected in actual")),
                    (None, None) => {}
                }
            }
            None
        }
        (Value::Array(ea), Value::Array(aa)) => {
            let both_strings = ea.iter().all(Value::is_string) && aa.iter().all(Value::is_string);
            let max_len = ea.len().max(aa.len());
            for i in 0..max_len {
                match (ea.get(i), aa.get(i)) {
                    (Some(ev), Some(av)) => {
                        if ev != av {
                            if both_strings {
                                let es = ev.as_str().unwrap_or("");
                                let as_ = av.as_str().unwrap_or("");
                                return Some(format!(
                                    "{path} line {}:\n  expected: {:?}\n  actual:   {:?}",
                                    i + 1,
                                    clip(es, 300),
                                    clip(as_, 300)
                                ));
                            }
                            if let Some(d) = first_diff(ev, av, &format!("{path}[{i}]")) {
                                return Some(d);
                            }
                        }
                    }
                    (Some(_), None) => {
                        return Some(format!(
                            "{path}: length differs, expected {} lines/elements, actual {}",
                            ea.len(),
                            aa.len()
                        ));
                    }
                    (None, Some(_)) => {
                        return Some(format!(
                            "{path}: length differs, expected {} lines/elements, actual {}",
                            ea.len(),
                            aa.len()
                        ));
                    }
                    (None, None) => {}
                }
            }
            None
        }
        (Value::String(es), Value::String(as_)) => {
            if es == as_ {
                return None;
            }
            let el: Vec<&str> = es.lines().collect();
            let al: Vec<&str> = as_.lines().collect();
            for i in 0..el.len().max(al.len()) {
                let x = el.get(i).copied();
                let y = al.get(i).copied();
                if x != y {
                    return Some(format!(
                        "{path} line {}:\n  expected: {:?}\n  actual:   {:?}",
                        i + 1,
                        clip(x.unwrap_or("<eof>"), 300),
                        clip(y.unwrap_or("<eof>"), 300)
                    ));
                }
            }
            Some(format!(
                "{path}: string differs only in trailing bytes (expected len {}, actual len {})",
                es.len(),
                as_.len()
            ))
        }
        _ => {
            if expected != actual {
                Some(format!(
                    "{path}: expected {}, actual {}",
                    clip(&expected.to_string(), 300),
                    clip(&actual.to_string(), 300)
                ))
            } else {
                None
            }
        }
    }
}

fn assert_golden_json(path: &Path, actual: &Value) {
    let pretty = format!("{}\n", serde_json::to_string_pretty(actual).unwrap());
    if update_golden() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &pretty).unwrap();
        eprintln!("[golden] updated {}", path.display());
        return;
    }
    let raw = fs::read_to_string(path).unwrap_or_else(|e| {
        panic!(
            "golden file {} is missing or unreadable: {e}\n\
             Generate it with: KORE_UPDATE_GOLDEN=1 cargo test -p kore-cli --test contract_golden",
            path.display()
        )
    });
    let expected: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("golden file {} is invalid JSON: {e}", path.display()));
    if &expected != actual {
        let detail = first_diff(&expected, actual, "$").unwrap_or_else(|| "(values differ)".into());
        panic!(
            "golden mismatch in {}\n{detail}\n\
             If this change is intentional, regenerate with:\n\
             KORE_UPDATE_GOLDEN=1 cargo test -p kore-cli --test contract_golden",
            path.display()
        );
    }
}

/// Visible top-level command names from the root help `Commands:` section.
fn parse_top_level_commands(root_help: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_commands = false;
    for line in root_help.lines() {
        if line.trim_end() == "Commands:" {
            in_commands = true;
            continue;
        }
        if !in_commands {
            continue;
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some(rest) = line.strip_prefix("  ") {
            if let Some(name) = rest.split_whitespace().next() {
                out.push(name.to_string());
            }
        }
    }
    out
}

#[test]
fn contract_golden_help_snapshots() {
    let env = TestEnv::new("help");

    let (rc, root_stdout, root_stderr) = run(&env, &["--help"]);
    assert_eq!(rc, 0, "kore --help must exit 0; stderr={root_stderr}");
    assert!(
        root_stderr.is_empty(),
        "kore --help wrote to stderr: {root_stderr}"
    );
    assert!(
        root_stdout.contains("Usage: kore"),
        "root help missing Usage:\n{root_stdout}"
    );

    let root = normalize_paths(root_stdout, &env);
    let names = parse_top_level_commands(&root);
    assert!(
        names.len() >= 40,
        "expected to parse >= 40 visible top-level commands, got {}: {names:?}",
        names.len()
    );
    for required in ["new", "ls", "block", "api", "server", "version", "help"] {
        assert!(
            names.iter().any(|n| n == required),
            "root help is missing expected command {required:?}: {names:?}"
        );
    }
    assert!(
        !names.iter().any(|n| n == "__internal"),
        "hidden __internal command must not be snapshotted as visible"
    );

    let mut commands = BTreeMap::new();
    for name in &names {
        let (rc, stdout, stderr) = run(&env, &[name.as_str(), "--help"]);
        assert_eq!(rc, 0, "`kore {name} --help` must exit 0; stderr={stderr}");
        assert!(
            stderr.is_empty(),
            "`kore {name} --help` wrote to stderr: {stderr}"
        );
        let text = normalize_paths(stdout, &env);
        assert!(
            text.contains("Usage:"),
            "`kore {name} --help` missing Usage:\n{text}"
        );
        commands.insert(name.clone(), text_lines(&text));
    }

    let golden = json!({
        "format": 1,
        "root": text_lines(&root),
        "commands": commands,
    });
    assert_golden_json(&golden_dir().join("cli_help.json"), &golden);
}

#[derive(Clone, Copy)]
enum Normalize {
    Plain,
    VersionText,
    VersionJson,
}

struct OutputCase {
    name: &'static str,
    argv: &'static [&'static str],
    normalize: Normalize,
}

const OUTPUT_CASES: &[OutputCase] = &[
    OutputCase {
        name: "bare_kore",
        argv: &[],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "help",
        argv: &["help"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "help_ls",
        argv: &["help", "ls"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "version",
        argv: &["version"],
        normalize: Normalize::VersionText,
    },
    OutputCase {
        name: "version_json",
        argv: &["version", "--json"],
        normalize: Normalize::VersionJson,
    },
    OutputCase {
        name: "version_flag_rejected",
        argv: &["--version"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "unknown_command",
        argv: &["nosuchcmd"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "unknown_flag",
        argv: &["ls", "--no-such-flag"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "usage_missing_argument",
        argv: &["wait"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "usage_run_command_required",
        argv: &["run"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "json_usage_error",
        argv: &["ls", "--json", "--no-such-flag"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "hosts_list_json",
        argv: &["hosts", "list", "--json"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "hosts_check_json",
        argv: &["hosts", "check", "--json"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "config_path",
        argv: &["config", "path"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "config_check_json",
        argv: &["config", "check", "--json"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "unreachable_text_no_daemon",
        argv: &["--autostart=false", "block", "inspect", "nope"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "unreachable_json_no_daemon",
        argv: &["--autostart=false", "ls", "--json"],
        normalize: Normalize::Plain,
    },
    OutputCase {
        name: "unreachable_api_describe_no_daemon",
        argv: &["--autostart=false", "api", "describe", "does.not.exist"],
        normalize: Normalize::Plain,
    },
];

#[test]
fn contract_golden_local_command_outputs() {
    let env = TestEnv::new("outputs");

    // `kore schema` is not a top-level command at the 0.8.4 baseline. If a
    // future CLI adds it, its help is already snapshotted via root help
    // discovery and its plain output is captured below.
    let (help_rc, help_out, _) = run(&env, &["--help"]);
    assert_eq!(help_rc, 0);
    let has_schema_command = parse_top_level_commands(&help_out)
        .iter()
        .any(|name| name == "schema");

    let mut cases = BTreeMap::new();
    for case in OUTPUT_CASES {
        let (rc, stdout, stderr) = run(&env, case.argv);
        let (stdout, stderr) = match case.normalize {
            Normalize::Plain => (normalize_paths(stdout, &env), normalize_paths(stderr, &env)),
            Normalize::VersionText => (
                normalize_version_text(normalize_paths(stdout, &env)),
                normalize_paths(stderr, &env),
            ),
            Normalize::VersionJson => (
                normalize_paths(normalize_version_json(&stdout), &env),
                normalize_paths(stderr, &env),
            ),
        };
        cases.insert(
            case.name.to_string(),
            json!({
                "argv": case.argv,
                "exit_code": rc,
                "stdout": text_lines(&stdout),
                "stderr": text_lines(&stderr),
            }),
        );
    }

    if has_schema_command {
        let (rc, stdout, stderr) = run(&env, &["schema"]);
        cases.insert(
            "schema".to_string(),
            json!({
                "argv": ["schema"],
                "exit_code": rc,
                "stdout": text_lines(&normalize_paths(stdout, &env)),
                "stderr": text_lines(&normalize_paths(stderr, &env)),
            }),
        );
    }

    // The harness never starts a daemon; confirm nothing was autostarted.
    assert!(
        !env.rdir.join("daemon.sock").exists(),
        "contract_golden must not autostart a daemon (found {})",
        env.rdir.join("daemon.sock").display()
    );

    let golden = json!({
        "format": 1,
        "cases": cases,
    });
    assert_golden_json(&golden_dir().join("cli_outputs.json"), &golden);
}

fn assert_json_error_envelope(
    stderr: &str,
    expected_code: &str,
    expected_exit_code: i64,
    expected_retryable: bool,
) -> Value {
    let trimmed = stderr.trim();
    assert!(
        trimmed.starts_with('{') && trimmed.ends_with('}'),
        "expected a single JSON error envelope on stderr, got:\n{stderr}"
    );
    let v: Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("stderr is not valid JSON: {e}\nraw={stderr:?}"));
    let obj = v.as_object().expect("error envelope must be an object");
    let keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from(["ok", "error"]),
        "error envelope top-level keys: {v}"
    );
    assert_eq!(v["ok"], false, "error envelope ok must be false: {v}");
    let err = v["error"].as_object().expect("error must be an object");
    let err_keys: BTreeSet<&str> = err.keys().map(String::as_str).collect();
    assert_eq!(
        err_keys,
        BTreeSet::from(["code", "message", "exit_code", "retryable"]),
        "error envelope error keys: {v}"
    );
    assert_eq!(v["error"]["code"], expected_code, "error code: {v}");
    assert_eq!(
        v["error"]["exit_code"], expected_exit_code,
        "exit_code: {v}"
    );
    assert_eq!(
        v["error"]["retryable"], expected_retryable,
        "retryable: {v}"
    );
    assert!(
        v["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "error message must be a non-empty string: {v}"
    );
    v
}

#[test]
fn contract_exit_codes_and_error_shapes() {
    let env = TestEnv::new("shapes");

    // Explicit exit code table for the deterministic local surface.
    let exit_cases: &[(&[&str], i32)] = &[
        (&[], 0),
        (&["version"], 0),
        (&["version", "--json"], 0),
        (&["help"], 0),
        (&["hosts", "list", "--json"], 0),
        (&["--version"], 2),
        (&["nosuchcmd"], 2),
        (&["ls", "--no-such-flag"], 2),
        (&["ls", "--json", "--no-such-flag"], 2),
        (&["wait"], 2),
        (&["run"], 2),
        (&["--autostart=false", "block", "inspect", "nope"], 4),
        (&["--autostart=false", "ls", "--json"], 4),
        (
            &["--autostart=false", "api", "describe", "does.not.exist"],
            4,
        ),
    ];
    for (argv, expected_rc) in exit_cases {
        let (rc, _stdout, stderr) = run(&env, argv);
        assert_eq!(
            rc, *expected_rc,
            "kore {argv:?} expected exit {expected_rc}, got {rc}; stderr={stderr}"
        );
    }

    // Bare kore prints root help and exits 0.
    let (rc, stdout, stderr) = run(&env, &[]);
    assert_eq!(rc, 0);
    assert!(stderr.is_empty(), "bare kore stderr: {stderr}");
    assert!(stdout.contains("Usage: kore") && stdout.contains("Commands:"));

    // `version --json` success shape.
    let (rc, stdout, stderr) = run(&env, &["version", "--json"]);
    assert_eq!(rc, 0, "stderr={stderr}");
    let ver: Value = serde_json::from_str(&stdout).expect("version --json parses");
    let ver_keys: BTreeSet<&str> = ver
        .as_object()
        .expect("version JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        ver_keys,
        BTreeSet::from([
            "api_revision",
            "built_at",
            "commit",
            "dirty",
            "kore_version",
            "platform",
            "protocol",
            "vt_engine"
        ]),
        "version --json keys: {ver}"
    );
    assert_eq!(ver["api_revision"], 31);
    assert_eq!(ver["protocol"], 2);
    assert!(ver["kore_version"].is_string());
    assert!(ver["platform"].is_string());
    assert!(ver["commit"].is_string());
    assert!(ver["built_at"].is_string());
    assert!(
        ver["dirty"].is_boolean(),
        "dirty must stay a boolean: {ver}"
    );
    assert!(ver["vt_engine"].is_string());

    // `hosts list --json` offline success shape.
    let (rc, stdout, stderr) = run(&env, &["hosts", "list", "--json"]);
    assert_eq!(rc, 0, "stderr={stderr}");
    let hosts: Value = serde_json::from_str(&stdout).expect("hosts list parses");
    let host_keys: BTreeSet<&str> = hosts
        .as_object()
        .expect("hosts JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        host_keys,
        BTreeSet::from(["home", "hosts", "warnings"]),
        "hosts list keys: {hosts}"
    );
    let home_keys: BTreeSet<&str> = hosts["home"]
        .as_object()
        .expect("home object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        home_keys,
        BTreeSet::from(["label", "endpoint", "this_machine", "reached"]),
        "hosts home keys: {hosts}"
    );
    assert_eq!(hosts["home"]["this_machine"], true);
    assert_eq!(hosts["home"]["reached"], false);
    assert!(hosts["home"]["endpoint"]
        .as_str()
        .unwrap()
        .ends_with("daemon.sock"));
    assert_eq!(hosts["hosts"], json!([]));
    assert_eq!(hosts["warnings"], json!([]));

    // Text usage error (exit 2): stdout empty, Cobra-style stderr, no JSON.
    let (rc, stdout, stderr) = run(&env, &["--version"]);
    assert_eq!(rc, 2);
    assert!(stdout.is_empty());
    assert!(
        stderr.starts_with("Error: unknown flag: --version\n"),
        "stderr={stderr}"
    );
    assert!(stderr.contains("\nUsage:\n  kore [flags] <COMMAND>\n"));
    assert!(stderr.contains("Run \"kore --help\" for more information."));
    assert!(
        !stderr.trim_start().starts_with('{'),
        "text error leaked JSON: {stderr}"
    );

    // JSON usage error (exit 2): single JSON error envelope on stderr.
    let (rc, stdout, stderr) = run(&env, &["ls", "--json", "--no-such-flag"]);
    assert_eq!(rc, 2);
    assert!(stdout.is_empty());
    let env_usage = assert_json_error_envelope(&stderr, "usage", 2, false);
    assert_eq!(
        env_usage["error"]["message"],
        "unknown flag: --no-such-flag"
    );

    // Text unreachable error (exit 4): deterministic message, no daemon started.
    let (rc, stdout, stderr) = run(&env, &["--autostart=false", "block", "inspect", "nope"]);
    assert_eq!(rc, 4);
    assert!(stdout.is_empty());
    let normalized_err = normalize_paths(stderr.clone(), &env);
    assert_eq!(
        normalized_err.trim(),
        "Error: no Kore server is running at <RUNTIME>/daemon.sock, and autostart is disabled"
    );
    assert!(!stderr.trim_start().starts_with('{'));

    // JSON unreachable error (exit 4): JSON envelope with normalized path.
    let (rc, stdout, stderr) = run(&env, &["--autostart=false", "ls", "--json"]);
    assert_eq!(rc, 4);
    assert!(stdout.is_empty());
    let env_unreachable = assert_json_error_envelope(&stderr, "unreachable", 4, true);
    let msg = env_unreachable["error"]["message"].as_str().unwrap();
    let normalized_msg = normalize_paths(msg.to_string(), &env);
    assert_eq!(
        normalized_msg,
        "no Kore server is running at <RUNTIME>/daemon.sock, and autostart is disabled"
    );

    assert!(
        !env.rdir.join("daemon.sock").exists(),
        "error-shape checks must not autostart a daemon"
    );
}
