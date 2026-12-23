//! Rex-parity `kore config`, `kore keymap`, `kore completion`, and `kore terminfo` commands.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::exit::CliExitError;
use crate::hosts::default_runtime_dir;
use crate::v21_rpc::{format_table, print_json_pretty, V21Client};

// ---------------------------------------------------------------------------
// CLI Definitions
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Print the resolved path to `kore.toml`
    Path {
        /// Output path information as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the current `kore.toml` configuration
    Show {
        /// Output configuration as JSON
        #[arg(long)]
        json: bool,
    },
    /// Load `kore.toml` and report bindings, actions, and any errors/warnings
    Check {
        /// Optional path to a `kore.toml` file (defaults to the account's config file)
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
        /// Output check report as JSON
        #[arg(long)]
        json: bool,
    },
    /// Make the running server read `kore.toml` again (`server.config_reload`)
    Reload {
        /// Output reload result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Read a setting from `kore.toml` (`key` or `section.key`)
    Get {
        /// Setting key (e.g. `keymap.ctrl+k` or `general.shell`)
        #[arg(value_name = "KEY")]
        key: String,
        /// Output value as JSON
        #[arg(long)]
        json: bool,
    },
    /// Safely set a value in `kore.toml` (`key` or `section.key`) preserving existing entries
    Set {
        /// Setting key (e.g. `keymap.ctrl+k` or `general.shell`)
        #[arg(value_name = "KEY")]
        key: String,
        /// Value to write
        #[arg(value_name = "VALUE")]
        value: String,
        /// Output updated entry as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug)]
pub struct KeymapArgs {
    /// Send the `client.keymap` request JSON in FILE (`-` reads stdin)
    #[arg(long = "request", value_name = "FILE")]
    pub request: Option<String>,
    /// Read local `kore.toml` directly without contacting a running server
    #[arg(long)]
    pub local: bool,
    /// Output the keymap response as JSON
    #[arg(long)]
    pub json: bool,
    #[command(subcommand)]
    pub action: Option<KeymapAction>,
}

#[derive(Subcommand, Debug)]
pub enum KeymapAction {
    /// List resolved key bindings (alias: `show`)
    #[command(visible_alias = "show")]
    List {
        /// Send the `client.keymap` request JSON in FILE (`-` reads stdin)
        #[arg(long = "request", value_name = "FILE")]
        request: Option<String>,
        /// Read local `kore.toml` directly without contacting a running server
        #[arg(long)]
        local: bool,
        /// Output the keymap response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Validate key bindings against the server or local `kore.toml`
    Check {
        /// Send the `client.keymap` request JSON in FILE (`-` reads stdin)
        #[arg(long = "request", value_name = "FILE")]
        request: Option<String>,
        /// Validate local `kore.toml` directly without contacting a running server
        #[arg(long)]
        local: bool,
        /// Output diagnostics as JSON
        #[arg(long)]
        json: bool,
    },
    /// Export resolved keymap bindings as JSON or TOML
    Export {
        /// Export format (`json` or `toml`)
        #[arg(long, default_value = "json", value_name = "FORMAT")]
        format: String,
        /// Export local `kore.toml` directly without contacting a running server
        #[arg(long)]
        local: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum CompletionAction {
    /// Generate Bash completion script
    Bash,
    /// Generate Zsh completion script
    Zsh,
    /// Generate Fish completion script
    Fish,
    /// Generate PowerShell completion script
    Powershell,
    /// Generate Nushell completion script
    Nu,
}

#[derive(Subcommand, Debug)]
pub enum TerminfoAction {
    /// Report the TERM a new terminal would be given, and why
    Status {
        /// Output the status report as JSON
        #[arg(long)]
        json: bool,
    },
    /// Install Kore's terminfo entry (`xterm-kore` / `xterm-ghostty`) and SSH guard
    Setup {
        /// Install the terminfo entry alone without editing SSH configuration
        #[arg(long = "entry-only")]
        entry_only: bool,
        /// Report what would change without writing anything
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Install machine-wide into `/usr/share/terminfo` and `/etc/ssh/ssh_config.d/50-kore.conf`
        #[arg(long)]
        system: bool,
        /// Output what the run did as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove Kore's SSH guard, leaving the terminfo entry installed
    Remove {
        /// Report what would change without writing anything
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Remove the machine-wide SSH guard instead of the user guard
        #[arg(long)]
        system: bool,
        /// Output what the run did as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the terminfo source (`kore terminfo show | tic -x -`)
    Show {
        /// Terminfo primary name (`xterm-kore` or `xterm-ghostty`)
        #[arg(long, default_value = "xterm-kore", value_name = "NAME")]
        name: String,
    },
    /// Install Kore's terminfo entry on other machines over SSH
    Host {
        /// One or more SSH destinations (`[user@]host`)
        #[arg(required = true, value_name = "DEST")]
        destinations: Vec<String>,
        /// Print commands without executing SSH
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Output per-host results as JSON
        #[arg(long)]
        json: bool,
    },
}

// ---------------------------------------------------------------------------
// `kore config` implementation
// ---------------------------------------------------------------------------

pub fn resolve_config_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("KORE_CONFIG") {
        let t = explicit.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    let rt_toml = default_runtime_dir().join("kore.toml");
    if rt_toml.exists() {
        return rt_toml;
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let t = xdg.trim();
        if !t.is_empty() {
            return PathBuf::from(t).join("kore").join("kore.toml");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home)
        .join(".config")
        .join("kore")
        .join("kore.toml")
}

#[derive(Debug, Clone)]
pub struct ParsedConfig {
    pub path: PathBuf,
    pub exists: bool,
    pub bindings: Vec<(Vec<String>, String, usize)>,
    pub actions: Vec<String>,
    pub settings: Vec<(String, String, String, usize)>, // (section, key, val, line)
    pub diagnostics: Vec<Value>,
}

pub fn parse_kore_toml_file(path: &Path) -> ParsedConfig {
    let exists = path.exists();
    let Ok(raw) = fs::read_to_string(path) else {
        return ParsedConfig {
            path: path.to_path_buf(),
            exists,
            bindings: Vec::new(),
            actions: Vec::new(),
            settings: Vec::new(),
            diagnostics: Vec::new(),
        };
    };

    let mut bindings = Vec::new();
    let mut actions = Vec::new();
    let mut settings = Vec::new();
    let mut diagnostics = Vec::new();
    let mut section = String::new();
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("kore.toml");

    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                diagnostics.push(json!({
                    "severity": "error",
                    "source": format!("{fname}:{line_no}"),
                    "message": format!("unclosed section header at line {line_no}"),
                }));
                continue;
            }
            section = line[1..line.len() - 1].trim().to_string();
            if section.is_empty() {
                diagnostics.push(json!({
                    "severity": "error",
                    "source": format!("{fname}:{line_no}"),
                    "message": format!("empty section header at line {line_no}"),
                }));
                continue;
            }
            if let Some(act_name) = section.strip_prefix("actions.") {
                let n = act_name.trim().to_string();
                if !n.is_empty() && !actions.contains(&n) {
                    actions.push(n);
                }
            }
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('=') else {
            diagnostics.push(json!({
                "severity": "error",
                "source": format!("{fname}:{line_no}"),
                "message": format!("expected key = value at line {line_no}"),
            }));
            continue;
        };
        let key = unquote_toml(lhs.trim());
        let val = unquote_toml(rhs.trim());
        if key.is_empty() {
            diagnostics.push(json!({
                "severity": "error",
                "source": format!("{fname}:{line_no}"),
                "message": format!("empty key at line {line_no}"),
            }));
            continue;
        }
        settings.push((section.clone(), key.clone(), val.clone(), line_no));
        if matches!(section.as_str(), "keymap" | "keys" | "bindings") {
            let seq: Vec<String> = key.split_whitespace().map(ToString::to_string).collect();
            if seq.is_empty() || val.is_empty() {
                diagnostics.push(json!({
                    "severity": "warning",
                    "source": format!("{fname}:{line_no}"),
                    "message": format!("incomplete keymap binding at line {line_no}"),
                }));
            } else {
                for k in &seq {
                    if let Err(e) = crate::send_key::parse_rex_key(k) {
                        diagnostics.push(json!({
                            "severity": "warning",
                            "source": format!("{fname}:{line_no}"),
                            "message": format!("key {k:?} in binding: {e}"),
                        }));
                    }
                }
                bindings.push((seq, val, line_no));
            }
        }
    }

    ParsedConfig {
        path: path.to_path_buf(),
        exists,
        bindings,
        actions,
        settings,
        diagnostics,
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => return &line[..i],
            _ => {}
        }
    }
    line
}

fn unquote_toml(s: &str) -> String {
    let t = s.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        t.to_string()
    }
}

fn format_toml_key(k: &str) -> String {
    if !k.is_empty()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        k.to_string()
    } else {
        format!("\"{}\"", k.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn format_toml_value(v: &str) -> String {
    let t = v.trim();
    if t == "true" || t == "false" || t.parse::<i64>().is_ok() {
        t.to_string()
    } else {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Safely update or insert `(section, key) = value` in a TOML string while preserving
/// all comments and unrelated lines/sections.
pub fn set_toml_key_in_str(existing: &str, section: &str, key: &str, value: &str) -> String {
    let formatted_line = format!("{} = {}", format_toml_key(key), format_toml_value(value));
    let mut lines: Vec<String> = if existing.is_empty() {
        Vec::new()
    } else {
        existing.lines().map(ToString::to_string).collect()
    };

    let mut cur_section = String::new();
    let mut section_found_at: Option<usize> = None;
    let mut section_end_at: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        let stripped = strip_toml_comment(line).trim();
        if stripped.starts_with('[') && stripped.ends_with(']') {
            if cur_section == section && section_found_at.is_some() && section_end_at.is_none() {
                section_end_at = Some(idx);
            }
            cur_section = stripped[1..stripped.len() - 1].trim().to_string();
            if cur_section == section {
                section_found_at = Some(idx);
            }
            continue;
        }
        if cur_section == section {
            if let Some((lhs, _)) = stripped.split_once('=') {
                if unquote_toml(lhs.trim()) == key {
                    lines[idx] = formatted_line;
                    let mut out = lines.join("\n");
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    return out;
                }
            }
        }
    }

    if section.is_empty() {
        // Insert before first section header if any.
        let insert_at = lines
            .iter()
            .position(|l| {
                let s = strip_toml_comment(l).trim();
                s.starts_with('[') && s.ends_with(']')
            })
            .unwrap_or(lines.len());
        lines.insert(insert_at, formatted_line);
    } else if section_found_at.is_some() {
        let insert_at = section_end_at.unwrap_or(lines.len());
        lines.insert(insert_at, formatted_line);
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(format!("[{section}]"));
        lines.push(formatted_line);
    }

    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn split_section_key(raw: &str) -> Result<(String, String)> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(CliExitError::usage("config key must not be empty").into());
    }
    if let Some((sec, k)) = t.split_once('.') {
        let sec = sec.trim();
        let k = k.trim();
        if k.is_empty() {
            return Err(CliExitError::usage(format!("invalid config key {raw:?}")).into());
        }
        Ok((sec.to_string(), k.to_string()))
    } else {
        Ok((String::new(), t.to_string()))
    }
}

pub async fn dispatch_config(v21: Option<&V21Client>, action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Path { json } => {
            let p = resolve_config_path();
            if json {
                print_json_pretty(&json!({
                    "path": p.display().to_string(),
                    "exists": p.exists(),
                }))?;
            } else {
                println!("{}", p.display());
            }
            Ok(())
        }
        ConfigAction::Show { json } => {
            let p = resolve_config_path();
            let exists = p.exists();
            let content = if exists {
                fs::read_to_string(&p)
                    .map_err(|e| CliExitError::runtime(format!("read {}: {e}", p.display())))?
            } else {
                String::new()
            };
            if json {
                print_json_pretty(&json!({
                    "path": p.display().to_string(),
                    "exists": exists,
                    "content": content,
                }))?;
            } else if !exists {
                println!("# {} (not created yet)", p.display());
            } else {
                print!("{content}");
                if !content.is_empty() && !content.ends_with('\n') {
                    println!();
                }
            }
            Ok(())
        }
        ConfigAction::Check { path, json } => {
            let p = path.unwrap_or_else(resolve_config_path);
            let parsed = parse_kore_toml_file(&p);
            let has_err = parsed
                .diagnostics
                .iter()
                .any(|d| d["severity"].as_str() == Some("error"));
            if json {
                print_json_pretty(&json!({
                    "path": parsed.path.display().to_string(),
                    "exists": parsed.exists,
                    "bindings": parsed.bindings.len(),
                    "actions": parsed.actions.len(),
                    "settings": parsed.settings.len(),
                    "diagnostics": parsed.diagnostics,
                    "ok": !has_err,
                }))?;
            } else {
                println!(
                    "config:   {} ({})",
                    parsed.path.display(),
                    if parsed.exists { "found" } else { "not found (using defaults)" }
                );
                println!("bindings: {}", parsed.bindings.len());
                println!("actions:  {}", parsed.actions.len());
                println!("settings: {}", parsed.settings.len());
                for d in &parsed.diagnostics {
                    println!(
                        "{}: {}: {}",
                        d["severity"].as_str().unwrap_or("info"),
                        d["source"].as_str().unwrap_or("config"),
                        d["message"].as_str().unwrap_or("")
                    );
                }
            }
            if has_err {
                return Err(CliExitError::runtime("config check failed with errors").into());
            }
            Ok(())
        }
        ConfigAction::Reload { json } => {
            let client = v21.ok_or_else(|| {
                CliExitError::unreachable("cannot reload config: no Kore server connection")
            })?;
            crate::server_cmds::cmd_server_reload(client, json).await
        }
        ConfigAction::Get { key, json } => {
            let (sec, k) = split_section_key(&key)?;
            let p = resolve_config_path();
            let parsed = parse_kore_toml_file(&p);
            let found = parsed
                .settings
                .iter()
                .rev()
                .find(|(s, kk, _, _)| s == &sec && kk == &k);
            let Some((_, _, val, _)) = found else {
                return Err(CliExitError::not_found(format!(
                    "config key {key:?} not found in {}",
                    p.display()
                ))
                .into());
            };
            if json {
                print_json_pretty(&json!({
                    "path": p.display().to_string(),
                    "key": key,
                    "value": val,
                }))?;
            } else {
                println!("{val}");
            }
            Ok(())
        }
        ConfigAction::Set { key, value, json } => {
            let (sec, k) = split_section_key(&key)?;
            let p = resolve_config_path();
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| CliExitError::runtime(format!("create {}: {e}", parent.display())))?;
            }
            let existing = if p.exists() {
                fs::read_to_string(&p)
                    .map_err(|e| CliExitError::runtime(format!("read {}: {e}", p.display())))?
            } else {
                String::new()
            };
            let updated = set_toml_key_in_str(&existing, &sec, &k, &value);
            kore_proto::fs_sec::atomic_write_private(&p, updated.as_bytes(), 0o600)
                .map_err(|e| CliExitError::runtime(format!("write {}: {e}", p.display())))?;
            if json {
                print_json_pretty(&json!({
                    "ok": true,
                    "path": p.display().to_string(),
                    "key": key,
                    "value": value,
                }))?;
            } else {
                println!("Set {key} = {value} in {}", p.display());
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// `kore keymap` implementation
// ---------------------------------------------------------------------------

fn read_keymap_request(request_file: Option<&str>) -> Result<Value> {
    let Some(raw) = request_file else {
        return Ok(json!({}));
    };
    let text = if raw == "-" {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        fs::read_to_string(raw)
            .map_err(|e| CliExitError::runtime(format!("read keymap request {raw}: {e}")))?
    };
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| CliExitError::usage(format!("invalid JSON in keymap request: {e}")))?;
    if !v.is_object() {
        return Err(CliExitError::usage("keymap request must be a JSON object").into());
    }
    Ok(v)
}

fn local_keymap_response() -> Value {
    let p = resolve_config_path();
    let parsed = parse_kore_toml_file(&p);
    let fname = p
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("kore.toml");
    let bindings: Vec<Value> = parsed
        .bindings
        .into_iter()
        .rev()
        .map(|(keys, action, line)| {
            json!({
                "keys": keys,
                "action": action,
                "source": format!("{fname}:{line}"),
            })
        })
        .collect();
    json!({
        "bindings": bindings,
        "diagnostics": parsed.diagnostics,
        "modes": [],
    })
}

async fn fetch_keymap(
    v21: Option<&V21Client>,
    request_file: Option<&str>,
    local_only: bool,
) -> Result<Value> {
    let req_payload = read_keymap_request(request_file)?;
    if local_only {
        return Ok(local_keymap_response());
    }
    if let Some(client) = v21 {
        // Prefer WS control RPC `client.keymap`, falling back to REST `/api/v2/call/client.keymap`.
        if let Ok(mut conn) = client.ws_connect().await {
            if let Ok(val) = conn.request::<Value, Value>("client.keymap", &req_payload).await {
                return Ok(val);
            }
        }
        return client
            .call_raw(
                "client.keymap",
                Some(&req_payload),
                kore_proto::object_model::CliCommand::Api,
            )
            .await;
    }
    Ok(local_keymap_response())
}

pub async fn dispatch_keymap(v21: Option<&V21Client>, args: KeymapArgs) -> Result<()> {
    match args.action {
        None => {
            let resp = fetch_keymap(v21, args.request.as_deref(), args.local).await?;
            render_keymap_output(&resp, args.json, false)
        }
        Some(KeymapAction::List {
            request,
            local,
            json,
        }) => {
            let eff_req = request.as_deref().or(args.request.as_deref());
            let resp = fetch_keymap(v21, eff_req, local || args.local).await?;
            render_keymap_output(&resp, json || args.json, false)
        }
        Some(KeymapAction::Check {
            request,
            local,
            json,
        }) => {
            let eff_req = request.as_deref().or(args.request.as_deref());
            let resp = fetch_keymap(v21, eff_req, local || args.local).await?;
            render_keymap_output(&resp, json || args.json, true)
        }
        Some(KeymapAction::Export { format, local }) => {
            let resp = fetch_keymap(v21, args.request.as_deref(), local || args.local).await?;
            match format.trim().to_ascii_lowercase().as_str() {
                "json" => {
                    print_json_pretty(&resp)?;
                    Ok(())
                }
                "toml" => {
                    println!("[keymap]");
                    if let Some(arr) = resp["bindings"].as_array() {
                        for b in arr {
                            let keys = b["keys"]
                                .as_array()
                                .map(|ks| {
                                    ks.iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                })
                                .unwrap_or_default();
                            let action = b["action"].as_str().unwrap_or("");
                            if !keys.is_empty() && !action.is_empty() {
                                println!(
                                    "{} = {}",
                                    format_toml_key(&keys),
                                    format_toml_value(action)
                                );
                            }
                        }
                    }
                    Ok(())
                }
                other => Err(CliExitError::usage(format!(
                    "invalid export format {other:?}; want json or toml"
                ))
                .into()),
            }
        }
    }
}

fn render_keymap_output(resp: &Value, json_out: bool, check_only: bool) -> Result<()> {
    let diags = resp["diagnostics"].as_array().cloned().unwrap_or_default();
    let has_err = diags
        .iter()
        .any(|d| d["severity"].as_str() == Some("error"));

    if json_out {
        print_json_pretty(resp)?;
    } else {
        let bindings = resp["bindings"].as_array().cloned().unwrap_or_default();
        if !check_only {
            let rows: Vec<Vec<String>> = bindings
                .iter()
                .map(|b| {
                    let keys = b["keys"]
                        .as_array()
                        .map(|ks| {
                            ks.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    let mode_prefixed = match b["mode"].as_str().filter(|s| !s.is_empty()) {
                        Some(m) => format!("{m}/{keys}"),
                        None => keys,
                    };
                    vec![
                        mode_prefixed,
                        b["action"].as_str().unwrap_or("").to_string(),
                        b["source"].as_str().unwrap_or("-").to_string(),
                    ]
                })
                .collect();
            print!("{}", format_table(&["KEY", "ACTION", "SOURCE"], &rows));
        } else {
            println!(
                "keymap: {} binding(s), {} diagnostic(s)",
                bindings.len(),
                diags.len()
            );
        }
        for d in &diags {
            eprintln!(
                "{}: {}: {}",
                d["severity"].as_str().unwrap_or("info"),
                d["source"].as_str().unwrap_or("keymap"),
                d["message"].as_str().unwrap_or("")
            );
        }
    }

    if has_err {
        return Err(CliExitError::runtime("keymap reported one or more errors").into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `kore completion` implementation (generated directly from clap::Command)
// ---------------------------------------------------------------------------

pub fn render_completion_script(mut root: clap::Command, action: &CompletionAction) -> String {
    root.build();
    let bin = root.get_name().to_string();
    let mut top_cmds: Vec<(String, String, Vec<String>)> = Vec::new();
    for sub in root.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        let name = sub.get_name().to_string();
        let about = sub
            .get_about()
            .map(|a| a.to_string().replace('\'', "").replace('"', ""))
            .unwrap_or_default();
        let mut sub_names = Vec::new();
        for child in sub.get_subcommands() {
            if !child.is_hide_set() {
                sub_names.push(child.get_name().to_string());
            }
        }
        top_cmds.push((name, about, sub_names));
    }

    let mut global_flags: Vec<String> = Vec::new();
    for arg in root.get_arguments() {
        if arg.is_hide_set() {
            continue;
        }
        if let Some(long) = arg.get_long() {
            global_flags.push(format!("--{long}"));
        }
        if let Some(short) = arg.get_short() {
            global_flags.push(format!("-{short}"));
        }
    }
    global_flags.push("-h".into());
    global_flags.push("--help".into());

    match action {
        CompletionAction::Bash => {
            let cmd_words = top_cmds
                .iter()
                .map(|(n, _, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let flag_words = global_flags.join(" ");
            let mut cases = String::new();
            for (name, _, subs) in &top_cmds {
                if !subs.is_empty() {
                    cases.push_str(&format!(
                        "        {name}) COMPREPLY=( $(compgen -W \"{} --help -h\" -- \"$cur\") ); return 0 ;;\n",
                        subs.join(" ")
                    ));
                }
            }
            format!(
                "# bash completion for {bin} (generated by `{bin} completion bash`)\n\
                 _{bin}_completions() {{\n\
                     local cur prev cmd\n\
                     cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
                     prev=\"${{COMP_WORDS[COMP_CWORD-1]}}\"\n\
                     cmd=\"${{COMP_WORDS[1]}}\"\n\
                     if [[ $COMP_CWORD -eq 1 ]]; then\n\
                         COMPREPLY=( $(compgen -W \"{cmd_words} {flag_words}\" -- \"$cur\") )\n\
                         return 0\n\
                     fi\n\
                     case \"$cmd\" in\n\
                 {cases}\
                     esac\n\
                     COMPREPLY=( $(compgen -W \"{flag_words}\" -- \"$cur\") )\n\
                 }}\n\
                 complete -F _{bin}_completions {bin}\n"
            )
        }
        CompletionAction::Zsh => {
            let mut cmd_descs = String::new();
            let mut sub_cases = String::new();
            for (name, about, subs) in &top_cmds {
                let clean = about.replace(':', "\\:");
                cmd_descs.push_str(&format!("        '{name}:{clean}'\n"));
                if !subs.is_empty() {
                    let s_list = subs
                        .iter()
                        .map(|s| format!("'{s}'"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    sub_cases.push_str(&format!(
                        "            {name}) _values 'subcommand' {s_list} ;;\n"
                    ));
                }
            }
            format!(
                "#compdef {bin}\n\
                 # zsh completion for {bin} (generated by `{bin} completion zsh`)\n\
                 _{bin}() {{\n\
                     local -a commands\n\
                     commands=(\n\
                 {cmd_descs}\
                     )\n\
                     _arguments -C \\\n\
                         '-S+[Connect to SERVER]:server:' \\\n\
                         '--server=[Connect to SERVER]:server:' \\\n\
                         '-C+[Act on client CLIENT]:client:' \\\n\
                         '--client=[Act on client CLIENT]:client:' \\\n\
                         '--timeout=[Request timeout]:duration:' \\\n\
                         '--color=[Color mode]:when:(auto always never)' \\\n\
                         '(-h --help)'{{-h,--help}}'[Print help]' \\\n\
                         '1:command:->cmds' \\\n\
                         '*::arg:->args'\n\
                     case $state in\n\
                         cmds) _describe -t commands '{bin} commands' commands ;;\n\
                         args)\n\
                             case $words[1] in\n\
                 {sub_cases}\
                             esac\n\
                             ;;\n\
                     esac\n\
                 }}\n\
                 compdef _{bin} {bin}\n"
            )
        }
        CompletionAction::Fish => {
            let mut out = format!("# fish completion for {bin} (generated by `{bin} completion fish`)\n");
            for (name, about, subs) in &top_cmds {
                out.push_str(&format!(
                    "complete -c {bin} -n '__fish_use_subcommand' -a '{name}' -d '{about}'\n"
                ));
                for sub in subs {
                    out.push_str(&format!(
                        "complete -c {bin} -n '__fish_seen_subcommand_from {name}' -a '{sub}'\n"
                    ));
                }
            }
            out
        }
        CompletionAction::Powershell => {
            let items = top_cmds
                .iter()
                .map(|(n, _, _)| format!("'{n}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "# PowerShell completion for {bin} (generated by `{bin} completion powershell`)\n\
                 Register-ArgumentCompleter -Native -CommandName '{bin}' -ScriptBlock {{\n\
                     param($wordToComplete, $commandAst, $cursorPosition)\n\
                     $commands = @({items})\n\
                     $commands | Where-Object {{ $_ -like \"$wordToComplete*\" }} | ForEach-Object {{\n\
                         [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n\
                     }}\n\
                 }}\n"
            )
        }
        CompletionAction::Nu => {
            let mut out = format!("# Nushell completion for {bin} (generated by `{bin} completion nu`)\n");
            out.push_str(&format!("export extern \"{bin}\" [\n    --server(-S): string\n    --client(-C): string\n    --timeout: string\n    --color: string\n    --help(-h)\n]\n"));
            for (name, about, _) in &top_cmds {
                out.push_str(&format!("# {about}\nexport extern \"{bin} {name}\" [ --help(-h) ]\n"));
            }
            out
        }
    }
}

pub fn cmd_completion(root: clap::Command, action: CompletionAction) -> Result<()> {
    print!("{}", render_completion_script(root, &action));
    Ok(())
}

// ---------------------------------------------------------------------------
// `kore terminfo` implementation (`xterm-kore` / `xterm-ghostty`)
// ---------------------------------------------------------------------------

const SSH_GUARD_BEGIN: &str = "# BEGIN kore terminfo guard";
const SSH_GUARD_END: &str = "# END kore terminfo guard";

pub fn terminfo_source(primary_name: &str) -> String {
    let header = match primary_name.trim() {
        "xterm-ghostty" | "ghostty" => "xterm-ghostty|ghostty|xterm-kore|kore|Kore / Ghostty terminal",
        _ => "xterm-kore|kore|xterm-ghostty|Kore terminal",
    };
    format!(
        "# Kore terminfo entry (Ghostty-compatible capabilities + OSC 7501 Pst).\n\
         # Install with: kore terminfo show | tic -x -\n\
         {header},\n\
         \tam, bce, ccc, hs, km, mc5i, mir, msgr, npc, xenl,\n\
         \tcolors#0x100, cols#80, it#8, lines#24, pairs#0x7fff,\n\
         \tTc, fullkbd, Sync=\\E[?2026%?%p1%{{1}}%-%tl%eh%;,\n\
         \tPst=\\E]7501;%p1%s\\E\\\\,\n\
         \tSetulc=\\E[58:2::%p1%{{65536}}%/%d:%p1%{{256}}%/%{{255}}%&%d:%p1%{{255}}%&%d%;m,\n\
         \tSmulx=\\E[4:%p1%dm,\n\
         \tuse=xterm-256color,\n"
    )
}

fn terminfo_installed(term_name: &str) -> bool {
    Command::new("infocmp")
        .arg(term_name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn ssh_guard_paths(system: bool) -> (PathBuf, PathBuf) {
    if system {
        (
            PathBuf::from("/etc/ssh/ssh_config.d/50-kore.conf"),
            PathBuf::from("/etc/ssh/ssh_config"),
        )
    } else {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
        let guard = home
            .join(".config")
            .join("kore")
            .join("ssh_terminfo.conf");
        let ssh_cfg = home.join(".ssh").join("config");
        (guard, ssh_cfg)
    }
}

fn ssh_guard_content() -> String {
    format!(
        "{SSH_GUARD_BEGIN}\n\
         Match exec \"test \\\"$TERM\\\" = xterm-kore -o \\\"$TERM\\\" = xterm-ghostty\"\n\
             SetEnv TERM=xterm-256color\n\
         {SSH_GUARD_END}\n"
    )
}

pub fn dispatch_terminfo(action: TerminfoAction) -> Result<()> {
    match action {
        TerminfoAction::Show { name } => {
            print!("{}", terminfo_source(&name));
            Ok(())
        }
        TerminfoAction::Status { json } => {
            let kore_installed = terminfo_installed("xterm-kore");
            let ghostty_installed = terminfo_installed("xterm-ghostty");
            let (guard_path, ssh_cfg) = ssh_guard_paths(false);
            let guard_present = guard_path.exists();
            let include_present = fs::read_to_string(&ssh_cfg)
                .map(|c| c.contains(&guard_path.display().to_string()))
                .unwrap_or(false);
            let override_term = std::env::var("KORE_TERM").ok().filter(|s| !s.trim().is_empty());
            let effective_term = if let Some(ref ov) = override_term {
                if ov != "auto" {
                    ov.clone()
                } else if kore_installed && guard_present {
                    "xterm-kore".into()
                } else if ghostty_installed {
                    "xterm-ghostty".into()
                } else {
                    "xterm-256color".into()
                }
            } else if kore_installed && guard_present {
                "xterm-kore".into()
            } else if ghostty_installed {
                "xterm-ghostty".into()
            } else {
                "xterm-256color".into()
            };

            if json {
                print_json_pretty(&json!({
                    "term": effective_term,
                    "kore_term_env": override_term,
                    "entries": {
                        "xterm-kore": kore_installed,
                        "xterm-ghostty": ghostty_installed,
                    },
                    "ssh_guard": {
                        "path": guard_path.display().to_string(),
                        "installed": guard_present,
                        "ssh_config_included": include_present,
                    },
                }))?;
            } else {
                println!("term:            {effective_term}");
                println!(
                    "xterm-kore:      {}",
                    if kore_installed { "installed" } else { "missing" }
                );
                println!(
                    "xterm-ghostty:   {}",
                    if ghostty_installed { "installed" } else { "missing" }
                );
                println!(
                    "ssh guard:       {} ({})",
                    if guard_present && include_present {
                        "active"
                    } else if guard_present {
                        "file present (not included in ~/.ssh/config)"
                    } else {
                        "not installed"
                    },
                    guard_path.display()
                );
                if !kore_installed || !guard_present {
                    println!("Run `kore terminfo setup` to install xterm-kore and configure the SSH guard.");
                }
            }
            Ok(())
        }
        TerminfoAction::Setup {
            entry_only,
            dry_run,
            system,
            json,
        } => {
            let (guard_path, ssh_cfg) = ssh_guard_paths(system);
            let src = terminfo_source("xterm-kore");
            let mut installed_entry = false;
            let mut installed_guard = false;

            if !dry_run {
                let mut tic = Command::new("tic");
                tic.arg("-x");
                if system {
                    tic.arg("-o").arg("/usr/share/terminfo");
                }
                tic.arg("-")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                let mut child = tic
                    .spawn()
                    .map_err(|e| CliExitError::runtime(format!("spawn tic: {e}")))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(src.as_bytes())?;
                }
                let out = child.wait_with_output()?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr);
                    return Err(CliExitError::runtime(format!(
                        "tic failed ({}): {}",
                        out.status,
                        err.trim()
                    ))
                    .into());
                }
                installed_entry = true;

                if !entry_only {
                    if let Some(parent) = guard_path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&guard_path, ssh_guard_content())?;
                    if !system {
                        if let Some(parent) = ssh_cfg.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        let include_line = format!("Include {}", guard_path.display());
                        let existing = if ssh_cfg.exists() {
                            fs::read_to_string(&ssh_cfg).map_err(|e| {
                                CliExitError::runtime(format!("read {}: {e}", ssh_cfg.display()))
                            })?
                        } else {
                            String::new()
                        };
                        if !existing.contains(&include_line) {
                            let next = if existing.is_empty() {
                                format!("{include_line}\n")
                            } else {
                                format!("{include_line}\n\n{existing}")
                            };
                            kore_proto::fs_sec::atomic_write_private(&ssh_cfg, next.as_bytes(), 0o600)?;
                        }
                    }
                    installed_guard = true;
                }
            }

            if json {
                print_json_pretty(&json!({
                    "ok": true,
                    "dry_run": dry_run,
                    "system": system,
                    "entry_only": entry_only,
                    "installed_entry": installed_entry,
                    "installed_guard": installed_guard,
                    "guard_path": guard_path.display().to_string(),
                }))?;
            } else if dry_run {
                println!(
                    "[dry-run] would compile xterm-kore via `tic -x -`{}",
                    if entry_only {
                        String::new()
                    } else {
                        format!(" and install SSH guard at {}", guard_path.display())
                    }
                );
            } else {
                println!("Installed xterm-kore terminfo entry.");
                if installed_guard {
                    println!("Installed SSH terminfo guard at {}.", guard_path.display());
                }
            }
            Ok(())
        }
        TerminfoAction::Remove {
            dry_run,
            system,
            json,
        } => {
            let (guard_path, ssh_cfg) = ssh_guard_paths(system);
            let existed = guard_path.exists();
            if !dry_run {
                if existed {
                    let _ = fs::remove_file(&guard_path);
                }
                if !system && ssh_cfg.exists() {
                    let include_line = format!("Include {}", guard_path.display());
                    if let Ok(existing) = fs::read_to_string(&ssh_cfg) {
                        let filtered: Vec<&str> = existing
                            .lines()
                            .filter(|l| l.trim() != include_line)
                            .collect();
                        let mut next = filtered.join("\n");
                        if !next.is_empty() {
                            next.push('\n');
                        }
                        kore_proto::fs_sec::atomic_write_private(&ssh_cfg, next.as_bytes(), 0o600)?;
                    }
                }
            }
            if json {
                print_json_pretty(&json!({
                    "ok": true,
                    "dry_run": dry_run,
                    "system": system,
                    "removed_guard": existed && !dry_run,
                    "guard_path": guard_path.display().to_string(),
                }))?;
            } else if dry_run {
                println!("[dry-run] would remove SSH guard at {}", guard_path.display());
            } else if existed {
                println!("Removed SSH guard at {} (terminfo entry left installed).", guard_path.display());
            } else {
                println!("SSH guard was not installed.");
            }
            Ok(())
        }
        TerminfoAction::Host {
            destinations,
            dry_run,
            json,
        } => {
            let src = terminfo_source("xterm-kore");
            let mut results = Vec::new();
            let mut any_failed = false;
            for dest in &destinations {
                if dry_run {
                    results.push(json!({ "host": dest, "ok": true, "dry_run": true }));
                    if !json {
                        println!("[dry-run] would install xterm-kore on {dest} via ssh + tic -x -");
                    }
                    continue;
                }
                let mut child = Command::new("ssh")
                    .args([
                        "-T",
                        "-o",
                        "BatchMode=yes",
                        "-o",
                        "ConnectTimeout=10",
                        "--",
                        dest,
                        "tic -x -",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| CliExitError::unreachable(format!("spawn ssh for {dest}: {e}")))?;
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(src.as_bytes());
                }
                let out = child.wait_with_output()?;
                let ok = out.status.success();
                if !ok {
                    any_failed = true;
                }
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                results.push(json!({
                    "host": dest,
                    "ok": ok,
                    "error": if err.is_empty() { Value::Null } else { Value::String(err.clone()) },
                }));
                if !json {
                    if ok {
                        println!("Installed xterm-kore on {dest}.");
                    } else {
                        eprintln!("Failed to install xterm-kore on {dest}: {err}");
                    }
                }
            }
            if json {
                print_json_pretty(&json!({ "hosts": results }))?;
            }
            if any_failed {
                return Err(CliExitError::runtime("failed to install terminfo on one or more hosts").into());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_set_and_parse_preserves_comments_and_sections() {
        let orig = "# Kore config\n[general]\nshell = \"/bin/zsh\"\n\n[keymap]\n\"ctrl+k\" = \"pane.split\"\n";
        let updated = set_toml_key_in_str(orig, "keymap", "ctrl+j", "pane.close");
        assert!(updated.contains("# Kore config"));
        assert!(updated.contains("shell = \"/bin/zsh\""));
        assert!(updated.contains("\"ctrl+k\" = \"pane.split\""));
        assert!(updated.contains("\"ctrl+j\" = \"pane.close\""));

        let replaced = set_toml_key_in_str(&updated, "general", "shell", "/bin/bash");
        assert!(replaced.contains("shell = \"/bin/bash\""));
        assert!(!replaced.contains("/bin/zsh"));
    }

    #[test]
    fn terminfo_source_contains_kore_and_ghostty_names_and_pst() {
        let src = terminfo_source("xterm-kore");
        assert!(src.contains("xterm-kore|kore|xterm-ghostty"));
        assert!(src.contains("Pst="));
        assert!(src.contains("use=xterm-256color"));
    }
}
