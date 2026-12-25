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
struct ToolSpec {
    name: &'static str,
    description: &'static str,
    schema: fn() -> Value,
    /// Build CLI argv (without the binary name) + optional stdin text.
    build: fn(&Value) -> std::result::Result<(Vec<String>, Option<String>), String>,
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
    push_opt(&mut argv, "-c", v, "cwd");
    push_opt(&mut argv, "-s", v, "session");
    push_opt(&mut argv, "-b", v, "block");
    push_opt(&mut argv, "--label", v, "label");
    push_bool(&mut argv, "--wait", v, "wait");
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
    push_bool(&mut argv, "--enter", v, "enter");
    argv.push("--".into());
    argv.push(text);
    Ok((argv, None))
}

fn build_capture(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["capture".to_string()];
    push_opt(&mut argv, "-b", v, "block");
    push_opt(&mut argv, "-s", v, "session");
    push_num(&mut argv, "-n", v, "lines");
    push_bool(&mut argv, "--last-command", v, "last_command");
    Ok((argv, None))
}

fn build_wait(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let target = str_arg(v, "target").ok_or_else(|| "target is required".to_string())?;
    let mut argv = vec!["wait".to_string(), target];
    push_num(&mut argv, "--until-port", v, "until_port");
    push_opt(&mut argv, "--until-match", v, "until_match");
    push_bool(&mut argv, "--until-prompt", v, "until_prompt");
    push_opt(&mut argv, "--for", v, "timeout");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_block_ls(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["block".to_string(), "ls".into(), "--json".into()];
    push_opt(&mut argv, "-s", v, "session");
    push_bool(&mut argv, "-A", v, "all");
    Ok((argv, None))
}

fn build_block_inspect(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["block".to_string(), "inspect".into()];
    if let Some(b) = str_arg(v, "block") {
        argv.push(b);
    }
    push_opt(&mut argv, "-s", v, "session");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_block_verify(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["block".to_string(), "verify".into()];
    if let Some(b) = str_arg(v, "block") {
        argv.push(b);
    }
    push_opt(&mut argv, "-s", v, "session");
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_split(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["split".to_string()];
    push_opt(&mut argv, "--split", v, "direction");
    push_opt(&mut argv, "--flavor", v, "flavor");
    push_opt(&mut argv, "--url", v, "url");
    push_opt(&mut argv, "--path", v, "path");
    push_opt(&mut argv, "-c", v, "cwd");
    push_opt(&mut argv, "-b", v, "block");
    push_opt(&mut argv, "-s", v, "session");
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
    argv.push("--json".into());
    Ok((argv, None))
}

fn build_open_panel(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let flavor = str_arg(v, "flavor").ok_or_else(|| "flavor is required".to_string())?;
    let mut argv = vec!["open".to_string(), "--flavor".into(), flavor];
    push_opt(&mut argv, "--url", v, "url");
    push_opt(&mut argv, "--path", v, "path");
    push_opt(&mut argv, "--label", v, "label");
    push_opt(&mut argv, "-s", v, "session");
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
    Ok((argv, Some(manifest.to_string())))
}

fn build_workspace_snapshot(v: &Value) -> std::result::Result<(Vec<String>, Option<String>), String> {
    let mut argv = vec!["workspace".to_string(), "snapshot".into(), "--json".into()];
    push_opt(&mut argv, "-s", v, "session");
    Ok((argv, None))
}

fn tools() -> Vec<ToolSpec> {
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
                    "split": { "type": "string", "enum": ["right", "left", "above", "below"] },
                    "cwd": { "type": "string" },
                    "session": { "type": "string" },
                    "block": { "type": "string" },
                    "label": { "type": "string" },
                    "wait": { "type": "boolean" },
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
                    "lines": { "type": "integer", "minimum": 1 },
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
                    "until_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "until_match": { "type": "string" },
                    "until_prompt": { "type": "boolean" },
                    "timeout": { "type": "string" }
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
                    "session": { "type": "string" }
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
                    "session": { "type": "string" }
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
                    "direction": { "type": "string", "enum": ["right", "left", "above", "below"] },
                    "flavor": { "type": "string" },
                    "url": { "type": "string" },
                    "path": { "type": "string" },
                    "cwd": { "type": "string" },
                    "block": { "type": "string" },
                    "session": { "type": "string" },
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
                    "all": { "type": "boolean" }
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
                    "label": { "type": "string" },
                    "session": { "type": "string" },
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
                    "session": { "type": "string" }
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
            assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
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
