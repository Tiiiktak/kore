//! Authoritative PTY block manager backed by immortal C99 `kore-pty-shim` processes,
//! native `kore-vt` engines, 4 MiB byte rings, and CRC32 `VtStore` checkpoints.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use kore_proto::model::{BlockInfo, BlockStatus, PaneSize};
use kore_proto::terminal_event::ProgramStatusState;
use kore_proto::wire::ResizeLeaseAction;
use kore_proto::APP_VERSION;
use kore_vt::create_engine;
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::binder::probe_live_process;
use crate::osc7577::{Osc7577Scanner, ProgramResumeRecord};
use crate::ring::ByteRing;
use crate::shim::{
    encode_resize, ensure_shim_binary, probe_shim_meta, spawn_shim, write_frame, ShimStoredMeta,
    C2S_KILL_AND_EXIT, C2S_RESIZE,
};
use crate::store::VtStore;
pub use crate::types::{BlockAttach, BlockEvent, CreateBlockOpts, GlobalBlockEvent};
use crate::types::{
    apply_shim_canonical_echo, bound_meta_command, default_shell_cmd, resolve_cwd, sock_path_for,
    unix_now, ManagedBlock, ResizeLease, ServerEnv, ShimCtrl, ShimInput, DEFAULT_RING_BYTES,
    DEFAULT_SCROLLBACK_LINES, RESIZE_LEASE_TTL, SHIM_INPUT_QUEUE_CAP,
};

/// Typed error returned when resolving a user-supplied block target.
#[derive(Debug, Clone)]
pub enum ResolveBlockError {
    NotFound(String),
    Ambiguous {
        query: String,
        candidates: Vec<BlockInfo>,
    },
}

