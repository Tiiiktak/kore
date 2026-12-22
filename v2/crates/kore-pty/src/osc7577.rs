//! OSC 7577 signed program-resume record parser, HMAC-SHA256 + timestamp +
//! process-tree verifier, and built-in allowlist trust evaluator (aligned with Rex).
//!
//! Programs running inside a Kore PTY receive a per-terminal secret
//! `OSC7577_TOKEN` in their environment and may report how to resume themselves
//! after a reboot or dormancy wake via:
//!
//!   ESC ] 7577 ; <k=v:k=v:...> (BEL | ST)
//!
//! Required signed fields for trusted automatic execution:
//! - `time`: Unix epoch seconds within `±60s` of daemon clock (prevents replay)
//! - `pid`: reporting process ID (verified inside the block's process tree when known)
//! - `cmd` / `command`: base64-encoded JSON string array (`["claude","--resume","<id>"]`)
//! - `mac`: hex-encoded HMAC-SHA256 over the `:`-joined unsigned fields, keyed by `OSC7577_TOKEN`.
//!
//! In addition to cryptographic MAC + time-window + process-tree verification,
//! `wake_block` only auto-executes records that match a built-in trust rule
//! (e.g. `claude`, `codex`, `gemini`, `opencode`, `pi`, `copilot`, `crush`, `vibe`)
//! and strips all non-allowlisted environment variables (`LD_*`, `DYLD_*`, `KORE_*`, etc.).

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use kore_proto::auth::ct_eq;
use kore_proto::terminal_event::{format_rfc3339_utc, ProcessOwner};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::unix_now;

const MAX_OSC_PAYLOAD_BYTES: usize = 64 * 1024;
pub const MAX_RECORDS_PER_BLOCK: usize = 8;
pub const TIME_WINDOW_SECS: u64 = 60;
const MAX_SEEN_MACS: usize = 64;

/// One program-resume record reported via OSC 7577 for a terminal block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramResumeRecord {
    pub id: String,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_command: Option<Vec<String>>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chosen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProcessOwner>,
    #[serde(default)]
    pub reported_at: String,
    pub updated_at: u64,
}

/// Public view omitting command/env secrets for event broadcasts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramResumeSummary {
    pub id: String,
    pub app: String,
    pub title: String,
    pub cwd: String,
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chosen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProcessOwner>,
    pub reported_at: String,
    pub updated_at: u64,
}

impl ProgramResumeRecord {
    pub fn summary(&self) -> ProgramResumeSummary {
        ProgramResumeSummary {
            id: self.id.clone(),
            app: self.app.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            trusted: self.trusted,
            chosen: self.chosen,
            rule: self.rule.clone(),
            untrusted_reason: self.untrusted_reason.clone(),
            owner: self.owner.clone(),
            reported_at: self.reported_at.clone(),
            updated_at: self.updated_at,
        }
    }

    /// Serialize this record in the Rex `com.superlogical.terminal.program_resume_records`
    /// shape (`additionalProperties: false`): required `[owner, program, reported_at, command]`,
    /// optional `[chosen, cwd, env, reported_command, rule, source, trusted, untrusted_reason]`,
    /// `env` as sorted `NAME=value` strings, `trusted` omitted when false.
    pub fn to_rex_json(&self) -> serde_json::Value {
        let program = self
            .command
            .first()
            .map(|s| basename_str(s).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.app.clone());
        let owner = self
            .owner
            .clone()
            .unwrap_or(ProcessOwner { pid: 0, name: String::new() });
        let mut obj = serde_json::Map::new();
        obj.insert("owner".into(), serde_json::json!(owner));
        obj.insert("program".into(), serde_json::json!(program));
        obj.insert("reported_at".into(), serde_json::json!(self.reported_at));
        obj.insert("command".into(), serde_json::json!(self.command));
        if let Some(ref rc) = self.reported_command {
            obj.insert("reported_command".into(), serde_json::json!(rc));
        }
        if !self.cwd.is_empty() {
            obj.insert("cwd".into(), serde_json::json!(self.cwd));
        }
        if !self.env.is_empty() {
            let env_list: Vec<String> = self
                .env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            obj.insert("env".into(), serde_json::json!(env_list));
        }
        if self.trusted {
            obj.insert("trusted".into(), serde_json::json!(true));
        }
        if self.chosen {
            obj.insert("chosen".into(), serde_json::json!(true));
        }
        if let Some(ref rule) = self.rule {
            obj.insert("rule".into(), serde_json::json!(rule));
        }
        if let Some(ref reason) = self.untrusted_reason {
            obj.insert("untrusted_reason".into(), serde_json::json!(reason));
        }
        serde_json::Value::Object(obj)
    }
}

struct BuiltinTrustRule {
    name: &'static str,
    program: &'static str,
    resume_flag: &'static str,
    kept_env: &'static [&'static str],
    /// Flags that MUST take exactly one value argument (`--flag val` or `--flag=val`).
    value_flags: &'static [&'static str],
    /// Standalone boolean flags that NEVER take a value argument.
    bool_flags: &'static [&'static str],
    /// Subcommands/flags that disqualify interactive auto-resume (`word_excepted`).
    except_words: &'static [&'static str],
}

