//! Universal ACP (Agent Client Protocol, JSON-RPC 2.0 over stdio) bridge (`kore acp`).
//!
//! Spawns any ACP-speaking coding agent (`claude-code-acp`, `codex-acp`, `opencode acp`,
//! `gemini --experimental-acp`, `goose acp`, `agy`, or any custom ACP command),
//! transparently proxies JSON-RPC 2.0 lines between stdin/stdout and the agent, and adds:
//! - Live OSC 7501 (Program Status), OSC 9;4 (Progress), OSC 7577 (Signed Resume),
//!   and OSC 777 (Desktop Notification) emission to `/dev/tty` (or `--osc-log`).
//! - Kore-backed ACP `terminal/*` capability (`terminal/create`, `terminal/output`,
//!   `terminal/wait_for_exit`, `terminal/kill`, `terminal/release`) using Kore daemon
//!   blocks when available, with automatic standalone local-process fallback.
//! - Automatic Kore pane/session context injection on the first `session/prompt`.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context, Result};
use clap::{ArgAction, Args};
use kore_daemon::acp::{
    acp_terminal_method, augment_initialize_request, inject_kore_context_into_prompt, AcpOscBridge,
};
use kore_daemon::agent_inject::{build_kore_context_prompt, detect_profile_from_command};
use kore_proto::object_model::{BlockId, CliCommand, SessionId};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command as TokioCommand};
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use uuid::Uuid;

use crate::v21_rpc::V21Client;
use crate::ws;

const MAX_LOCAL_OUTPUT_BYTES: usize = 512 * 1024;

#[derive(Args, Debug, Clone)]
pub struct AcpArgs {
    /// Inject Kore terminal session/block context into the first ACP session/prompt
    #[arg(
        long = "inject-context",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value_t = true,
        action = ArgAction::Set
    )]
    pub inject_context: bool,
    /// Bridge ACP session/update and permission events to Kore OSC 7501/9;4/7577/777
    #[arg(
        long = "osc-bridge",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value_t = true,
        action = ArgAction::Set
    )]
    pub osc_bridge: bool,
    /// Append emitted OSC sequences to PATH instead of /dev/tty
    #[arg(long = "osc-log", value_name = "PATH")]
    pub osc_log: Option<PathBuf>,
    /// Override the reported agent app name (auto-detected from command by default)
    #[arg(long, value_name = "NAME")]
    pub agent: Option<String>,
    /// Fulfill ACP terminal/* requests with local processes instead of Kore daemon blocks
    #[arg(long = "no-daemon-terminal")]
    pub no_daemon_terminal: bool,
    /// ACP agent command and arguments to run (e.g. `-- codex-acp`)
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

/// Optional runtime context passed into `run_acp_bridge_with_io` (defaults to env vars).
#[derive(Debug, Clone, Default)]
pub struct AcpRuntimeEnv {
    pub server_url: String,
    pub host_id: String,
    pub session_id: String,
    pub window_id: Option<String>,
    pub block_id: String,
    pub osc7577_token: Option<String>,
    pub cwd: Option<String>,
}

impl AcpRuntimeEnv {
    pub fn from_env() -> Self {
        let osc7577_token = std::env::var("KORE_OSC7577_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("OSC7577_TOKEN")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        Self {
            server_url: std::env::var("KORE_SERVER").unwrap_or_default(),
            host_id: std::env::var("KORE_HOST").unwrap_or_default(),
            session_id: std::env::var("KORE_SESSION").unwrap_or_default(),
            window_id: std::env::var("KORE_WINDOW")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            block_id: std::env::var("KORE_BLOCK").unwrap_or_default(),
            osc7577_token,
            cwd: std::env::current_dir()
                .ok()
                .and_then(|p| p.to_str().map(ToString::to_string)),
        }
    }

    fn context_prompt(&self) -> Option<String> {
        if self.block_id.trim().is_empty() && self.session_id.trim().is_empty() {
            return None;
        }
        Some(build_kore_context_prompt(
            &self.server_url,
            &self.host_id,
            &self.session_id,
            self.window_id.as_deref(),
            &self.block_id,
        ))
    }
}

