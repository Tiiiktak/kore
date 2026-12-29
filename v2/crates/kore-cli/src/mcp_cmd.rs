//! `kore mcp` — Model Context Protocol (MCP) server over stdio.
//!
//! Speaks newline-delimited JSON-RPC 2.0 on stdin/stdout and exposes the core
//! Kore operations as strongly-typed MCP tools. Each tool invocation spawns the
//! same `kore` binary with the corresponding CLI subcommand and `--json`, so
//! every tool shares the CLI's target resolution, auth, and error handling.
//!
//! Supported JSON-RPC methods: `initialize`, `notifications/initialized`,
//! `ping`, `tools/list`, `tools/call`.

use std::io::{self, BufRead, Write};
use std::process::Command;

use anyhow::Result;
use kore_proto::APP_VERSION;
use serde_json::{json, Value};

/// One MCP tool: name, description, JSON input schema, and argv builder.
pub(crate) struct ToolSpec {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) schema: fn() -> Value,
    /// Build CLI argv (without the binary name) + optional stdin text.
    pub(crate) build: fn(&Value) -> std::result::Result<(Vec<String>, Option<String>), String>,
}

fn str_arg(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn push_opt(argv: &mut Vec<String>, flag: &str, v: &Value, key: &str) {
    if let Some(s) = str_arg(v, key) {
        argv.push(flag.to_string());
        argv.push(s);
    }
}

fn push_bool(argv: &mut Vec<String>, flag: &str, v: &Value, key: &str) {
    if v.get(key).and_then(Value::as_bool).unwrap_or(false) {
        argv.push(flag.to_string());
    }
}

fn push_num(argv: &mut Vec<String>, flag: &str, v: &Value, key: &str) {
    if let Some(n) = v.get(key).and_then(Value::as_u64) {
        argv.push(flag.to_string());
        argv.push(n.to_string());
    }
}

/// For clap `Option<bool>` flags declared with `require_equals = true` / `num_args = 0..=1`
/// (e.g. `--focus=false`), emit the explicit `--flag=true|false` form only when present.
fn push_opt_bool(argv: &mut Vec<String>, flag: &str, v: &Value, key: &str) {
    if let Some(b) = v.get(key).and_then(Value::as_bool) {
        argv.push(format!("{flag}={b}"));
    }
}

/// Emit a repeatable string option (`--flag VALUE` per array element).
fn push_str_array(
    argv: &mut Vec<String>,
    flag: &str,
    v: &Value,
    key: &str,
) -> std::result::Result<(), String> {
    let Some(val) = v.get(key) else {
        return Ok(());
    };
    if val.is_null() {
        return Ok(());
    }
    let arr = val
        .as_array()
        .ok_or_else(|| format!("{key} must be an array of strings"))?;
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{key} entries must be strings"))?;
        if s.trim().is_empty() {
            return Err(format!("{key} entries must be non-empty"));
        }
        argv.push(flag.to_string());
        argv.push(s.to_string());
    }
    Ok(())
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn build_ls(_v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    Ok((vec!["ls".into(), "--json".into()], None))
}

fn build_run(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let command = v
        .get("command")
        .and_then(Value::as_array)
        .ok_or_else(|| "command must be a non-empty string array".to_string())?;
    if command.is_empty() {
        return Err("command must be a non-empty string array".to_string());
    }
    let mut argv = vec!["run".to_string()];
    push_opt(&mut argv, "--split", v, "split");
    push_num(&mut argv, "--ratio", v, "ratio");
    push_opt(&mut argv, "-c", v, "cwd");
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    push_opt(&mut argv, "-b", v, "block");
    push_opt(&mut argv, "--label", v, "label");
    push_bool(&mut argv, "--keep-open", v, "keep_open");
    push_opt(&mut argv, "--shell", v, "shell");
    push_bool(&mut argv, "--interactive", v, "interactive");
    push_str_array(&mut argv, "--env", v, "env")?;
    push_opt_bool(&mut argv, "--focus", v, "focus");
    push_bool(&mut argv, "--wait", v, "wait");
    push_opt(&mut argv, "--for", v, "wait_timeout");
    push_bool(&mut argv, "--output", v, "output");
    argv.push("--json".into());
    argv.push("--".into());
    for part in command {
        let s = part
            .as_str()
            .ok_or_else(|| "command entries must be strings".to_string())?;
        argv.push(s.to_string());
    }
    Ok((argv, None))
}

fn build_send(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let text = str_arg(v, "text").ok_or_else(|| "text is required".to_string())?;
    let mut argv = vec!["send".to_string()];
    push_opt(&mut argv, "-b", v, "block");
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    push_bool(&mut argv, "--enter", v, "enter");
    argv.push("--".into());
    argv.push(text);
    Ok((argv, None))
}

fn build_capture(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["capture".to_string()];
    push_opt(&mut argv, "-b", v, "block");
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    push_opt(&mut argv, "--format", v, "format");
    push_bool(&mut argv, "--trim", v, "trim");
    push_bool(&mut argv, "--unwrap", v, "unwrap");
    push_num(&mut argv, "-n", v, "lines");
    push_bool(&mut argv, "--screen", v, "screen");
    push_bool(&mut argv, "--last-command", v, "last_command");
    Ok((argv, None))
}

fn build_wait(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let target = str_arg(v, "target").ok_or_else(|| "target is required".to_string())?;
    let mut argv = vec!["wait".to_string(), target];
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    // `for` is the canonical CLI flag; `timeout` stays accepted for compatibility.
    if str_arg(v, "for").is_some() {
        push_opt(&mut argv, "--for", v, "for");
    } else {
        push_opt(&mut argv, "--for", v, "timeout");
    }
    if let Some(n) = v.get("until_port").and_then(Value::as_u64) {
        if !(1..=65535).contains(&n) {
            return Err("until_port must be between 1 and 65535".to_string());
        }
        argv.push("--until-port".into());
        argv.push(n.to_string());
    }
    push_opt(&mut argv, "--until-match", v, "until_match");
    push_bool(&mut argv, "--until-prompt", v, "until_prompt");
    push_bool(&mut argv, "--until-exit", v, "until_exit");
    push_opt(&mut argv, "--poll", v, "poll");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_block_ls(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["block".to_string(), "ls".into(), "--json".into()];
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    push_bool(&mut argv, "-A", v, "all");
    Ok((argv, None))
}

fn build_block_inspect(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["block".to_string(), "inspect".into()];
    if let Some(b) = str_arg(v, "block") {
        argv.push(b);
    }
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_block_verify(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["block".to_string(), "verify".into()];
    if let Some(b) = str_arg(v, "block") {
        argv.push(b);
    }
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_split(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["split".to_string()];
    push_opt(&mut argv, "--split", v, "direction");
    push_num(&mut argv, "--ratio", v, "ratio");
    push_opt(&mut argv, "--flavor", v, "flavor");
    push_opt(&mut argv, "--url", v, "url");
    push_opt(&mut argv, "--path", v, "path");
    push_opt(&mut argv, "-c", v, "cwd");
    push_opt(&mut argv, "-b", v, "block");
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    push_opt(&mut argv, "--label", v, "label");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_view(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["view".to_string()];
    if let Some(s) = str_arg(v, "session") {
        argv.push(s);
    }
    push_bool(&mut argv, "--all", v, "all");
    push_opt_bool(&mut argv, "--short", v, "short");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_open_panel(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let flavor = str_arg(v, "flavor").ok_or_else(|| "flavor is required".to_string())?;
    let mut argv = vec!["open".to_string(), "--flavor".into(), flavor];
    push_opt(&mut argv, "--url", v, "url");
    push_opt(&mut argv, "--path", v, "path");
    push_opt(&mut argv, "--panel-config", v, "panel_config");
    push_opt(&mut argv, "--label", v, "label");
    push_opt(&mut argv, "--window-label", v, "window_label");
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-w", v, "window");
    push_opt(&mut argv, "--bounds", v, "bounds");
    push_opt_bool(&mut argv, "--focus", v, "focus");
    push_bool(&mut argv, "--verify", v, "verify");
    push_bool(&mut argv, "--floating", v, "floating");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_workspace_apply(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let manifest = v
        .get("manifest")
        .ok_or_else(|| "manifest object is required".to_string())?;
    if !manifest.is_object() {
        return Err("manifest must be a JSON object".to_string());
    }
    let mut argv = vec!["workspace".to_string(), "apply".into(), "-f".into(), "-".into(), "--json".into()];
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "--idempotency-key", v, "idempotency_key");
    Ok((argv, Some(manifest.to_string())))
}

fn build_workspace_snapshot(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["workspace".to_string(), "snapshot".into(), "--json".into()];
    push_opt(&mut argv, "-s", v, "session");
    Ok((argv, None))
}

pub(crate) fn tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "kore_ls",
            description: "List Kore sessions on the connected server (JSON).",
            schema: empty_schema,
            build: build_ls,
        },
        ToolSpec {
            name: "kore_run",
            description: "Run a command in a new terminal block (optionally split, cwd, --wait, --output).",
            schema: || json!({
                "type": "object",
                "properties": {
                    "command": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                    "split": { "type": "string", "enum": ["right", "left", "above", "below", "up", "down"] },
                    "ratio": { "type": "integer", "minimum": 1, "maximum": 99 },
                    "cwd": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" },
                    "block": { "type": "string" },
                    "label": { "type": "string" },
                    "keep_open": { "type": "boolean" },
                    "shell": { "type": "string" },
                    "interactive": { "type": "boolean" },
                    "env": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Repeatable NAME=VALUE entries (or bare NAME to copy from caller shell)."
                    },
                    "focus": { "type": "boolean" },
                    "wait": { "type": "boolean" },
                    "wait_timeout": { "type": "string" },
                    "output": { "type": "boolean" }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            build: build_run,
        },
        ToolSpec {
            name: "kore_send",
            description: "Send literal text to a terminal block (optional --enter).",
            schema: || json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "block": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" },
                    "enter": { "type": "boolean" }
                },
                "required": ["text"],
                "additionalProperties": false
            }),
            build: build_send,
        },
        ToolSpec {
            name: "kore_capture",
            description: "Capture terminal viewport/scrollback, or only the last command's output (--last-command).",
            schema: || json!({
                "type": "object",
                "properties": {
                    "block": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" },
                    "format": { "type": "string", "enum": ["text", "html", "vt"] },
                    "lines": { "type": "integer", "minimum": 1 },
                    "screen": { "type": "boolean" },
                    "trim": { "type": "boolean" },
                    "unwrap": { "type": "boolean" },
                    "last_command": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            build: build_capture,
        },
        ToolSpec {
            name: "kore_wait",
            description: "Wait for a block/window/session exit, a listening port, output match, or prompt idle.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" },
                    "for": { "type": "string", "description": "Maximum duration to wait (e.g. 30s, 500ms)." },
                    "timeout": { "type": "string", "description": "Deprecated alias of `for`." },
                    "until_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "until_match": { "type": "string" },
                    "until_prompt": { "type": "boolean" },
                    "until_exit": { "type": "boolean" },
                    "poll": { "type": "string", "description": "Poll interval for --until-* conditions (default 250ms)." }
                },
                "required": ["target"],
                "additionalProperties": false
            }),
            build: build_wait,
        },
        ToolSpec {
            name: "kore_block_ls",
            description: "List blocks/panels in a session or across sessions (JSON).",
            schema: || json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string" },
                    "window": { "type": "string" },
                    "all": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            build: build_block_ls,
        },
        ToolSpec {
            name: "kore_block_inspect",
            description: "Inspect a block: metadata, shell_state, foreground process, listening ports, telemetry (JSON).",
            schema: || json!({
                "type": "object",
                "properties": {
                    "block": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" }
                },
                "additionalProperties": false
            }),
            build: build_block_inspect,
        },
        ToolSpec {
            name: "kore_block_verify",
            description: "Closed-loop verify a panel (browser/file/terminal). Returns isError=true on exit 5.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "block": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" }
                },
                "additionalProperties": false
            }),
            build: build_block_verify,
        },
        ToolSpec {
            name: "kore_split",
            description: "Split a pane to create a terminal, file, browser, or custom panel.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "enum": ["right", "left", "above", "below", "up", "down"] },
                    "ratio": { "type": "integer", "minimum": 1, "maximum": 99 },
                    "flavor": { "type": "string" },
                    "url": { "type": "string" },
                    "path": { "type": "string" },
                    "cwd": { "type": "string" },
                    "block": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" },
                    "label": { "type": "string" }
                },
                "additionalProperties": false
            }),
            build: build_split,
        },
        ToolSpec {
            name: "kore_view",
            description: "Show the host/session/window/block hierarchy with flavors and panel_config (JSON).",
            schema: || json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string" },
                    "all": { "type": "boolean" },
                    "short": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            build: build_view,
        },
        ToolSpec {
            name: "kore_open_panel",
            description: "Open a polymorphic panel tab (terminal/file/browser/custom), optionally verified.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "flavor": { "type": "string" },
                    "url": { "type": "string" },
                    "path": { "type": "string" },
                    "panel_config": { "type": "string", "description": "Raw JSON object for panel_config." },
                    "label": { "type": "string" },
                    "window_label": { "type": "string" },
                    "session": { "type": "string" },
                    "window": { "type": "string" },
                    "bounds": { "type": "string", "description": "Floating bounds x,y,w,h in [0,1]." },
                    "focus": { "type": "boolean" },
                    "verify": { "type": "boolean" },
                    "floating": { "type": "boolean" }
                },
                "required": ["flavor"],
                "additionalProperties": false
            }),
            build: build_open_panel,
        },
        ToolSpec {
            name: "kore_workspace_apply",
            description: "Apply a declarative workspace manifest (tabs with block/split layouts) atomically.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "manifest": { "type": "object" },
                    "session": { "type": "string" },
                    "idempotency_key": { "type": "string" }
                },
                "required": ["manifest"],
                "additionalProperties": false
            }),
            build: build_workspace_apply,
        },
        ToolSpec {
            name: "kore_workspace_snapshot",
            description: "Export the live session layout as a declarative workspace manifest (JSON).",
            schema: || json!({
                "type": "object",
                "properties": { "session": { "type": "string" } },
                "additionalProperties": false
            }),
            build: build_workspace_snapshot,
        },
    ]
}

