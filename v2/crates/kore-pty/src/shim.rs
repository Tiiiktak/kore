//! Async Rust client & auto-compiler for the detached C99 `kore-pty-shim` process.
//!
//! Speaks the exact 8-byte little-endian header binary IPC defined in `v2/shim/kore_pty_shim.c`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use kore_proto::model::PaneSize;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

const SHIM_C_SOURCE: &str = include_str!("../../../shim/kore_pty_shim.c");

pub const C2S_ATTACH: u8 = 0x01;
pub const C2S_INPUT: u8 = 0x02;
pub const C2S_RESIZE: u8 = 0x03;
pub const C2S_SIGNAL: u8 = 0x04;
pub const C2S_GET_META: u8 = 0x05;
pub const C2S_DETACH: u8 = 0x06;
pub const C2S_KILL_AND_EXIT: u8 = 0x07;
pub const C2S_ACK_EXIT: u8 = 0x08;

pub const S2C_ATTACH_ACK: u8 = 0x81;
pub const S2C_DATA: u8 = 0x82;
pub const S2C_REPLAY_DONE: u8 = 0x83;
pub const S2C_EXITED: u8 = 0x84;
pub const S2C_META: u8 = 0x85;
pub const S2C_ERROR: u8 = 0x86;

const FRAME_HDR_LEN: usize = 8;
const META_BIN_LEN: usize = 40;
const MAX_FRAME_PAYLOAD: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ShimMetaBin {
    pub base_seq: u64,
    pub head_seq: u64,
    pub child_pid: u32,
    pub pgid: u32,
    pub fg_pgid: u32,
    pub cols: u16,
    pub rows: u16,
    pub mode_bits: u8,
    pub child_alive: bool,
    pub exit_code: i32,
    pub gap: bool,
}