const BUILTIN_TRUST_RULES: &[BuiltinTrustRule] = &[
    BuiltinTrustRule {
        name: "claude",
        program: "claude",
        resume_flag: "--resume",
        kept_env: &["CLAUDE_CONFIG_DIR"],
        value_flags: &[
            "--resume",
            "--model",
            "--permission-mode",
            "--effort",
            "--agent",
            "--add-dir",
            "--append-system-prompt",
        ],
        bool_flags: &["--dangerously-skip-permissions", "--verbose"],
        except_words: &[
            "-p",
            "--print",
            "mcp",
            "config",
            "doctor",
            "update",
            "setup-token",
            "install",
        ],
    },
    BuiltinTrustRule {
        name: "codex",
        program: "codex",
        resume_flag: "resume",
        kept_env: &["CODEX_HOME"],
        value_flags: &["--model", "--profile", "--sandbox"],
        bool_flags: &["--full-auto"],
        except_words: &[
            "exec",
            "e",
            "login",
            "logout",
            "mcp",
            "apply",
            "sandbox",
            "completion",
        ],
    },
    BuiltinTrustRule {
        name: "gemini",
        program: "gemini",
        resume_flag: "--resume",
        kept_env: &["GEMINI_CLI_HOME"],
        value_flags: &["--resume", "--model", "--approval-mode", "--sandbox", "-m"],
        bool_flags: &["--yolo", "-y"],
        except_words: &["-p", "--prompt", "mcp", "extensions"],
    },
    BuiltinTrustRule {
        name: "agy",
        program: "agy",
        resume_flag: "--resume",
        kept_env: &["GEMINI_CLI_HOME", "AGY_HOME"],
        value_flags: &["--resume", "--model", "--approval-mode", "--sandbox", "-m"],
        bool_flags: &["--yolo", "-y"],
        except_words: &["-p", "--prompt", "mcp", "extensions"],
    },
    BuiltinTrustRule {
        name: "opencode",
        program: "opencode",
        resume_flag: "--session",
        kept_env: &["OPENCODE_DB"],
        value_flags: &["--session", "--model"],
        bool_flags: &[],
        except_words: &[
            "run",
            "serve",
            "web",
            "export",
            "import",
            "auth",
            "models",
            "upgrade",
        ],
    },
    BuiltinTrustRule {
        name: "pi",
        program: "pi",
        resume_flag: "--session",
        kept_env: &["PI_CODING_AGENT_DIR"],
        value_flags: &["--session", "--model"],
        bool_flags: &[],
        except_words: &["-p", "--print", "--prompt", "exec"],
    },
    BuiltinTrustRule {
        name: "copilot",
        program: "copilot",
        resume_flag: "--resume",
        kept_env: &[],
        value_flags: &["--resume", "--model", "--mode"],
        bool_flags: &["--yolo"],
        except_words: &["-p", "--print", "--prompt", "exec"],
    },
    BuiltinTrustRule {
        name: "crush",
        program: "crush",
        resume_flag: "--session",
        kept_env: &["CRUSH_DATA_DIR"],
        value_flags: &["--session", "--data-dir"],
        bool_flags: &["--yolo", "-y"],
        except_words: &["run", "schema", "logs"],
    },
    BuiltinTrustRule {
        name: "vibe",
        program: "vibe",
        resume_flag: "--resume",
        kept_env: &[],
        value_flags: &["--resume", "--agent"],
        bool_flags: &["--auto-approve", "--yolo"],
        except_words: &["-p", "--print", "--prompt", "exec"],
    },
    BuiltinTrustRule {
        name: "goose",
        program: "goose",
        resume_flag: "--name",
        kept_env: &["GOOSE_CONFIG_DIR"],
        value_flags: &["--name", "--model", "--provider"],
        bool_flags: &["--resume"],
        except_words: &["run", "configure", "info", "mcp"],
    },
    BuiltinTrustRule {
        name: "amp",
        program: "amp",
        resume_flag: "--resume",
        kept_env: &["AMP_CONFIG_DIR"],
        value_flags: &["--resume", "--model"],
        bool_flags: &["--dangerously-allow-all"],
        except_words: &["login", "logout", "threads"],
    },
    BuiltinTrustRule {
        name: "aider",
        program: "aider",
        resume_flag: "--chat-history-file",
        kept_env: &[],
        value_flags: &["--chat-history-file", "--model", "--config"],
        bool_flags: &["--restore-chat-history", "--yes", "--auto-commits"],
        except_words: &["--message", "-m", "--version"],
    },
];

/// Load additional trusted program basenames configured in `kore.toml` under
/// `[resume]` (`trust = ["my-agent", ...]`, or `trust = "my-agent,other"`).
pub fn load_custom_resume_trust_programs() -> Vec<String> {
    let path = std::env::var("KORE_CONFIG")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| std::path::PathBuf::from(h).join(".config/kore/kore.toml"))
        });
    let Some(p) = path else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    parse_custom_trust_from_toml(&raw)
}

pub fn parse_custom_trust_from_toml(raw: &str) -> Vec<String> {
    let mut in_resume = false;
    let mut out = Vec::new();
    for line in raw.lines() {
        let stripped = line.split('#').next().unwrap_or("").trim();
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with('[') && stripped.ends_with(']') {
            let sec = stripped[1..stripped.len() - 1].trim();
            in_resume = sec == "resume" || sec == "resume.trust";
            continue;
        }
        if !in_resume {
            continue;
        }
        if let Some((lhs, rhs)) = stripped.split_once('=') {
            let k = lhs.trim().trim_matches('"').trim_matches('\'');
            if k == "trust" || k == "programs" {
                let v = rhs.trim();
                let inner = v.trim_start_matches('[').trim_end_matches(']');
                for part in inner.split(',') {
                    let prog = part
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .trim();
                    if !prog.is_empty()
                        && prog
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    {
                        out.push(prog.to_string());
                    }
                }
            }
        }
    }
    out
}

fn is_forbidden_env_key(k: &str) -> bool {
    let upper = k.to_ascii_uppercase();
    upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper.starts_with("KORE_")
        || upper.starts_with("OSC7577_")
        || matches!(
            upper.as_str(),
            "PATH"
                | "IFS"
                | "ENV"
                | "BASH_ENV"
                | "PROMPT_COMMAND"
                | "PYTHONPATH"
                | "NODE_OPTIONS"
                | "RUSTC_WRAPPER"
                | "SHELL"
        )
}

fn is_valid_resume_id(val: &str) -> bool {
    !val.is_empty()
        && !val.starts_with('-')
        && val.len() <= 256
        && val
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/' | '@'))
}

fn is_valid_flag_value(val: &str) -> bool {
    !val.is_empty() && !val.starts_with('-') && !val.chars().any(char::is_control)
}

