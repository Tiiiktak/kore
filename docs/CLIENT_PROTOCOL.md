# Kore Client Wire Protocol & Native Client / Relay Architecture

This document defines Kore's **transport-agnostic client protocol** (see **[v2/PROTOCOL_V2.md](../v2/PROTOCOL_V2.md)** for the authoritative v2.1 `kore.control.v2` wire schema) so Web Onyx (`v2/web/`), `kore` CLI (`v2/crates/kore-cli/`), and **native Apple clients (macOS / iPad / iPhone in `v2/apple/`)** share one exact wire contract—following the same architectural separation pioneered by Rex.

---

## 0. Kore 2.1.0 Client & Panel Contract (`Host Node → Session → Tab → Panel`)

- **Polymorphic Panels (`BlockView`)**:
  - `flavor`: `"kore.terminal.shell"` (aliases `"terminal"`/`"shell"`), `"file"`, `"browser"`, or extensible `"kore.panel.<name>"` / `"custom:<name>"`.
  - `panel_config?: object`: Optional JSON object omitted when unset (`skip_serializing_if = "Option::is_none"`), e.g. `{"path": "/workspace"}` for `file` panels and `{"url": "http://localhost:3000"}` for `browser` panels.
  - **Live sync RPC**: `session.set_block_config` (`{session_id, block_id, panel_config, merge?}`) → `{revision}`, emitting ordered `block_config_changed` + `session_view_changed` events to all attached Apple, Web, and CLI clients.
  - **Zero-PTY virtual blocks**: Non-terminal panels never spawn PTYs, survive daemon restarts (`reconcile_boot`), and guard terminal-only RPCs (`write`/`capture`/`data.connect` → `bad_request`; `resize` → safe no-op `{}`).
- **Zero-Keychain Local Auth (macOS)**: macOS clients persist credentials strictly in `0600` private files synced with `~/.config/kore/hosts.json` and connect locally over zero-token `0600` UDS—zero macOS Keychain prompts.
- **100% Bilingual i18n (`zh-Hans` + `en`) & Rex-Grade Craft**: All Apple and Web UI surfaces maintain 100% Simplified Chinese and English parity, `<16ms` optimistic local updates, stacked overlapping multi-panel Tab icons with dynamic focus/hover z-order, and Apple HIG spring motion.

---

## 1. Design Principles (REX-Aligned)

1. **Server-Authoritative Terminal State, Thin Clients**:
   - The host `PtyDaemon` + `VtEngine` (`StdlibVtEngine` or `libghostty-vt`) owns the authoritative VT grid, scrollback, mode bits, and monotonic `seq` byte ring.
   - Any client (Browser, CLI, or future iOS Swift + GhosttyKit/libghostty-vt app) can disconnect, lock screen, switch Wi-Fi ↔ 5G, or roam across networks and resume cleanly via `(reconnect_token, since_seq)` with zero lost bytes.
2. **Transport Independence**:
   - **Primary**: Multiplexed WebSocket v3 (`/ws?proto=3&token=...&reconnect_token=...`) carrying JSON control frames and 12-byte-framed binary PTY data (`0x01..0x09`).
   - **Fallback**: Standard HTTP SSE (`/api/kore/stream?mode=term` or `/api/kore/bytes`) + REST writes (`POST /api/kore/input`, `POST /api/kore/resize`), driven by a single client transport health state machine (`idle -> connecting -> ws_open | ws_degraded | offline`) with **non-destructive background probing** (an active SSE stream is never torn down to guess-retry WS; it upgrades only after a background WS handshake actually opens).
3. **Zero-Inbound-Port Relay Readiness**:
   - Kore already implements outbound Reverse WebSocket federation (`src/kore/multihost/reverse_ws.py`). A future public **Relay Server** plugs in at the exact same boundary—accepting outbound persistent WSS tunnels from private intranet Kore control planes and terminating authenticated WSS/HTTP2 connections from native iOS/mobile clients.

---

## 2. Topology with Future Native iOS Client & Relay Server

```mermaid
flowchart LR
    subgraph Mobile["Future Native iOS Client (Swift)"]
        UI["SwiftUI Workspace & Quick-Keys"]
        VT["GhosttyKit / libghostty-vt Renderer"]
        TM["URLSessionWebSocketTask\n+ NWPathMonitor Transport Manager"]
    end

    subgraph Relay["Future Relay Server (Public Edge)"]
        AuthGW["TLS + Token / mTLS / Passkey Auth"]
        Mux["Host-ID Tunnel Router\n(Zero PTY Decoding — Opaque Framing)"]
        Push["APNs Wake / Activity Push Bridge"]
    end

    subgraph Intranet["Private Cluster (Zero Inbound Ports)"]
        KoreSrv["Kore Control Server (workbench/server.py)\nOutbound WSS Connector"]
        Daemon["PtyDaemon + C99 kore-pty-shim + VtStore"]
    end

    UI <--> VT
    VT <--> TM
    TM <-->|"WSS proto=3\n12B Binary Frames + since_seq"| AuthGW
    AuthGW <--> Mux
    Mux <-->|"Outbound Persistent WSS\n(same pattern as reverse_ws.py)"| KoreSrv
    KoreSrv <--> Daemon
    KoreSrv -. "Agent Idle / Attention Event" .-> Push
    Push -. "APNs" .-> UI
```

