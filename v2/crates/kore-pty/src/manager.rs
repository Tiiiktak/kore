//! Immortal PTY block manager coordinating live C99 shims, native `kore-vt`,
//! bounded byte rings, `VtStore` checkpoints, resize leases, and broadcast streams.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use kore_proto::model::{BlockInfo, BlockStatus, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::wire::ResizeLeaseAction;
use kore_vt::{create_engine, VtEngine};
use sha2::{Digest, Sha256};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::binder::{probe_agent_binding, probe_live_process};
use crate::ring::ByteRing;
use crate::shim::{
    encode_resize, ensure_shim_binary, probe_shim_meta, read_frame, spawn_shim, write_frame,
    ShimFrame, ShimStoredMeta, C2S_ACK_EXIT, C2S_ATTACH, C2S_INPUT, C2S_KILL_AND_EXIT, C2S_RESIZE,
};
use crate::store::{StoredBlockMeta, VtStore};

const DEFAULT_RING_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_SCROLLBACK_LINES: usize = 10_000;
const RESIZE_LEASE_TTL: Duration = Duration::from_secs(30);

/// Live event broadcast to attached clients for a single block.
#[derive(Debug, Clone)]
pub enum BlockEvent {
    Data { seq: u64, bytes: Bytes },
    Resized { size: PaneSize },
    Exited { exit_code: i32, seq: u64 },
    Woken { block: Box<BlockInfo> },
}

/// Result of attaching to a block: immediate viewport-first snapshot + optional delta + live stream.
pub struct BlockAttach {
    pub block: BlockInfo,
    /// Present when client cannot delta-resume (`since_seq == 0` or evicted).
    pub viewport: Option<ViewportSnapshot>,
    /// Present when client delta-resumes cleanly from `since_seq` with zero wipe!
    pub resume_delta: Option<(u64, Bytes)>,
    pub rx: broadcast::Receiver<BlockEvent>,
}

#[derive(Debug, Clone, Default)]
pub struct CreateBlockOpts {
    pub name: Option<String>,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub command: Option<Vec<String>>,
    pub size: Option<PaneSize>,
    pub env: Vec<(String, String)>,
    pub ephemeral: bool,
}

enum ShimCmd {
    Input(Bytes),
    Resize(PaneSize),
    KillAndExit(u32),
    AckExit,
}

struct ResizeLease {
    owner: String,
    expires_at: Instant,
}

struct ManagedBlock {
    info: BlockInfo,
    command: Vec<String>,
    sock_path: PathBuf,
    vt: Box<dyn VtEngine>,
    ring: ByteRing,
    tx: broadcast::Sender<BlockEvent>,
    cmd_tx: Option<mpsc::UnboundedSender<ShimCmd>>,
    lease: Option<ResizeLease>,
    fg_pgid: u32,
    last_output_at: Option<Instant>,
}

pub struct PtyManager {
    host_id: String,
    runtime_dir: PathBuf,
    shim_bin: PathBuf,
    store: VtStore,
    blocks: Arc<Mutex<HashMap<String, ManagedBlock>>>,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sock_path_for(runtime_dir: &Path, block_id: &str) -> PathBuf {
    let digest = Sha256::digest(block_id.as_bytes());
    let h: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    runtime_dir.join("s").join(format!("{h}.sock"))
}

fn default_shell_cmd() -> Vec<String> {
    let sh = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/bash".into());
    vec![sh, "-l".into()]
}

fn resolve_cwd(raw: Option<&str>) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let expanded = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("~") => home.clone(),
        Some(s) if s.starts_with("~/") => format!("{home}/{}", &s[2..]),
        Some(s) => s.to_string(),
    };
    if Path::new(&expanded).is_dir() {
        expanded
    } else if Path::new(&home).is_dir() {
        home
    } else {
        "/tmp".into()
    }
}

