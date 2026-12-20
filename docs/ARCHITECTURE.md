# <img src="assets/kore-logo.svg" alt="kore" width="28" align="absmiddle" /> Kore Architecture

## Kore 2.1.0 Unified Architecture (`v2/`)

Kore 2.1.0 unifies the Rust daemon (`v2/crates/`), CLI (`kore-cli`), Web Onyx workbench (`v2/web/`), and native Apple macOS/iPad/iOS apps (`v2/apple/`) around one authoritative object model and wire protocol ([v2/PROTOCOL_V2.md](../v2/PROTOCOL_V2.md)):

### Canonical 4-Level Hierarchy: `Host Node → Session → Tab → Polymorphic Panel`
- **Host Node (节点)**: Local `0600` UDS daemon or remote federated/TLS/SSH/Relay host managed in `~/.config/kore/hosts.json`.
- **Session (项目)**: Named project/workspace container (`session:<uuid>`) grouped under its Host Node.
- **Tab (标签页 / Window)**: A tab (`window:<uuid>`) owning an authoritative tiled binary `SplitTree` plus z-ordered `Floating` layers. Multi-panel tabs display stacked overlapping flavor icons with dynamic focus/hover z-order.
- **Polymorphic Panel (面板 / Block)**: Any leaf (`block:<uuid>`) inside a Tab's tiled split tree or floating layer, dispatched by `flavor` + optional persisted `panel_config`:
  - `terminal` (`kore.terminal.shell`) — PTY-backed shell or AI coding agent (`libghostty-vt` + immortal C99 PTY shim).
  - `file` (`kore.file`, zero-PTY) — embedded remote file browser/preview/editor (`panel_config.path`).
  - `browser` (`kore.browser`, zero-PTY) — embedded web browser / dev-server preview (`panel_config.url`).
  - Custom virtual panels (`kore.panel.<name>` / `custom:<name>`, zero-PTY).
- Live config changes use `session.set_block_config`, persisting atomically to `object_model.json` and broadcasting ordered `block_config_changed` + `session_view_changed` events to every connected client.

### Platform Standards
- **Zero-Keychain `0600` macOS Auth**: macOS clients authenticate locally via `0600` private files synced with `~/.config/kore/hosts.json` and zero-token peer-UID UDS—never triggering macOS Keychain prompts.
- **100% Bilingual i18n (`zh-Hans` + `en`)**: Complete Simplified Chinese and English parity across Apple `.lproj/*.strings` and Web Onyx.
- **Rex-Grade UI Craft & HIG Motion**: `<16ms` optimistic local updates, smooth spring/shared-element transitions, and polymorphic split/float/zoom controls across Desktop, iPad, iPhone, and Web.

---

## Legacy Runtime Architecture (v0.8.1 Python Reference)

This section describes Kore's original **v0.8.1** runtime architecture: the 3-layer Immortal Native-PTY stack, multi-node federation, WebSocket v3 control/data transport, live workbench layout RPC, and defense-in-depth security model.

All backend components run on **100% Python standard library** (Python ≥ 3.9) plus an optional, auto-compiled pure C99 PTY shim (`kore_pty_shim.c`) with a transparent pure-Python fallback.

---

## System Overview

```mermaid
flowchart TB
    subgraph Clients["Clients & Agents"]
        Browser["Browser Workbench (React + xterm.js)"]
        Mobile["Mobile Terminal (Joystick + Quick-Keys)"]
        CLI["kore CLI / MCP Client"]
    end

    subgraph Server["Central Workbench Server (workbench/server.py)"]
        Auth["Token Auth & Host/Origin Guard"]
        API["REST API + Action Dispatcher"]
        WS3["WS v3 (/ws/control, /ws/data) + 4-Tier WsOutbox"]
        Layout["WorkspaceLayout Engine (layout_ops.py)"]
        Broker["EventBroker + Local SQLite EventStore"]
        WriteDoor["koreops.py Write Door + Allowlist"]
        RevHub["ReverseAgentHub (/ws/agent)"]
    end

    subgraph Worker["Node Runtime (Local Host or Remote Worker)"]
        Agent["kore-agent.py (HTTP/HTTPS or Reverse WS)"]
        Router["BackendRouter (native-pty | tmux | structured)"]
        Daemon["PtyDaemon + VtEngine + SessionBinder"]
        Shim["kore-pty-shim (Detached C99 Process)"]
        VtStore["Host-Local VtStore (GHOSTSNP)"]
        Proc["Child Process (Shell / AI Coding Agent)"]
    end

    Browser <--> Auth
    Mobile <--> Auth
    CLI <--> Auth
    Auth --> API
    Auth --> WS3
    API --> Layout
    API --> WriteDoor
    Layout --> Broker
    Broker --> WS3
    WriteDoor --> Router
    WriteDoor --> RevHub
    RevHub <--> Agent
    Agent --> Router
    Router --> Daemon
    Daemon <--> Shim
    Daemon --> VtStore
    Shim <--> Proc
    Proc -. "kore CLI & Hooks" .-> Auth
```

