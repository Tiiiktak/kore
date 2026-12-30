//! Authoritative PTY block manager backed by immortal C99 `kore-pty-shim` processes,
//! native `kore-vt` engines, 4 MiB byte rings, and CRC32 `VtStore` checkpoints.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use kore_proto::model::{BlockInfo, BlockStatus, PaneSize};
use kore_proto::object_model::{parse_full_id, BlockId, IdKind, LocalPty, NodeId};
use kore_proto::terminal_event::ProgramStatusState;
use kore_proto::wire::ResizeLeaseAction;
use kore_vt::create_engine;
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::agent_inject::{
    augment_agent_launch_command, auto_inject_enabled, auto_prepare_agent_on_launch,
    build_injected_env, EnvInjectionContext,
};
pub use crate::agent_inject::{validate_user_env_pair, validate_user_env_pairs};
use crate::binder::probe_live_process;
use crate::osc7577::{Osc7577Scanner, ProgramResumeRecord};
use crate::ring::ByteRing;
use crate::shim::{
    encode_resize, ensure_shim_binary, hangup_shim_socket, probe_shim_meta, spawn_shim,
    update_shim_meta, write_frame, ShimStoredMeta, C2S_KILL_AND_EXIT, C2S_RESIZE,
};
use crate::store::VtStore;
pub use crate::types::{
    BlockAttach, BlockEvent, ClipboardEntry, CommandHistoryEntry, CommandHistorySnapshot,
    CommandRecord, CreateBlockOpts, GlobalBlockEvent, SemanticEvent,
};
use crate::types::{
    apply_shim_canonical_echo, bound_meta_command, bound_meta_cwd, bound_meta_name,
    default_shell_cmd, resolve_cwd, sock_path_for, unix_now, BellScanner, BlockSlot, ClipboardRing,
    ManagedBlock, Osc133CommandTracker, Osc52Scanner, ResizeLease, ServerEnv, ShimCtrl, ShimInput,
    DEFAULT_RING_BYTES, DEFAULT_SCROLLBACK_LINES, RESIZE_LEASE_TTL, SHIM_INPUT_QUEUE_CAP,
};

/// Capacity of the additive [`SemanticEvent`] broadcast channel.
pub(crate) const SEMANTIC_EVENT_CHANNEL_CAPACITY: usize = 256;

/// Process-wide PTY input bytes accepted by shim writers (reported by
/// [`PtyManager::pty_stats`]; a daemon process owns a single `PtyManager`).
static TOTAL_BYTES_IN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_pty_bytes_in(n: u64) {
    if n > 0 {
        TOTAL_BYTES_IN.fetch_add(n, Ordering::Relaxed);
    }
}

