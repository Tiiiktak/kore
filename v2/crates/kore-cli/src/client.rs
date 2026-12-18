//! HTTP REST + WebSocket v2 client (including raw-mode POSIX PTY `attach`).

use std::io::{self, Read, Write};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use kore_proto::model::{BlockInfo, HostInfo, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::wire::{BinaryFrame, ClientControl, FrameType, ResizeLeaseAction};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMsg;

#[derive(Clone)]
pub struct KoreClient {
    pub base_url: String,
    pub token: String,
    http: reqwest::Client,
}

impl KoreClient {
    pub fn new(base_url: String, token: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(15))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            http,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.token.is_empty() {
            rb
        } else {
            rb.bearer_auth(&self.token)
        }
    }

    pub async fn host_info(&self) -> Result<HostInfo> {
        let v: Value = self
            .auth(self.http.get(self.url("/api/host")))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(serde_json::from_value(v["host"].clone())?)
    }

    pub async fn list_blocks(&self) -> Result<(HostInfo, Vec<BlockInfo>)> {
        let v: Value = self
            .auth(self.http.get(self.url("/api/blocks")))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let host: HostInfo = serde_json::from_value(v["host"].clone())?;
        let blocks: Vec<BlockInfo> = serde_json::from_value(v["blocks"].clone())?;
        Ok((host, blocks))
    }

    pub async fn create_block(
        &self,
        name: Option<String>,
        cwd: Option<String>,
        command: Option<Vec<String>>,
        size: Option<PaneSize>,
    ) -> Result<BlockInfo> {
        let body = serde_json::json!({
            "name": name,
            "cwd": cwd,
            "command": command,
            "size": size,
        });
        let v: Value = self
            .auth(self.http.post(self.url("/api/blocks")).json(&body))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(serde_json::from_value(v["block"].clone())?)
    }

    pub async fn send_input(&self, block_id: &str, text: String, enter: bool) -> Result<()> {
        let body = serde_json::json!({ "text": text, "enter": enter });
        let resp = self
            .auth(self.http.post(self.url(&format!("/api/blocks/{block_id}/input"))).json(&body))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("input failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default()));
        }
        Ok(())
    }

    pub async fn capture(&self, block_id: &str, lines: usize, ansi: bool, screen: bool) -> Result<String> {
        let v: Value = self
            .auth(self.http.get(self.url(&format!(
                "/api/blocks/{block_id}/capture?lines={lines}&ansi={ansi}&screen={screen}"
            ))))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(v["text"].as_str().unwrap_or_default().to_string())
    }

    pub async fn wake_block(&self, block_id: &str) -> Result<BlockInfo> {
        let v: Value = self
            .auth(self.http.post(self.url(&format!("/api/blocks/{block_id}/wake"))))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(serde_json::from_value(v["block"].clone())?)
    }

    pub async fn kill_block(&self, block_id: &str) -> Result<()> {
        let resp = self
            .auth(self.http.delete(self.url(&format!("/api/blocks/{block_id}"))))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("kill failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default()));
        }
        Ok(())
    }

    pub async fn relay_hosts(&self, relay_base: &str) -> Result<Value> {
        let url = format!("{}/api/hosts", relay_base.trim_end_matches('/'));
        let v: Value = self
            .auth(self.http.get(url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(v)
    }

    /// Raw-mode terminal attach over WS v2 (`Ctrl-]` to detach cleanly).
    pub async fn attach(&self, block_id: &str, relay_host: Option<&str>) -> Result<()> {
        let ws_base = self
            .base_url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let ws_url = if let Some(hid) = relay_host {
            format!("{ws_base}/ws/client/{hid}?token={}", self.token)
        } else {
            format!("{ws_base}/ws?token={}", self.token)
        };

        let (ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .with_context(|| format!("connect WS {ws_url}"))?;
        let (mut sink, mut stream) = ws.split();

        let _raw_guard = RawModeGuard::enter().ok();
        let init_size = terminal_size().unwrap_or_default();

        // 1. Hello + OwnBlock + Subscribe (viewport-first!)
        let hello = serde_json::to_string(&ClientControl::Hello {
            protocol_version: kore_proto::PROTOCOL_VERSION,
            client_kind: "kore-cli".into(),
            reconnect_token: None,
        })?;
        sink.send(WsMsg::Text(hello)).await?;

        let own = serde_json::to_string(&ClientControl::OwnBlock {
            block_id: block_id.to_string(),
            action: ResizeLeaseAction::Take,
            size: Some(init_size),
        })?;
        sink.send(WsMsg::Text(own)).await?;

        let sub = serde_json::to_string(&ClientControl::Subscribe {
            sub_id: 1,
            block_id: block_id.to_string(),
            since_seq: 0,
            want_scrollback: false,
        })?;
        sink.send(WsMsg::Text(sub)).await?;

        let (in_tx, mut in_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_r = Arc::clone(&stop);

        // Blocking stdin reader thread (exits on Ctrl-] 0x1d)
        std::thread::spawn(move || {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 1024];
            while !stop_r.load(std::sync::atomic::Ordering::Relaxed) {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf[..n].contains(&0x1d) {
                            let _ = in_tx.send(Vec::new());
                            break;
                        }
                        if in_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let mut sigwinch = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
        let mut seq: u64 = 1;
        let mut stdout = io::stdout();

        loop {
            tokio::select! {
                Some(bytes) = in_rx.recv() => {
                    if bytes.is_empty() {
                        break; // Ctrl-] detach
                    }
                    let frame = BinaryFrame::new(FrameType::TermInput, 1, seq, bytes);
                    seq += 1;
                    if sink.send(WsMsg::Binary(frame.encode().to_vec())).await.is_err() {
                        break;
                    }
                }
                _ = sigwinch.recv() => {
                    if let Some(sz) = terminal_size() {
                        let msg = serde_json::to_string(&ClientControl::OwnBlock {
                            block_id: block_id.to_string(),
                            action: ResizeLeaseAction::Take,
                            size: Some(sz),
                        })?;
                        let _ = sink.send(WsMsg::Text(msg)).await;
                    }
                }
                next = stream.next() => {
                    match next {
                        Some(Ok(WsMsg::Binary(raw))) => {
                            if let Ok(frame) = BinaryFrame::decode(&raw) {
                                match frame.ftype {
                                    FrameType::TermViewport => {
                                        if let Ok(vp) = serde_json::from_slice::<ViewportSnapshot>(&frame.payload) {
                                            let vis = if vp.cursor.visible { "\x1b[?25h" } else { "\x1b[?25l" };
                                            let _ = write!(
                                                stdout,
                                                "\x1b[?2026h\x1b[0m\x1b[H\x1b[2J{}{}\x1b[{};{}H\x1b[?2026l",
                                                vp.viewport_ansi,
                                                vis,
                                                vp.cursor.y + 1,
                                                vp.cursor.x + 1
                                            );
                                            let _ = stdout.flush();
                                        }
                                    }
                                    FrameType::TermData => {
                                        let _ = stdout.write_all(&frame.payload);
                                        let _ = stdout.flush();
                                    }
                                    FrameType::TermEvent => {
                                        if let Ok(v) = serde_json::from_slice::<Value>(&frame.payload) {
                                            if v["event"] == "exited" {
                                                break;
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Some(Ok(WsMsg::Close(_))) | None => break,
                        _ => {}
                    }
                }
            }
        }

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = write!(stdout, "\x1b[0m\x1b[?25h\r\n[kore detached]\r\n");
        let _ = stdout.flush();
        Ok(())
    }
}

fn terminal_size() -> Option<PaneSize> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        Some(PaneSize::clamped(ws.ws_col, ws.ws_row, ws.ws_xpixel, ws.ws_ypixel))
    } else {
        None
    }
}

struct RawModeGuard {
    orig: libc::termios,
}

impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut orig) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = orig;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { orig })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig);
        }
    }
}