### Storage Split: Hot Local vs. Durable State

Shared network filesystems (NFS/GPFS) can stall a single `open()` or `fsync()` for minutes and block process forks. Kore enforces a strict two-tier storage split:

- **Host-local runtime (`KORE_RUNTIME_DIR`, default `/tmp/kore-<uid>`)**: PTY shim Unix sockets (`pty/s/`), `PtyDaemon` lock/socket/PID, `VtStore` checkpoints (`pty/vt/`), SQLite event store, agent state (`agent-state/`), client-agent registry (`agents.json`), server/client logs, and write ledgers (`ccops/`). Never placed on NFS/GPFS.
- **Durable user state (`KORE_STATE_HOME`, default `~/.kore`)**: minted tokens (`wb.token`, `agent.token`), user labels (`labels.json`), configuration (`config.json`), and session registry (`sessions.json`, cached in memory and refreshed off-thread).

---

## 1. 3-Layer Immortal Native-PTY

Kore's native PTY engine decouples kernel PTY ownership from daemon lifecycle and terminal state reconstruction so live sessions survive `PtyDaemon` restarts, code upgrades, and OOM kills with zero byte loss.

```mermaid
flowchart LR
    Child["Child Process (setsid + TIOCSCTTY)"] <-->|"kernel master_fd"| Shim["Layer 1: kore-pty-shim\n(C99 epoll + bounded byte ring\n+ 0600 UDS)"]
    Shim <-->|"Binary IPC\nATTACH(since_byte_seq)\nS2C_DATA / REPLAY_DONE"| Daemon["Layer 2: PtyDaemon\n(flock single-instance\n+ VtEngine + SessionBinder)"]
    Daemon -->|"Atomic 0600 write\nCRC32-verified GHOSTSNP"| Store["Layer 3: Host-Local VtStore\n(<runtime_dir>/pty/vt/)"]
    Store -. "Reboot / Crash Hydration\n(dormant snapshot -> Enter-to-wake)" .-> Daemon
```

### Layer 1: `kore-pty-shim` (`src/kore/backends/shim/kore_pty_shim.c`)

- Pure C99 + POSIX/Linux (`epoll`, `openpty`, Unix domain socket), zero third-party libraries, `<50 KiB` binary, ~1–5 MiB RSS depending on ring capacity.
- Auto-compiled on first use when a C compiler (`gcc`/`cc`) is present and verified via safe executable checks; falls back transparently to a pure-Python stdlib shim process when no compiler is available (`KORE_PTY_SHIM=0` selects direct kernel PTY mode).
- Owns `master_fd` in a detached session (`setsid` + `TIOCSCTTY`) and continuously drains PTY output into a bounded ring buffer indexed by a monotonic 64-bit `byte_seq`—even while `PtyDaemon` is disconnected, upgrading, or killed (`SIGKILL`).
- Exposes a 0600 Unix domain socket (`<runtime_dir>/pty/s/<hash12>.sock`) with a compact framed binary protocol (`<BBHI` header):
  - **Client → Shim**: `C2S_ATTACH` (`since_byte_seq`), `C2S_INPUT`, `C2S_RESIZE`, `C2S_SIGNAL`, `C2S_GET_META` (non-disruptive live probe of `child_pid`, `pgid`, `fg_pgid`, `mode_bits`, and ring cursors), `C2S_DETACH`, `C2S_KILL_AND_EXIT`, `C2S_ACK_EXIT`.
  - **Shim → Client**: `S2C_ATTACH_ACK`, `S2C_DATA`, `S2C_REPLAY_DONE`, `S2C_EXITED`, `S2C_META`, `S2C_ERROR`.