fn tool_list_json() -> Value {
    let list: Vec<Value> = tools()
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": (t.schema)(),
            })
        })
        .collect();
    json!({ "tools": list })
}

fn call_tool(params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let Some(spec) = tools().into_iter().find(|t| t.name == name) else {
        return json!({
            "content": [{ "type": "text", "text": format!("unknown tool: {name}") }],
            "isError": true
        });
    };
    let (argv, stdin_text) = match (spec.build)(&args) {
        Ok(v) => v,
        Err(msg) => {
            return json!({
                "content": [{ "type": "text", "text": format!("invalid arguments for {name}: {msg}") }],
                "isError": true
            });
        }
    };
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            return json!({
                "content": [{ "type": "text", "text": format!("cannot resolve kore binary: {e}") }],
                "isError": true
            });
        }
    };
    let mut cmd = Command::new(exe);
    cmd.args(&argv);
    cmd.env("KORE_OUTPUT", "json");
    let output = if let Some(text) = stdin_text {
        use std::process::Stdio;
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return json!({
                    "content": [{ "type": "text", "text": format!("spawn kore failed: {e}") }],
                    "isError": true
                });
            }
        };
        if let Some(mut sin) = child.stdin.take() {
            let _ = sin.write_all(text.as_bytes());
        }
        match child.wait_with_output() {
            Ok(o) => o,
            Err(e) => {
                return json!({
                    "content": [{ "type": "text", "text": format!("wait kore failed: {e}") }],
                    "isError": true
                });
            }
        }
    } else {
        match cmd.output() {
            Ok(o) => o,
            Err(e) => {
                return json!({
                    "content": [{ "type": "text", "text": format!("spawn kore failed: {e}") }],
                    "isError": true
                });
            }
        }
    };
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    let err = String::from_utf8_lossy(&output.stderr);
    if !err.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(err.trim_end());
    }
    let is_error = !output.status.success();
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error
    })
}