### Why the Relay Stays Simple & Safe
- **No terminal state on the Relay**: The Relay only routes authenticated client channels to the target control server's outbound tunnel. All VT state, `VtStore` checkpoints, and write allowlists remain inside the private cluster.
- **No protocol fork**: Native iOS speaks the **exact same** `/ws?proto=3` control & binary frames and `/api/kore/*` REST endpoints as the Web client and CLI.

---

## 3. WebSocket v3 Wire Contract (`/ws?proto=3`)

### 3.1 Handshake & Resumability
1. Client opens `/ws?proto=3&token=<wb_token>[&reconnect_token=<rt>]`.
2. Server sends `hello` (`protocol_version`, `client_id`, `reconnect_token`, `broker_seq`, `apc_nonce`, `server_capabilities`).
3. Client replies with `client_hello` (`protocol_version: 3`, `binary: true`, `kind: "browser" | "ios" | "cli"`, `client_actions`).
4. Control plane bootstraps in 1 RTT via `session.bootstrap` (`after_seq`) -> `session.bootstrap_ok` (`roster`, `capabilities`, `activities`, `layout`, `tunnels`, `undoable`).

### 3.2 Binary Data-Plane Framing (12-Byte Big-Endian Header `!BBHQ`)
Every binary WebSocket frame (`Opcode 0x02`) uses the fixed 12-byte header defined in `src/kore/workbench/web/src/lib/term/binary-wire.ts` and `src/kore/workbench/ws_outbox.py`:

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | 1 B | `ftype` | Frame type (`0x01`..`0x09`) |
| `1` | 1 B | `flags` | Bit flags (e.g., `0x01` zlib-compressed snapshot) |
| `2` | 2 B | `sub_id` | Client-allocated `uint16` subscription handle |
| `4` | 8 B | `seq` | Monotonic `uint64` byte sequence or `client_seq` |
| `12..` | N B | `payload` | Raw UTF-8/VT bytes or compact JSON payload |

Key frame types:
- `0x01` (`TERM_DATA`): Raw PTY output bytes (server -> client).
- `0x02` (`TERM_SNAPSHOT`): Authoritative VT viewport + scrollback + mode bits + cursor snapshot (server -> client, sent on initial attach or `since_seq` eviction).
- `0x03` (`TERM_INPUT`): Pipelined client keystrokes with `client_seq` deduplication (client -> server).
- `0x04` (`TERM_RESIZE` / `own_block`): Resize lease negotiation (`take` / `request` / `disown`) with pixel dimensions `(cols, rows, pixel_w, pixel_h)`.
- `0x05` (`TERM_RESUME_ACK`): Confirms seamless delta resume from `since_seq` with zero screen wipe.

### 3.3 Mobile Resize & Keyboard Contract
- Default mobile display mode is **`fit` (mobile reflow)** (`DEFAULT_MOBILE_DISPLAY_MODE = 'fit'`), with optional `pan` (desktop width mirror) and `zoom` (scale-to-fit) modes.
- **Dual Keyboard-Geometry Rule** (shared by Web and future iOS):
  - In `fit` mode when the soft keyboard opens on **Normal Screen**, PTY rows are frozen (avoiding disruptive SIGWINCH redraws in coding-agent TUIs) while the viewport scrolls cleanly above the keyboard.
  - On **Alternate Screen** (`vim`, `htop`, `tmux`), PTY rows resize cleanly to fit the visible height above the keyboard.
  - When backgrounded (`document.hidden` / iOS `scenePhase == .background`), the mobile client disowns its resize lease (`own_block("disown")`) so attached desktop clients immediately reclaim width, and reclaims on foreground resume.

---

## 4. Client Diagnostics & Telemetry (`/api/kore/telemetry`)

To make connection stability, WebView quirks, and mobile performance observable without touching terminal contents, Kore provides a bounded, privacy-sanitized telemetry endpoint:

- **`POST /api/kore/telemetry`** (Bearer-authenticated, max 32 KiB / 50 events per batch):
  - Records environment boot snapshots (`client_boot`), WS lifecycle (`ws_connect_start`, `ws_open`, `ws_close`, `ws_heartbeat_timeout`, `ws_transport_state`), terminal attach & fallback latency (`term_attach_start`, `term_first_frame`, `term_fallback_sse`, `term_upgrade_ws`, `term_sse_error`, `term_disconnect`, `term_webgl_fallback`), network transitions (`net_online`, `net_offline`, `net_change`, `page_visibility`), and runtime errors (`page_error`, `unhandled_rejection`).
  - Secret scrubbing strips any token/secret/cookie/authorization keys and redacts Bearer values before writing to host-local `<KORE_RUNTIME_DIR>/telemetry.jsonl` (auto-rotated at 5 MiB, mode `0600`).
- **`GET /api/kore/telemetry?limit=100&summary=1&type=&tab_id=`** (Bearer or `?token=`):
  - Returns the recent event ring and an aggregated diagnostic summary (per-client UA/viewport/transport state, WS handshake & fallback wait averages, TTFF by wire, close/fallback reasons, recent errors).