- Retains exit code and trailing ring bytes for up to 120 s (`EXIT_RETAIN_MS`) after child exit until `C2S_ACK_EXIT` is received.

### Layer 2: `PtyDaemon`, `VtEngine`, and `SessionBinder`

- **`PtyDaemon`** (`src/kore/backends/native_pty.py`): Single-instance per-user host daemon protected by a persistent `flock` lock file (eliminating split-brain daemons). Multiplexes session creation, input, resize, tap subscriptions, `--undoable` grace holds, hot reload (`kore daemon reload`), and dormant-to-live waking.
- **`VtEngine`** (`src/kore/protocols/vt_engine.py`): Authoritative server-side VT100/xterm state machine tracking primary and alternate screen grids, bounded scrollback (default 10,000 lines), exact cursor `(cx, cy)`, SGR attributes (16/256/24-bit RGB), `DECSTBM` scroll regions, bracketed paste (`?2004`), mouse tracking (`?1000/?1002/?1003/?1006`), DEC Mode 2026 synchronized output, DEC Mode 2027 grapheme clustering, Kitty keyboard flag stacks, `OSC 0/2` titles, and detached device query replies (`DA1`/`DA2`/`DSR`/`DECRQM`). Uses `StdlibVtEngine` by default and opportunistically accelerates with `libghostty-vt` via `ctypes` when installed.
- **`SessionBinder`** (`src/kore/providers/session_binder.py`): Convergent binding engine shared across `native-pty` and `tmux` (local and remote). Resolves live coding-agent transcripts in two passes: deterministic ground truth (PID/FD/cmdline + verified hook with `hook_pid` and `hook_pid_start_ticks`), followed by collision-free CWD + screen-fingerprint correlation guarded by `ExclusiveClaimTable` so sibling panes in the same directory never cross-bind. Computes display titles via a strict `user > llm > first_prompt > cwd` cascade.

### Layer 3: Host-Local `VtStore` & Non-Destructive Dormant Wake

- **`VtStore`** (`src/kore/protocols/vt_store.py`): Persists session metadata (`<hash16>.meta.json`) and CRC32-verified `GHOSTSNP` binary terminal snapshots (`<hash16>-<gen>.ghostsnp`) atomically (`0600` temp + `os.replace`) into `<runtime_dir>/pty/vt/`.
- **Startup recovery flow**:
  1. Scan live `kore-pty-shim` sockets and re-attach seamlessly from `checkpoint_byte_seq`, replaying any delta bytes produced during daemon downtime.
  2. Materialize checkpoints whose shim is gone (e.g., after a host reboot) as **dormant** sessions: full viewport, scrollback, cwd, and provider resume provenance remain visible in read-only mode.
  3. On user input (Enter-to-wake in the workbench or `POST /api/kore/wake`), `PtyDaemon` wakes the session **in place** on the same session entity and monotonic event ring using `ProviderDriver.build_resume_argv()` (resuming the exact Claude/Codex/AGY conversation or shell cwd) with full control-plane env propagation (`KORE_SERVER_URL`, `KORE_WB_TOKEN`, `KORE_NODE_LABEL`).

---

## 2. Multi-Node Federation & Reverse WebSocket

Kore uses an explicit two-role **server / worker** topology with zero cluster-manager dependencies and zero shared-filesystem assumptions.

- **Server node (`kore server`)**: Hosts the web workbench, REST/WS API, agent registry, and routing engine. The server host is also a worker—local commands execute directly in-process / via local `PtyDaemon` or `tmux`.
- **Worker node (`kore client --server <addr> --token <tok>`)**: Runs `kore-agent.py` (stdlib only) to expose `/exec`, `/runtime`, `/tap`, `/upload`, and TCP tunnels on behalf of that host.

### Transport Modes

