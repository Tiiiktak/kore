#![allow(dead_code)]
//! Terminal block CLI command handlers (`new`, `ls`, `run`, `send`, `send-key`,
//! `capture`, `wake`, `kill`).

use std::io::{self, Read};

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::json;

use crate::client::KoreClient;
use crate::exit::CliExitError;
use crate::ws;

/// Translate a Rex or tmux key name (e.g. `ctrl+c`, `shift+left`, `[KeyQ]`, `Enter`, `C-c`) into VT bytes.
#[cfg(test)]
pub fn send_key_to_bytes(key: &str) -> Result<Vec<u8>> {
    Ok(crate::send_key::parse_rex_key(key)?.vt_bytes)
}

/// Parse repeatable `-e/--env KEY=VAL` arguments into a JSON object map.
pub fn parse_env_pairs(pairs: &[String]) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut map = serde_json::Map::new();
    for raw in pairs {
        let Some((k, v)) = raw.split_once('=') else {
            return Err(CliExitError::usage(format!(
                "invalid --env '{raw}'; expected KEY=VAL"
            ))
            .into());
        };
        if k.is_empty() || k.contains('\0') {
            return Err(CliExitError::usage(format!(
                "invalid --env key in '{raw}'; key must be non-empty"
            ))
            .into());
        }
        map.insert(k.to_string(), json!(v));
    }
    Ok(map)
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_new(
    client: &KoreClient,
    name: Option<String>,
    cwd: Option<String>,
    node: Option<&str>,
    env: &[String],
    ephemeral: bool,
    command: Vec<String>,
    json_out: bool,
) -> Result<()> {
    let env_map = parse_env_pairs(env)?;
    let mut body = json!({
        "ephemeral": ephemeral,
        "client_request_id": uuid::Uuid::new_v4().to_string(),
    });
    if let Some(n) = name {
        body["name"] = json!(n);
    }
    if let Some(d) = cwd {
        body["cwd"] = json!(d);
    }
    if !env_map.is_empty() {
        body["env"] = serde_json::Value::Object(env_map);
    }
    if !command.is_empty() {
        body["command"] = json!(command);
    }
    let resp = client.create_block(body, node).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        let id = resp["entity_id"]
            .as_str()
            .or_else(|| resp["block"]["id"].as_str())
            .unwrap_or("");
        let bname = resp["name"]
            .as_str()
            .or_else(|| resp["block"]["name"].as_str())
            .unwrap_or(id);
        let bcwd = resp["cwd"]
            .as_str()
            .or_else(|| resp["block"]["cwd"].as_str())
            .unwrap_or("");
        println!("{id:<16}  {bname:<20}  {bcwd}");
    }
    Ok(())
}