/// Send a geometry change to a block's shim. While input is backpressured on
/// the attached socket, also deliver `C2S_RESIZE` out-of-band so the PTY's
/// TIOCSWINSZ stays in step with the daemon VT (PR #12).
fn send_shim_resize(blk: &ManagedBlock, clamped: PaneSize) {
    if let Some(tx) = &blk.ctrl_tx {
        let _ = tx.send(ShimCtrl::Resize(clamped));
    }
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
}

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
                write!(f, "block target \"{query}\" is ambiguous")?;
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
    /// Block registry: ID -> isolated per-block state slot.
    ///
    /// This mutex guards ONLY the map of `Arc<BlockSlot>`; it is never held
    /// across VT work, checkpoint builds, or blocking I/O. Callers clone the
    /// `Arc` out via [`PtyManager::block_slot`] / [`PtyManager::block_slots`],
    /// drop the registry guard, and then lock just the target block.
    pub(crate) blocks: Mutex<HashMap<String, Arc<BlockSlot>>>,
    pub(crate) global_tx: broadcast::Sender<GlobalBlockEvent>,
    /// Additive semantic transition feed for server-side waits (`block.wait`).
    pub(crate) semantic_tx: broadcast::Sender<SemanticEvent>,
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
        let (semantic_tx, _) = broadcast::channel(SEMANTIC_EVENT_CHANNEL_CAPACITY);
        Ok(Self {
            host_id: host_id.clone(),
            runtime_dir,
            shim_bin,
            store,
            server_env: Mutex::new(ServerEnv {
                server_url: String::new(),
                host_id,
                node_label: String::new(),
                node_ip: String::new(),
            }),
            blocks: Mutex::new(HashMap::new()),
            global_tx,
            semantic_tx,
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
            node_label: String::new(),
            node_ip: String::new(),
        };
        let (global_tx, _) = broadcast::channel(256);
        let (semantic_tx, _) = broadcast::channel(SEMANTIC_EVENT_CHANNEL_CAPACITY);
        let mgr = Arc::new(Self {
            host_id,
            runtime_dir,
            shim_bin,
            store,
            server_env: Mutex::new(server_env),
            blocks: Mutex::new(HashMap::new()),
            global_tx,
            semantic_tx,
        });
        mgr.recover_on_startup().await?;
        Ok(mgr)
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    /// Clone the `Arc` for one block out of the registry. The registry guard is
    /// dropped before returning, so callers can lock that block's state (VT
    /// feed, capture, checkpoint build, blocking I/O) without blocking lookups
    /// or any operation on another block.
    ///
    /// Lock ordering rule: a block slot lock is never held while acquiring the
    /// registry lock or another block's slot lock.
    pub(crate) fn block_slot(&self, block_id: &str) -> Option<Arc<BlockSlot>> {
        self.blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(block_id)
            .map(Arc::clone)
    }

    /// Snapshot every `(id, slot)` pair; the registry guard is dropped before
    /// any block state lock is taken.
    pub(crate) fn block_slots(&self) -> Vec<(String, Arc<BlockSlot>)> {
        let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .map(|(id, slot)| (id.clone(), Arc::clone(slot)))
            .collect()
    }

    pub(crate) fn insert_block_slot(&self, block_id: String, slot: Arc<BlockSlot>) {
        self.blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(block_id, slot);
    }

    pub(crate) fn remove_block_slot(&self, block_id: &str) -> Option<Arc<BlockSlot>> {
        self.blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(block_id)
    }

    /// Configure `KORE_SERVER` and `KORE_HOST` injected into every spawned or woken PTY shell.
    pub fn set_server_env(&self, server_url: String, host_id: String) {
        let mut env = self.server_env.lock().unwrap_or_else(|e| e.into_inner());
        env.server_url = server_url;
        if !host_id.is_empty() {
            env.host_id = host_id;
        }
    }

    /// Configure non-secret `KORE_NODE_LABEL` and `KORE_NODE_IP` injected into spawned PTYs.
    pub fn set_server_node_info(&self, node_label: String, node_ip: String) {
        let mut env = self.server_env.lock().unwrap_or_else(|e| e.into_inner());
        env.node_label = node_label;
        env.node_ip = node_ip;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_block_env(
        &self,
        block_id: &str,
        session_id: &str,
        window_id: Option<&str>,
        home_node_id: Option<&str>,
        resume_token: &str,
        command: &[String],
        explicit_agent: Option<&str>,
        extra: Vec<(String, String)>,
    ) -> Vec<(String, String)> {
        let (server_url, host_id, node_label, node_ip) = {
            let env = self.server_env.lock().unwrap_or_else(|e| e.into_inner());
            (
                env.server_url.clone(),
                env.host_id.clone(),
                env.node_label.clone(),
                env.node_ip.clone(),
            )
        };
        build_injected_env(EnvInjectionContext {
            runtime_dir: &self.runtime_dir,
            server_url: &server_url,
            host_id: &host_id,
            node_label: (!node_label.is_empty()).then_some(node_label.as_str()),
            node_ip: (!node_ip.is_empty()).then_some(node_ip.as_str()),
            home_node_id,
            session_id,
            window_id,
            block_id,
            resume_token,
            command,
            explicit_agent,
            extra,
        })
    }

    pub fn subscribe_global_events(&self) -> broadcast::Receiver<GlobalBlockEvent> {
        self.global_tx.subscribe()
    }

    /// Subscribe to additive block semantic transitions (prompt ready, command
    /// started/finished, block exited) for server-side waits without polling.
    ///
    /// Lagged receivers get `RecvError::Lagged`; callers should re-read
    /// [`command_history`](Self::command_history) and reconcile.
    pub fn subscribe_semantic_events(&self) -> broadcast::Receiver<SemanticEvent> {
        self.semantic_tx.subscribe()
    }

    pub fn program_status(&self, block_id: &str) -> Option<ProgramStatusState> {
        let slot = self.block_slot(block_id)?;
        let blk = slot.lock();
        Some(blk.program_status.clone())
    }

    pub fn program_resume_records(&self, block_id: &str) -> Option<Vec<ProgramResumeRecord>> {
        let slot = self.block_slot(block_id)?;
        let blk = slot.lock();
        Some(blk.osc7577.records().to_vec())
    }

    /// Read an OSC 52 clipboard entry for `block_id` (`None` or `Some(0)` selects the newest copy).
    pub fn clipboard_read(
        &self,
        block_id: &str,
        id: Option<u64>,
    ) -> Result<Option<ClipboardEntry>> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut blk = slot.lock();
        Ok(blk.clipboard.get(id))
    }

    /// Query terminal input mode flags `(echo, canonical, signals)` derived from live shim termios bits.
    pub fn terminal_input_mode(&self, block_id: &str) -> Result<(bool, bool, bool)> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        // kore_pty_shim.c MODE_CANONICAL_ECHO = 0x20 (bit 5 = ICANON|ECHO).
        let cooked = (blk.shim_mode_bits & 0x20) != 0;
        let signals = cooked || (blk.vt.mode_bits() & kore_proto::model::mode_bits::ALT_SCREEN) == 0;
        Ok((cooked, cooked, signals))
    }

    /// Subscribe directly to a block's live `BlockEvent` stream (used by `/ws/data`).
    pub fn subscribe_block_events(&self, block_id: &str) -> Result<broadcast::Receiver<BlockEvent>> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        Ok(blk.tx.subscribe())
    }

    pub async fn create_block(self: &Arc<Self>, opts: CreateBlockOpts) -> Result<BlockInfo> {
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let id = match opts.block_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => {
                match parse_full_id(custom) {
                    Ok((IdKind::Block, _)) => {}
                    _ => bail!("bad_request: invalid block_id {custom:?}"),
                }
                if self.block_slot(custom).is_some() {
                    bail!("conflict: block_id already exists: {custom}");
                }
                custom.to_string()
            }
            None => format!("block:{short}"),
        };
        let name = opts
            .name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("kore-{short}"));
        let session_id = opts
            .session_id
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("session:{short}"));
        let home_node_id = opts
            .home_node_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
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
            name: bound_meta_name(&name),
            session_id: session_id.clone(),
            cwd: bound_meta_cwd(&cwd),
            command: bound_meta_command(&command),
            provider: "shell".into(),
            created_at: now,
            home_node_id: home_node_id.clone(),
            ephemeral: opts.ephemeral,
        };
        let window_id = opts
            .window_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let agent_profile = opts
            .agent_profile
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let resume_token = Uuid::new_v4().simple().to_string();
        let env_vars = self.build_block_env(
            &id,
            &session_id,
            window_id.as_deref(),
            home_node_id.as_deref(),
            &resume_token,
            &command,
            agent_profile.as_deref(),
            opts.env,
        );

        // Automatic idempotent agent readiness & context injection at pane launch
        // (runs inside `spawn_blocking` so GPFS/disk I/O never stalls the Tokio runtime;
        // respects `KORE_AUTO_INJECT`; never clobbers existing user configs).
        let home_dir_opt = env_vars
            .iter()
            .rev()
            .find(|(k, _)| k == "HOME")
            .map(|(_, v)| PathBuf::from(v))
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let claude_hook_active = if let Some(home_dir) = home_dir_opt {
            let cmd_bg = command.clone();
            let ag_bg = agent_profile.clone();
            tokio::task::spawn_blocking(move || {
                auto_prepare_agent_on_launch(&cmd_bg, ag_bg.as_deref(), &home_dir);
                let claude_prof =
                    crate::agent_inject::profile_by_kind(crate::agent_inject::AgentKind::Claude);
                claude_prof
                    .hook_path_with_opts(&home_dir, false, true)
                    .is_some_and(|hp| {
                        crate::agent_inject::inspect_hook_file(&hp, claude_prof)
                            == crate::agent_inject::FileInstallState::Current
                    })
            })
            .await
            .unwrap_or(false)
        } else {
            false
        };
        // Only fall back to `--append-system-prompt` argv injection for Claude when its
        // SessionStart hook is not active (prevents double prompt injection + cmdline leak).
        let launch_command = if auto_inject_enabled() && !claude_hook_active {
            if let Some((_, prompt)) = env_vars.iter().find(|(k, _)| k == "KORE_AGENT_PROMPT") {
                augment_agent_launch_command(&command, agent_profile.as_deref(), prompt)
            } else {
                command.clone()
            }
        } else {
            command.clone()
        };

        spawn_shim(
            &self.shim_bin,
            &sock_path,
            &cwd,
            size,
            DEFAULT_RING_BYTES,
            &meta,
            &launch_command,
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
            last_fg_owner_at: None,
            cached_fg_owner: None,
            resume_token: resume_token.clone(),
            home_node_id,
            window_id,
            agent_profile,
            program_status: ProgramStatusState::default(),
            osc7577: Osc7577Scanner::new(resume_token),
            bell_scanner: BellScanner::default(),
            osc52: Osc52Scanner::default(),
            clipboard: ClipboardRing::default(),
            command_history: Osc133CommandTracker::default(),
        };
        let initial_cp = if !opts.ephemeral {
            Some(Self::build_checkpoint(&blk))
        } else {
            None
        };
        self.insert_block_slot(id.clone(), BlockSlot::new(blk));
        if let Some((cp_meta, cp_snap)) = initial_cp {
            self.save_checkpoint_pair(&cp_meta, &cp_snap);
        }
        self.spawn_shim_pump(id, sock_path, 0, input_rx, ctrl_rx, input_writing);
        Ok(info)
    }

    /// Snapshot live blocks without holding the registry lock across per-block
    /// state locks, `/proc` probes, or `.jsonl` I/O: each block's state is
    /// locked alone and released before the next one.
    pub fn list_blocks(&self) -> Vec<BlockInfo> {
        struct ProbeTarget {
            id: String,
            pid: u32,
            fg_pgid: u32,
            is_busy: bool,
            cached: Option<(String, String)>,
        }

        let now_inst = Instant::now();
        let slots = self.block_slots();
        let mut probe_targets: Vec<ProbeTarget> = Vec::new();
        for (_, slot) in &slots {
            let blk = slot.lock();
            if blk.info.status != BlockStatus::Running {
                continue;
            }
            let Some(pid) = blk.info.pid else {
                continue;
            };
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
            probe_targets.push(ProbeTarget {
                id: blk.info.id.clone(),
                pid,
                fg_pgid: blk.fg_pgid,
                is_busy,
                cached,
            });
        }

        // Run all /proc + transcript probes OUTSIDE any block or registry lock!
        let probes: Vec<_> = probe_targets
            .into_iter()
            .map(|t| {
                let c_ref = t.cached.as_ref().map(|(p, fp)| (p.as_str(), fp.as_str()));
                let res = probe_live_process(t.pid, t.fg_pgid, t.is_busy, c_ref);
                (t.id, res)
            })
            .collect();

        let by_id: HashMap<&str, &Arc<BlockSlot>> =
            slots.iter().map(|(id, slot)| (id.as_str(), slot)).collect();
        for (id, probe) in &probes {
            let Some(slot) = by_id.get(id.as_str()) else {
                continue;
            };
            let mut blk = slot.lock();
            if let Some(c) = &probe.cwd {
                blk.info.cwd = c.clone();
            }
            if probe.fg_pgid > 1 {
                blk.fg_pgid = probe.fg_pgid;
            }
            blk.info.fg_process = probe.fg_process.clone();
            blk.info.fg_pid = probe.fg_pid.clone();
            blk.info.agent = probe.agent.clone();
        }
        let mut out: Vec<BlockInfo> = slots
            .iter()
            .map(|(_, slot)| slot.lock().info.clone())
            .collect();
        out.sort_by_key(|b| b.created_at);
        out
    }

    pub fn get_block(&self, block_id: &str) -> Option<BlockInfo> {
        let resolved = self.resolve_block_id(block_id)?;
        let slot = self.block_slot(&resolved)?;
        let info = slot.lock().info.clone();
        Some(info)
    }

    /// Update a block's ephemeral flag and synchronize its persisted `VtStore` checkpoint
    /// (and live shim metadata when running).
    pub fn set_ephemeral(&self, block_id: &str, ephemeral: bool) -> Result<BlockInfo> {
        let resolved = self
            .resolve_block_id(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let slot = self
            .block_slot(&resolved)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let (info, checkpoint, live_shim) = {
            let mut blk = slot.lock();
            blk.info.ephemeral = ephemeral;
            blk.info.updated_at = unix_now();
            let cp = if !ephemeral && blk.info.status != BlockStatus::Exited {
                Some(Self::build_checkpoint(&blk))
            } else {
                None
            };
            let live_shim = (blk.info.status == BlockStatus::Running).then(|| {
                (
                    blk.sock_path.clone(),
                    ShimStoredMeta {
                        id: blk.info.id.clone(),
                        name: bound_meta_name(&blk.info.name),
                        session_id: blk.info.session_id.clone(),
                        cwd: bound_meta_cwd(&blk.info.cwd),
                        command: bound_meta_command(&blk.command),
                        provider: blk
                            .info
                            .agent
                            .as_ref()
                            .map(|a| a.provider.clone())
                            .unwrap_or_else(|| "shell".into()),
                        created_at: blk.info.created_at,
                        home_node_id: blk.home_node_id.clone(),
                        ephemeral,
                    },
                )
            });
            (blk.info.clone(), cp, live_shim)
        };
        if ephemeral {
            self.store.remove(&info.id);
        } else if let Some((meta, snap)) = checkpoint {
            self.save_checkpoint_pair(&meta, &snap);
        }
        if let Some((sock_path, shim_meta)) = live_shim {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = update_shim_meta(&sock_path, &shim_meta).await;
                });
            }
        }
        Ok(info)
    }

    /// Opportunistically compress scrollback pages on blocks that have been idle
    /// for at least `idle_secs` seconds (bounding RSS for long-running sessions).
    ///
    /// Compresses one block per critical section (that block's own state lock)
    /// so pumps for other blocks can interleave instead of waiting behind one
    /// global `compress_scrollback` pass.
    pub fn compress_idle_scrollbacks(&self, idle_secs: u64) -> u64 {
        let now = Instant::now();
        let mut compressed = 0u64;
        for (_, slot) in self.block_slots() {
            let mut blk = slot.lock();
            let idle = blk
                .last_output_at
                .is_none_or(|t| now.saturating_duration_since(t).as_secs() >= idle_secs);
            if idle && blk.vt.scrollback_len() > 0 {
                compressed = compressed.saturating_add(blk.vt.compress_scrollback(false));
            }
        }
        compressed
    }

    pub fn promote_block(&self, block_id: &str) -> Result<BlockInfo> {
        self.set_ephemeral(block_id, false)
    }

    pub fn set_block_title(&self, block_id: &str, title: String, source: String) -> Result<BlockInfo> {
        let resolved = self
            .resolve_block_id(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let slot = self
            .block_slot(&resolved)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut blk = slot.lock();
        blk.info.custom_title = title.clone();
        if !title.is_empty() {
            blk.info.title = title;
        }
        blk.info.title_source = source;
        blk.info.updated_at = unix_now();
        Ok(blk.info.clone())
    }

    pub fn is_block_busy(&self, block_id: &str) -> bool {
        let Some(slot) = self.block_slot(block_id) else {
            return false;
        };
        let blk = slot.lock();
        blk.last_output_at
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
        // Snapshot the registry (Arcs only), then lock one block at a time.
        let slots = self.block_slots();
        if slots.iter().any(|(id, _)| id == q) {
            return Ok(q.to_string());
        }
        // Exact ID match (case-insensitive for hex IDs)
        let exact_id: Vec<BlockInfo> = slots
            .iter()
            .filter_map(|(_, slot)| {
                let blk = slot.lock();
                blk.info.id.eq_ignore_ascii_case(q).then(|| blk.info.clone())
            })
            .collect();
        if exact_id.len() == 1 {
            return Ok(exact_id[0].id.clone());
        }
        // Name / stripped-label / session_id match (case-insensitive, must be unique!)
        let mut by_name: Vec<BlockInfo> = slots
            .iter()
            .filter_map(|(_, slot)| {
                let blk = slot.lock();
                let b_stripped = blk.info.name.strip_prefix("kore-").unwrap_or(&blk.info.name);
                let hit = blk.info.name.eq_ignore_ascii_case(q)
                    || b_stripped.eq_ignore_ascii_case(stripped)
                    || blk.info.session_id.eq_ignore_ascii_case(q);
                hit.then(|| blk.info.clone())
            })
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
        let mut by_suffix: Vec<BlockInfo> = slots
            .iter()
            .filter_map(|(_, slot)| {
                let blk = slot.lock();
                blk.info
                    .id
                    .to_ascii_lowercase()
                    .ends_with(&q_lower)
                    .then(|| blk.info.clone())
            })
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
        self.attach_for_sub(block_id, since_seq, false)
    }

    /// Attach to `block_id`, optionally capturing raw `libghostty-vt` snapshot
    /// bytes atomically under the exact same per-block state lock as
    /// `viewport_snapshot(head)` so `GHOSTSNP` `meta.seq` and raw VT state are
    /// always at the identical seq. Only this block's lock is taken.
    pub fn attach_for_sub(
        &self,
        block_id: &str,
        since_seq: u64,
        capture_ghostty_raw: bool,
    ) -> Result<BlockAttach> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        let rx = blk.tx.subscribe();
        let head = blk.ring.head_seq();
        let resume = attach_resume_plan(&blk.ring, since_seq);
        if let Some((delta_head, delta)) = resume.delta {
            return Ok(BlockAttach {
                block: blk.info.clone(),
                viewport: None,
                ghostty_raw: None,
                resume_delta: Some((delta_head, delta)),
                had_gap: false,
                rx,
            });
        }
        let mut vp = blk.vt.viewport_snapshot(head, false);
        apply_shim_canonical_echo(&mut vp, blk.shim_mode_bits);
        let ghostty_raw = if capture_ghostty_raw {
            blk.vt.ghostty_snapshot_raw()
        } else {
            None
        };
        Ok(BlockAttach {
            block: blk.info.clone(),
            viewport: Some(vp),
            ghostty_raw,
            resume_delta: None,
            had_gap: resume.had_gap,
            rx,
        })
    }

    /// Encode a `TERM_VIEWPORT` (`0x02`) payload from an atomically captured
    /// `(vp, ghostty_raw)` pair: uses native `GHOSTSNP` when `ghostty_raw` is
    /// present AND the compressed payload fits within `MAX_GHOSTSNP_BYTES`
    /// (512 KiB), otherwise falls back seamlessly to `KORESNP1` (`PROTOCOL_V2.md` §2.5).
    ///
    /// Never re-locks the registry or re-reads live VT state, guaranteeing
    /// `meta.seq` and `raw_ghostty` are always from the exact same instant.
    pub fn encode_viewport_snapshot(
        vp: &kore_proto::snapshot::ViewportSnapshot,
        ghostty_raw: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        if let Some(raw) = ghostty_raw {
            let gsnap = kore_proto::snapshot::GhosttySnapshot {
                meta: kore_proto::snapshot::GhosttySnapshotMeta {
                    seq: vp.seq,
                    scrollback_lines: vp.scrollback_lines,
                    scrollback_base_line: vp.scrollback_base_line,
                    scrollback_epoch: vp.scrollback_epoch,
                    mode_bits: vp.mode_bits,
                    title: vp.title.clone(),
                    cwd: vp.cwd.clone(),
                    ghostty_vt_version: crate::vt_engine_version().to_string(),
                },
                raw_ghostty: raw.to_vec(),
            };
            if let Ok(bytes) = gsnap.to_bytes(true) {
                if bytes.len() <= kore_proto::snapshot::MAX_GHOSTSNP_BYTES {
                    return Ok(bytes);
                }
            }
        }
        vp.to_bytes(true).map_err(Into::into)
    }

    pub fn scrollback_slice(
        &self,
        block_id: &str,
        before_line: Option<usize>,
        count: usize,
        req_epoch: Option<u64>,
    ) -> Result<kore_proto::wire::ScrollbackChunk> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        Ok(blk.vt.scrollback_slice(before_line, count, req_epoch))
    }

    pub fn capture(&self, block_id: &str, lines: usize, ansi: bool, screen_only: bool) -> Result<String> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        Ok(if ansi {
            blk.vt.ansi_text_tail(lines, screen_only)
        } else {
            blk.vt.plain_text_tail(lines, screen_only)
        })
    }

    pub fn capture_opts(&self, block_id: &str, opts: kore_vt::CaptureOptions) -> Result<String> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        Ok(blk.vt.capture(opts))
    }

    /// Format terminal content via `libghostty-vt` formatter (`text`, `vt`, or `html`)
    /// for `kore.terminal.format`.
    pub fn format_terminal(
        &self,
        block_id: &str,
        format: &str,
        trim: bool,
        unwrap: bool,
        extras: u32,
    ) -> Result<String> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        Ok(blk.vt.format_content(format, trim, unwrap, extras))
    }

    pub fn terminal_size(&self, block_id: &str) -> Result<PaneSize> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        Ok(blk.info.size)
    }

    pub fn terminal_title(&self, block_id: &str) -> Result<String> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        let t = blk.vt.title();
        if !t.is_empty() {
            Ok(t.to_string())
        } else {
            Ok(blk.info.title.clone())
        }
    }

    pub fn terminal_pwd(&self, block_id: &str) -> Result<String> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        let c = blk.vt.cwd();
        if !c.is_empty() {
            Ok(c.to_string())
        } else {
            Ok(blk.info.cwd.clone())
        }
    }

    pub fn terminal_modes(&self, block_id: &str) -> Result<u32> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        let mut bits = blk.vt.mode_bits();
        if (blk.shim_mode_bits & 0x20) != 0 {
            bits |= kore_proto::model::mode_bits::CANONICAL_ECHO;
        }
        Ok(bits)
    }

    /// Return `(status, child_pid, fg_pgid)` without performing `/proc` I/O.
    pub fn terminal_process_snapshot(&self, block_id: &str) -> Result<(BlockStatus, Option<u32>, u32)> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
        Ok((blk.info.status, blk.info.pid, blk.fg_pgid))
    }

    pub fn clear_terminal(&self, block_id: &str) -> Result<()> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut blk = slot.lock();
        blk.vt.feed(b"\x1b[2J\x1b[3J\x1b[H");
        Ok(())
    }

    pub fn reset_terminal(&self, block_id: &str) -> Result<()> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let removed_event = {
            let mut blk = slot.lock();
            blk.vt.reset();
            let removed = blk.program_status.clear_with_ids();
            if removed.is_empty() {
                None
            } else {
                Some(GlobalBlockEvent::ProgramStatusRemoved {
                    block_id: block_id.to_string(),
                    block_name: blk.info.name.clone(),
                    ids: removed,
                    reason: "reset",
                    state: blk.program_status.clone(),
                })
            }
        };
        if let Some(event) = removed_event {
            let _ = self.global_tx.send(event);
        }
        Ok(())
    }

    /// Force-apply a resize directly (used by v2.1 `kore.terminal.resize` after
    /// checking authoritative v2.1 `RuntimeState` ownership). Returns `(applied, new_size)`.
    pub fn apply_v2_1_resize(&self, block_id: &str, size: PaneSize) -> Result<(bool, PaneSize)> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut blk = slot.lock();
        let clamped = PaneSize::clamped(size.cols, size.rows, size.pixel_w, size.pixel_h);
        let geom_changed = clamped.cols != blk.info.size.cols
            || clamped.rows != blk.info.size.rows
            || clamped.pixel_w != blk.info.size.pixel_w
            || clamped.pixel_h != blk.info.size.pixel_h;
        if geom_changed {
            blk.info.size = clamped;
            blk.vt.resize(clamped);
            send_shim_resize(&blk, clamped);
            let _ = blk.tx.send(BlockEvent::Resized { size: clamped });
        }
        Ok((geom_changed, blk.info.size))
    }

    /// Enqueue PTY input synchronously (non-blocking) without waiting for shim write
    /// completion. Returns an error if the bounded input queue is full so callers never
    /// experience silent drops.
    pub fn write_input(&self, block_id: &str, data: Bytes) -> Result<()> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let blk = slot.lock();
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
            let slot = self
                .block_slot(block_id)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            let blk = slot.lock();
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
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut blk = slot.lock();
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
                send_shim_resize(&blk, clamped);
                let _ = blk.tx.send(BlockEvent::Resized { size: clamped });
            } else {
                blk.info.size.pixel_w = clamped.pixel_w;
                blk.info.size.pixel_h = clamped.pixel_h;
            }
        }
        Ok(blk.info.size)
    }

    /// Apply a client's size request (`TERM_RESIZE` / `resize` / `kore.terminal.resize`)
    /// without changing block ownership (`PROTOCOL_V2.md` §Size and ownership):
    /// applies immediately iff `client_id` owns the block or no client owns it.
    pub fn request_resize(
        &self,
        block_id: &str,
        client_id: &str,
        size: PaneSize,
    ) -> Result<PaneSize> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let mut blk = slot.lock();
        let now = Instant::now();
        if let Some(l) = &blk.lease {
            if l.expires_at <= now {
                blk.lease = None;
            }
        }
        if let Some(l) = &blk.lease {
            if l.owner != client_id {
                return Ok(blk.info.size);
            }
        }
        let clamped = PaneSize::clamped(size.cols, size.rows, size.pixel_w, size.pixel_h);
        let geom_changed = clamped.cols != blk.info.size.cols || clamped.rows != blk.info.size.rows;
        if geom_changed {
            blk.info.size = clamped;
            blk.vt.resize(clamped);
            send_shim_resize(&blk, clamped);
            let _ = blk.tx.send(BlockEvent::Resized { size: clamped });
        } else {
            blk.info.size.pixel_w = clamped.pixel_w;
            blk.info.size.pixel_h = clamped.pixel_h;
        }
        Ok(blk.info.size)
    }

    pub fn kill_block(&self, block_id: &str) -> Result<()> {
        tracing::warn!(block_id = %block_id, "pty kill_block invoked");
        let sock_path = {
            let slot = self
                .remove_block_slot(block_id)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            let blk = slot.lock();
            if let Some(tx) = &blk.ctrl_tx {
                let _ = tx.send(ShimCtrl::KillAndExit(350));
            }
            blk.sock_path.clone()
        };
        // Out-of-band kill over a fresh non-attached UDS connection so killing a block
        // whose attached connection is EPOLLIN-paused (wedged PTY reader) still succeeds.
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                if let Ok(mut stream) = tokio::net::UnixStream::connect(&sock_path).await {
                    let _ = write_frame(&mut stream, C2S_KILL_AND_EXIT, &350u32.to_le_bytes()).await;
                }
            });
        }
        // Checkpoint file I/O happens outside any registry or block lock.
        self.store.remove(block_id);
        self.store.remove_rekey_aliases_for(block_id);
        let _ = self.semantic_tx.send(SemanticEvent::BlockExited {
            block_id: block_id.to_string(),
            exit_code: None,
        });
        Ok(())
    }

    /// Kill a block and await bounded shim socket unlink so callers (such as
    /// `DELETE /api/v2/blocks/:id`) never leave a racing shim socket behind on
    /// immediate daemon restarts.
    pub async fn kill_block_and_wait(&self, block_id: &str) -> Result<()> {
        tracing::warn!(block_id = %block_id, "pty kill_block_and_wait invoked");
        let sock_path = {
            let slot = self
                .remove_block_slot(block_id)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            let blk = slot.lock();
            if let Some(tx) = &blk.ctrl_tx {
                let _ = tx.send(ShimCtrl::KillAndExit(350));
            }
            blk.sock_path.clone()
        };
        self.store.remove(block_id);
        self.store.remove_rekey_aliases_for(block_id);
        let _ = hangup_shim_socket(&sock_path).await;
        let _ = self.semantic_tx.send(SemanticEvent::BlockExited {
            block_id: block_id.to_string(),
            exit_code: None,
        });
        Ok(())
    }

    /// Snapshot the current live shims and VT checkpoints on this node in the
    /// exact `BTreeMap<BlockId, LocalPty>` shape expected by
    /// `ObjectModelStore::reconcile_boot` and `BootedStore::reconcile_home_list`.
    pub fn local_pty_inventory(&self) -> BTreeMap<BlockId, LocalPty> {
        let mut out = BTreeMap::new();
        for (_, slot) in self.block_slots() {
            let blk = slot.lock();
            let home = blk.home_node_id.as_deref().map(NodeId::from);
            let entry = match blk.info.status {
                BlockStatus::Running => LocalPty::Live { home },
                BlockStatus::Dormant => LocalPty::Checkpoint { home },
                BlockStatus::Exited => continue,
            };
            out.insert(BlockId::new(&blk.info.id), entry);
        }
        out
    }

    /// Idempotently rewrite a block's `home_node_id` in memory, in its on-disk
    /// checkpoint metadata (paired with a fresh snapshot for live blocks so
    /// `checkpoint_seq` never advances past `.koresnp`), and on its live shim
    /// (`C2S_SET_META`). Must complete BEFORE removing a given-up block from
    /// the peer's store.
    pub async fn rewrite_home_node_id(&self, block_id: &str, home: &NodeId) -> Result<()> {
        let slot = self
            .block_slot(block_id)
            .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
        let (sock_path, is_running, shim_meta, cp_meta, snap) = {
            let mut blk = slot.lock();
            blk.home_node_id = Some(home.0.clone());
            let shim_meta = ShimStoredMeta {
                id: blk.info.id.clone(),
                name: bound_meta_name(&blk.info.name),
                session_id: blk.info.session_id.clone(),
                cwd: bound_meta_cwd(&blk.info.cwd),
                command: bound_meta_command(&blk.command),
                provider: blk
                    .info
                    .agent
                    .as_ref()
                    .map(|a| a.provider.clone())
                    .unwrap_or_else(|| "shell".into()),
                created_at: blk.info.created_at,
                home_node_id: blk.home_node_id.clone(),
                ephemeral: blk.info.ephemeral,
            };
            let (cp_meta, snap) = Self::build_checkpoint(&blk);
            (
                blk.sock_path.clone(),
                blk.info.status == BlockStatus::Running,
                shim_meta,
                cp_meta,
                snap,
            )
        };
        if is_running {
            self.store.save(&cp_meta, &snap)?;
            let _ = update_shim_meta(&sock_path, &shim_meta).await?;
        } else {
            self.store.save_meta_only(&cp_meta)?;
        }
        Ok(())
    }

    /// Re-key a local block from `old_id` to `new_id` (used during v2.0→v2.1
    /// migration when a local 8-hex block collides with a remote leaf, BEFORE
    /// boot reconciliation so the renamed block is never reaped).
    ///
    /// Updates the live shim first (`C2S_SET_META`); if the live shim is a
    /// pre-v2.1 shim without `C2S_SET_META` (`Ok(false)`) or rejects `SET_META`
    /// (`Err`), falls back cleanly to persisting `old_id -> new_id` in
    /// `<runtime_dir>/vt/rekeys.json` so subsequent restarts still attach the
    /// live shell under `new_id` without failing boot or leaking checkpoints.
    pub async fn rekey_block_id(self: &Arc<Self>, old_id: &str, new_id: &str) -> Result<()> {
        if old_id == new_id {
            return Ok(());
        }
        match parse_full_id(new_id) {
            Ok((IdKind::Block, _)) => {}
            _ => bail!("bad_request: invalid rekey target block_id {new_id:?}"),
        }

        // Phase 1: validate and build bounded shim metadata WITHOUT mutating state yet.
        let (sock_path, is_running, shim_meta) = {
            if self.block_slot(new_id).is_some() {
                bail!("conflict: rekey target block_id already exists: {new_id}");
            }
            let slot = self
                .block_slot(old_id)
                .ok_or_else(|| anyhow!("block not found for rekey: {old_id}"))?;
            let blk = slot.lock();
            let shim_meta = ShimStoredMeta {
                id: new_id.to_string(),
                name: bound_meta_name(&blk.info.name),
                session_id: blk.info.session_id.clone(),
                cwd: bound_meta_cwd(&blk.info.cwd),
                command: bound_meta_command(&blk.command),
                provider: blk
                    .info
                    .agent
                    .as_ref()
                    .map(|a| a.provider.clone())
                    .unwrap_or_else(|| "shell".into()),
                created_at: blk.info.created_at,
                home_node_id: blk.home_node_id.clone(),
                ephemeral: blk.info.ephemeral,
            };
            (
                blk.sock_path.clone(),
                blk.info.status == BlockStatus::Running,
                shim_meta,
            )
        };

        // Phase 2: persist the new ID on the live shim (or durable rekey alias table)
        // BEFORE touching checkpoints so a shim rejection never leaves orphan files.
        if is_running {
            match update_shim_meta(&sock_path, &shim_meta).await {
                Ok(true) => {}
                Ok(false) => {
                    tracing::warn!(
                        old_block_id = %old_id,
                        new_block_id = %new_id,
                        "live shim lacks C2S_SET_META (v2.0 shim); recording durable rekey alias"
                    );
                    self.store.record_rekey_alias(old_id, new_id)?;
                }
                Err(e) => {
                    tracing::warn!(
                        old_block_id = %old_id,
                        new_block_id = %new_id,
                        error = %e,
                        "live shim rejected C2S_SET_META; falling back to durable rekey alias"
                    );
                    self.store.record_rekey_alias(old_id, new_id)?;
                }
            }
        }

        // Phase 3: move in-memory entry to `new_id`, capture fresh checkpoint+snapshot
        // pair (matching `blk.info.seq` so no output is skipped on restart), and
        // re-attach the shim pump under `new_id`. The registry guard is held only
        // for the remove+insert of the `Arc`; the block state lock is taken after
        // it is released (never nested).
        let (since_seq, old_cmd_tx, cp_meta, snap) = {
            let slot = {
                let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
                if map.contains_key(new_id) {
                    bail!("conflict: rekey target block_id already exists: {new_id}");
                }
                let slot = map
                    .remove(old_id)
                    .ok_or_else(|| anyhow!("block not found for rekey: {old_id}"))?;
                map.insert(new_id.to_string(), Arc::clone(&slot));
                slot
            };
            let mut blk = slot.lock();
            let old_tx = blk.ctrl_tx.take();
            blk.input_tx = None;
            let since_seq = blk.ring.head_seq();
            blk.info.id = new_id.to_string();
            let (cp_meta, snap) = Self::build_checkpoint(&blk);
            (since_seq, old_tx, cp_meta, snap)
        };

        if is_running {
            self.store.save(&cp_meta, &snap)?;
            self.store.remove(old_id);
            if let Some(tx) = old_cmd_tx {
                let _ = tx.send(ShimCtrl::Detach);
            }
            let (input_tx, input_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
            let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<ShimCtrl>();
            let input_writing = Arc::new(AtomicBool::new(false));
            if let Some(slot) = self.block_slot(new_id) {
                let mut blk = slot.lock();
                blk.input_tx = Some(input_tx);
                blk.ctrl_tx = Some(ctrl_tx);
                blk.input_writing = Arc::clone(&input_writing);
            }
            self.spawn_shim_pump(
                new_id.to_string(),
                sock_path,
                since_seq,
                input_rx,
                ctrl_rx,
                input_writing,
            );
        } else {
            self.store.rekey(old_id, &cp_meta)?;
        }
        Ok(())
    }

    /// Hang up a running shim and remove its socket & checkpoint (used by boot
    /// step 4 `plan.reap()` and `reap_foreign_home`).
    pub async fn reap_block(&self, block_id: &str) -> Result<()> {
        let sock_opt = self.remove_block_slot(block_id).map(|slot| {
            let blk = slot.lock();
            if let Some(tx) = &blk.ctrl_tx {
                let _ = tx.send(ShimCtrl::KillAndExit(350));
            }
            blk.sock_path.clone()
        });
        if let Some(sp) = sock_opt {
            let _ = hangup_shim_socket(&sp).await;
        }
        self.store.remove(block_id);
        self.store.remove_rekey_aliases_for(block_id);
        Ok(())
    }

    /// Remove a dormant block's checkpoint from memory and disk (`plan.delete_checkpoints()`).
    pub fn delete_checkpoint(&self, block_id: &str) {
        if let Some(slot) = self.block_slot(block_id) {
            // Inspect the block under its own lock, then (only if it is not
            // running) remove that exact slot from the registry. The two locks
            // are never held at the same time.
            let removable = slot.lock().info.status != BlockStatus::Running;
            if removable {
                let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
                if map
                    .get(block_id)
                    .is_some_and(|cur| Arc::ptr_eq(cur, &slot))
                {
                    map.remove(block_id);
                }
            }
        }
        // Checkpoint file I/O happens outside any registry or block lock.
        self.store.remove(block_id);
        self.store.remove_rekey_aliases_for(block_id);
    }

    /// Reap every live PTY and checkpoint homed on `home` (`kore daemon reap --home`).
    /// Refuses invalid UUIDs, refuses this daemon's own `node_id`, and skips any
    /// block ID present in `protected` (referenced by the local `object_model.json`).
    /// Returns `(reaped_ptys, deleted_checkpoints)`.
    pub async fn reap_foreign_home(
        &self,
        home: &NodeId,
        protected: &BTreeSet<String>,
    ) -> Result<(usize, usize)> {
        let raw = home.0.trim();
        let target = Uuid::parse_str(raw)
            .map_err(|_| anyhow!("bad_request: invalid home_node_id UUID: {raw:?}"))?
            .hyphenated()
            .to_string();
        if target.eq_ignore_ascii_case(&self.host_id) {
            bail!("bad_request: refusing to reap this daemon's own node_id ({target})");
        }
        let (live_ids, cp_ids): (Vec<String>, Vec<String>) = {
            let mut live = Vec::new();
            let mut cps = Vec::new();
            for (_, slot) in self.block_slots() {
                let blk = slot.lock();
                if protected.contains(&blk.info.id) {
                    continue;
                }
                if blk
                    .home_node_id
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(&target))
                {
                    match blk.info.status {
                        BlockStatus::Running => live.push(blk.info.id.clone()),
                        BlockStatus::Dormant => cps.push(blk.info.id.clone()),
                        BlockStatus::Exited => {}
                    }
                }
            }
            (live, cps)
        };
        for id in &live_ids {
            self.reap_block(id).await?;
        }
        for id in &cp_ids {
            self.delete_checkpoint(id);
        }
        Ok((live_ids.len(), cp_ids.len()))
    }

    /// Offline reap of foreign PTYs and checkpoints homed on `home` in `runtime_dir`
    /// (called by `kore daemon reap --home` when no daemon is running locally, while
    /// holding `daemon.lock`). Skips any block ID in `protected`.
    pub async fn reap_foreign_home_offline(
        runtime_dir: &Path,
        home: &NodeId,
        protected: &BTreeSet<String>,
    ) -> Result<(usize, usize)> {
        let raw = home.0.trim();
        let target = Uuid::parse_str(raw)
            .map_err(|_| anyhow!("bad_request: invalid home_node_id UUID: {raw:?}"))?
            .hyphenated()
            .to_string();
        let store = VtStore::open(runtime_dir)?;
        let rekey_aliases = store.load_rekey_aliases()?;
        let mut reaped_ptys = 0usize;
        let mut reaped_ids = std::collections::HashSet::new();
        let sock_dir = runtime_dir.join("s");
        if let Ok(entries) = std::fs::read_dir(&sock_dir) {
            for ent in entries.flatten() {
                let sp = ent.path();
                if sp.extension().and_then(|e| e.to_str()) != Some("sock") {
                    continue;
                }
                if let Ok((bin, Some(meta))) = probe_shim_meta(&sp).await {
                    let effective_id = rekey_aliases
                        .get(&meta.id)
                        .cloned()
                        .unwrap_or_else(|| meta.id.clone());
                    if protected.contains(&effective_id) {
                        continue;
                    }
                    if bin.child_alive
                        && meta
                            .home_node_id
                            .as_deref()
                            .is_some_and(|h| h.eq_ignore_ascii_case(&target))
                    {
                        let _ = hangup_shim_socket(&sp).await;
                        store.remove_rekey_aliases_for(&effective_id);
                        reaped_ids.insert(effective_id);
                        reaped_ptys += 1;
                    }
                }
            }
        }
        let mut deleted_checkpoints = 0usize;
        for (meta, _) in store.load_all() {
            if protected.contains(&meta.id) {
                continue;
            }
            if meta
                .home_node_id
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&target))
                || reaped_ids.contains(&meta.id)
            {
                store.remove(&meta.id);
                store.remove_rekey_aliases_for(&meta.id);
                if !reaped_ids.contains(&meta.id) {
                    deleted_checkpoints += 1;
                }
            }
        }
        Ok((reaped_ptys, deleted_checkpoints))
    }

    /// Return the OSC 133 command history snapshot for a local block.
    pub fn command_history(&self, block_id: &str) -> Option<CommandHistorySnapshot> {
        let slot = self.block_slot(block_id)?;
        let blk = slot.lock();
        Some(blk.command_history.snapshot())
    }

    /// Snapshot `(block_id, child_pid, fg_pgid)` for all currently running local blocks
    /// so background monitors can probe foreground processes and listening ports outside locks.
    pub fn running_block_pids(&self) -> Vec<(String, u32, u32)> {
        let mut out = Vec::new();
        for (id, slot) in self.block_slots() {
            let blk = slot.lock();
            if blk.info.status == BlockStatus::Running {
                if let Some(pid) = blk.info.pid {
                    out.push((id, pid, blk.fg_pgid));
                }
            }
        }
        out
    }

    /// Per-block and aggregate PTY counters for observability (`/metrics` can
    /// expose these without reaching into `PtyManager` internals).
    ///
    /// `bytes_out` is the monotonic per-block PTY output byte counter kept by
    /// the block's `ByteRing` (bytes since creation/wake or checkpoint
    /// watermark); `bytes_in` is the process-wide PTY input byte counter
    /// (the daemon owns a single `PtyManager`).
    pub fn pty_stats(&self) -> serde_json::Value {
        let now = Instant::now();
        let (running, dormant, exited, active, bytes_out, mut per_block) = {
            let slots = self.block_slots();
            let mut running = 0usize;
            let mut dormant = 0usize;
            let mut exited = 0usize;
            let mut active = 0usize;
            let mut bytes_out = 0u64;
            let mut per_block: Vec<serde_json::Value> = Vec::with_capacity(slots.len());
            for (_, slot) in slots {
                let blk = slot.lock();
                let is_active = blk
                    .last_output_at
                    .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(4));
                if is_active {
                    active += 1;
                }
                match blk.info.status {
                    BlockStatus::Running => running += 1,
                    BlockStatus::Dormant => dormant += 1,
                    BlockStatus::Exited => exited += 1,
                }
                let out = blk.ring.head_seq();
                bytes_out = bytes_out.saturating_add(out);
                per_block.push(serde_json::json!({
                    "block_id": blk.info.id,
                    "name": blk.info.name,
                    "status": blk.info.status,
                    "active": is_active,
                    "bytes_out": out,
                    "seq": blk.info.seq,
                    "input_queue_free": blk.input_tx.as_ref().map(|tx| tx.capacity()),
                }));
            }
            (running, dormant, exited, active, bytes_out, per_block)
        };
        per_block.sort_by(|a, b| {
            let ka = a.get("block_id").and_then(|v| v.as_str());
            let kb = b.get("block_id").and_then(|v| v.as_str());
            ka.cmp(&kb)
        });
        serde_json::json!({
            "blocks": per_block.len(),
            "running_blocks": running,
            "dormant_blocks": dormant,
            "exited_blocks": exited,
            "active_blocks": active,
            "bytes_in": TOTAL_BYTES_IN.load(Ordering::Relaxed),
            "bytes_out": bytes_out,
            "per_block": per_block,
        })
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