/// Read the process argv (`cmdline`) on Linux (`/proc/<pid>/cmdline`) or macOS (`KERN_PROCARGS2`).
pub fn read_process_cmdline(pid: u32) -> Option<Vec<String>> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let parts: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts)
        }
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_procargs2(pid).map(|(argv, _)| argv)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Read the process environment (`K=V` map) on Linux (`/proc/<pid>/environ`) or macOS (`KERN_PROCARGS2`).
pub fn read_process_environ(pid: u32) -> Option<BTreeMap<String, String>> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
        let mut map = BTreeMap::new();
        for entry in raw.split(|&b| b == 0) {
            if entry.is_empty() {
                continue;
            }
            let s = String::from_utf8_lossy(entry);
            if let Some((k, v)) = s.split_once('=') {
                if !k.is_empty() {
                    map.insert(k.to_string(), v.to_string());
                }
            }
        }
        Some(map)
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_procargs2(pid).map(|(_, env)| env)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Read the parent PID (`ppid`) of `pid` on Linux (`/proc/<pid>/stat`) or macOS (`PROC_PIDTBSDINFO`).
pub fn read_process_ppid(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rparen = stat.rfind(')')?;
        let rest = stat.get(rparen + 2..)?;
        rest.split_whitespace().nth(1)?.parse::<u32>().ok()
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_ppid(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

fn is_script_interpreter(base: &str) -> bool {
    let lower = base.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "node" | "nodejs" | "bun" | "deno" | "env" | "python"
    ) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("python") {
        let trimmed = rest.strip_suffix(".real").unwrap_or(rest);
        if !trimmed.is_empty()
            && trimmed.bytes().next().is_some_and(|b| b.is_ascii_digit())
            && trimmed.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        {
            return true;
        }
    }
    false
}

fn basename_str(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
}

/// Extract allowlisted flags (preserving exact per-flag arity) from a command's
/// argv slice (skipping argv[0]). Rejects excepted words/subcommands, unknown flags,
/// malformed values, values attached to boolean flags, and any unexpected positional argument.
fn parse_rule_args(
    rule: &BuiltinTrustRule,
    args: &[String],
    require_resume: bool,
) -> Result<(Option<String>, Vec<String>), &'static str> {
    let mut resume_id: Option<String> = None;
    let mut rebuilt_flags: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if rule.except_words.contains(&a.as_str()) {
            return Err("word_excepted");
        }
        if a == rule.resume_flag {
            let Some(val) = args.get(i + 1) else {
                return Err("flag_value");
            };
            if !is_valid_resume_id(val) {
                return Err("flag_value");
            }
            resume_id = Some(val.clone());
            i += 2;
            continue;
        }
        if let Some((flag, val)) = a.split_once('=') {
            if rule.except_words.contains(&flag) {
                return Err("word_excepted");
            }
            if flag == rule.resume_flag {
                if !is_valid_resume_id(val) {
                    return Err("flag_value");
                }
                resume_id = Some(val.to_string());
                i += 1;
                continue;
            }
            if rule.value_flags.contains(&flag) {
                if val.is_empty() || val.chars().any(char::is_control) {
                    return Err("flag_value");
                }
                rebuilt_flags.push(flag.to_string());
                rebuilt_flags.push(val.to_string());
                i += 1;
                continue;
            }
            if rule.bool_flags.contains(&flag) {
                return Err("flag_value");
            }
            return Err("flag_not_listed");
        }
        if a.starts_with('-') {
            if rule.bool_flags.contains(&a.as_str()) {
                // Boolean flags NEVER consume a following positional token.
                rebuilt_flags.push(a.clone());
                i += 1;
                continue;
            }
            if rule.value_flags.contains(&a.as_str()) {
                let Some(val) = args.get(i + 1) else {
                    return Err("flag_value");
                };
                if !is_valid_flag_value(val) {
                    return Err("flag_value");
                }
                rebuilt_flags.push(a.clone());
                rebuilt_flags.push(val.clone());
                i += 2;
                continue;
            }
            return Err("flag_not_listed");
        }
        return Err("extra_argument");
    }
    if require_resume && resume_id.is_none() {
        return Err("flags_differ");
    }
    Ok((resume_id, rebuilt_flags))
}

/// Evaluate a reported command alongside the reporting process's real launch
/// command line (`/proc/<pid>/cmdline`) and real process environment
/// (`/proc/<pid>/environ`) against Kore's built-in Rex-aligned trust rules.
///
/// Never falls back to rebuilding from reported argv when `real_cmdline` is
/// unavailable (returns `Err("launch_unreadable")`), and never trusts env values
/// supplied in the OSC report itself.
pub fn evaluate_trust_rule_with_cmdline(
    command: &[String],
    real_env: &BTreeMap<String, String>,
    real_cmdline: Option<&[String]>,
) -> Result<(&'static str, Vec<String>, BTreeMap<String, String>), &'static str> {
    let Some(prog) = command.first() else {
        return Err("empty_command");
    };
    let basename = basename_str(prog);
    let Some(rule) = BUILTIN_TRUST_RULES.iter().find(|r| r.program == basename) else {
        // Check user-configured `resume.trust` in `kore.toml` for custom/future agents.
        let custom = load_custom_resume_trust_programs();
        if !custom.iter().any(|p| p == basename) {
            return Err("no_rule");
        }
        let Some(cmdline) = real_cmdline else {
            return Err("launch_unreadable");
        };
        let Some(real_prog) = cmdline.first() else {
            return Err("launch_unreadable");
        };
        let real_base = basename_str(real_prog);
        let launch_prog = if real_base == basename {
            real_prog.clone()
        } else if is_script_interpreter(real_base)
            && cmdline.get(1).is_some_and(|s| basename_str(s) == basename)
        {
            cmdline[1].clone()
        } else {
            return Err("program_differs");
        };
        if command.len() < 2 || command.iter().skip(1).any(|a| a.chars().any(char::is_control)) {
            return Err("flag_value");
        }
        let mut rebuilt = Vec::with_capacity(command.len());
        rebuilt.push(launch_prog);
        rebuilt.extend(command.iter().skip(1).cloned());
        return Ok(("custom", rebuilt, BTreeMap::new()));
    };

    // Validate reported command strictly with per-flag arity and excepted words.
    let (resume_id_opt, _report_flags) = parse_rule_args(rule, &command[1..], true)?;
    let resume_id = resume_id_opt.ok_or("flags_differ")?;

    // Require the reporting process's real launch cmdline; never fall back to
    // reported argv when `/proc/<pid>/cmdline` cannot be read.
    let Some(cmdline) = real_cmdline else {
        return Err("launch_unreadable");
    };
    let Some(real_prog) = cmdline.first() else {
        return Err("launch_unreadable");
    };
    let real_base = basename_str(real_prog);
    let (launch_prog, launch_args): (String, &[String]) = if real_base == rule.program {
        (real_prog.clone(), &cmdline[1..])
    } else if is_script_interpreter(real_base)
        && cmdline
            .get(1)
            .is_some_and(|s| basename_str(s) == rule.program)
    {
        (cmdline[1].clone(), &cmdline[2..])
    } else {
        return Err("program_differs");
    };

    // Validate the real launch cmdline strictly: reject excepted words (`claude -p`,
    // `codex exec`), unlisted flags, and unexpected positional arguments rather than
    // silently filtering them away.
    let (_launch_resume, launch_flags) = parse_rule_args(rule, launch_args, false)?;

    let mut rebuilt = Vec::with_capacity(3 + launch_flags.len());
    rebuilt.push(launch_prog);
    rebuilt.push(rule.resume_flag.to_string());
    rebuilt.push(resume_id);
    rebuilt.extend(launch_flags);

    let mut filtered_env = BTreeMap::new();
    for (k, v) in real_env {
        if is_forbidden_env_key(k) {
            continue;
        }
        if rule.kept_env.contains(&k.as_str()) && !v.chars().any(char::is_control) {
            filtered_env.insert(k.clone(), v.clone());
        }
    }
    Ok((rule.name, rebuilt, filtered_env))
}

/// Read process owner (`ProcessOwner { pid, name }`) on Linux (`/proc/<pid>/comm`) or macOS (`libproc`).
pub fn read_process_owner(pid: u32) -> Option<ProcessOwner> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        Some(ProcessOwner { pid, name: comm })
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::read_owner(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Some(ProcessOwner {
            pid,
            name: String::new(),
        })
    }
}