pub async fn cmd_ls(client: &KoreClient, node: Option<&str>, json_out: bool) -> Result<()> {
    let resp = client.list_blocks(node).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }
    let blocks = resp["blocks"].as_array().cloned().unwrap_or_default();
    if blocks.is_empty() {
        println!("(no terminal blocks)");
        return Ok(());
    }
    println!(
        "{:<16} {:<20} {:<9} {:<7} {:<10} CWD",
        "ID", "NAME", "STATUS", "SIZE", "AGENT"
    );
    for b in blocks {
        let id = b["id"].as_str().unwrap_or("");
        let name = b["name"].as_str().unwrap_or("");
        let status = b["status"].as_str().unwrap_or("");
        let cols = b["size"]["cols"].as_u64().unwrap_or(0);
        let rows = b["size"]["rows"].as_u64().unwrap_or(0);
        let agent = b["agent"]["provider"]
            .as_str()
            .map(|p| {
                let act = b["agent"]["activity"].as_str().unwrap_or("idle");
                format!("{p}:{act}")
            })
            .unwrap_or_else(|| "-".into());
        let cwd = b["cwd"].as_str().unwrap_or("");
        println!("{id:<16} {name:<20} {status:<9} {cols:>3}x{rows:<3} {agent:<10} {cwd}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_run(
    client: &KoreClient,
    name: Option<String>,
    cwd: Option<String>,
    node: Option<&str>,
    env: &[String],
    wait: bool,
    keep: bool,
    ephemeral: bool,
    command: Vec<String>,
    json_out: bool,
) -> Result<ws::WaitResult> {
    let env_map = parse_env_pairs(env)?;
    let auto_gc = wait && !keep;
    let effective_ephemeral = if auto_gc { true } else { ephemeral };
    let mut body = json!({
        "command": command,
        "ephemeral": effective_ephemeral,
        "client_request_id": uuid::Uuid::new_v4().to_string(),
    });
    if let Some(n) = name {
        body["name"] = json!(n);
    }
    if let Some(d) = cwd {
        body["cwd"] = json!(d);
    }
    if !env_map.is_empty() {
        body["env"] = serde_json::Value::Object(env_map);
    }
    let resp = client.create_block(body, node).await?;
    let target = resp["name"]
        .as_str()
        .or_else(|| resp["entity_id"].as_str())
        .or_else(|| resp["block"]["id"].as_str())
        .unwrap_or("")
        .to_string();

    if !wait {
        if json_out {
            println!("{}", serde_json::to_string_pretty(&resp)?);
        } else {
            println!("{target}");
        }
        return Ok(ws::WaitResult::from_raw(Some(0)));
    }

    if json_out {
        // Emit creation payload BEFORE blocking on wait so streaming JSON callers
        // know the spawned block ID immediately (matches Rex `run --wait --json`).
        let created = json!({
            "event": "created",
            "ok": true,
            "name": target,
            "block_id": resp["entity_id"].as_str().or_else(|| resp["block"]["id"].as_str()).unwrap_or(&target),
        });
        println!("{}", serde_json::to_string(&created)?);
    }

    let wait_res = ws::wait_block(client, &target, node, None, !json_out).await;
    if auto_gc {
        let _ = client.kill_block_opts(&target, node, true).await;
    }
    let outcome = wait_res?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "event": "exited",
                "ok": true,
                "name": target,
                "exit_code": outcome.json_exit_code(),
                "removed": auto_gc,
            }))?
        );
    }
    Ok(outcome)
}

pub async fn cmd_send(
    client: &KoreClient,
    target: &str,
    text: Option<String>,
    enter: bool,
    raw: bool,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let content = match text {
        Some(t) => t,
        None => {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .context("read stdin for kore send")?;
            buf
        }
    };
    let payload = if raw {
        let mut bytes = content.into_bytes();
        if enter {
            bytes.push(b'\r');
        }
        json!({ "data_b64": B64.encode(&bytes) })
    } else {
        json!({ "text": content, "enter": enter })
    };
    let resp = client.send_input(target, node, payload).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    }
    Ok(())
}

pub async fn cmd_send_key(
    client: &KoreClient,
    target: &str,
    keys: &[String],
    action: Option<crate::send_key::KeyAction>,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    // Validate and encode ALL keys before resolving/contacting the server (Rex parity: exit 2).
    let (bytes, key_events) = crate::send_key::encode_keys(keys, action)?;
    let payload = json!({
        "data_b64": B64.encode(&bytes),
        "key_events": key_events,
    });
    let resp = client.send_input(target, node, payload).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    }
    Ok(())
}

/// Validate `--format` for `kore capture` (`text`, `html`, `vt`).
pub fn validate_capture_format(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" => Ok("text"),
        "html" => Ok("html"),
        "vt" => Ok("vt"),
        _ => Err(CliExitError::usage(format!(
            "invalid format {}: want text, html, or vt",
            crate::exit::go_quote(raw)
        ))
        .into()),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_capture(
    client: &KoreClient,
    target: &str,
    format: &str,
    trim: bool,
    unwrap: bool,
    lines: Option<usize>,
    screen: bool,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let norm_fmt = validate_capture_format(format)?;
    let resp = client
        .capture(target, node, norm_fmt, trim, unwrap, lines, screen)
        .await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }
    let txt = resp["text"]
        .as_str()
        .or_else(|| resp["output"].as_str())
        .unwrap_or("");
    print!("{txt}");
    // Rex parity: capture output ALWAYS ends with a newline (even when empty).
    if !txt.ends_with('\n') {
        println!();
    }
    Ok(())
}

pub async fn cmd_wake(
    client: &KoreClient,
    target: &str,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let resp = client.wake_block(target, node).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("woken {target}");
    }
    Ok(())
}