impl std::fmt::Display for ResolveBlockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(q) => write!(f, "block target \"{q}\" not found"),
            Self::Ambiguous { query, candidates } => {
                write!(f, "block target \"{query}\" is ambiguous; matches:")?;
                for c in candidates {
                    let label = c.name.strip_prefix("kore-").unwrap_or(&c.name);
                    let hex: String = c.id.chars().filter(|ch| ch.is_ascii_hexdigit()).collect();
                    let short = if hex.len() > 6 {
                        &hex[hex.len() - 6..]
                    } else {
                        hex.as_str()
                    };
                    write!(f, "\n  {label}  …{short}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ResolveBlockError {}

/// Handle representing an input write that has ALREADY been enqueued into the
/// block's shim writer channel. Awaiting `wait()` completes once the shim socket
/// accepts every chunk (or errors if the shim closes first).
pub struct PendingShimWrite {
    done_rx: Option<oneshot::Receiver<()>>,
}

impl PendingShimWrite {
    pub async fn wait(self) -> Result<()> {
        let Some(rx) = self.done_rx else {
            return Ok(());
        };
        rx.await
            .map_err(|_| anyhow!("shim closed before accepting input"))
    }
}

pub struct PtyManager {
    pub(crate) host_id: String,
    pub(crate) runtime_dir: PathBuf,
    pub(crate) shim_bin: PathBuf,
    pub(crate) store: VtStore,
    pub(crate) server_env: Mutex<ServerEnv>,
    pub(crate) blocks: Arc<Mutex<HashMap<String, ManagedBlock>>>,
    pub(crate) global_tx: broadcast::Sender<GlobalBlockEvent>,
}

/// Validate a user-supplied environment variable key/value pair before passing
/// it to a PTY child. Enforces POSIX identifier syntax `[A-Za-z_][A-Za-z0-9_]*`,
/// rejects `=` and NUL bytes, and blocks Kore-managed reserved variables.
pub fn validate_user_env_pair(key: &str, value: &str) -> Result<(), String> {
    if key.is_empty() || key.contains('=') || key.contains('\0') {
        return Err(format!("invalid env key {key:?}: must match [A-Za-z_][A-Za-z0-9_]*"));
    }
    let mut chars = key.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first_ok || !rest_ok {
        return Err(format!("invalid env key {key:?}: must match [A-Za-z_][A-Za-z0-9_]*"));
    }
    if value.contains('\0') {
        return Err(format!("invalid env value for {key:?}: NUL byte not allowed"));
    }
    let upper = key.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "KORE_BLOCK"
            | "KORE_SESSION"
            | "KORE_SERVER"
            | "KORE_HOST"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
    ) || upper.starts_with("OSC7577_")
        || upper.starts_with("TERM_PROGRAM")
    {
        return Err(format!("env key {key:?} is reserved by Kore"));
    }
    Ok(())
}

pub fn validate_user_env_pairs(pairs: &[(String, String)]) -> Result<(), String> {
    for (k, v) in pairs {
        validate_user_env_pair(k, v)?;
    }
    Ok(())
}

impl PtyManager {
    /// Construct a manager around an existing shim binary without probing or
    /// compiling one. Intended for daemon unit tests that do not spawn PTYs.
    pub fn with_shim_binary_for_test(
        host_id: String,
        runtime_dir: PathBuf,
        shim_bin: PathBuf,
    ) -> Result<Self> {
        let store = VtStore::open(&runtime_dir)?;
        let (global_tx, _) = broadcast::channel(256);
        Ok(Self {
            host_id: host_id.clone(),
            runtime_dir,
            shim_bin,
            store,
            server_env: Mutex::new(ServerEnv {
                server_url: String::new(),
                host_id,
            }),
            blocks: Arc::new(Mutex::new(HashMap::new())),
            global_tx,
        })
    }

    /// Boot `PtyManager`: validates private dirs, compiles C99 shim, re-attaches
    /// any live shims from `<runtime_dir>/s/`, and hydrates any unattached
    /// `VtStore` checkpoints as dormant blocks!
    pub async fn boot(host_id: String, runtime_dir: PathBuf) -> Result<Arc<Self>> {
        kore_proto::fs_sec::ensure_private_dir(&runtime_dir)?;
        kore_proto::fs_sec::ensure_private_dir(&runtime_dir.join("s"))?;
        let shim_bin = ensure_shim_binary(&runtime_dir)?;
        let store = VtStore::open(&runtime_dir)?;
        let server_env = ServerEnv {
            server_url: std::env::var("KORE_SERVER").unwrap_or_default(),
            host_id: host_id.clone(),
        };
        let (global_tx, _) = broadcast::channel(256);
        let mgr = Arc::new(Self {
            host_id,
            runtime_dir,
            shim_bin,
            store,
            server_env: Mutex::new(server_env),
            blocks: Arc::new(Mutex::new(HashMap::new())),
            global_tx,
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

    /// Configure `KORE_SERVER` and `KORE_HOST` injected into every spawned or woken PTY shell.
    pub fn set_server_env(&self, server_url: String, host_id: String) {
        let mut env = self.server_env.lock().unwrap_or_else(|e| e.into_inner());
        env.server_url = server_url;
        if !host_id.is_empty() {
            env.host_id = host_id;
        }
    }

    pub(crate) fn build_block_env(
        &self,
        block_id: &str,
        name: &str,
        resume_token: &str,
        extra: Vec<(String, String)>,
    ) -> Vec<(String, String)> {
        let (server_url, host_id) = {
            let env = self.server_env.lock().unwrap_or_else(|e| e.into_inner());
            (env.server_url.clone(), env.host_id.clone())
        };
        let mut out = Vec::with_capacity(extra.len() + 10);
        out.push(("TERM".into(), "xterm-256color".into()));
        out.push(("COLORTERM".into(), "truecolor".into()));
        out.push(("TERM_PROGRAM".into(), "kore".into()));
        out.push(("TERM_PROGRAM_VERSION".into(), APP_VERSION.into()));
        if !host_id.is_empty() {
            out.push(("KORE_HOST".into(), host_id));
        }
        if !server_url.is_empty() {
            out.push(("KORE_SERVER".into(), server_url));
        }
        for (k, v) in extra {
            if validate_user_env_pair(&k, &v).is_ok() {
                out.push((k, v));
            }
        }
        // Kore-managed terminal identity and OSC 7577 MAC token are placed last so
        // user `--env` pairs cannot spoof block identity or resume verification.
        out.push(("KORE_BLOCK".into(), block_id.to_string()));
        out.push(("KORE_SESSION".into(), name.to_string()));
        if !resume_token.is_empty() {
            out.push(("OSC7577_TOKEN".into(), resume_token.to_string()));
        }
        out
    }

    pub fn subscribe_global_events(&self) -> broadcast::Receiver<GlobalBlockEvent> {
        self.global_tx.subscribe()
    }

    pub fn program_status(&self, block_id: &str) -> Option<ProgramStatusState> {
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        map.get(block_id).map(|b| b.program_status.clone())
    }

    pub fn program_resume_records(&self, block_id: &str) -> Option<Vec<ProgramResumeRecord>> {
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        map.get(block_id).map(|b| b.osc7577.records().to_vec())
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
            command: bound_meta_command(&command),
            provider: "shell".into(),
            created_at: now,
        };
        let resume_token = Uuid::new_v4().simple().to_string();
        let env_vars = self.build_block_env(&id, &name, &resume_token, opts.env);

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
        let (input_tx, input_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<ShimCtrl>();
        let input_writing = Arc::new(AtomicBool::new(false));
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
            input_tx: Some(input_tx),
            ctrl_tx: Some(ctrl_tx),
            input_writing: Arc::clone(&input_writing),
            lease: None,
            fg_pgid: bin.fg_pgid,
            shim_mode_bits: bin.mode_bits,
            waking: false,
            last_output_at: None,
            resume_token: resume_token.clone(),
            program_status: ProgramStatusState::default(),
            osc7577: Osc7577Scanner::new(resume_token),
        };
        let initial_cp = if !opts.ephemeral {
            Some(Self::build_checkpoint(&blk))
        } else {
            None
        };
        self.blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), blk);
        if let Some((cp_meta, cp_snap)) = initial_cp {
            self.save_checkpoint_pair(&cp_meta, &cp_snap);
        }
        self.spawn_shim_pump(id, sock_path, 0, input_rx, ctrl_rx, input_writing);
        Ok(info)
    }

    /// Snapshot live blocks without holding `self.blocks` lock across `/proc` or `.jsonl` I/O!
    pub fn list_blocks(&self) -> Vec<BlockInfo> {
        struct ProbeTarget {
            id: String,
            pid: u32,
            fg_pgid: u32,
            is_busy: bool,
            cached: Option<(String, String)>,
        }

        let now_inst = Instant::now();
        let probe_targets: Vec<ProbeTarget> = {
            let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            map.values()
                .filter_map(|blk| {
                    if blk.info.status != BlockStatus::Running {
                        return None;
                    }
                    let pid = blk.info.pid?;
                    let is_busy = blk
                        .last_output_at
                        .map(|t| now_inst.duration_since(t) < Duration::from_secs(4))
                        .unwrap_or(false);
                    let cached = blk.info.agent.as_ref().and_then(|a| {
                        if !a.transcript_path.is_empty() && !a.first_prompt.is_empty() {
                            Some((a.transcript_path.clone(), a.first_prompt.clone()))
                        } else {
                            None
                        }
                    });
                    Some(ProbeTarget {
                        id: blk.info.id.clone(),
                        pid,
                        fg_pgid: blk.fg_pgid,
                        is_busy,
                        cached,
                    })
                })
                .collect()
        };

        // Run all /proc + transcript probes OUTSIDE the mutex!
        let probes: Vec<_> = probe_targets
            .into_iter()
            .map(|t| {
                let c_ref = t.cached.as_ref().map(|(p, fp)| (p.as_str(), fp.as_str()));
                let res = probe_live_process(t.pid, t.fg_pgid, t.is_busy, c_ref);
                (t.id, res)
            })
            .collect();

        let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        for (id, probe) in probes {
            if let Some(blk) = map.get_mut(&id) {
                if let Some(c) = probe.cwd {
                    blk.info.cwd = c;
                }
                if probe.fg_pgid > 1 {
                    blk.fg_pgid = probe.fg_pgid;
                }
                blk.info.fg_process = probe.fg_process;
                blk.info.fg_pid = probe.fg_pid;
                blk.info.agent = probe.agent;
            }
        }
        let mut out: Vec<BlockInfo> = map.values().map(|b| b.info.clone()).collect();
        out.sort_by_key(|b| b.created_at);
        out
    }

    pub fn get_block(&self, block_id: &str) -> Option<BlockInfo> {
        let resolved = self.resolve_block_id(block_id)?;
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&resolved).map(|b| b.info.clone())
    }

    /// Update a block's ephemeral flag and synchronize its persisted `VtStore` checkpoint.
    pub fn set_ephemeral(&self, block_id: &str, ephemeral: bool) -> Result<BlockInfo> {
        let resolved = self
            .resolve_block_id(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let (info, checkpoint) = {
            let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            let blk = map
                .get_mut(&resolved)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            blk.info.ephemeral = ephemeral;
            blk.info.updated_at = unix_now();
            let cp = if !ephemeral && blk.info.status != BlockStatus::Exited {
                Some(Self::build_checkpoint(blk))
            } else {
                None
            };
            (blk.info.clone(), cp)
        };
        if ephemeral {
            self.store.remove(&info.id);
        } else if let Some((meta, snap)) = checkpoint {
            self.save_checkpoint_pair(&meta, &snap);
        }
        Ok(info)
    }

    pub fn promote_block(&self, block_id: &str) -> Result<BlockInfo> {
        self.set_ephemeral(block_id, false)
    }

    pub fn set_block_title(&self, block_id: &str, title: String, source: String) -> Result<BlockInfo> {
        let resolved = self
            .resolve_block_id(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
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
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        map.get(block_id)
            .and_then(|b| b.last_output_at)
            .map(|t| Instant::now().duration_since(t) < Duration::from_secs(4))
            .unwrap_or(false)
    }

    pub fn resolve_block_id_checked(&self, query: &str) -> std::result::Result<String, ResolveBlockError> {
        let q = query.trim();
        if q.is_empty() {
            return Err(ResolveBlockError::NotFound(query.to_string()));
        }
        let q_lower = q.to_ascii_lowercase();
        let stripped = q.strip_prefix("kore-").unwrap_or(q);
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(q) {
            return Ok(q.to_string());
        }
        // Exact ID match (case-insensitive for hex IDs)
        let exact_id: Vec<&ManagedBlock> = map
            .values()
            .filter(|b| b.info.id.eq_ignore_ascii_case(q))
            .collect();
        if exact_id.len() == 1 {
            return Ok(exact_id[0].info.id.clone());
        }
        // Name / stripped-label / session_id match (must be unique!)
        let mut by_name: Vec<BlockInfo> = map
            .values()
            .filter(|b| {
                let b_stripped = b.info.name.strip_prefix("kore-").unwrap_or(&b.info.name);
                b.info.name == q || b_stripped == stripped || b.info.session_id == q
            })
            .map(|b| b.info.clone())
            .collect();
        by_name.sort_by(|a, b| a.id.cmp(&b.id));
        match by_name.len() {
            1 => return Ok(by_name[0].id.clone()),
            n if n > 1 => {
                return Err(ResolveBlockError::Ambiguous {
                    query: q.to_string(),
                    candidates: by_name,
                });
            }
            _ => {}
        }
        // Case-insensitive ID suffix match (must be unique!)
        let mut by_suffix: Vec<BlockInfo> = map
            .values()
            .filter(|b| b.info.id.to_ascii_lowercase().ends_with(&q_lower))
            .map(|b| b.info.clone())
            .collect();
        by_suffix.sort_by(|a, b| a.id.cmp(&b.id));
        match by_suffix.len() {
            1 => Ok(by_suffix[0].id.clone()),
            n if n > 1 => Err(ResolveBlockError::Ambiguous {
                query: q.to_string(),
                candidates: by_suffix,
            }),
            _ => Err(ResolveBlockError::NotFound(q.to_string())),
        }
    }

    pub fn resolve_block_id(&self, query: &str) -> Option<String> {
        self.resolve_block_id_checked(query).ok()
    }

    /// Viewport-first attach: returns ONLY visible viewport (~2.6 KiB) or exact `since_seq` delta!
    pub fn attach(&self, block_id: &str, since_seq: u64) -> Result<BlockAttach> {
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let rx = blk.tx.subscribe();
        let head = blk.ring.head_seq();
        let resume = attach_resume_plan(&blk.ring, since_seq);
        if let Some((delta_head, delta)) = resume.delta {
            return Ok(BlockAttach {
                block: blk.info.clone(),
                viewport: None,
                resume_delta: Some((delta_head, delta)),
                had_gap: false,
                rx,
            });
        }
        let mut vp = blk.vt.viewport_snapshot(head, false);
        apply_shim_canonical_echo(&mut vp, blk.shim_mode_bits);
        Ok(BlockAttach {
            block: blk.info.clone(),
            viewport: Some(vp),
            resume_delta: None,
            had_gap: resume.had_gap,
            rx,
        })
    }

    pub fn scrollback_slice(
        &self,
        block_id: &str,
        before_line: Option<usize>,
        count: usize,
        req_epoch: Option<u64>,
    ) -> Result<kore_proto::wire::ScrollbackChunk> {
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        Ok(blk.vt.scrollback_slice(before_line, count, req_epoch))
    }

    pub fn capture(&self, block_id: &str, lines: usize, ansi: bool, screen_only: bool) -> Result<String> {
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        Ok(if ansi {
            blk.vt.ansi_text_tail(lines, screen_only)
        } else {
            blk.vt.plain_text_tail(lines, screen_only)
        })
    }

    /// Enqueue PTY input synchronously (non-blocking) without waiting for shim write
    /// completion. Returns an error if the bounded input queue is full so callers never
    /// experience silent drops.
    pub fn write_input(&self, block_id: &str, data: Bytes) -> Result<()> {
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        let blk = map
            .get(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let Some(tx) = &blk.input_tx else {
            bail!("block {block_id} is dormant/exited; wake it first");
        };
        tx.try_send(ShimInput { data, done: None }).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => anyhow!("shim input queue full"),
            mpsc::error::TrySendError::Closed(_) => anyhow!("shim input channel closed"),
        })
    }

    /// Cancel-safely acquire a slot in the bounded shim input channel and enqueue `data`.
    /// If the future is dropped before returning `Ok`, zero bytes were enqueued so the
    /// caller may safely roll back any dedup reservation. Once `Ok(pending)` is returned,
    /// the bytes are owned by the shim writer; call `pending.wait().await` to observe
    /// shim acceptance.
    pub async fn enqueue_input(&self, block_id: &str, data: Bytes) -> Result<PendingShimWrite> {
        if data.is_empty() {
            return Ok(PendingShimWrite { done_rx: None });
        }
        let tx = {
            let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            let blk = map
                .get(block_id)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            blk.input_tx
                .clone()
                .ok_or_else(|| anyhow!("block {block_id} is dormant/exited; wake it first"))?
        };
        let permit = tx
            .reserve_owned()
            .await
            .map_err(|_| anyhow!("shim input channel closed"))?;
        let (done_tx, done_rx) = oneshot::channel();
        permit.send(ShimInput {
            data,
            done: Some(done_tx),
        });
        Ok(PendingShimWrite {
            done_rx: Some(done_rx),
        })
    }

    /// Write PTY input with true end-to-end backpressure, returning `Ok(())` only after
    /// the shim writer has handed every chunk to the shim Unix socket (which applies
    /// EPOLLIN backpressure when `pty_out` reaches high-water and never discards input).
    pub async fn write_input_acked(&self, block_id: &str, data: Bytes) -> Result<()> {
        self.enqueue_input(block_id, data).await?.wait().await
    }

    /// Authoritative REX resize lease (`take` | `request` | `disown`).
    pub fn own_block(
        &self,
        block_id: &str,
        client_id: &str,
        action: ResizeLeaseAction,
        size: Option<PaneSize>,
    ) -> Result<PaneSize> {
        let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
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
            let geom_changed = clamped.cols != blk.info.size.cols || clamped.rows != blk.info.size.rows;
            if geom_changed {
                blk.info.size = clamped;
                blk.vt.resize(clamped);
                if let Some(tx) = &blk.ctrl_tx {
                    let _ = tx.send(ShimCtrl::Resize(clamped));
                }
                // If input is currently backpressured on the attached socket, also deliver
                // C2S_RESIZE out-of-band so PTY TIOCSWINSZ stays in sync with daemon VT.
                let input_busy = blk.input_writing.load(Ordering::Relaxed)
                    || blk
                        .input_tx
                        .as_ref()
                        .is_some_and(|tx| tx.capacity() < SHIM_INPUT_QUEUE_CAP);
                if input_busy && tokio::runtime::Handle::try_current().is_ok() {
                    let sock_path = blk.sock_path.clone();
                    tokio::spawn(async move {
                        if let Ok(mut stream) = tokio::net::UnixStream::connect(&sock_path).await {
                            let _ = write_frame(&mut stream, C2S_RESIZE, &encode_resize(clamped)).await;
                        }
                    });
                }
                let _ = blk.tx.send(BlockEvent::Resized { size: clamped });
            } else {
                blk.info.size.pixel_w = clamped.pixel_w;
                blk.info.size.pixel_h = clamped.pixel_h;
            }
        }
        Ok(blk.info.size)
    }

    pub fn kill_block(&self, block_id: &str) -> Result<()> {
        let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        let blk = map
            .remove(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        if let Some(tx) = &blk.ctrl_tx {
            let _ = tx.send(ShimCtrl::KillAndExit(350));
        }
        // Out-of-band kill over a fresh non-attached UDS connection so killing a block
        // whose attached connection is EPOLLIN-paused (wedged PTY reader) still succeeds.
        let sock_path = blk.sock_path.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                if let Ok(mut stream) = tokio::net::UnixStream::connect(&sock_path).await {
                    let _ = write_frame(&mut stream, C2S_KILL_AND_EXIT, &350u32.to_le_bytes()).await;
                }
            });
        }
        self.store.remove(block_id);
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct AttachResumePlan {
    /// `Some((head, delta))` when the exact byte delta `(since_seq..head]` is retained.
    delta: Option<(u64, Bytes)>,
    /// True when a nonzero cursor could not be resumed exactly and the client
    /// must discard stale terminal state before applying the replacement snapshot.
    had_gap: bool,
}

fn attach_resume_plan(ring: &ByteRing, since_seq: u64) -> AttachResumePlan {
    if since_seq == 0 {
        return AttachResumePlan { delta: None, had_gap: false };
    }
    if let Some(bytes) = ring.slice_since(since_seq) {
        return AttachResumePlan {
            delta: Some((ring.head_seq(), bytes)),
            had_gap: false,
        };
    }
    // The cursor was evicted from the byte ring or is ahead of the daemon's
    // durable stream (e.g. stale state after a shim/daemon restart). Both
    // require a full viewport snapshot and a gap signal so clients discard
    // stale terminal state instead of resuming from an unsafe cursor.
    AttachResumePlan { delta: None, had_gap: true }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_resume_plan_covers_first_attach_delta_eviction_and_ahead_cursor() {
        let mut ring = ByteRing::new(64 * 1024);

        // First attach has no cursor and no gap.
        assert_eq!(
            attach_resume_plan(&ring, 0),
            AttachResumePlan { delta: None, had_gap: false }
        );

        ring.push(b"hello");
        ring.push(b" world");
        assert_eq!(ring.head_seq(), 11);

        // A retained cursor resumes from the exact delta without a gap.
        assert_eq!(
            attach_resume_plan(&ring, 5),
            AttachResumePlan {
                delta: Some((11, Bytes::from_static(b" world"))),
                had_gap: false,
            }
        );
        // Resuming from the current head is still an exact empty delta.
        assert_eq!(
            attach_resume_plan(&ring, 11),
            AttachResumePlan {
                delta: Some((11, Bytes::new())),
                had_gap: false,
            }
        );

        // A cursor ahead of the daemon's durable stream must force a snapshot
        // and signal a gap so clients discard their stale state.
        assert_eq!(
            attach_resume_plan(&ring, 12),
            AttachResumePlan { delta: None, had_gap: true }
        );

        // A cursor evicted from the bounded ring also forces a gap snapshot.
        let big = vec![b'A'; 70_000];
        let head = ring.push(&big);
        assert!(head > 70_000);
        assert_eq!(
            attach_resume_plan(&ring, 1),
            AttachResumePlan { delta: None, had_gap: true }
        );
    }
}