enum AcpTerminalHandle {
    KoreBlock {
        session_id: String,
        block_id: String,
        output_byte_limit: Option<usize>,
    },
    LocalProcess {
        child: Arc<AsyncMutex<Child>>,
        output: Arc<Mutex<(Vec<u8>, bool)>>,
        exit_code: Arc<Mutex<Option<i32>>>,
        output_byte_limit: Option<usize>,
    },
}

struct AcpTerminalManager {
    v21: Option<Arc<V21Client>>,
    default_session_id: Option<String>,
    handles: HashMap<String, AcpTerminalHandle>,
}

impl AcpTerminalManager {
    fn new(v21: Option<Arc<V21Client>>, default_session_id: Option<String>) -> Self {
        Self {
            v21,
            default_session_id: default_session_id.filter(|s| !s.trim().is_empty()),
            handles: HashMap::new(),
        }
    }

    async fn resolve_kore_session(&self) -> Option<String> {
        if let Some(ref sid) = self.default_session_id {
            return Some(sid.clone());
        }
        let v21 = self.v21.as_ref()?;
        let list = v21
            .call_raw("session.list", None, CliCommand::Api)
            .await
            .ok()?;
        list.get("sessions")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| {
                s.get("session_id")
                    .or_else(|| s.get("id"))
                    .and_then(Value::as_str)
            })
            .map(ToString::to_string)
    }

    async fn handle_request(&mut self, method: &str, id: Value, params: &Value) -> Value {
        let res = match method {
            "terminal/create" => self.create_terminal(params).await,
            "terminal/output" => self.terminal_output(params).await,
            "terminal/wait_for_exit" => self.wait_for_exit(params).await,
            "terminal/kill" => self.kill_terminal(params).await,
            "terminal/release" => self.release_terminal(params).await,
            _ => Err(anyhow!("unsupported terminal method: {method}")),
        };
        match res {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            }),
            Err(e) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32000,
                    "message": e.to_string(),
                }
            }),
        }
    }

    async fn create_terminal(&mut self, params: &Value) -> Result<Value> {
        let cmd = params
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("terminal/create requires non-empty 'command'"))?;
        let args: Vec<String> = params
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let cwd = params
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let env_pairs: Vec<(String, String)> = params
            .get("env")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let k = item.get("name").and_then(Value::as_str)?;
                        let v = item.get("value").and_then(Value::as_str)?;
                        Some((k.to_string(), v.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let output_byte_limit = params
            .get("outputByteLimit")
            .and_then(Value::as_u64)
            .map(|n| n as usize);

        let mut full_cmd = Vec::with_capacity(1 + args.len());
        full_cmd.push(cmd.to_string());
        full_cmd.extend(args.iter().cloned());

        // Prefer real Kore v2.1 daemon block when connected.
        if let Some(v21) = self.v21.as_ref().cloned() {
            if let Some(sid) = self.resolve_kore_session().await {
                let mut options = json!({
                    "command": full_cmd,
                    "ephemeral": true,
                });
                if let Some(ref c) = cwd {
                    options["cwd"] = json!(c);
                }
                if !env_pairs.is_empty() {
                    let env_map: serde_json::Map<String, Value> = env_pairs
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                        .collect();
                    options["env"] = Value::Object(env_map);
                }
                let req_payload = json!({
                    "session_id": sid,
                    "flavor": kore_proto::object_model::TERMINAL_SHELL_FLAVOR,
                    "options": options,
                });
                if let Ok(resp) = v21
                    .call_raw("session.new_block", Some(&req_payload), CliCommand::Api)
                    .await
                {
                    if let Some(bid) = resp
                        .get("block")
                        .and_then(|b| b.get("id"))
                        .or_else(|| resp.get("block_id"))
                        .and_then(Value::as_str)
                    {
                        let tid = bid.to_string();
                        self.handles.insert(
                            tid.clone(),
                            AcpTerminalHandle::KoreBlock {
                                session_id: sid,
                                block_id: tid.clone(),
                                output_byte_limit,
                            },
                        );
                        return Ok(json!({ "terminalId": tid }));
                    }
                }
            }
        }

        // Clean standalone local-process fallback when daemon is unavailable.
        let mut child_cmd = TokioCommand::new(cmd);
        child_cmd
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(ref c) = cwd {
            child_cmd.current_dir(c);
        }
        for (k, v) in &env_pairs {
            child_cmd.env(k, v);
        }
        let mut child = child_cmd
            .spawn()
            .with_context(|| format!("failed to spawn ACP terminal command {cmd:?}"))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let output = Arc::new(Mutex::new((Vec::<u8>::new(), false)));
        let cap = output_byte_limit
            .unwrap_or(MAX_LOCAL_OUTPUT_BYTES)
            .min(MAX_LOCAL_OUTPUT_BYTES);

        if let Some(mut r) = stdout {
            let buf_ref = output.clone();
            tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                while let Ok(n) = r.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    append_bounded(&buf_ref, &tmp[..n], cap);
                }
            });
        }
        if let Some(mut r) = stderr {
            let buf_ref = output.clone();
            tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                while let Ok(n) = r.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    append_bounded(&buf_ref, &tmp[..n], cap);
                }
            });
        }

        let tid = format!("acp-term-{}", &Uuid::new_v4().simple().to_string()[..8]);
        self.handles.insert(
            tid.clone(),
            AcpTerminalHandle::LocalProcess {
                child: Arc::new(AsyncMutex::new(child)),
                output,
                exit_code: Arc::new(Mutex::new(None)),
                output_byte_limit,
            },
        );
        Ok(json!({ "terminalId": tid }))
    }

    async fn terminal_output(&mut self, params: &Value) -> Result<Value> {
        let tid = require_terminal_id(params)?;
        let handle = self
            .handles
            .get(&tid)
            .ok_or_else(|| anyhow!("unknown terminalId: {tid}"))?;
        match handle {
            AcpTerminalHandle::KoreBlock {
                session_id,
                block_id,
                output_byte_limit,
            } => {
                let v21 = self
                    .v21
                    .as_ref()
                    .ok_or_else(|| anyhow!("Kore daemon client unavailable"))?;
                let fmt_payload = json!({
                    "session_id": session_id,
                    "block_id": block_id,
                    "method": "format",
                    "args": { "format": "text" },
                });
                let fmt = v21
                    .call_raw("block.method", Some(&fmt_payload), CliCommand::BlockCall)
                    .await?;
                let mut text = fmt
                    .get("content")
                    .or_else(|| fmt.get("text"))
                    .or_else(|| fmt.get("output"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut truncated = false;
                if let Some(limit) = output_byte_limit {
                    if text.len() > *limit {
                        let start = text.len() - *limit;
                        let mut cut = start;
                        while !text.is_char_boundary(cut) && cut < text.len() {
                            cut += 1;
                        }
                        text = text[cut..].to_string();
                        truncated = true;
                    }
                }
                let proc_payload = json!({
                    "session_id": session_id,
                    "block_id": block_id,
                    "method": "process",
                    "args": {},
                });
                let proc_info = v21
                    .call_raw("block.method", Some(&proc_payload), CliCommand::BlockCall)
                    .await
                    .ok();
                let exit_status = proc_info
                    .as_ref()
                    .and_then(|p| {
                        p.get("last_exit")
                            .and_then(|le| le.get("exit_code"))
                            .or_else(|| p.get("exit_code"))
                            .and_then(Value::as_i64)
                    })
                    .map(|code| json!({ "exitCode": code }));
                let mut resp = json!({
                    "output": text,
                    "truncated": truncated,
                });
                if let Some(es) = exit_status {
                    resp["exitStatus"] = es;
                }
                Ok(resp)
            }
            AcpTerminalHandle::LocalProcess {
                child,
                output,
                exit_code,
                output_byte_limit,
            } => {
                // Non-blocking check if child has exited
                if exit_code.lock().unwrap().is_none() {
                    let mut ch = child.lock().await;
                    if let Ok(Some(st)) = ch.try_wait() {
                        *exit_code.lock().unwrap() = Some(st.code().unwrap_or(1));
                    }
                }
                let (bytes, was_trunc) = {
                    let g = output.lock().unwrap();
                    (g.0.clone(), g.1)
                };
                let (slice, truncated) = match output_byte_limit {
                    Some(lim) if bytes.len() > *lim => (&bytes[bytes.len() - *lim..], true),
                    _ => (bytes.as_slice(), was_trunc),
                };
                let text = String::from_utf8_lossy(slice).into_owned();
                let mut resp = json!({
                    "output": text,
                    "truncated": truncated,
                });
                if let Some(code) = *exit_code.lock().unwrap() {
                    resp["exitStatus"] = json!({ "exitCode": code });
                }
                Ok(resp)
            }
        }
    }

    async fn wait_for_exit(&mut self, params: &Value) -> Result<Value> {
        let tid = require_terminal_id(params)?;
        let handle = self
            .handles
            .get(&tid)
            .ok_or_else(|| anyhow!("unknown terminalId: {tid}"))?;
        match handle {
            AcpTerminalHandle::KoreBlock {
                session_id,
                block_id,
                ..
            } => {
                let v21 = self
                    .v21
                    .as_ref()
                    .ok_or_else(|| anyhow!("Kore daemon client unavailable"))?;
                let wait_res = ws::wait_block_v21(
                    v21,
                    &SessionId(session_id.clone()),
                    &BlockId(block_id.clone()),
                    None,
                )
                .await?;
                Ok(json!({ "exitCode": wait_res.exit_code }))
            }
            AcpTerminalHandle::LocalProcess {
                child, exit_code, ..
            } => {
                if let Some(code) = *exit_code.lock().unwrap() {
                    return Ok(json!({ "exitCode": code }));
                }
                let st = child.lock().await.wait().await?;
                let code = st.code().unwrap_or(1);
                *exit_code.lock().unwrap() = Some(code);
                // Yield briefly so stdout/stderr reader tasks finish draining.
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                Ok(json!({ "exitCode": code }))
            }
        }
    }

    async fn kill_terminal(&mut self, params: &Value) -> Result<Value> {
        let tid = require_terminal_id(params)?;
        let handle = self
            .handles
            .get(&tid)
            .ok_or_else(|| anyhow!("unknown terminalId: {tid}"))?;
        match handle {
            AcpTerminalHandle::KoreBlock {
                session_id,
                block_id,
                ..
            } => {
                if let Some(v21) = self.v21.as_ref() {
                    let close_payload = json!({ "session_id": session_id, "block_id": block_id });
                    let _ = v21
                        .call_raw("block.close", Some(&close_payload), CliCommand::Api)
                        .await;
                }
                Ok(json!({}))
            }
            AcpTerminalHandle::LocalProcess {
                child, exit_code, ..
            } => {
                let mut ch = child.lock().await;
                let _ = ch.kill().await;
                if let Ok(st) = ch.wait().await {
                    *exit_code.lock().unwrap() = Some(st.code().unwrap_or(137));
                }
                Ok(json!({}))
            }
        }
    }

    async fn release_terminal(&mut self, params: &Value) -> Result<Value> {
        let tid = require_terminal_id(params)?;
        if let Some(handle) = self.handles.remove(&tid) {
            match handle {
                AcpTerminalHandle::KoreBlock {
                    session_id,
                    block_id,
                    ..
                } => {
                    if let Some(v21) = self.v21.as_ref() {
                        let close_payload =
                            json!({ "session_id": session_id, "block_id": block_id });
                        let _ = v21
                            .call_raw("block.close", Some(&close_payload), CliCommand::Api)
                            .await;
                    }
                }
                AcpTerminalHandle::LocalProcess { child, .. } => {
                    let mut ch = child.lock().await;
                    let _ = ch.kill().await;
                    let _ = ch.wait().await;
                }
            }
        }
        Ok(json!({}))
    }
}

fn require_terminal_id(params: &Value) -> Result<String> {
    params
        .get("terminalId")
        .or_else(|| params.get("terminal_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| anyhow!("missing required 'terminalId'"))
}

fn append_bounded(buf: &Arc<Mutex<(Vec<u8>, bool)>>, chunk: &[u8], cap: usize) {
    let mut g = buf.lock().unwrap();
    g.0.extend_from_slice(chunk);
    if g.0.len() > cap {
        let drop_n = g.0.len() - cap;
        g.0.drain(..drop_n);
        g.1 = true;
    }
}

fn emit_osc_sequences(seqs: &[String], osc_log: Option<&Path>) {
    if seqs.is_empty() {
        return;
    }
    let combined: String = seqs.iter().map(String::as_str).collect();
    if let Some(path) = osc_log {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(combined.as_bytes());
            let _ = f.flush();
        }
        return;
    }
    if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
        let _ = tty.write_all(combined.as_bytes());
        let _ = tty.flush();
    }
}

/// Top-level `kore acp` command handler using process stdio.
pub async fn cmd_acp(args: AcpArgs, v21: Option<Arc<V21Client>>) -> Result<i32> {
    let env = AcpRuntimeEnv::from_env();
    let v21_opt = if args.no_daemon_terminal { None } else { v21 };
    run_acp_bridge_with_io(args, env, v21_opt, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Core testable ACP bridge loop operating over arbitrary async client `reader`/`writer`.
pub async fn run_acp_bridge_with_io<R, W>(
    args: AcpArgs,
    env: AcpRuntimeEnv,
    v21: Option<Arc<V21Client>>,
    client_in: R,
    mut client_out: W,
) -> Result<i32>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send,
{
    let prog = args
        .command
        .first()
        .ok_or_else(|| anyhow!("missing ACP agent command"))?;
    let mut child = TokioCommand::new(prog)
        .args(&args.command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("failed to launch ACP agent {prog:?}"))?;

    let agent_pid = child.id().unwrap_or_else(std::process::id);
    let agent_app = args
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            let detected = detect_profile_from_command(&args.command);
            if detected.id != "generic" {
                detected.id.to_string()
            } else {
                Path::new(prog)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("acp")
                    .to_string()
            }
        });

    let child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("ACP child stdin unavailable"))?;
    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("ACP child stdout unavailable"))?;

    let bridge = Arc::new(Mutex::new(AcpOscBridge::new(
        agent_app,
        env.osc7577_token.clone(),
        agent_pid,
        env.cwd.clone(),
    )));
    let context_prompt = if args.inject_context {
        env.context_prompt()
    } else {
        None
    };

    let (agent_tx, mut agent_rx) = mpsc::unbounded_channel::<String>();

    // Task 1: drain framed lines into child's stdin.
    let writer_task = tokio::spawn(async move {
        let mut stdin = child_stdin;
        while let Some(line) = agent_rx.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if !line.ends_with('\n') && stdin.write_all(b"\n").await.is_err() {
                break;
            }
            if stdin.flush().await.is_err() {
                break;
            }
        }
    });

    // Task 2: read client -> agent JSON-RPC lines, augment initialize / inject context, forward.
    let bridge_in = bridge.clone();
    let tx_from_client = agent_tx.clone();
    let osc_bridge_in = args.osc_bridge;
    let osc_log_in = args.osc_log.clone();
    let client_reader_task = tokio::spawn(async move {
        let mut reader = BufReader::new(client_in);
        let mut line = String::new();
        let mut injected_once = false;
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let forward = match serde_json::from_str::<Value>(trimmed) {
                        Ok(mut val) => {
                            augment_initialize_request(&mut val);
                            if !injected_once {
                                if let Some(ref ctx) = context_prompt {
                                    if inject_kore_context_into_prompt(&mut val, ctx) {
                                        injected_once = true;
                                    }
                                }
                            }
                            if osc_bridge_in {
                                let seqs = bridge_in.lock().unwrap().observe_client_message(&val);
                                emit_osc_sequences(&seqs, osc_log_in.as_deref());
                            }
                            serde_json::to_string(&val).unwrap_or_else(|_| trimmed.to_string())
                        }
                        Err(_) => trimmed.to_string(),
                    };
                    if tx_from_client.send(forward).is_err() {
                        break;
                    }
                }
            }
        }
        drop(tx_from_client);
    });

    // Main loop: read agent -> client lines, bridge OSC, intercept `terminal/*`, forward others.
    let mut term_mgr = AcpTerminalManager::new(v21, Some(env.session_id.clone()));
    let mut agent_reader = BufReader::new(child_stdout);
    let mut out_line = String::new();
    loop {
        out_line.clear();
        match agent_reader.read_line(&mut out_line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = out_line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if args.osc_bridge {
                        let seqs = bridge.lock().unwrap().process_agent_message(&val);
                        emit_osc_sequences(&seqs, args.osc_log.as_deref());
                    }
                    if let Some(method) = acp_terminal_method(&val) {
                        let id = val.get("id").cloned().unwrap_or(Value::Null);
                        let params = val.get("params").cloned().unwrap_or_else(|| json!({}));
                        let resp = term_mgr.handle_request(method, id, &params).await;
                        if let Ok(s) = serde_json::to_string(&resp) {
                            let _ = agent_tx.send(s);
                        }
                        continue;
                    }
                }
                client_out.write_all(out_line.as_bytes()).await?;
                client_out.flush().await?;
            }
        }
    }

    drop(agent_tx);
    client_reader_task.abort();
    // Clean up any leaked ACP terminal handles before exiting.
    let leftover_ids: Vec<String> = term_mgr.handles.keys().cloned().collect();
    for tid in leftover_ids {
        let _ = term_mgr
            .release_terminal(&json!({ "terminalId": tid }))
            .await;
    }
    let _ = writer_task.await;
    let status = child.wait().await?;
    Ok(status.code().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn e2e_mock_acp_agent_osc_bridge_context_injection_and_terminal_capability() {
        let dir = std::env::temp_dir().join(format!(
            "kore-acp-e2e-{}-{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let osc_log = dir.join("osc.log");
        let agent_script = dir.join("mock_acp_agent.py");

        // Real Python mock ACP agent speaking JSON-RPC 2.0 over stdio:
        // 1. Verifies initialize carries clientCapabilities.terminal == True
        // 2. Responds to session/new with sessionId
        // 3. On session/prompt: verifies injected Kore context, emits session/update
        //    (tool_call + plan 1/2), session/request_permission, invokes terminal/create,
        //    terminal/wait_for_exit, terminal/output, terminal/kill, terminal/release,
        //    and finally returns end_turn with the terminal output!
        fs::write(
            &agent_script,
            r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    return json.loads(line)

term_cap = False
while True:
    msg = recv()
    if msg is None:
        break
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        term_cap = bool(((params.get("clientCapabilities") or {}).get("terminal")))
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "sawTerminalCap": term_cap}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-live-42"}})
    elif method == "session/prompt":
        prompt = params.get("prompt") or []
        saw_kore_ctx = any("KORE_BLOCK=block:acp01" in (p.get("text") or "") for p in prompt)
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-live-42",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-1",
                    "title": "Run diagnostics",
                    "kind": "execute",
                    "status": "in_progress"
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-live-42",
                "update": {
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "Step 1", "status": "completed"},
                        {"content": "Step 2", "status": "in_progress"}
                    ]
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "id": 900,
            "method": "session/request_permission",
            "params": {
                "sessionId": "acp-live-42",
                "toolCall": {"title": "Deploy service"}
            }
        })
        # Exercise all 5 ACP terminal/* requests directly against Kore ACP bridge!
        send({
            "jsonrpc": "2.0",
            "id": 1001,
            "method": "terminal/create",
            "params": {"command": "/bin/sh", "args": ["-c", "printf acp-hello-world"]}
        })
        r_create = recv()
        tid = r_create["result"]["terminalId"]

        send({"jsonrpc": "2.0", "id": 1002, "method": "terminal/wait_for_exit", "params": {"terminalId": tid}})
        r_wait = recv()

        send({"jsonrpc": "2.0", "id": 1003, "method": "terminal/output", "params": {"terminalId": tid}})
        r_out = recv()

        send({"jsonrpc": "2.0", "id": 1004, "method": "terminal/kill", "params": {"terminalId": tid}})
        _ = recv()

        send({"jsonrpc": "2.0", "id": 1005, "method": "terminal/release", "params": {"terminalId": tid}})
        _ = recv()

        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "stopReason": "end_turn",
                "sawKoreContext": saw_kore_ctx,
                "termExitCode": r_wait["result"]["exitCode"],
                "termOutput": r_out["result"]["output"],
            }
        })
        break