1. **Direct HTTP/HTTPS Keep-Alive (`AgentHttpPool`)**: Worker binds an agent port (default `:8199`, or OS-chosen) and registers via periodic heartbeats to `POST /api/agents/register`. Server connects to the worker using pooled HTTP/HTTPS connections with optional TLS/mTLS (`KORE_AGENT_TLS_*`).
2. **Outbound Reverse WebSocket (`--reverse`)**: Implemented by `ReverseAgentClient` and `ReverseAgentHub` (`src/kore/multihost/reverse_ws.py`). Worker opens a single persistent outbound RFC 6455 WebSocket (`ws://` or `wss://`) to `/ws/agent` on the server. All `/exec`, `/runtime`, `/tap`, `/upload`, and TCP port-forward streams multiplex over that outbound channel—requiring **zero inbound ports** on NATed or firewalled worker hosts.

```mermaid
sequenceDiagram
    participant W as Worker (kore-agent --reverse)
    participant S as Server (ReverseAgentHub /ws/agent)
    participant B as Browser / CLI

    W->>S: Outbound WS Upgrade /ws/agent (Bearer KORE_AGENT_TOKEN)
    S-->>W: 101 Switching Protocols + Register in Agents Registry
    B->>S: POST /api/kore/input or GET /ws/data (subscribe pane)
    S->>W: Multiplexed RPC / Tap Stream Frame over /ws/agent
    W-->>S: Streamed PTY Bytes / RPC Result
    S-->>B: Binary TERM_DATA / JSON Response
```

Every entity across the cluster carries an immutable typed ID (`session:<hex>`, `window:<hex>`, `block:<hex>`, `node:<hex>`, `tunnel:<hex>` from `src/kore/protocols/entity_ids.py`) decoupled from mutable human labels.

---

## 3. WebSocket v3 Control/Data & 4-Tier `WsOutbox`

Kore's wire protocol (`PROTOCOL_VERSION = 3`, `API_REVISION = 43`, defined as a single source of truth in `src/kore/contracts/schema.py` and code-generated to TypeScript via `scripts/gen_contracts.py`) separates control messages from high-throughput terminal byte streams:

- **`/ws/control`** (and legacy multiplexed `/ws`): JSON frames for `hello`/`welcome`, `roster_update`, `projection_update`, `activity_update`, `chat_delta`, `layout_sync`, `client_action`, `ui_prompt`, and `own_block_update`.
- **`/ws/data`**: Compact binary frames (`src/kore/protocols/binary_wire.py`) with a fixed 12-byte big-endian `!BBHQ` header `(version=1, ftype, sub_id, seq)`:
  - `0x01 TERM_DATA` — incremental live PTY bytes
  - `0x02 TERM_SNAPSHOT` — viewport-first snapshot (`cols`, `rows`, `cx`, `cy`, `mode_bits`, viewport + scrollback, optional bounded `zlib` with 128 MiB decompression-bomb guard, or `GHOSTSNP` TLV)
  - `0x03 TERM_INPUT` — binary keystrokes from client
  - `0x04 TERM_RESUME_REQ` / `0x05 TERM_RESUME_ACK` / `0x06 TERM_SEQ_GAP` — lossless sequence-based reconnect and gap recovery
  - `0x07 TERM_APC_EVENT` — 64-bit nonce-authenticated APC events (`ESC _ kore1;<nonce>;<json> ESC \`) preventing terminal-output spoofing
  - `0x08 AUDIO_PCM` — bidirectional PCM frames

### Non-Blocking 4-Tier `WsOutbox` (`src/kore/workbench/ws_outbox.py`)

To prevent noisy stdout bursts from starving heartbeats, typing acks, or control messages, each WebSocket runs a dedicated writer thread draining four strict priority queues:

| Priority | Tier | Traffic | Backpressure Policy |
|---|---|---|---|
| **P0** | `PRIO_CRITICAL` | `pong`, `hello`/`welcome`, `term_input_ack`, `own_block_update`, `ui_prompt`, RFC 6455 control | Never starved or dropped |
| **P1** | `PRIO_FOCUSED_TERM` | Binary frames for the user's focused pane | Prioritized immediately after P0 |
| **P2** | `PRIO_BACKGROUND_TERM` | Binary frames for unfocused panes | Coalesced/dropped into per-sub `needs_recovery` snapshot sync instead of blocking or disconnecting the socket |
| **P3** | `PRIO_CONTROL_EVENTS` | `roster_update`, `projection_update`, `chat_delta`, `activity_update` | Bounded fan-out |

Sockets are hardened with `TCP_NODELAY`, `SO_KEEPALIVE` (`15s/5s/3`), Linux `TCP_USER_TIMEOUT = 20000ms`, and C-backed 64 KiB vectorized big-int RFC 6455 XOR masking.

For the full transport-agnostic client wire specification, non-destructive WS/SSE transport state machine, client diagnostics telemetry (`/api/kore/telemetry`), and the planned **Native iOS Client + Relay Server** gateway architecture, see [docs/CLIENT_PROTOCOL.md](CLIENT_PROTOCOL.md).

---

## 4. Live Workbench Layout & Client Action RPC

The workbench frontend (`src/kore/workbench/web/`) is a React 19 + TypeScript + Tailwind + xterm.js application bundled by `vite-plugin-singlefile` into a single `src/kore/workbench/index.html`.

- **Authoritative Server-Side Split Tree (`src/kore/workbench/layout_ops.py`)**: Mirrors the frontend's binary split tree (`group` / `split` nodes with clamped `0.08..0.92` ratios) in pure Python. CLI layout commands (`kore split`, `focus`, `zoom`, `move`, `swap`, `resize`, `window ...`) mutate the layout via `POST /api/kore/layout/op`, persist to the local SQLite `EventStore`, and broadcast `layout_sync` frames to all connected browsers—working seamlessly even when zero browsers are open.
- **Client Action & Prompt RPC**: `kore do` and `kore prompt` (`input|pick|confirm`) dispatch structured RPC messages to targeted or active browser clients (`-C <client>`) and await responses over the control channel.
- **Unified Chat + Terminal Views**: Sessions support live in-place switching between a native xterm.js terminal and a structured `ChatEvent v1` conversation stream (supporting Claude Code, Codex/DUCX, Antigravity, and generic ACP runtimes) with tail-first pagination and subagent isolation.

---

## 5. Security & Write Policy

Kore enforces defense-in-depth across authentication, command execution, filesystem access, and deployment policy:

1. **Two Strict Token Domains**:
   - **Workbench token (`WB_TOKEN_FILE`, `~/.kore/wb.token`, `0600`)**: Authenticates browser and CLI clients to the workbench server. Reads accept `Authorization: Bearer` or `?token=`; all writes require the `Bearer` header plus an explicit `confirm` token (`"<verb>:<node_ip>:<session>"`).
   - **Agent token (`KORE_AGENT_TOKEN`, `~/.kore/agent.token`, `0600`)**: Authenticates worker registration (`POST /api/agents/register`), `/ws/agent`, and server → worker `/exec`. A browser token can never register a worker or invoke `/exec`; an agent token can never access workbench endpoints.
2. **Audited Write Door & Allowlist (`src/kore/koreops.py` + `src/kore/dispatch-allowlist.json`)**: All web/CLI write operations flow through a single resident write agent that serializes per-session locks, enforces rate limits (`max_per_minute`), `nodes` / `deny_nodes`, `protected_sessions` (read-only interlock), `cwd_roots`, `allowed_keys`, `fs.ops`, and `node_actions`, and logs every action to an audit ledger (never logging secrets).
3. **Node-Side File Sandbox**: File browser reads, writes, and `kore cp` execute inside a fixed `python3 -I` sandbox script on the target node. Roots (`$HOME`, active session cwds, `KORE_FS_ROOTS`) and deny rules (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.kore`, `/proc`, `/sys`, `/dev`, `KORE_FS_DENY`) are checked **after `realpath`** and fail closed if any configured root or deny entry is non-absolute.
4. **Fail-Closed Device Policy (`src/kore/multihost/device_policy.py`)**: Reads `/etc/kore/device-policy.json[c]` (if present) using strictest-intersection merging. Refuses to allow remote access, anonymous access, tunnels, or resume trust if the file is a symlink, group/world-writable, malformed, or unreadable.
5. **Network & Browser Guards**: DNS-rebinding `Host` header validation (`is_valid_host_header`), WebSocket `Origin` enforcement, scoped/expiring `/s/<token>` share links (hashed at rest, per-link rate limit), and CSP-sandboxed reverse-proxy web preview tickets (`/api/kore/wview/*`).