fn write_response(out: &mut impl Write, id: &Value, result: Value) -> Result<()> {
    let line = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    writeln!(out, "{}", serde_json::to_string(&line)?)?;
    out.flush()?;
    Ok(())
}

fn write_error(out: &mut impl Write, id: &Value, code: i64, message: &str) -> Result<()> {
    let line = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    });
    writeln!(out, "{}", serde_json::to_string(&line)?)?;
    out.flush()?;
    Ok(())
}

/// Run the MCP stdio loop until stdin closes.
pub fn run_stdio() -> Result<()> {
    let stdin = io::stdin();
    let mut out = io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                write_error(&mut out, &Value::Null, -32700, &format!("parse error: {e}"))?;
                continue;
            }
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            // Notification (e.g. `notifications/initialized`): no response.
            continue;
        };
        match method {
            "initialize" => {
                let result = json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "kore", "version": APP_VERSION },
                });
                write_response(&mut out, &id, result)?;
            }
            "ping" => write_response(&mut out, &id, json!({}))?,
            "tools/list" => write_response(&mut out, &id, tool_list_json())?,
            "tools/call" => {
                let result = call_tool(&params);
                write_response(&mut out, &id, result)?;
            }
            other => {
                write_error(&mut out, &id, -32601, &format!("method not found: {other}"))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};

    /// Explicit tool -> CLI subcommand path map (kept in sync with `tools()`).
    const TOOL_COMMANDS: &[(&str, &[&str])] = &[
        ("kore_ls", &["ls"]),
        ("kore_run", &["run"]),
        ("kore_send", &["send"]),
        ("kore_capture", &["capture"]),
        ("kore_wait", &["wait"]),
        ("kore_block_ls", &["block", "ls"]),
        ("kore_block_inspect", &["block", "inspect"]),
        ("kore_block_verify", &["block", "verify"]),
        ("kore_split", &["split"]),
        ("kore_view", &["view"]),
        ("kore_open_panel", &["open"]),
        ("kore_workspace_apply", &["workspace", "apply"]),
        ("kore_workspace_snapshot", &["workspace", "snapshot"]),
    ];

    /// Properties carried by positional clap arguments instead of `--flags`.
    const POSITIONAL_PROPS: &[(&str, &str)] = &[
        ("kore_run", "command"),
        ("kore_send", "text"),
        ("kore_wait", "target"),
        ("kore_block_inspect", "block"),
        ("kore_block_verify", "block"),
        ("kore_view", "session"),
    ];

    /// Properties whose flag differs from the hyphenated property name.
    const LONG_OVERRIDES: &[(&str, &str, &str)] = &[
        ("kore_wait", "timeout", "for"),
        ("kore_workspace_apply", "manifest", "file"),
    ];

    fn find_command<'a>(root: &'a clap::Command, path: &[&str]) -> &'a clap::Command {
        let mut cmd = root;
        for seg in path {
            cmd = cmd
                .get_subcommands()
                .find(|c| c.get_name() == *seg)
                .unwrap_or_else(|| panic!("missing subcommand {seg:?} in path {path:?}"));
        }
        cmd
    }

    fn long_options(cmd: &clap::Command) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        for arg in cmd.get_arguments() {
            if let Some(l) = arg.get_long() {
                out.insert(l.to_string());
            }
            if let Some(aliases) = arg.get_all_aliases() {
                out.extend(aliases.into_iter().map(ToString::to_string));
            }
        }
        out
    }

    fn parse_argv(argv: &[String]) -> crate::Cli {
        let mut full = vec!["kore".to_string()];
        full.extend(argv.iter().cloned());
        match crate::Cli::try_parse_from(full) {
            Ok(cli) => cli,
            Err(e) => panic!("argv {argv:?} failed to parse: {e}"),
        }
    }

    fn representative_inputs() -> Vec<(&'static str, Value)> {
        vec![
            ("kore_ls", json!({})),
            (
                "kore_run",
                json!({
                    "command": ["echo", "hi"],
                    "split": "right",
                    "ratio": 40,
                    "cwd": "/tmp",
                    "session": "s1",
                    "window": "w1",
                    "block": "b1",
                    "label": "lbl",
                    "keep_open": true,
                    "shell": "bash",
                    "interactive": true,
                    "env": ["FOO=1", "BAR"],
                    "focus": false,
                    "wait": true,
                    "wait_timeout": "1s",
                    "output": true
                }),
            ),
            (
                "kore_send",
                json!({"text": "hello", "block": "b1", "session": "s1", "window": "w1", "enter": true}),
            ),
            (
                "kore_capture",
                json!({
                    "block": "b1",
                    "session": "s1",
                    "window": "w1",
                    "format": "vt",
                    "lines": 10,
                    "screen": true,
                    "trim": true,
                    "unwrap": true,
                    "last_command": true
                }),
            ),
            (
                "kore_wait",
                json!({
                    "target": "b1",
                    "session": "s1",
                    "window": "w1",
                    "for": "2s",
                    "until_port": 8080,
                    "until_match": "ok",
                    "until_prompt": true,
                    "until_exit": true,
                    "poll": "100ms"
                }),
            ),
            ("kore_block_ls", json!({"session": "s1", "window": "w1", "all": true})),
            ("kore_block_inspect", json!({"block": "b1", "session": "s1", "window": "w1"})),
            ("kore_block_verify", json!({"block": "b1", "session": "s1", "window": "w1"})),
            (
                "kore_split",
                json!({
                    "direction": "up",
                    "ratio": 30,
                    "flavor": "terminal",
                    "cwd": "/tmp",
                    "block": "b1",
                    "session": "s1",
                    "window": "w1",
                    "label": "x"
                }),
            ),
            ("kore_view", json!({"session": "s1", "all": true, "short": false})),
            (
                "kore_open_panel",
                json!({
                    "flavor": "browser",
                    "url": "http://127.0.0.1:8080/",
                    "panel_config": "{}",
                    "label": "x",
                    "window_label": "tab",
                    "session": "s1",
                    "window": "w1",
                    "bounds": "0.15,0.15,0.7,0.7",
                    "focus": false,
                    "verify": true,
                    "floating": true
                }),
            ),
            (
                "kore_workspace_apply",
                json!({"manifest": {"tabs": []}, "session": "s1", "idempotency_key": "k1"}),
            ),
            ("kore_workspace_snapshot", json!({"session": "s1"})),
        ]
    }

    #[test]
    fn tool_list_has_unique_names_and_schemas() {
        let list = tool_list_json();
        let tools = list["tools"].as_array().unwrap();
        assert!(tools.len() >= 10);
        let mut names = std::collections::BTreeSet::new();
        for t in tools {
            let name = t["name"].as_str().unwrap();
            assert!(names.insert(name.to_string()), "duplicate tool {name}");
            assert_eq!(t["inputSchema"]["type"], "object");
            assert!(t["inputSchema"]["properties"].is_object());
            assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
        let expected: std::collections::BTreeSet<&str> =
            TOOL_COMMANDS.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, expected.into_iter().map(ToString::to_string).collect());
    }

    #[test]
    fn every_schema_property_maps_to_a_cli_flag_or_positional() {
        let root = crate::Cli::command();
        let specs = tools();
        for (tool, path) in TOOL_COMMANDS {
            let spec = specs
                .iter()
                .find(|t| t.name == *tool)
                .unwrap_or_else(|| panic!("tool {tool} missing from tools()"));
            let schema = (spec.schema)();
            let props = schema["properties"].as_object().unwrap();
            let cmd = find_command(&root, path);
            let longs = long_options(cmd);
            for prop in props.keys() {
                if let Some((_, positional)) = POSITIONAL_PROPS
                    .iter()
                    .find(|(t, p)| *t == *tool && *p == prop.as_str())
                {
                    assert!(
                        cmd.get_positionals().any(|a| a.get_id() == *positional),
                        "{tool}: positional argument {positional:?} missing for property {prop:?}"
                    );
                    continue;
                }
                let flag = LONG_OVERRIDES
                    .iter()
                    .find(|(t, p, _)| *t == *tool && *p == prop.as_str())
                    .map(|(_, _, f)| f.to_string())
                    .unwrap_or_else(|| prop.replace('_', "-"));
                assert!(
                    longs.contains(&flag),
                    "{tool}: property {prop:?} maps to --{flag}, not present in {path:?} (found: {longs:?})"
                );
            }
        }
    }

    #[test]
    fn build_functions_produce_parseable_argvs() {
        let inputs = representative_inputs();
        // Every tool has a representative input.
        let expected: std::collections::BTreeSet<&str> =
            TOOL_COMMANDS.iter().map(|(n, _)| *n).collect();
        let covered: std::collections::BTreeSet<&str> =
            inputs.iter().map(|(n, _)| *n).collect();
        assert_eq!(covered, expected);

        for (name, args) in &inputs {
            let spec = tools().into_iter().find(|t| t.name == *name).unwrap();
            let (argv, stdin) = (spec.build)(args)
                .unwrap_or_else(|e| panic!("{name}: build failed for {args}: {e}"));
            // Deliberately just parse; the parsed value is discarded.
            let _ = parse_argv(&argv);
            assert_eq!(stdin.is_some(), *name == "kore_workspace_apply");
        }
    }

    #[test]
    fn wait_accepts_for_and_legacy_timeout() {
        let (argv_for, _) = build_wait(&json!({"target": "b1", "for": "3s"})).unwrap();
        assert!(argv_for.windows(2).any(|w| w == ["--for", "3s"]));
        parse_argv(&argv_for);

        let (argv_timeout, _) = build_wait(&json!({"target": "b1", "timeout": "4s"})).unwrap();
        assert!(argv_timeout.windows(2).any(|w| w == ["--for", "4s"]));
        parse_argv(&argv_timeout);

        // `for` wins when both are supplied.
        let (argv_both, _) =
            build_wait(&json!({"target": "b1", "for": "1s", "timeout": "9s"})).unwrap();
        assert!(argv_both.windows(2).any(|w| w == ["--for", "1s"]));
        assert!(!argv_both.contains(&"9s".to_string()));
    }

    #[test]
    fn wait_rejects_out_of_range_until_port() {
        assert!(build_wait(&json!({"target": "b1", "until_port": 0})).is_err());
        assert!(build_wait(&json!({"target": "b1", "until_port": 70000})).is_err());
        assert!(build_wait(&json!({"target": "b1", "until_port": 65535})).is_ok());
    }

    #[test]
    fn run_env_type_errors_are_reported() {
        assert!(build_run(&json!({"command": ["echo"], "env": "FOO=1"})).is_err());
        assert!(build_run(&json!({"command": ["echo"], "env": [1]})).is_err());
        assert!(build_run(&json!({"command": ["echo"], "env": [""]})).is_err());
    }

    #[test]
    fn argv_builders_map_arguments() {
        let (argv, stdin) = build_run(&json!({"command": ["echo", "hi"], "split": "right", "wait": true})).unwrap();
        assert!(stdin.is_none());
        assert_eq!(&argv[..2], &["run".to_string(), "--split".to_string()]);
        assert!(argv.contains(&"right".to_string()));
        assert!(argv.contains(&"--wait".to_string()));
        assert!(argv.contains(&"--json".to_string()));
        assert_eq!(&argv[argv.len() - 3..], &["--".to_string(), "echo".to_string(), "hi".to_string()]);

        let (argv, stdin) = build_workspace_apply(&json!({"manifest": {"tabs": []}})).unwrap();
        assert_eq!(&argv[..4], &["workspace".to_string(), "apply".to_string(), "-f".to_string(), "-".to_string()]);
        assert_eq!(stdin.as_deref(), Some(r#"{"tabs":[]}"#));

        assert!(build_run(&json!({"command": []})).is_err());
        assert!(build_send(&json!({})).is_err());
        assert!(build_workspace_apply(&json!({"manifest": "nope"})).is_err());
    }

    #[test]
    fn tools_call_rejects_unknown_tool() {
        let r = call_tool(&json!({"name": "nope", "arguments": {}}));
        assert_eq!(r["isError"], true);
    }
}