"#,
        )
        .unwrap();
        fs::set_permissions(&agent_script, fs::Permissions::from_mode(0o755)).unwrap();

        let (mut client_write, bridge_read) = tokio::io::duplex(16 * 1024);
        let (bridge_write, client_read) = tokio::io::duplex(16 * 1024);

        let args = AcpArgs {
            inject_context: true,
            osc_bridge: true,
            osc_log: Some(osc_log.clone()),
            agent: Some("codex".into()),
            no_daemon_terminal: true,
            command: vec![agent_script.to_string_lossy().into_owned()],
        };
        let env = AcpRuntimeEnv {
            server_url: "unix:///tmp/kore-test/daemon.sock".into(),
            host_id: "host-acp".into(),
            session_id: "session:acp01".into(),
            window_id: Some("window:w01".into()),
            block_id: "block:acp01".into(),
            osc7577_token: Some("tok-acp-e2e".into()),
            cwd: Some(dir.to_string_lossy().into_owned()),
        };

        let bridge_task = tokio::spawn(async move {
            run_acp_bridge_with_io(args, env, None, bridge_read, bridge_write).await
        });

        let mut reader = BufReader::new(client_read);
        async fn read_msg<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Value {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            serde_json::from_str::<Value>(line.trim()).unwrap()
        }

        // 1. Send initialize WITHOUT terminal capability -> bridge must add terminal: true!
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": 1, "clientCapabilities": {} }
        });
        client_write
            .write_all(format!("{init_req}\n").as_bytes())
            .await
            .unwrap();
        let init_resp = read_msg(&mut reader).await;
        assert_eq!(init_resp["id"], 1);
        assert_eq!(init_resp["result"]["sawTerminalCap"], true);

        // 2. Send session/new -> bridge records sessionId & emits OSC 7577
        let new_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {} });
        client_write
            .write_all(format!("{new_req}\n").as_bytes())
            .await
            .unwrap();
        let new_resp = read_msg(&mut reader).await;
        assert_eq!(new_resp["result"]["sessionId"], "acp-live-42");

        // 3. Send session/prompt -> agent runs updates + terminal/* + returns end_turn
        let prompt_req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": "acp-live-42",
                "prompt": [{ "type": "text", "text": "hello" }]
            }
        });
        client_write
            .write_all(format!("{prompt_req}\n").as_bytes())
            .await
            .unwrap();

        // Drain agent notifications until id == 3 response arrives
        let mut final_resp = None;
        for _ in 0..10 {
            let m = read_msg(&mut reader).await;
            if m.get("id") == Some(&json!(3)) {
                final_resp = Some(m);
                break;
            }
        }
        let final_resp = final_resp.expect("expected session/prompt response");
        assert_eq!(final_resp["result"]["stopReason"], "end_turn");
        assert_eq!(final_resp["result"]["sawKoreContext"], true);
        assert_eq!(final_resp["result"]["termExitCode"], 0);
        assert_eq!(final_resp["result"]["termOutput"], "acp-hello-world");

        drop(client_write);
        let code = bridge_task.await.unwrap().unwrap();
        assert_eq!(code, 0);

        // Verify ALL OSC protocols were emitted to the log!
        let osc_data = fs::read_to_string(&osc_log).unwrap();
        assert!(
            osc_data.contains("\x1b]7577;") && osc_data.contains("acp-live-42"),
            "missing OSC 7577 resume record in {osc_data:?}"
        );
        assert!(
            osc_data.contains("\x1b]7501;") && osc_data.contains("state=working"),
            "missing OSC 7501 working in {osc_data:?}"
        );
        assert!(
            osc_data.contains("\x1b]9;4;1;50\x1b\\"),
            "missing OSC 9;4 50% progress in {osc_data:?}"
        );
        assert!(
            osc_data.contains("state=blocked") && osc_data.contains("kind=permission"),
            "missing OSC 7501 blocked permission in {osc_data:?}"
        );
        assert!(
            osc_data.contains("\x1b]777;notify;") && osc_data.contains("Deploy service"),
            "missing OSC 777 notification in {osc_data:?}"
        );
        assert!(
            osc_data.contains("state=done") && osc_data.contains("\x1b]9;4;0;0\x1b\\"),
            "missing OSC 7501 done + OSC 9;4 clear in {osc_data:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