impl PtyManager {
    /// Boot `PtyManager`: compiles C99 shim, re-attaches any live shims from `<runtime_dir>/s/`,
    /// and hydrates any unattached `VtStore` checkpoints as dormant blocks!
    pub async fn boot(host_id: String, runtime_dir: PathBuf) -> Result<Arc<Self>> {
        fs::create_dir_all(runtime_dir.join("s"))?;
        let shim_bin = ensure_shim_binary(&runtime_dir)?;
        let store = VtStore::open(&runtime_dir)?;
        let mgr = Arc::new(Self {
            host_id,
            runtime_dir,
            shim_bin,
            store,
            blocks: Arc::new(Mutex::new(HashMap::new())),
        });
        mgr.recover_on_startup().await;
        Ok(mgr)
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    async fn recover_on_startup(self: &Arc<Self>) {
        // 1. Load stored checkpoints by block_id
        let mut checkpoints: HashMap<String, (StoredBlockMeta, Option<ViewportSnapshot>)> = HashMap::new();
        for (meta, snap) in self.store.load_all() {
            checkpoints.insert(meta.id.clone(), (meta, snap));
        }

        // 2. Scan live shim sockets and re-attach seamlessly!
        let mut live_ids = std::collections::HashSet::new();
        if let Ok(entries) = fs::read_dir(self.runtime_dir.join("s")) {
            for ent in entries.flatten() {
                let sp = ent.path();
                if sp.extension().and_then(|e| e.to_str()) != Some("sock") {
                    continue;
                }
                match probe_shim_meta(&sp).await {
                    Ok((bin, Some(meta))) if bin.child_alive => {
                        live_ids.insert(meta.id.clone());
                        let size = PaneSize::clamped(bin.cols, bin.rows, 0, 0);
                        let mut vt = create_engine(size, DEFAULT_SCROLLBACK_LINES);
                        let mut ring = ByteRing::new(DEFAULT_RING_BYTES);
                        let mut since_seq = 0u64;
                        if let Some((cp_meta, Some(snap))) = checkpoints.get(&meta.id) {
                            if !snap.scrollback_ansi.is_empty() {
                                vt.feed(snap.scrollback_ansi.as_bytes());
                                vt.feed(b"\r\n");
                            }
                            vt.feed(snap.viewport_ansi.as_bytes());
                            ring.set_watermark(cp_meta.checkpoint_seq);
                            since_seq = cp_meta.checkpoint_seq;
                        }
                        let (cwd_live, agent) = probe_agent_binding(bin.child_pid, bin.fg_pgid);
                        let now = unix_now();
                        let info = BlockInfo {
                            id: meta.id.clone(),
                            name: meta.name.clone(),
                            session_id: meta.session_id.clone(),
                            host_id: self.host_id.clone(),
                            cwd: cwd_live.unwrap_or_else(|| meta.cwd.clone()),
                            title: meta.name.clone(),
                            custom_title: String::new(),
                            title_source: String::new(),
                            status: BlockStatus::Running,
                            size,
                            seq: bin.head_seq,
                            pid: Some(bin.child_pid),
                            fg_process: String::new(),
                            fg_pid: None,
                            exit_code: None,
                            ephemeral: false,
                            agent,
                            created_at: if meta.created_at > 0 { meta.created_at } else { now },
                            updated_at: now,
                        };
                        let (tx, _) = broadcast::channel(256);
                        let cmd_tx = self.spawn_shim_pump(meta.id.clone(), sp.clone(), since_seq);
                        let blk = ManagedBlock {
                            info,
                            command: if meta.command.is_empty() { default_shell_cmd() } else { meta.command },
                            sock_path: sp,
                            vt,
                            ring,
                            tx,
                            cmd_tx: Some(cmd_tx),
                            lease: None,
                            fg_pgid: bin.fg_pgid,
                            last_output_at: None,
                        };
                        self.blocks.lock().unwrap().insert(meta.id.clone(), blk);
                        info!(block_id = %meta.id, pid = bin.child_pid, "re-attached live immortal shim");
                    }
                    Ok((_bin, _)) => {
                        let _ = fs::remove_file(&sp);
                    }
                    Err(_) => {
                        let _ = fs::remove_file(&sp);
                    }
                }
            }
        }

        // 3. Hydrate remaining checkpoints as dormant blocks (read-only until woken)
        for (id, (meta, snap_opt)) in checkpoints {
            if live_ids.contains(&id) {
                continue;
            }
            let size = meta.size;
            let mut vt = create_engine(size, DEFAULT_SCROLLBACK_LINES);
            let mut ring = ByteRing::new(DEFAULT_RING_BYTES);
            if let Some(snap) = &snap_opt {
                if !snap.scrollback_ansi.is_empty() {
                    vt.feed(snap.scrollback_ansi.as_bytes());
                    vt.feed(b"\r\n");
                }
                vt.feed(snap.viewport_ansi.as_bytes());
            }
            ring.set_watermark(meta.checkpoint_seq);
            let (tx, _) = broadcast::channel(64);
            let info = BlockInfo {
                id: id.clone(),
                name: meta.name.clone(),
                session_id: meta.session_id.clone(),
                host_id: self.host_id.clone(),
                cwd: meta.cwd.clone(),
                title: snap_opt.as_ref().map(|s| s.title.clone()).filter(|t| !t.is_empty()).unwrap_or(meta.name.clone()),
                custom_title: String::new(),
                title_source: String::new(),
                status: BlockStatus::Dormant,
                size,
                seq: meta.checkpoint_seq,
                pid: None,
                fg_process: String::new(),
                fg_pid: None,
                exit_code: None,
                ephemeral: false,
                agent: None,
                created_at: meta.created_at,
                updated_at: meta.updated_at,
            };
            let blk = ManagedBlock {
                info,
                command: if meta.command.is_empty() { default_shell_cmd() } else { meta.command },
                sock_path: sock_path_for(&self.runtime_dir, &id),
                vt,
                ring,
                tx,
                cmd_tx: None,
                lease: None,
                fg_pgid: 0,
                last_output_at: None,
            };
            self.blocks.lock().unwrap().insert(id, blk);
        }
    }

    fn spawn_shim_pump(
        self: &Arc<Self>,
        block_id: String,
        sock_path: PathBuf,
        since_seq: u64,
    ) -> mpsc::UnboundedSender<ShimCmd> {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ShimCmd>();
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(stream) = UnixStream::connect(&sock_path).await else {
                warn!(%block_id, "failed to connect to shim socket");
                return;
            };
            let (mut rd, mut wr) = stream.into_split();
            if let Err(e) = write_frame(&mut wr, C2S_ATTACH, &since_seq.to_le_bytes()).await {
                warn!(%block_id, error = %e, "failed to send C2S_ATTACH");
                return;
            }

            let writer_bid = block_id.clone();
            let writer_task = tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    let res = match cmd {
                        ShimCmd::Input(data) => write_frame(&mut wr, C2S_INPUT, &data).await,
                        ShimCmd::Resize(sz) => write_frame(&mut wr, C2S_RESIZE, &encode_resize(sz)).await,
                        ShimCmd::KillAndExit(grace) => write_frame(&mut wr, C2S_KILL_AND_EXIT, &grace.to_le_bytes()).await,
                        ShimCmd::AckExit => write_frame(&mut wr, C2S_ACK_EXIT, &[]).await,
                    };
                    if let Err(e) = res {
                        debug!(block_id = %writer_bid, error = %e, "shim writer closed");
                        break;
                    }
                }
            });

            loop {
                match read_frame(&mut rd).await {
                    Ok(Some(ShimFrame::AttachAck(bin))) => {
                        let mut map = mgr.blocks.lock().unwrap();
                        if let Some(blk) = map.get_mut(&block_id) {
                            blk.info.pid = if bin.child_pid > 0 { Some(bin.child_pid) } else { None };
                            blk.fg_pgid = bin.fg_pgid;
                            if bin.gap {
                                blk.ring.set_watermark(bin.base_seq);
                            }
                        }
                    }
                    Ok(Some(ShimFrame::Data { bytes, .. })) => {
                        let mut map = mgr.blocks.lock().unwrap();
                        if let Some(blk) = map.get_mut(&block_id) {
                            blk.vt.feed(&bytes);
                            let seq = blk.ring.push(&bytes);
                            blk.info.seq = seq;
                            blk.info.updated_at = unix_now();
                            blk.last_output_at = Some(Instant::now());
                            let t = blk.vt.title();
                            if !t.is_empty() {
                                blk.info.title = t.to_string();
                            }
                            let c = blk.vt.cwd();
                            if !c.is_empty() {
                                blk.info.cwd = c.to_string();
                            }
                            // Forward detached VT query replies (DA1/DSR) back to child
                            for reply in blk.vt.take_pending_replies() {
                                if let Some(tx) = &blk.cmd_tx {
                                    let _ = tx.send(ShimCmd::Input(Bytes::from(reply)));
                                }
                            }
                            let _ = blk.tx.send(BlockEvent::Data { seq, bytes });
                        }
                    }
                    Ok(Some(ShimFrame::ReplayDone { .. })) => {
                        debug!(%block_id, "shim replay done");
                    }
                    Ok(Some(ShimFrame::Exited { exit_code, .. })) => {
                        let mut map = mgr.blocks.lock().unwrap();
                        if let Some(blk) = map.get_mut(&block_id) {
                            blk.info.status = BlockStatus::Exited;
                            blk.info.exit_code = Some(exit_code);
                            blk.info.updated_at = unix_now();
                            let seq = blk.info.seq;
                            let _ = blk.tx.send(BlockEvent::Exited { exit_code, seq });
                            if let Some(tx) = &blk.cmd_tx {
                                let _ = tx.send(ShimCmd::AckExit);
                            }
                        }
                        break;
                    }
                    Ok(Some(ShimFrame::Error(msg))) => {
                        warn!(%block_id, %msg, "shim reported error");
                    }
                    Ok(Some(ShimFrame::Meta { .. })) => {}
                    Ok(None) | Err(_) => break,
                }
            }
            writer_task.abort();
        });
        cmd_tx
    }

    pub async fn create_block(self: &Arc<Self>, opts: CreateBlockOpts) -> Result<BlockInfo> {
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let id = format!("block:{short}");
        let name = opts
            .name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("kore-{short}"));
        let session_id = opts
            .session_id
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("session:{short}"));
        let cwd = resolve_cwd(opts.cwd.as_deref());
        let command = opts
            .command
            .filter(|c| !c.is_empty())
            .unwrap_or_else(default_shell_cmd);
        let size = opts.size.unwrap_or_default();
        let size = PaneSize::clamped(size.cols, size.rows, size.pixel_w, size.pixel_h);
        let sock_path = sock_path_for(&self.runtime_dir, &id);
        let now = unix_now();

        let meta = ShimStoredMeta {
            id: id.clone(),
            name: name.clone(),
            session_id: session_id.clone(),
            cwd: cwd.clone(),
            command: command.clone(),
            provider: "shell".into(),
            created_at: now,
        };

        let mut env_vars = opts.env;
        env_vars.push(("KORE_BLOCK".into(), id.clone()));
        env_vars.push(("KORE_SESSION".into(), session_id.clone()));
        env_vars.push(("TERM".into(), "xterm-256color".into()));
        env_vars.push(("COLORTERM".into(), "truecolor".into()));

        spawn_shim(
            &self.shim_bin,
            &sock_path,
            &cwd,
            size,
            DEFAULT_RING_BYTES,
            &meta,
            &command,
            &env_vars,
        )
        .await?;

        let (bin, _) = probe_shim_meta(&sock_path).await?;
        let (tx, _) = broadcast::channel(256);
        let vt = create_engine(size, DEFAULT_SCROLLBACK_LINES);
        let ring = ByteRing::new(DEFAULT_RING_BYTES);

        let info = BlockInfo {
            id: id.clone(),
            name: name.clone(),
            session_id,
            host_id: self.host_id.clone(),
            cwd,
            title: name,
            custom_title: String::new(),
            title_source: String::new(),
            status: BlockStatus::Running,
            size,
            seq: 0,
            pid: if bin.child_pid > 0 { Some(bin.child_pid) } else { None },
            fg_process: String::new(),
            fg_pid: None,
            exit_code: None,
            ephemeral: opts.ephemeral,
            agent: None,
            created_at: now,
            updated_at: now,
        };

        let blk = ManagedBlock {
            info: info.clone(),
            command,
            sock_path: sock_path.clone(),
            vt,
            ring,
            tx,
            cmd_tx: None,
            lease: None,
            fg_pgid: bin.fg_pgid,
            last_output_at: None,
        };
        {
            let mut map = self.blocks.lock().unwrap();
            map.insert(id.clone(), blk);
        }
        let cmd_tx = self.spawn_shim_pump(id.clone(), sock_path, 0);
        {
            let mut map = self.blocks.lock().unwrap();
            if let Some(b) = map.get_mut(&id) {
                b.cmd_tx = Some(cmd_tx);
            }
        }
        Ok(info)
    }

    pub fn list_blocks(&self) -> Vec<BlockInfo> {
        let mut map = self.blocks.lock().unwrap();
        let mut out = Vec::with_capacity(map.len());
        let now_inst = Instant::now();
        for blk in map.values_mut() {
            if blk.info.status == BlockStatus::Running {
                if let Some(pid) = blk.info.pid {
                    let is_busy = blk
                        .last_output_at
                        .map(|t| now_inst.duration_since(t) < Duration::from_secs(4))
                        .unwrap_or(false);
                    let probe = probe_live_process(pid, blk.fg_pgid, is_busy);
                    if let Some(c) = probe.cwd {
                        blk.info.cwd = c;
                    }
                    blk.info.fg_process = probe.fg_process;
                    blk.info.fg_pid = probe.fg_pid;
                    blk.info.agent = probe.agent;
                }
            }
            out.push(blk.info.clone());
        }
        out.sort_by_key(|b| b.created_at);
        out
    }

    pub fn get_block(&self, block_id: &str) -> Option<BlockInfo> {
        let resolved = self.resolve_block_id(block_id)?;
        let map = self.blocks.lock().unwrap();
        map.get(&resolved).map(|b| b.info.clone())
    }

    pub fn promote_block(&self, block_id: &str) -> Result<BlockInfo> {
        let resolved = self
            .resolve_block_id(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut map = self.blocks.lock().unwrap();
        let blk = map
            .get_mut(&resolved)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        blk.info.ephemeral = false;
        blk.info.updated_at = unix_now();
        Ok(blk.info.clone())
    }

    pub fn set_block_title(&self, block_id: &str, title: String, source: String) -> Result<BlockInfo> {
        let resolved = self
            .resolve_block_id(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut map = self.blocks.lock().unwrap();
        let blk = map
            .get_mut(&resolved)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        blk.info.custom_title = title.clone();
        if !title.is_empty() {
            blk.info.title = title;
        }
        blk.info.title_source = source;
        blk.info.updated_at = unix_now();
        Ok(blk.info.clone())
    }

    pub fn is_block_busy(&self, block_id: &str) -> bool {
        let map = self.blocks.lock().unwrap();
        map.get(block_id)
            .and_then(|b| b.last_output_at)
            .map(|t| Instant::now().duration_since(t) < Duration::from_secs(4))
            .unwrap_or(false)
    }

    pub fn resolve_block_id(&self, query: &str) -> Option<String> {
        let q = query.trim();
        let stripped = q.strip_prefix("kore-").unwrap_or(q);
        let map = self.blocks.lock().unwrap();
        if map.contains_key(q) {
            return Some(q.to_string());
        }
        map.values()
            .find(|b| {
                let b_stripped = b.info.name.strip_prefix("kore-").unwrap_or(&b.info.name);
                b.info.name == q
                    || b_stripped == stripped
                    || b.info.session_id == q
                    || b.info.id.ends_with(q)
            })
            .map(|b| b.info.id.clone())
    }

    /// Viewport-first attach: returns ONLY visible viewport (~3-6 KiB) or exact `since_seq` delta!
    pub fn attach(&self, block_id: &str, since_seq: u64) -> Result<BlockAttach> {
        let map = self.blocks.lock().unwrap();
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let rx = blk.tx.subscribe();
        if since_seq > 0 {
            if let Some(delta) = blk.ring.slice_since(since_seq) {
                return Ok(BlockAttach {
                    block: blk.info.clone(),
                    viewport: None,
                    resume_delta: Some((blk.info.seq, delta)),
                    rx,
                });
            }
        }
        let vp = blk.vt.viewport_snapshot(blk.info.seq, false);
        Ok(BlockAttach {
            block: blk.info.clone(),
            viewport: Some(vp),
            resume_delta: None,
            rx,
        })
    }

    pub fn scrollback_slice(
        &self,
        block_id: &str,
        before_line: Option<usize>,
        count: usize,
    ) -> Result<(usize, usize, Vec<String>)> {
        let map = self.blocks.lock().unwrap();
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        Ok(blk.vt.scrollback_slice(before_line, count))
    }

    pub fn capture(&self, block_id: &str, lines: usize, ansi: bool, screen_only: bool) -> Result<String> {
        let map = self.blocks.lock().unwrap();
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        Ok(if ansi {
            blk.vt.ansi_text_tail(lines, screen_only)
        } else {
            blk.vt.plain_text_tail(lines, screen_only)
        })
    }

    pub fn write_input(&self, block_id: &str, data: Bytes) -> Result<()> {
        let map = self.blocks.lock().unwrap();
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let Some(tx) = &blk.cmd_tx else {
            bail!("block {block_id} is dormant/exited; wake it first");
        };
        tx.send(ShimCmd::Input(data))
            .map_err(|_| anyhow!("shim input channel closed"))
    }

    /// Authoritative REX resize lease (`take` | `request` | `disown`).
    pub fn own_block(
        &self,
        block_id: &str,
        client_id: &str,
        action: ResizeLeaseAction,
        size: Option<PaneSize>,
    ) -> Result<PaneSize> {
        let mut map = self.blocks.lock().unwrap();
        let blk = map
            .get_mut(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let now = Instant::now();
        if let Some(l) = &blk.lease {
            if l.expires_at <= now {
                blk.lease = None;
            }
        }
        match action {
            ResizeLeaseAction::Disown => {
                if blk.lease.as_ref().map(|l| l.owner.as_str()) == Some(client_id) {
                    blk.lease = None;
                }
                return Ok(blk.info.size);
            }
            ResizeLeaseAction::Request => {
                if let Some(l) = &blk.lease {
                    if l.owner != client_id {
                        return Ok(blk.info.size);
                    }
                }
            }
            ResizeLeaseAction::Take => {}
        }
        blk.lease = Some(ResizeLease {
            owner: client_id.to_string(),
            expires_at: now + RESIZE_LEASE_TTL,
        });
        if let Some(sz) = size {
            let clamped = PaneSize::clamped(sz.cols, sz.rows, sz.pixel_w, sz.pixel_h);
            if clamped != blk.info.size {
                blk.info.size = clamped;
                blk.vt.resize(clamped);
                if let Some(tx) = &blk.cmd_tx {
                    let _ = tx.send(ShimCmd::Resize(clamped));
                }
                let _ = blk.tx.send(BlockEvent::Resized { size: clamped });
            }
        }
        Ok(blk.info.size)
    }

    pub async fn wake_block(self: &Arc<Self>, block_id: &str) -> Result<BlockInfo> {
        let (name, session_id, cwd, command, size, sock_path, prev_seq, created_at) = {
            let map = self.blocks.lock().unwrap();
            let blk = map
                .get(block_id)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            if blk.info.status == BlockStatus::Running {
                return Ok(blk.info.clone());
            }
            (
                blk.info.name.clone(),
                blk.info.session_id.clone(),
                blk.info.cwd.clone(),
                blk.command.clone(),
                blk.info.size,
                blk.sock_path.clone(),
                blk.info.seq,
                blk.info.created_at,
            )
        };
        let meta = ShimStoredMeta {
            id: block_id.to_string(),
            name: name.clone(),
            session_id: session_id.clone(),
            cwd: cwd.clone(),
            command: command.clone(),
            provider: "shell".into(),
            created_at,
        };
        let env_vars = vec![
            ("KORE_BLOCK".into(), block_id.to_string()),
            ("KORE_SESSION".into(), session_id),
            ("TERM".into(), "xterm-256color".into()),
            ("COLORTERM".into(), "truecolor".into()),
        ];
        spawn_shim(
            &self.shim_bin,
            &sock_path,
            &cwd,
            size,
            DEFAULT_RING_BYTES,
            &meta,
            &command,
            &env_vars,
        )
        .await?;
        let (bin, _) = probe_shim_meta(&sock_path).await?;
        let cmd_tx = self.spawn_shim_pump(block_id.to_string(), sock_path, 0);
        let mut map = self.blocks.lock().unwrap();
        let blk = map
            .get_mut(block_id)
            .ok_or_else(|| anyhow!("block vanished during wake: {block_id}"))?;
        blk.cmd_tx = Some(cmd_tx);
        blk.info.status = BlockStatus::Running;
        blk.info.pid = if bin.child_pid > 0 { Some(bin.child_pid) } else { None };
        blk.info.exit_code = None;
        blk.info.seq = prev_seq;
        blk.info.updated_at = unix_now();
        let info = blk.info.clone();
        let _ = blk.tx.send(BlockEvent::Woken { block: Box::new(info.clone()) });
        Ok(info)
    }

    pub fn kill_block(&self, block_id: &str) -> Result<()> {
        let mut map = self.blocks.lock().unwrap();
        let blk = map
            .remove(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        if let Some(tx) = &blk.cmd_tx {
            let _ = tx.send(ShimCmd::KillAndExit(350));
        }
        self.store.remove(block_id);
        Ok(())
    }

    /// Persist CRC32 checkpoints for all blocks (called periodically and before graceful shutdown/reload).
    pub fn flush_checkpoints(&self) {
        let map = self.blocks.lock().unwrap();
        for blk in map.values() {
            let meta = StoredBlockMeta {
                id: blk.info.id.clone(),
                name: blk.info.name.clone(),
                session_id: blk.info.session_id.clone(),
                cwd: blk.info.cwd.clone(),
                command: blk.command.clone(),
                provider: blk
                    .info
                    .agent
                    .as_ref()
                    .map(|a| a.provider.clone())
                    .unwrap_or_else(|| "shell".into()),
                size: blk.info.size,
                checkpoint_seq: blk.info.seq,
                created_at: blk.info.created_at,
                updated_at: blk.info.updated_at,
            };
            let snap = blk.vt.viewport_snapshot(blk.info.seq, true);
            if let Err(e) = self.store.save(&meta, &snap) {
                warn!(block_id = %blk.info.id, error = %e, "checkpoint save failed");
            }
        }
    }
}