/// Rex-parity `kore kill SESSION...`: validates and resolves EVERY target atomically
/// before destroying any, and prints nothing on success.
pub async fn cmd_kill(
    client: &KoreClient,
    targets: &[String],
    node: Option<&str>,
) -> Result<()> {
    for t in targets {
        crate::exit::validate_target(t)?;
    }
    // Phase 1: resolve every target before destroying any.
    let mut resolved_ids = Vec::with_capacity(targets.len());
    for t in targets {
        let info = client
            .get_block(t, node)
            .await
            .map_err(|e| crate::exit::rewrite_target_error(e, t, "session", false))?;
        let id = info["block"]["id"]
            .as_str()
            .or_else(|| info["id"].as_str())
            .unwrap_or(t)
            .to_string();
        if !resolved_ids.contains(&id) {
            resolved_ids.push(id);
        }
    }
    // Phase 2: destroy all resolved targets silently.
    for id in &resolved_ids {
        client
            .kill_block(id, node)
            .await
            .map_err(|e| crate::exit::rewrite_target_error(e, id, "session", false))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_key_named_and_ctrl_mappings() {
        assert_eq!(send_key_to_bytes("Enter").unwrap(), b"\r");
        assert_eq!(send_key_to_bytes("Tab").unwrap(), b"\t");
        assert_eq!(send_key_to_bytes("Esc").unwrap(), b"\x1b");
        assert_eq!(send_key_to_bytes("BSpace").unwrap(), b"\x7f");
        assert_eq!(send_key_to_bytes("Space").unwrap(), b" ");
        assert_eq!(send_key_to_bytes("Up").unwrap(), b"\x1b[A");
        assert_eq!(send_key_to_bytes("Down").unwrap(), b"\x1b[B");
        assert_eq!(send_key_to_bytes("Right").unwrap(), b"\x1b[C");
        assert_eq!(send_key_to_bytes("Left").unwrap(), b"\x1b[D");
        assert_eq!(send_key_to_bytes("Home").unwrap(), b"\x1b[H");
        assert_eq!(send_key_to_bytes("End").unwrap(), b"\x1b[F");
        assert_eq!(send_key_to_bytes("PgUp").unwrap(), b"\x1b[5~");
        assert_eq!(send_key_to_bytes("PgDn").unwrap(), b"\x1b[6~");
        assert_eq!(send_key_to_bytes("C-a").unwrap(), vec![0x01]);
        assert_eq!(send_key_to_bytes("C-c").unwrap(), vec![0x03]);
        assert_eq!(send_key_to_bytes("C-z").unwrap(), vec![0x1a]);
        assert_eq!(send_key_to_bytes("C-Z").unwrap(), vec![0x1a]);
        assert_eq!(send_key_to_bytes("C-]").unwrap(), vec![0x1d]);
        assert_eq!(send_key_to_bytes("M-x").unwrap(), b"\x1bx");
        assert_eq!(send_key_to_bytes("A").unwrap(), b"a");
        assert_eq!(send_key_to_bytes("shift+a").unwrap(), b"A");
        assert_eq!(send_key_to_bytes("ctrl+c").unwrap(), vec![0x03]);
        assert_eq!(send_key_to_bytes("shift+left").unwrap(), b"\x1b[1;2D");
        assert_eq!(send_key_to_bytes("[KeyQ]").unwrap(), b"q");
        assert!(send_key_to_bytes("NotARealKey").is_err());

        assert_eq!(validate_capture_format("text").unwrap(), "text");
        assert_eq!(validate_capture_format("html").unwrap(), "html");
        assert_eq!(validate_capture_format("vt").unwrap(), "vt");
        let bad_fmt = validate_capture_format("pdf").unwrap_err();
        assert_eq!(crate::exit::classify_error(&bad_fmt), crate::exit::EXIT_USAGE);
        assert_eq!(bad_fmt.to_string(), r#"invalid format "pdf": want text, html, or vt"#);
    }

    #[test]
    fn parse_env_pairs_validates_and_preserves_equals_in_value() {
        let m = parse_env_pairs(&[
            "FOO=bar".into(),
            "TOKEN=a=b==c".into(),
            "EMPTY=".into(),
        ])
        .unwrap();
        assert_eq!(m["FOO"], json!("bar"));
        assert_eq!(m["TOKEN"], json!("a=b==c"));
        assert_eq!(m["EMPTY"], json!(""));

        let missing_eq = parse_env_pairs(&["NOEQUALS".into()]).unwrap_err();
        assert_eq!(crate::exit::classify_error(&missing_eq), crate::exit::EXIT_USAGE);
        let empty_key = parse_env_pairs(&["=val".into()]).unwrap_err();
        assert_eq!(crate::exit::classify_error(&empty_key), crate::exit::EXIT_USAGE);
    }
}