impl ShimMetaBin {
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() < META_BIN_LEN {
            bail!("meta_bin too short ({} < {META_BIN_LEN})", b.len());
        }
        Ok(Self {
            base_seq: u64::from_le_bytes(b[0..8].try_into()?),
            head_seq: u64::from_le_bytes(b[8..16].try_into()?),
            child_pid: u32::from_le_bytes(b[16..20].try_into()?),
            pgid: u32::from_le_bytes(b[20..24].try_into()?),
            fg_pgid: u32::from_le_bytes(b[24..28].try_into()?),
            cols: u16::from_le_bytes(b[28..30].try_into()?),
            rows: u16::from_le_bytes(b[30..32].try_into()?),
            mode_bits: b[32],
            child_alive: b[33] != 0,
            exit_code: i32::from_le_bytes(b[34..38].try_into()?),
            gap: b[38] != 0,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShimStoredMeta {
    pub id: String,
    pub name: String,
    pub session_id: String,
    pub cwd: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Debug, Clone)]
pub enum ShimFrame {
    AttachAck(ShimMetaBin),
    Data { end_seq: u64, bytes: Bytes },
    ReplayDone { head_seq: u64 },
    Exited { exit_code: i32, head_seq: u64 },
    Meta { bin: ShimMetaBin, json: String },
    Error(String),
}

/// Ensure the C99 `kore-pty-shim` binary is compiled into `<runtime_dir>/bin/`.
pub fn ensure_shim_binary(runtime_dir: &Path) -> Result<PathBuf> {
    let digest = Sha256::digest(SHIM_C_SOURCE.as_bytes());
    let hash12: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    let bin_dir = runtime_dir.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let bin_path = bin_dir.join(format!("kore-pty-shim-{hash12}"));
    if bin_path.is_file() {
        return Ok(bin_path);
    }

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let src_path = bin_dir.join(format!("kore_pty_shim_{hash12}.{}.{nonce}.c", std::process::id()));
    let tmp_bin = bin_dir.join(format!("kore-pty-shim-{hash12}.tmp.{}.{nonce}", std::process::id()));
    fs::write(&src_path, SHIM_C_SOURCE)?;

    let compiler = if Command::new("gcc").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok() {
        "gcc"
    } else if Command::new("cc").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok() {
        "cc"
    } else {
        bail!("no C compiler (gcc/cc) found to build kore-pty-shim");
    };

    let status = Command::new(compiler)
        .args(["-std=c99", "-O2", "-Wall", "-Wextra"])
        .arg(&src_path)
        .arg("-o")
        .arg(&tmp_bin)
        .arg("-lutil")
        .status()
        .with_context(|| format!("invoke {compiler} to compile kore_pty_shim.c"))?;
    let _ = fs::remove_file(&src_path);
    if !status.success() {
        let _ = fs::remove_file(&tmp_bin);
        bail!("failed to compile kore_pty_shim.c (exit {:?})", status.code());
    }
    fs::set_permissions(&tmp_bin, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp_bin, &bin_path)?;
    Ok(bin_path)
}

/// Spawn a detached C99 `kore-pty-shim` process and wait until its UDS socket accepts connections.
#[allow(clippy::too_many_arguments)]
pub async fn spawn_shim(
    shim_bin: &Path,
    sock_path: &Path,
    cwd: &str,
    size: PaneSize,
    ring_bytes: usize,
    meta: &ShimStoredMeta,
    command: &[String],
    env_vars: &[(String, String)],
) -> Result<()> {
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let meta_json = serde_json::to_string(meta)?;
    let mut cmd = tokio::process::Command::new(shim_bin);
    cmd.arg("--sock")
        .arg(sock_path)
        .arg("--cols")
        .arg(size.cols.to_string())
        .arg("--rows")
        .arg(size.rows.to_string())
        .arg("--px-w")
        .arg(size.pixel_w.to_string())
        .arg("--px-h")
        .arg(size.pixel_h.to_string())
        .arg("--cwd")
        .arg(cwd)
        .arg("--ring-bytes")
        .arg(ring_bytes.to_string())
        .arg("--meta-json")
        .arg(&meta_json)
        .arg("--")
        .args(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Isolate spawned PTY child from any inherited Kore/tmux parent env vars
    for k in ["TMUX", "TMUX_PANE", "KORE_PTY_SHIM"] {
        cmd.env_remove(k);
    }
    for (k, v) in env_vars {
        cmd.env(k, v);
    }

    // kore_pty_shim.c double-forks, binds & listens on sock_path, forks the PTY child,
    // writes a 1-line JSON readiness handshake to stdout, and exits 0 cleanly!
    let out = cmd.output().await.context("spawn kore-pty-shim")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("kore-pty-shim failed ({}): {}", out.status, stderr.trim());
    }
    // Verify UDS is immediately connectable
    for _ in 0..50 {
        if UnixStream::connect(sock_path).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    bail!("timed out waiting for shim socket {}", sock_path.display())
}

pub async fn write_frame<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    ftype: u8,
    payload: &[u8],
) -> Result<()> {
    if payload.len() > MAX_FRAME_PAYLOAD {
        bail!("shim frame payload too large ({} > {MAX_FRAME_PAYLOAD})", payload.len());
    }
    let mut hdr = [0u8; FRAME_HDR_LEN];
    hdr[0] = ftype;
    hdr[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&hdr).await?;
    if !payload.is_empty() {
        w.write_all(payload).await?;
    }
    w.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<Option<ShimFrame>> {
    let mut hdr = [0u8; FRAME_HDR_LEN];
    match r.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let ftype = hdr[0];
    let plen = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    if plen > MAX_FRAME_PAYLOAD {
        bail!("shim frame payload too large ({plen})");
    }
    let mut payload = vec![0u8; plen];
    if plen > 0 {
        r.read_exact(&mut payload).await?;
    }
    let frame = match ftype {
        S2C_ATTACH_ACK => ShimFrame::AttachAck(ShimMetaBin::decode(&payload)?),
        S2C_DATA => {
            if payload.len() < 8 {
                bail!("S2C_DATA too short");
            }
            let end_seq = u64::from_le_bytes(payload[0..8].try_into()?);
            ShimFrame::Data {
                end_seq,
                bytes: Bytes::copy_from_slice(&payload[8..]),
            }
        }
        S2C_REPLAY_DONE => {
            if payload.len() < 8 {
                bail!("S2C_REPLAY_DONE too short");
            }
            let head_seq = u64::from_le_bytes(payload[0..8].try_into()?);
            ShimFrame::ReplayDone { head_seq }
        }
        S2C_EXITED => {
            if payload.len() < 12 {
                bail!("S2C_EXITED too short");
            }
            let exit_code = i32::from_le_bytes(payload[0..4].try_into()?);
            let head_seq = u64::from_le_bytes(payload[4..12].try_into()?);
            ShimFrame::Exited { exit_code, head_seq }
        }
        S2C_META => {
            let bin = ShimMetaBin::decode(&payload)?;
            let json = String::from_utf8_lossy(&payload[META_BIN_LEN..]).to_string();
            ShimFrame::Meta { bin, json }
        }
        S2C_ERROR => ShimFrame::Error(String::from_utf8_lossy(&payload).to_string()),
        other => return Err(anyhow!("unknown shim frame type 0x{other:02x}")),
    };
    Ok(Some(frame))
}

/// Non-disruptive probe of a live shim socket (`C2S_GET_META`) with 2s timeout.
pub async fn probe_shim_meta(sock_path: &Path) -> Result<(ShimMetaBin, Option<ShimStoredMeta>)> {
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut stream = UnixStream::connect(sock_path).await?;
        write_frame(&mut stream, C2S_GET_META, &[]).await?;
        match read_frame(&mut stream).await? {
            Some(ShimFrame::Meta { bin, json }) => {
                #[derive(Deserialize)]
                struct Envelope {
                    meta: Option<ShimStoredMeta>,
                }
                let parsed = serde_json::from_str::<Envelope>(&json).ok().and_then(|e| e.meta);
                Ok((bin, parsed))
            }
            other => bail!("unexpected GET_META reply: {other:?}"),
        }
    })
    .await
    .map_err(|_| anyhow!("timed out probing shim socket {}", sock_path.display()))?
}

pub fn encode_resize(size: PaneSize) -> [u8; 8] {
    let mut pl = [0u8; 8];
    pl[0..2].copy_from_slice(&size.cols.to_le_bytes());
    pl[2..4].copy_from_slice(&size.rows.to_le_bytes());
    pl[4..6].copy_from_slice(&size.pixel_w.to_le_bytes());
    pl[6..8].copy_from_slice(&size.pixel_h.to_le_bytes());
    pl
}