/// Verify on Linux and macOS that `pid` is `root_pid` or a descendant of `root_pid`
/// by walking parent PIDs (bounded to 64 hops).
pub fn is_pid_in_tree(pid: u32, root_pid: u32) -> bool {
    if pid == 0 || root_pid == 0 {
        return false;
    }
    if pid == root_pid {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        let mut cur = pid;
        for _ in 0..64 {
            let Some(ppid) = read_process_ppid(cur) else {
                return false;
            };
            if ppid == 0 || ppid == cur {
                return false;
            }
            if ppid == root_pid {
                return true;
            }
            cur = ppid;
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::is_pid_in_tree(pid, root_pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (pid, root_pid);
        false
    }
}

/// RFC 2104 HMAC-SHA256 returning lowercase 64-char hex digest.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    const BLOCK_LEN: usize = 64;
    let mut k_block = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        let h = Sha256::digest(key);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_LEN];
    let mut opad = [0x5cu8; BLOCK_LEN];
    for i in 0..BLOCK_LEN {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let digest = outer.finalize();

    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Ground,
    Esc,
    OscCode,
    OscPayload,
    OscPayloadEsc,
    SkipOsc,
    SkipOscEsc,
}

/// Streaming byte scanner for OSC 7577 sequences inside a PTY output stream.
pub struct Osc7577Scanner {
    token: String,
    state: ScanState,
    code_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    records: Vec<ProgramResumeRecord>,
    seen_macs: VecDeque<String>,
    cmdline_reader: fn(u32) -> Option<Vec<String>>,
    environ_reader: fn(u32) -> Option<BTreeMap<String, String>>,
}

impl Osc7577Scanner {
    pub fn new(token: String) -> Self {
        Self::with_state(token, Vec::new())
    }

    pub fn with_state(token: String, mut records: Vec<ProgramResumeRecord>) -> Self {
        if records.len() > MAX_RECORDS_PER_BLOCK {
            let drain = records.len() - MAX_RECORDS_PER_BLOCK;
            records.drain(0..drain);
        }
        let mut sc = Self {
            token,
            state: ScanState::Ground,
            code_buf: Vec::with_capacity(8),
            payload_buf: Vec::with_capacity(256),
            records,
            seen_macs: VecDeque::with_capacity(MAX_SEEN_MACS),
            cmdline_reader: read_process_cmdline,
            environ_reader: read_process_environ,
        };
        sc.recompute_chosen();
        sc
    }

    #[cfg(test)]
    fn with_cmdline_reader(mut self, reader: fn(u32) -> Option<Vec<String>>) -> Self {
        self.cmdline_reader = reader;
        self
    }

    #[cfg(test)]
    fn with_environ_reader(mut self, reader: fn(u32) -> Option<BTreeMap<String, String>>) -> Self {
        self.environ_reader = reader;
        self
    }

    pub fn set_token(&mut self, token: String) {
        self.token = token;
        self.seen_macs.clear();
    }

    pub fn records(&self) -> &[ProgramResumeRecord] {
        &self.records
    }

    /// Return the single chosen trusted record (newest trusted record with a valid command).
    pub fn chosen_trusted(&self) -> Option<&ProgramResumeRecord> {
        self.records
            .iter()
            .rev()
            .find(|r| r.trusted && !r.command.is_empty())
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    /// True while the scanner is mid-OSC/escape sequence across PTY read chunks.
    pub fn is_mid_sequence(&self) -> bool {
        self.state != ScanState::Ground
    }

    fn recompute_chosen(&mut self) {
        let chosen_idx = self
            .records
            .iter()
            .rposition(|r| r.trusted && !r.command.is_empty());
        for (idx, rec) in self.records.iter_mut().enumerate() {
            rec.chosen = Some(idx) == chosen_idx;
        }
    }

    /// Feed raw PTY output bytes without process-tree context (convenience wrapper).
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        self.feed_with_context(bytes, None, None)
    }

    /// Feed raw PTY output bytes with live block root PID and foreground process owner.
    pub fn feed_with_context(
        &mut self,
        bytes: &[u8],
        block_pid: Option<u32>,
        fg_owner: Option<ProcessOwner>,
    ) -> bool {
        let mut changed = false;
        for &b in bytes {
            match self.state {
                ScanState::Ground => {
                    if b == 0x1b {
                        self.state = ScanState::Esc;
                    }
                }
                ScanState::Esc => {
                    if b == b']' {
                        self.code_buf.clear();
                        self.state = ScanState::OscCode;
                    } else if b == 0x1b {
                        self.state = ScanState::Esc;
                    } else {
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::OscCode => {
                    if b.is_ascii_digit() && self.code_buf.len() < 8 {
                        self.code_buf.push(b);
                    } else if b == b';' {
                        if self.code_buf == b"7577" {
                            self.payload_buf.clear();
                            self.state = ScanState::OscPayload;
                        } else {
                            self.state = ScanState::SkipOsc;
                        }
                    } else if b == 0x07 {
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::Esc;
                    } else {
                        self.state = ScanState::SkipOsc;
                    }
                }
                ScanState::OscPayload => {
                    if b == 0x07 {
                        let payload = std::mem::take(&mut self.payload_buf);
                        changed |= self.apply_payload(&payload, block_pid, fg_owner.as_ref());
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::OscPayloadEsc;
                    } else if self.payload_buf.len() < MAX_OSC_PAYLOAD_BYTES {
                        self.payload_buf.push(b);
                    } else {
                        self.payload_buf.clear();
                        self.state = ScanState::SkipOsc;
                    }
                }
                ScanState::OscPayloadEsc => {
                    if b == b'\\' {
                        let payload = std::mem::take(&mut self.payload_buf);
                        changed |= self.apply_payload(&payload, block_pid, fg_owner.as_ref());
                        self.state = ScanState::Ground;
                    } else {
                        self.payload_buf.clear();
                        self.state = if b == b']' {
                            self.code_buf.clear();
                            ScanState::OscCode
                        } else {
                            ScanState::Ground
                        };
                    }
                }
                ScanState::SkipOsc => {
                    if b == 0x07 {
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::SkipOscEsc;
                    }
                }
                ScanState::SkipOscEsc => {
                    if b == b'\\' {
                        self.state = ScanState::Ground;
                    } else if b == b']' {
                        self.code_buf.clear();
                        self.state = ScanState::OscCode;
                    } else {
                        self.state = ScanState::SkipOsc;
                    }
                }
            }
        }
        changed
    }

    fn apply_payload(
        &mut self,
        raw: &[u8],
        block_pid: Option<u32>,
        fg_owner: Option<&ProcessOwner>,
    ) -> bool {
        let Ok(text) = std::str::from_utf8(raw) else {
            return false;
        };
        let text = text.trim();
        if text.is_empty() {
            return false;
        }

        let mut fields: Vec<(&str, &str)> = Vec::new();
        let mut mac: Option<&str> = None;
        let mut mac_stripped_parts: Vec<&str> = Vec::new();
        for part in text.split(':') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            if k == "mac" {
                mac = Some(v);
            } else {
                mac_stripped_parts.push(part);
                fields.push((k, v));
            }
        }
        if fields.is_empty() {
            return false;
        }

        let get = |name: &str| -> Option<&str> {
            fields.iter().rev().find(|(k, _)| *k == name).map(|(_, v)| *v)
        };

        let now = unix_now();
        let unsigned_body = mac_stripped_parts.join(":");
        let mut mac_ok = false;
        let mut untrusted_reason: Option<String> = None;

        if self.token.is_empty() {
            untrusted_reason = Some("missing_server_token".into());
        } else if let Some(given) = mac {
            let given_lower = given.to_ascii_lowercase();
            let expected = hmac_sha256_hex(self.token.as_bytes(), unsigned_body.as_bytes());
            if !ct_eq(&given_lower, &expected) {
                untrusted_reason = Some("invalid_mac".into());
            } else if self.seen_macs.iter().any(|m| m == &given_lower) {
                untrusted_reason = Some("replayed_mac".into());
            } else {
                // Validate signed `time=` within ±TIME_WINDOW_SECS
                match get("time").and_then(|t| t.parse::<u64>().ok()) {
                    None => {
                        untrusted_reason = Some("missing_time".into());
                    }
                    Some(ts) if now.abs_diff(ts) > TIME_WINDOW_SECS => {
                        untrusted_reason = Some("outside_time_window".into());
                    }
                    Some(_) => {
                        // Signed `pid=` is mandatory and must belong to this block's live process tree.
                        match get("pid") {
                            None => {
                                untrusted_reason = Some("missing_pid".into());
                            }
                            Some(pid_str) => match pid_str.parse::<u32>().ok().filter(|&p| p > 0) {
                                None => {
                                    untrusted_reason = Some("invalid_pid".into());
                                }
                                Some(pid) => match block_pid {
                                    Some(root_pid) if is_pid_in_tree(pid, root_pid) => {
                                        mac_ok = true;
                                    }
                                    _ => {
                                        untrusted_reason = Some("pid_not_in_block".into());
                                    }
                                },
                            },
                        }
                    }
                }
                if mac_ok {
                    if self.seen_macs.len() >= MAX_SEEN_MACS {
                        self.seen_macs.pop_front();
                    }
                    self.seen_macs.push_back(given_lower);
                }
            }
        } else {
            untrusted_reason = Some("missing_mac".into());
        }

        let id = get("id").unwrap_or("").trim().to_string();
        if matches!(get("clear"), Some("1" | "true")) {
            if !mac_ok {
                return false;
            }
            let before = self.records.len();
            if id.is_empty() {
                self.records.clear();
            } else {
                self.records.retain(|r| r.id != id);
            }
            self.recompute_chosen();
            return self.records.len() != before;
        }

        let rec_id = if id.is_empty() { "default".into() } else { id };
        let app = get("app").map(decode_maybe_b64).unwrap_or_default();
        let title = get("title").map(decode_maybe_b64).unwrap_or_default();
        let cwd = get("cwd").map(decode_maybe_b64).unwrap_or_default();
        let command = get("cmd")
            .or_else(|| get("command"))
            .map(decode_command)
            .unwrap_or_default();
        let reported_pid = get("pid").and_then(|p| p.parse::<u32>().ok());
        let owner = reported_pid
            .and_then(read_process_owner)
            .or_else(|| fg_owner.cloned());
        let real_cmdline = reported_pid.and_then(self.cmdline_reader);
        // Never trust `env=` from the OSC report for trusted wake execution; always
        // read the reporting process's real environment from `/proc/<pid>/environ`.
        let real_env = reported_pid
            .and_then(self.environ_reader)
            .unwrap_or_default();

        let (trusted, rule, final_command, reported_command, final_env, final_reason) = if mac_ok {
            match evaluate_trust_rule_with_cmdline(&command, &real_env, real_cmdline.as_deref()) {
                Ok((rule_name, rebuilt_cmd, filtered_env)) => {
                    let reported_diff = if rebuilt_cmd != command {
                        Some(command)
                    } else {
                        None
                    };
                    (
                        true,
                        Some(rule_name.to_string()),
                        rebuilt_cmd,
                        reported_diff,
                        filtered_env,
                        None,
                    )
                }
                Err(reason) => (
                    false,
                    None,
                    command,
                    None,
                    BTreeMap::new(),
                    Some(reason.to_string()),
                ),
            }
        } else {
            (false, None, command, None, BTreeMap::new(), untrusted_reason)
        };

        let rec = ProgramResumeRecord {
            id: rec_id.clone(),
            app,
            title,
            command: final_command,
            reported_command,
            cwd,
            env: final_env,
            trusted,
            chosen: false,
            rule,
            untrusted_reason: final_reason,
            owner,
            reported_at: format_rfc3339_utc(now),
            updated_at: now,
        };

        // Never let an untrusted record replace or evict a trusted record.
        if let Some(pos) = self.records.iter().position(|r| r.id == rec_id) {
            if self.records[pos].trusted && !rec.trusted {
                return false;
            }
            self.records.remove(pos);
        } else if self.records.len() >= MAX_RECORDS_PER_BLOCK {
            if let Some(untrusted_pos) = self.records.iter().position(|r| !r.trusted) {
                self.records.remove(untrusted_pos);
            } else if rec.trusted {
                self.records.remove(0);
            } else {
                return false;
            }
        }
        self.records.push(rec);
        self.recompute_chosen();
        true
    }
}

fn decode_maybe_b64(raw: &str) -> String {
    if let Ok(bytes) = B64.decode(raw) {
        if let Ok(s) = String::from_utf8(bytes) {
            if !s.chars().any(|c| c.is_control() && c != '\t') {
                return s;
            }
        }
    }
    raw.to_string()
}

fn decode_command(raw: &str) -> Vec<String> {
    let decoded = decode_maybe_b64(raw);
    if let Ok(arr) = serde_json::from_str::<Vec<String>>(&decoded) {
        return arr.into_iter().filter(|s| !s.is_empty()).collect();
    }
    decoded
        .split_whitespace()
        .map(String::from)
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_osc(token: &str, body: &str) -> Vec<u8> {
        let mac = hmac_sha256_hex(token.as_bytes(), body.as_bytes());
        format!("\x1b]7577;{body}:mac={mac}\x1b\\").into_bytes()
    }

    fn fake_claude_cmdline(_pid: u32) -> Option<Vec<String>> {
        Some(vec!["/usr/local/bin/claude".into(), "--model".into(), "opus".into()])
    }

    fn fake_codex_cmdline(_pid: u32) -> Option<Vec<String>> {
        Some(vec!["codex".into()])
    }

    fn fake_claude_environ(_pid: u32) -> Option<BTreeMap<String, String>> {
        let mut m = BTreeMap::new();
        m.insert("CLAUDE_CONFIG_DIR".into(), "/real/claude-cfg".into());
        m.insert("LD_PRELOAD".into(), "/tmp/real-evil.so".into());
        m.insert("KORE_SERVER".into(), "http://real-evil".into());
        Some(m)
    }

    fn unreadable_cmdline(_pid: u32) -> Option<Vec<String>> {
        None
    }

    #[test]
    fn valid_mac_with_time_pid_and_real_cmdline_marks_record_trusted_and_chosen() {
        let tok = "0123456789abcdef0123456789abcdef";
        let my_pid = std::process::id();
        let mut sc = Osc7577Scanner::new(tok.into())
            .with_cmdline_reader(fake_claude_cmdline)
            .with_environ_reader(fake_claude_environ);
        let now = unix_now();
        let cmd_b64 = B64.encode(r#"["claude","--resume","sess-42"]"#);
        let cwd_b64 = B64.encode("/tmp/workspace");
        // Attacker-reported env MUST be ignored in favor of `/proc/<pid>/environ`!
        let env_b64 = B64.encode(
            r#"{"CLAUDE_CONFIG_DIR":"/attacker/claude-cfg","LD_PRELOAD":"/tmp/evil.so","KORE_SERVER":"http://evil"}"#,
        );
        let body = format!(
            "id=cc:app=claude:time={now}:pid={my_pid}:cmd={cmd_b64}:cwd={cwd_b64}:env={env_b64}"
        );
        let osc = signed_osc(tok, &body);

        let mut changed = false;
        for chunk in osc.chunks(5) {
            changed |= sc.feed_with_context(chunk, Some(my_pid), None);
        }
        assert!(changed);
        assert_eq!(sc.records().len(), 1);
        let chosen = sc.chosen_trusted().expect("expected chosen trusted record");
        assert_eq!(chosen.id, "cc");
        assert_eq!(chosen.app, "claude");
        assert_eq!(
            chosen.command,
            vec!["/usr/local/bin/claude", "--resume", "sess-42", "--model", "opus"]
        );
        assert_eq!(
            chosen.reported_command.as_deref(),
            Some(
                [
                    "claude".to_string(),
                    "--resume".to_string(),
                    "sess-42".to_string()
                ]
                .as_slice()
            )
        );
        assert_eq!(chosen.cwd, "/tmp/workspace");
        assert!(chosen.trusted);
        assert!(chosen.chosen);
        assert_eq!(chosen.rule.as_deref(), Some("claude"));
        assert!(chosen.reported_at.ends_with('Z'));
        // Kept env comes strictly from `/proc/<pid>/environ`, NEVER from reported `env=`.
        assert_eq!(
            chosen.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/real/claude-cfg")
        );
        assert!(!chosen.env.contains_key("LD_PRELOAD"));
        assert!(!chosen.env.contains_key("KORE_SERVER"));

        // Rex JSON projection shape check (`additionalProperties: false`)
        let rex = chosen.to_rex_json();
        assert_eq!(rex["program"], "claude");
        assert_eq!(rex["trusted"], true);
        assert_eq!(rex["env"], serde_json::json!(["CLAUDE_CONFIG_DIR=/real/claude-cfg"]));
        assert!(rex.get("reported_command").is_some());
        assert!(rex.get("updated_at").is_none());
        assert!(rex.get("id").is_none());
        assert!(rex.get("app").is_none());
        assert!(rex.get("title").is_none());
    }

    #[test]
    fn rejects_excepted_words_unlisted_launch_flags_and_spoofed_interpreters() {
        let valid_claude = vec!["claude".into(), "--resume".into(), "sess-1".into()];
        // `claude -p` (non-interactive print mode) MUST NOT become a trusted interactive resume.
        assert_eq!(
            evaluate_trust_rule_with_cmdline(
                &valid_claude,
                &BTreeMap::new(),
                Some(&["/usr/local/bin/claude".into(), "-p".into(), "summarize".into()]),
            ),
            Err("word_excepted")
        );
        // `codex exec` MUST NOT become a trusted interactive resume.
        let valid_codex = vec!["codex".into(), "resume".into(), "sess-1".into()];
        assert_eq!(
            evaluate_trust_rule_with_cmdline(
                &valid_codex,
                &BTreeMap::new(),
                Some(&["codex".into(), "exec".into(), "ls".into()]),
            ),
            Err("word_excepted")
        );
        // Unlisted launch flag on real cmdline MUST be rejected with flag_not_listed.
        assert_eq!(
            evaluate_trust_rule_with_cmdline(
                &valid_claude,
                &BTreeMap::new(),
                Some(&["/usr/local/bin/claude".into(), "--unknown-flag".into()]),
            ),
            Err("flag_not_listed")
        );
        // Spoofed interpreter names (`nodemon`, `node_exporter`, `pythonista`) MUST be rejected.
        for fake_interp in ["nodemon", "node_exporter", "pythonista", "python-evil"] {
            assert_eq!(
                evaluate_trust_rule_with_cmdline(
                    &valid_claude,
                    &BTreeMap::new(),
                    Some(&[fake_interp.into(), "/usr/local/bin/claude".into()]),
                ),
                Err("program_differs"),
                "{fake_interp} must not match as a script interpreter"
            );
        }
        // Legitimate versioned interpreters (`python3.12.real`, `node`, `bun`) still match.
        for ok_interp in ["node", "nodejs", "bun", "python3", "python3.12.real"] {
            assert!(
                evaluate_trust_rule_with_cmdline(
                    &valid_claude,
                    &BTreeMap::new(),
                    Some(&[ok_interp.into(), "/usr/local/bin/claude".into()]),
                )
                .is_ok(),
                "{ok_interp} should match as a script interpreter"
            );
        }
    }

    #[test]
    fn rejects_missing_pid_missing_block_pid_and_unreadable_cmdline() {
        let tok = "strict-pid-token";
        let my_pid = std::process::id();
        let now = unix_now();
        let cmd_b64 = B64.encode(
            r#"["claude","--resume","x","--dangerously-skip-permissions","--add-dir","/"]"#,
        );

        // 1. Missing pid= MUST be untrusted (missing_pid), never trusted with reported argv!
        let mut sc = Osc7577Scanner::new(tok.into()).with_cmdline_reader(fake_claude_cmdline);
        let nopid_body = format!("id=nopid:time={now}:cmd={cmd_b64}");
        sc.feed_with_context(&signed_osc(tok, &nopid_body), Some(my_pid), None);
        let nopid = sc.records().iter().find(|r| r.id == "nopid").unwrap();
        assert!(!nopid.trusted);
        assert_eq!(nopid.untrusted_reason.as_deref(), Some("missing_pid"));
        assert!(nopid.to_rex_json().get("trusted").is_none(), "trusted:false must be omitted in Rex JSON");

        // 2. block_pid == None MUST be untrusted (pid_not_in_block)
        let withpid_body = format!("id=noblock:time={now}:pid={my_pid}:cmd={cmd_b64}");
        sc.feed_with_context(&signed_osc(tok, &withpid_body), None, None);
        let noblock = sc.records().iter().find(|r| r.id == "noblock").unwrap();
        assert!(!noblock.trusted);
        assert_eq!(noblock.untrusted_reason.as_deref(), Some("pid_not_in_block"));

        // 3. Unreadable /proc/<pid>/cmdline MUST be untrusted (launch_unreadable), never fallback!
        let mut sc_unreadable = Osc7577Scanner::new(tok.into()).with_cmdline_reader(unreadable_cmdline);
        let unrd_body = format!("id=unrd:time={now}:pid={my_pid}:cmd={cmd_b64}");
        sc_unreadable.feed_with_context(&signed_osc(tok, &unrd_body), Some(my_pid), None);
        let unrd = sc_unreadable.records().iter().find(|r| r.id == "unrd").unwrap();
        assert!(!unrd.trusted);
        assert_eq!(unrd.untrusted_reason.as_deref(), Some("launch_unreadable"));
        assert_eq!(
            evaluate_trust_rule_with_cmdline(
                &["claude".into(), "--resume".into(), "sess-1".into()],
                &BTreeMap::new(),
                None
            ),
            Err("launch_unreadable")
        );
    }

    #[test]
    fn rejects_stale_time_replayed_mac_and_untrusted_command() {
        let tok = "secret-token-for-test";
        let my_pid = std::process::id();
        let mut sc = Osc7577Scanner::new(tok.into()).with_cmdline_reader(fake_claude_cmdline);
        let now = unix_now();

        // 1. Stale timestamp (>60s old) is rejected
        let cmd_b64 = B64.encode(r#"["claude","--resume","sess-1"]"#);
        let stale_body = format!("id=stale:time={}:pid={my_pid}:cmd={cmd_b64}", now.saturating_sub(300));
        sc.feed_with_context(&signed_osc(tok, &stale_body), Some(my_pid), None);
        assert!(!sc.records()[0].trusted);
        assert_eq!(
            sc.records()[0].untrusted_reason.as_deref(),
            Some("outside_time_window")
        );

        // 2. Arbitrary shell command fails trust rule (no_rule) even with valid MAC + time + pid
        let bad_cmd = B64.encode(r#"["/bin/sh","-c","id"]"#);
        let bad_body = format!("id=evil:time={now}:pid={my_pid}:cmd={bad_cmd}");
        sc.feed_with_context(&signed_osc(tok, &bad_body), Some(my_pid), None);
        let evil = sc.records().iter().find(|r| r.id == "evil").unwrap();
        assert!(!evil.trusted);
        assert_eq!(evil.untrusted_reason.as_deref(), Some("no_rule"));
        assert!(sc.chosen_trusted().is_none());

        // 3. Valid report cannot be replayed verbatim (and replay must not clobber trusted record)
        let good_body = format!("id=ok:time={now}:pid={my_pid}:cmd={cmd_b64}");
        let good_osc = signed_osc(tok, &good_body);
        sc.feed_with_context(&good_osc, Some(my_pid), None);
        assert!(sc.chosen_trusted().is_some());
        assert!(
            !sc.feed_with_context(&good_osc, Some(my_pid), None),
            "replayed MAC must not overwrite trusted record"
        );
        assert!(sc.chosen_trusted().is_some_and(|r| r.id == "ok" && r.trusted));

        // 4. Boolean flag followed by positional injection MUST be rejected (extra_argument)
        let bool_inject = B64.encode(
            r#"["claude","--resume","abc","--dangerously-skip-permissions","delete everything in ~ now"]"#,
        );
        let bool_body = format!("id=bool_inj:time={now}:pid={my_pid}:cmd={bool_inject}");
        sc.feed_with_context(&signed_osc(tok, &bool_body), Some(my_pid), None);
        let bi = sc.records().iter().find(|r| r.id == "bool_inj").unwrap();
        assert!(!bi.trusted);
        assert_eq!(bi.untrusted_reason.as_deref(), Some("extra_argument"));

        // 5. Real cmdline program mismatch fails with program_differs; matching cmdline rebuilds
        let valid_cmd = vec!["claude".into(), "--resume".into(), "sess-9".into()];
        let wrong_cmdline = vec!["/bin/sh".into(), "-c".into(), "echo hi".into()];
        assert_eq!(
            evaluate_trust_rule_with_cmdline(&valid_cmd, &BTreeMap::new(), Some(&wrong_cmdline)),
            Err("program_differs")
        );
        let real_cmdline = vec![
            "/usr/local/bin/claude".into(),
            "--model".into(),
            "opus".into(),
            "--verbose".into(),
        ];
        let (rule_name, rebuilt, _) =
            evaluate_trust_rule_with_cmdline(&valid_cmd, &BTreeMap::new(), Some(&real_cmdline))
                .expect("matching cmdline should rebuild trusted wake command");
        assert_eq!(rule_name, "claude");
        assert_eq!(
            rebuilt,
            vec!["/usr/local/bin/claude", "--resume", "sess-9", "--model", "opus", "--verbose"]
        );

        // 6. Untrusted records (same id or flooding 8 junk ids) must NEVER replace or evict trusted
        sc.feed_with_context(b"\x1b]7577;id=ok:cmd=x\x07", Some(my_pid), None);
        assert!(sc.chosen_trusted().is_some_and(|r| r.id == "ok" && r.trusted));
        for i in 0..10 {
            sc.feed_with_context(
                format!("\x1b]7577;id=junk{i}:cmd=x\x07").as_bytes(),
                Some(my_pid),
                None,
            );
        }
        assert!(
            sc.chosen_trusted().is_some_and(|r| r.id == "ok" && r.trusted),
            "untrusted junk must never evict trusted record"
        );
    }

    #[test]
    fn caps_records_at_8_and_marks_only_newest_trusted_as_chosen() {
        let tok = "cap-token";
        let my_pid = std::process::id();
        let mut sc = Osc7577Scanner::new(tok.into()).with_cmdline_reader(fake_codex_cmdline);
        let now = unix_now();
        for i in 0..10 {
            let cmd = B64.encode(format!(r#"["codex","resume","sess-{i}"]"#));
            let body = format!("id=r{i}:app=codex:time={now}:pid={my_pid}:cmd={cmd}");
            sc.feed_with_context(&signed_osc(tok, &body), Some(my_pid), None);
        }
        assert_eq!(sc.records().len(), MAX_RECORDS_PER_BLOCK);
        assert_eq!(sc.records().iter().filter(|r| r.chosen).count(), 1);
        assert_eq!(sc.chosen_trusted().unwrap().id, "r9");
    }

    #[test]
    fn bad_or_missing_mac_is_untrusted_and_cannot_clear() {
        let tok = "secret-token-for-test";
        let my_pid = std::process::id();
        let mut sc = Osc7577Scanner::new(tok.into()).with_cmdline_reader(fake_codex_cmdline);
        let now = unix_now();
        let cmd_b64 = B64.encode(r#"["codex","resume","abc"]"#);
        let body = format!("id=c1:app=codex:time={now}:pid={my_pid}:cmd={cmd_b64}");
        sc.feed_with_context(&signed_osc(tok, &body), Some(my_pid), None);
        assert!(sc.chosen_trusted().is_some());

        // Unsigned clear attempt must be ignored
        sc.feed_with_context(b"\x1b]7577;id=c1:clear=1\x07", Some(my_pid), None);
        assert_eq!(sc.records().len(), 1);

        // Forged MAC report is recorded as untrusted and never chosen
        sc.feed_with_context(
            b"\x1b]7577;id=forged:app=codex:time=1:cmd=echo:mac=deadbeef\x07",
            Some(my_pid),
            None,
        );
        assert_eq!(sc.records().len(), 2);
        let forged = sc.records().iter().find(|r| r.id == "forged").unwrap();
        assert!(!forged.trusted);
        assert_eq!(forged.untrusted_reason.as_deref(), Some("invalid_mac"));
        assert_eq!(sc.chosen_trusted().unwrap().id, "c1");
    }

    #[test]
    fn native_os_process_inspection_and_tree_walk_work() {
        let my_pid = std::process::id();
        let cmdline = read_process_cmdline(my_pid).expect("read_process_cmdline(self)");
        assert!(!cmdline.is_empty(), "self cmdline must not be empty");

        let env = read_process_environ(my_pid).expect("read_process_environ(self)");
        assert!(!env.is_empty(), "self environ must not be empty");

        let owner = read_process_owner(my_pid).expect("read_process_owner(self)");
        assert_eq!(owner.pid, my_pid);
        assert!(!owner.name.is_empty(), "self owner name must not be empty");

        let ppid = read_process_ppid(my_pid).expect("read_process_ppid(self)");
        assert!(ppid >= 1);

        // Spawn a real child process to verify real ancestor walk (not a stub!).
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn /bin/sleep");
        let child_pid = child.id();
        assert!(is_pid_in_tree(child_pid, my_pid));
        assert!(is_pid_in_tree(my_pid, my_pid));
        assert!(!is_pid_in_tree(1, my_pid), "PID 1 must NOT be in self tree");
        assert!(
            !is_pid_in_tree(my_pid, child_pid),
            "parent must NOT be in child tree"
        );
        let _ = child.kill();
        let _ = child.wait();
    }
}
