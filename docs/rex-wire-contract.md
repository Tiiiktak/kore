# Kore × REX 1:1 Parity — Shared Wire, Module, Ownership & Verification Contract

> **Contract Version**: `v3.0` (`PROTOCOL_VERSION = 3`, strictly backward-compatible with `v2`)
> **Baseline Commit**: `dev` @ `ba63264` (ahead of `v0.8.0` / `main` @ `249ce9e`)
> **Purpose**: Single source of truth locking file ownership, binary/JSON WebSocket framing, Python stdlib module APIs, REST/CLI contracts, and frontend TypeScript seams across 5 parallel `workspace:"share"` engineering streams so every branch merges cleanly and compiles on first try.

---

## 1. Repo, Toolchain & Verification Baseline

Verified on the `kore` repository workspace:

| Item | Verified State |
|---|---|
| **Git branch / HEAD** | `dev` @ `ba63264` (working tree clean before Wave 0 docs) |
| **Python runtime** | `/usr/bin/python3` (`Python 3.10.6`); **`pytest` is NOT installed on this host** |
| **Node / npm** | `node` (`v25.9.0`), `npm 11.12.1` |
| **Frontend test/lint** | `npx tsc --noEmit` (0 errors), `npm run lint` (`oxlint`, 0 errors / 29 baseline warnings), `npm run build` (`tsc -b && vite build`). No `vitest` installed. |
| **Xterm packages** | Installed: `@xterm/xterm@6.0.0`, `@xterm/addon-fit@0.11.0`, `@xterm/addon-unicode11@0.9.0`, `@xterm/addon-webgl@0.19.0`. **Not yet installed (verified reachable on `https://registry.npmjs.org/`)**: `@xterm/addon-search@0.16.0`, `@xterm/addon-web-links@0.12.0`. |
| **Hard repo invariants** | 1. **100% Python stdlib-only backend** (`pyproject.toml:20`, `CLAUDE.md:6`) — zero pip/PyPI runtime deps.<br>2. **NFS/GPFS safety** (`docs/LESSONS.md:15-35`) — hot state/sockets/SQLite MUST live under host-local `KORE_RUNTIME_DIR` / `$DSHOK_HOT_ROOT`, never wait on `~/.kore` on poll paths.<br>3. **Soft Onyx unfocused brightness rule** — uniform `1px currentColor` focus frame; **NEVER dim/reduce opacity of unfocused pane terminal content**.<br>4. **Contract drift check** — `python3 scripts/gen_contracts.py --check` must pass.<br>5. **Leak gate** — `scripts/leakscan` must pass (never embed internal hostnames/company strings).<br>6. **Test runner rule** — All new Python tests MUST inherit `unittest.TestCase` (stdlib `unittest`) so they run identically under both `python3 -m unittest` and `pytest`! |

### Standard Verification Commands (per Stream)
- **Backend syntax & unit tests**:
  ```bash
  python3 -m py_compile src/kore/...
  PYTHONPATH=src python3 -m unittest discover -s tests -p "test_rex_*.py" -v
  PYTHONPATH=src python3 -m unittest tests/test_contracts.py tests/test_transport.py tests/test_orchestration_and_broker.py -v
  ```
- **Contract check (mandatory for `server-proto-eng`)**:
  ```bash
  python3 scripts/gen_contracts.py --check
  ```
- **Frontend typecheck, lint & build**:
  ```bash
  cd src/kore/workbench/web
  npx tsc --noEmit
  npm run lint
  npm run build
  ```
- **Compiled bundle rule**: Individual stream workers MUST **NOT** commit `src/kore/workbench/index.html` (2.1 MiB generated single-file artifact). Only the coordinator/integration pass runs `npm run build && cp -f dist/index.html ../index.html` after all 5 branches merge.

---

## 2. Strict Non-Overlapping File Ownership Matrix

Every file in the repository belongs to **at most one** stream. Workers MUST NOT edit files outside their column. If a cross-stream seam requires a change, coordinate via the swarm board (`@coordinator` or peer `@mention`).

| Stream | Exclusive New Files | Exclusive Modified Files | Exclusive Test Files |
|---|---|---|---|
| **`pty-core-eng`** | `src/kore/protocols/__init__.py`<br>`src/kore/protocols/osc7501.py`<br>`src/kore/protocols/osc7577.py`<br>`src/kore/protocols/binary_wire.py`<br>`src/kore/protocols/machine_id.py`<br>`src/kore/protocols/entity_ids.py` | `src/kore/backends/base.py`<br>`src/kore/backends/native_pty.py`<br>`src/kore/backends/router.py` | `tests/test_rex_protocols.py`<br>`tests/test_rex_pty_core.py` |
| **`multihost-eng`** | `src/kore/multihost/__init__.py`<br>`src/kore/multihost/reverse_ws.py`<br>`src/kore/multihost/ssh_bootstrap.py`<br>`src/kore/multihost/port_tunnel.py`<br>`src/kore/multihost/kore_open.py`<br>`src/kore/multihost/device_policy.py` | `src/kore/workbench/tunnel.py`<br>`src/kore/kore-agent.py`<br>`src/kore/kore-bridge.py`<br>`src/kore/node_runtime.py` | `tests/test_rex_multihost.py` |
| **`server-proto-eng`** | *(none required; optional helper `src/kore/workbench/help_schema.py`)* | `src/kore/contracts/schema.py`<br>`src/kore/workbench/web/src/lib/contracts.generated.ts`<br>`src/kore/orchestration/broker.py`<br>`src/kore/chat/event_store.py`<br>`src/kore/workbench/server.py`<br>`src/kore/koreops.py`<br>`src/kore/cli.py` | `tests/test_rex_server_proto.py`<br>`tests/test_contracts.py` |
| **`term-ux-eng`** | `src/kore/workbench/web/src/lib/term/binary-wire.ts`<br>`src/kore/workbench/web/src/lib/term/themes.ts`<br>`src/kore/workbench/web/src/lib/term/copy-mode.ts`<br>`src/kore/workbench/web/src/lib/term/audio-bridge.ts`<br>`src/kore/workbench/web/src/components/terminal/TerminalSearchBar.tsx`<br>`src/kore/workbench/web/src/components/terminal/WaitingCover.tsx`<br>`src/kore/workbench/web/src/components/terminal/CursorShaderOverlay.tsx` | `src/kore/workbench/web/package.json`<br>`src/kore/workbench/web/package-lock.json`<br>`src/kore/workbench/web/src/lib/term/kws.ts`<br>`src/kore/workbench/web/src/lib/term/terminal.ts`<br>`src/kore/workbench/web/src/lib/term/settings.ts`<br>`src/kore/workbench/web/src/components/terminal/TerminalView.tsx`<br>`src/kore/workbench/web/src/components/terminal/MobileInput.tsx` | Frontend TS checks (`tsc`, `oxlint`) + optional Node test script in `tests/` (e.g., `tests/test_rex_wire_ts_parity.py`) |
| **`ui-layout-eng`** | `src/kore/workbench/web/src/lib/keybindings.ts`<br>`src/kore/workbench/web/src/lib/activity.ts`<br>`src/kore/workbench/web/src/components/shell/ActivityModeDrawer.tsx`<br>`src/kore/workbench/web/src/components/shell/FloatingPanesLayer.tsx`<br>`src/kore/workbench/web/src/components/shell/QuickTerminalOverlay.tsx`<br>`src/kore/workbench/web/src/components/shell/PathBrowserDialog.tsx`<br>`src/kore/workbench/web/src/components/shell/WhichKeyHud.tsx`<br>`src/kore/workbench/web/src/components/shell/UiPromptModal.tsx`<br>`src/kore/workbench/web/src/components/shell/BusyCloseDialog.tsx`<br>`src/kore/workbench/web/src/components/shell/ProgramIcon.tsx` | `src/kore/workbench/web/src/lib/pane/types.ts`<br>`src/kore/workbench/web/src/lib/pane/store.ts`<br>`src/kore/workbench/web/src/lib/runtime/client-runtime.ts`<br>`src/kore/workbench/web/src/lib/api.ts`<br>`src/kore/workbench/web/src/App.tsx`<br>`src/kore/workbench/web/src/components/shell/SessionSidebar.tsx`<br>`src/kore/workbench/web/src/components/pane/TabGroupPanel.tsx`<br>`src/kore/workbench/web/src/components/pane/TabGroupHeaderStrip.tsx`<br>`src/kore/workbench/web/src/components/CommandPalette.tsx`<br>`src/kore/workbench/web/src/components/ShortcutsDialog.tsx`<br>`src/kore/workbench/web/src/components/SettingsMenu.tsx`<br>`src/kore/workbench/web/src/components/wm/BrowserView.tsx`<br>`src/kore/workbench/web/src/index.css` | Frontend TS checks (`tsc`, `oxlint`, `vite build`) |
| **Coordinator / Integrator** | *(none)* | `src/kore/workbench/index.html` (rebuilt ONLY post-merge)<br>`pyproject.toml` (only if wheel artifacts need updating) | Full integration & `scripts/leakscan` |

### Isolated Worktree Compilation Rule
Because the 5 streams develop concurrently in separate `workspace:"share"` worktrees:
- `server-proto-eng` owns `contracts.generated.ts`. Until branches merge, `term-ux-eng` and `ui-layout-eng` MUST NOT edit `contracts.generated.ts`; instead, they define matching TypeScript types inside their own owned files (`src/lib/term/binary-wire.ts`, `src/lib/activity.ts`, `src/lib/term/kws.ts`, `src/lib/api.ts`) strictly conforming to Sections 3 and 6 below.
- Similarly, `server-proto-eng` and `multihost-eng` should import from `kore.protocols.*` / `kore.multihost.*` using defensive `try ... except ImportError` fallbacks ONLY where needed for isolated pre-merge unit testing, while targeting the exact signatures locked in Section 4 so integration is zero-glue.

---

## 3. Binary & JSON WebSocket Wire Protocol (`PROTOCOL_VERSION = 3`)

Endpoint: `GET /ws?token=<WB_TOKEN>[&proto=3][&reconnect_token=<tok>]`
Backward compatibility: All `PROTOCOL_VERSION = 2` JSON text frames (`sub`, `unsub`, `chat_sub`, `chat_unsub`, `roster_sub`, `roster_unsub`, `prime`, `hello`, `geom`, `out`, `err`, `end`, `roster_snapshot`, `roster_update`, `projection_update`, `queue_update`, `command_receipt`, `capabilities`) continue to work unmodified when a client does not opt into binary framing.

### 3.1 Connection Handshake & Heartbeat

1. **Server → Client immediately on upgrade (`hello`)**:
   ```json
   {
     "t": "hello",
     "protocol_version": 3,
     "broker_seq": 42,
     "version": "0.9.0",
     "reconnect_token": "rk_<32_url_safe_chars>",
     "reconnect_ttl_s": 60,
     "client_id": "cli_<16_hex>",
     "apc_nonce": "18446744073709551615",
     "server_capabilities": {
       "binary_frames": true,
       "ws_term_input": true,
       "since_seq_resume": true,
       "own_block_queue": true,
       "undo_close": true,
       "osc7501": true,
       "osc7577": true,
       "layout_sync": true,
       "ui_prompt": true,
       "audio_pcm": true,
       "zlib_snapshot": true
     }
   }
   ```
   *Note*: `apc_nonce` is serialized as a decimal string of an unsigned 64-bit integer (`0..2^64-1`) in JSON to avoid JS IEEE-754 `Number` precision loss above `2^53 - 1`.

2. **Client → Server optional capability negotiation (`welcome` / `client_hello`)**:
   ```json
   {
     "t": "client_hello",
     "protocol_version": 3,
     "reconnect_token": "rk_...",
     "client_id": "cli_...",
     "binary": true,
     "zlib": false
   }
   ```
   Server replies:
   ```json
   {
     "t": "welcome",
     "protocol_version": 3,
     "resumed": true,
     "client_id": "cli_...",
     "reconnect_token": "rk_<rotated>",
     "reconnect_ttl_s": 60,
     "apc_nonce": "<same_nonce_if_resumed_else_fresh>",
     "binary": true
   }
   ```
   - **60s Hold Semantics**: Abnormal socket drop retains `client_id` + `reconnect_token` + block ownership slots for `60s` (`connection_state: "lost"`). Normal WS Close `1000` releases immediately.
   - **Slow-Consumer Disconnect Policy**: If a client's outbound control/broker queue exceeds **8 MiB** (`8 * 1024 * 1024` bytes) or 512 frames, the server closes the WS with Close code `4008` (`"slow consumer > 8 MiB"`) so the client cleanly reconnects and runs `session.bootstrap`.

3. **Application-Level Heartbeat (`ping` / `pong`)**:
   - Required because browser JS cannot observe RFC 6455 opcode `0x9` Ping frames.
   - Client sends `{"t":"ping","ts":1734370000123}` every `15s` (decoupled from terminal data frames); expects `{"t":"pong","ts":1734370000123,"server_ts":1734370000125}` within `10s`, otherwise closes socket and triggers reconnect immediately.
   - Server also accepts `pong` and continues RFC 6455 `0x9` pings on a 15s timer.

### 3.2 Control Plane JSON Frames (Text Opcode `0x01`)

#### 1) 1-RTT `session.bootstrap` (Subscribe-Before-Snapshot, Zero Race)
- **Client → Server**:
  ```json
  {
    "t": "session.bootstrap",
    "req_id": "req_1",
    "after_seq": 0,
    "want_tickets": 8
  }
  ```
- **Server behavior**: Atomically registers subscriber in `ProjectionBroker` **BEFORE** taking the roster/activity/layout snapshot (guaranteeing `event.seq > snapshot_seq` for all subsequent events).
- **Server → Client**:
  ```json
  {
    "t": "session.bootstrap_ok",
    "req_id": "req_1",
    "seq": 105,
    "capabilities": { /* CapabilitiesManifest */ },
    "roster": { /* Roster */ },
    "activities": [ /* ActivityRecord[] */ ],
    "undoable": [ /* UndoableEntry[] */ ],
    "layout": { /* WorkspaceLayoutSync | null */ },
    "tunnels": [ /* TunnelSpec[] */ ]
  }
  ```

#### 2) Terminal Subscription (`sub` / `unsub`) with `sub_num` & `since_seq`
- **Client → Server**:
  ```json
  {
    "t": "sub",
    "id": "win-1|10.0.0.1/kore-dev",
    "sub_num": 1,
    "node_ip": "10.0.0.1",
    "name": "kore-dev",
    "window": null,
    "pane": null,
    "since_seq": 4820,
    "binary": true
  }
  ```
  - `sub_num`: Client-allocated `uint16` (`1..65535`) mapping string `id` ↔ binary header `sub_id` (`u16`). If omitted (`0` or absent), server uses legacy JSON `{"t":"out","id":...,"b64":...}` text frames (100% v2 compatible!).
  - `since_seq`: Last monotonic `seq` consumed by client for this session (`0` = fresh attach / full snapshot).
- **Server → Client on `since_seq` miss**: Sends binary `TERM_SEQ_GAP (0x06)` (or JSON `{"t":"seq_gap","id":...,"sub_num":1,"base_seq":5000,"requested_seq":4820}`) followed by fresh snapshot/replay. Client ONLY calls `term.reset()` on `TERM_SEQ_GAP` or fresh attach (`since_seq === 0`).

#### 3) Pipelined Terminal Input over WS (`term_input` / `term_input_ack`)
- **Client → Server (JSON fallback or binary `TERM_INPUT 0x03`)**:
  ```json
  {
    "t": "term_input",
    "id": "win-1|10.0.0.1/kore-dev",
    "sub_num": 1,
    "node_ip": "10.0.0.1",
    "name": "kore-dev",
    "client_seq": 17,
    "data_b64": "bHMK",
    "window": null,
    "pane": null
  }
  ```
  - Server enforces the exact same `koreops` allowlist (`protected_sessions`, `writable`, rate limit, audit ledger) as HTTP `/api/kore/input`, deduplicates per `(client_id, id, client_seq)` within a 64-entry ring so reconnect retries never double-type, and replies:
  ```json
  {
    "t": "term_input_ack",
    "id": "win-1|10.0.0.1/kore-dev",
    "sub_num": 1,
    "client_seq": 17,
    "ok": true,
    "error": ""
  }
  ```

#### 4) Per-Block Ownership Queue (`own_block` / `own_block_update`)
- **Client → Server**:
  ```json
  {
    "t": "own_block",
    "node_ip": "10.0.0.1",
    "name": "kore-dev",
    "action": "take",
    "cols": 140,
    "rows": 42,
    "pixel_w": 1120,
    "pixel_h": 756
  }
  ```
  `action`: `"take"` (preempt head of queue) | `"request"` (take only if unowned, else enqueue behind all `take` entries) | `"disown"` (release ownership).
- **Server → Client (`own_block_update`)**:
  ```json
  {
    "t": "own_block_update",
    "seq": 106,
    "session_key": "10.0.0.1/kore-dev",
    "owner_client_id": "cli_abc",
    "queue": ["cli_abc", "cli_def"],
    "cols": 140,
    "rows": 42
  }
  ```

#### 5) Undo Close (`undo_close` / `undo_close_update`)
- **Client → Server**:
  - Soft-close with grace period: `{"t":"undo_close","action":"close","node_ip":"10.0.0.1","name":"kore-dev","undoable_for_secs":60}` (`0` = kill immediately, clamped `0..600`, default `60`).
  - Revive live PTY: `{"t":"undo_close","action":"restore","undo_id":"undo_..."}`
- **Server → Client broadcast (`undo_close_update`)**:
  ```json
  {
    "t": "undo_close_update",
    "seq": 107,
    "entries": [
      {
        "undo_id": "undo_9f2a",
        "node_ip": "10.0.0.1",
        "name": "kore-dev",
        "entity_id": "session:01j...",
        "label": "dev",
        "provider": "claude",
        "cwd": "/data/work",
        "closed_at": 1734370000.0,
        "expires_at": 1734370060.0,
        "undoable_for_secs": 60
      }
    ]
  }
  ```

#### 6) OSC 7501 Activity Updates (`activity_update`)
- **Server → Client broadcast**:
  ```json
  {
    "t": "activity_update",
    "seq": 108,
    "session_key": "10.0.0.1/kore-dev",
    "records": [
      {
        "session_key": "10.0.0.1/kore-dev",
        "node_ip": "10.0.0.1",
        "name": "kore-dev",
        "id": "build/test",
        "state": "blocked",
        "kind": "permission",
        "progress": 65,
        "app": "claude",
        "title": "Allow bash command?",
        "msg": "rm -rf dist && npm run build",
        "priority": 100,
        "updated_at": 1734370012.4
      }
    ]
  }
  ```
  Priority order (higher = more urgent): `blocked` (`100`) > `error` (`80`) > `done` (`60`) > `working` (`40`) > `idle` (`10`).

#### 7) Cross-Client Human-in-the-Loop UI Prompts (`ui_prompt` / `ui_prompt_reply`)
- **Server → All Clients (`ui_prompt`)**:
  ```json
  {
    "t": "ui_prompt",
    "seq": 109,
    "prompt_id": "prm_01",
    "mode": "pick",
    "title": "Select deploy target",
    "placeholder": "Filter hosts...",
    "options": [{"value": "prod-a", "label": "prod-a (10.0.0.2)", "desc": "GPU node"}],
    "default_value": "",
    "timeout_s": 120,
    "session_key": "10.0.0.1/kore-dev"
  }
  ```
  (`mode`: `"input"` | `"pick"` | `"confirm"`).
- **Client → Server (`ui_prompt_reply`)**:
  ```json
  {
    "t": "ui_prompt_reply",
    "prompt_id": "prm_01",
    "cancelled": false,
    "value": "prod-a"
  }
  ```
- **Server → All Clients (`ui_prompt_resolved`)**:
  ```json
  {
    "t": "ui_prompt_resolved",
    "seq": 110,
    "prompt_id": "prm_01",
    "winner_client_id": "cli_abc",
    "cancelled": false
  }
  ```
  First responder wins; all other connected clients immediately dismiss the modal!

#### 8) Server-Side Layout, Theme & Keybinding Sync (`layout_sync`)
- **Client → Server** (or `PUT /api/kore/layout`):
  ```json
  {
    "t": "layout_sync",
    "revision": 12,
    "profile": "default",
    "payload": {
      "workspaces": {},
      "workspaceOrder": [],
      "activeWorkspaceId": "",
      "dockPosition": "left",
      "chromeVisibility": "always",
      "density": "comfortable",
      "themeId": "merino-dark",
      "keybindings": {},
      "terminalSettings": {}
    }
  }
  ```
- **Server → Other Clients broadcast**:
  ```json
  {
    "t": "layout_sync",
    "seq": 111,
    "revision": 13,
    "profile": "default",
    "origin_client_id": "cli_abc",
    "payload": { /* same shape */ }
  }
  ```

#### 9) Remote OAuth / URL Open Notification (`open_url`)
- **Server → Active Clients**:
  ```json
  {
    "t": "open_url",
    "seq": 112,
    "url": "https://accounts.example.com/oauth?redirect_uri=http://127.0.0.1:43210/cb",
    "tunnel_id": "tun_oauth_1",
    "local_port": 43210,
    "node_ip": "10.0.0.2",
    "session_key": "10.0.0.2/kore-dev"
  }
  ```

---

### 3.3 Binary WebSocket Data Plane (RFC 6455 Opcode `0x02`)

Every binary WS frame uses a **12-byte big-endian fixed header** (`struct.pack("!BBHQ", version, frame_type, sub_id, seq)`) followed by raw `payload` bytes:

```
 0               1               2               3
+---------------+---------------+-------------------------------+
| version (u8=1)| ftype (u8)    |         sub_id (u16 BE)       |
+---------------+---------------+-------------------------------+
|                     seq (u64 BE, high 32)                     |
+---------------------------------------------------------------+
|                     seq (u64 BE, low 32)                      |
+---------------------------------------------------------------+
|                     payload (0 .. N bytes)                    |
+---------------------------------------------------------------+
```

| `ftype` | Constant | Direction | `seq` Meaning | `payload` Format |
|---|---|---|---|---|
| `0x01` | `TERM_DATA` | S → C | Monotonic PTY `EventRing` seq | Raw UTF-8/VT terminal bytes (zero base64, zero-copy `Uint8Array(buf, 12)` in browser) |
| `0x02` | `TERM_SNAPSHOT` | S → C | Snapshot high-water `seq` | Viewport-first TLV stream: `[u8 flags (bit0=zlib)][u16 cols][u16 rows][u16 cx][u16 cy][u8 mode_bits][u32 viewport_len][viewport_bytes][u32 scrollback_len][scrollback_bytes]` (if `flags & 1`, body after `flags` is `zlib.compress()`'d) |
| `0x03` | `TERM_INPUT` | C → S | Client monotonic `client_seq` | Raw UTF-8/VT input bytes typed/pasted by user (no hex encoding!) |
| `0x04` | `TERM_RESUME_REQ` | C → S | Last consumed `since_seq` | UTF-8 JSON `{"id":"...","node_ip":"...","name":"..."}` (optional if `sub_id` already bound) |
| `0x05` | `TERM_RESUME_ACK` | S → C | Server current `head_seq` | UTF-8 JSON `{"resumed":true,"replayed_from":N,"cols":C,"rows":R}` |
| `0x06` | `TERM_SEQ_GAP` | S → C | Server `base_seq` (oldest available) | UTF-8 JSON `{"requested_seq":M,"base_seq":B,"reason":"ring_evicted"}` — signals client to `term.reset()` and await `TERM_SNAPSHOT` |
| `0x07` | `TERM_APC_EVENT` | S → C | Monotonic `seq` | Raw UTF-8 APC frame: `ESC _ kore1;<u64_nonce_dec>;<json> ESC \` (or direct `[u64_be nonce][utf8 json]` verified against `hello.apc_nonce` so untrusted stdout can NEVER forge resize/exit/theme/osc7501 events!) |
| `0x08` | `AUDIO_PCM` | C ↔ S | Monotonic audio frame seq | `[u8 codec (1=pcm16k_mono, 2=pcm48k_stereo)][u8 dir (0=mic_up, 1=spk_down)][raw int16 LE PCM samples]` |

**Endianness & JS safety**:
- Header uses **Big-Endian (`!BBHQ`)** matching JS `DataView.getUint8` / `getUint16(2, false)` / `getBigUint64(4, false)`.
- In JS, `seq` is read via `BigInt` (`Number(view.getBigUint64(4, false))` is exact up to `2^53 - 1`, sufficient for >285M years at 1000 events/s).
- `mode_bits` in `TERM_SNAPSHOT`: `bit0=alt_screen`, `bit1=cursor_visible`, `bit2=mouse_any`, `bit3=mouse_sgr`, `bit4=bracketed_paste`, `bit5=canonical_echo` (hint for optional canonical-only predictive echo).

---

## 4. Python Module Interfaces (100% Stdlib Only)

### 4.1 `src/kore/protocols/` (Owned by `pty-core-eng`)

#### `src/kore/protocols/osc7501.py`
Exact compliance with REX `OSC 7501` specification:
- Format: `OSC 7501 ; key=value:key=value (BEL | ST)` (`\x1b]7501;...\x07` or `\x1b]7501;...\x1b\\`).
- Probe query: `OSC 7501 ; ? ST` (parser detects probe and signals capability support).
- **Exact 7 fields**: `state` (required: `idle|working|done|blocked|error|clear`), `id` (optional hierarchical path ≤8 levels, ≤128 B), `kind` (only valid when `state=="blocked"`: `permission|question|auth`), `progress` (only valid when `state in ("working","blocked")`: int `0..100`), `app` (≤32 B), `title` (base64 UTF-8, decoded ≤192 B), `msg` (base64 single-line UTF-8, decoded ≤2048 B).
- **Hard security/resource limits**: max raw sequence `4096` bytes; max `256` active records per terminal (LRU eviction); strip/reject C0/C1 control chars (`U+0000..001F`, `0x7F`, `0x80..009F`) and Unicode BiDi override codepoints (`U+202A..202E`, `U+2066..2069`, `U+200E..200F`, `U+061C`); auto-clear `working`/`blocked` on `OSC 133;A` prompt mark or child process exit while preserving `done`/`error` until acked; suppress legacy `OSC 9;4` once any `OSC 7501` record is observed.
- **Public API**:
  ```python
  PRIORITY_RANK: dict[str, int]  # blocked=100, error=80, done=60, working=40, idle=10

  @dataclass
  class Osc7501Record:
      id: str
      state: str
      kind: str = ""
      progress: int | None = None
      app: str = ""
      title: str = ""
      msg: str = ""
      updated_at: float = 0.0
      def to_dict(self, *, session_key: str = "", node_ip: str = "", name: str = "") -> dict[str, Any]: ...

  class Osc7501Tracker:
      def __init__(self, *, max_records: int = 256) -> None: ...
      def feed_bytes(self, data: bytes) -> list[Osc7501Record]: ...  # streaming parser (handles split chunks across reads + OSC 133;A + OSC 9;4)
      def on_process_exit(self, exit_code: int) -> list[Osc7501Record]: ...
      def clear_ack(self, record_id: str | None = None) -> None: ...
      def records(self) -> list[Osc7501Record]: ...
      def highest_priority(self) -> Osc7501Record | None: ...
      @property
      def osc7501_seen(self) -> bool: ...
  ```

#### `src/kore/protocols/osc7577.py`
Exact compliance with verified REX `OSC 7577` specification:
- Format: `OSC 7577 ; key=value:...:mac=<64-lowercase-hex> ST`.
- **Exact 7 fields**: `pid` (required int), `time` (required int Unix epoch, must be within `±60s` and monotonically non-decreasing per session), `mac` (required, MUST be last field, `[0-9a-f]{64}`), `argv` (base64 comma-separated args, mutually exclusive with `clear=1`), `clear` (`1`, mutually exclusive with `argv`), `cwd` (optional base64 abs path), `need` (optional comma-separated deps).
- **CRITICAL CRYPTOGRAPHIC SPEC**: `mac` is **NOT HMAC (RFC 2104)** — it is **suffix-keyed plain SHA-256**:
  ```python
  expected = hashlib.sha256(f"{body_before_mac}:{token}".encode("utf-8")).hexdigest()
  ok = hmac.compare_digest(mac, expected)
  ```
- **Trust Engine**: Fail-closed by default. Requires explicit `ResumeTrustRule` match (allowed `cwd` prefixes, allowed binary names, forbidden/stripped flags — built-in `claude` rule strips `--dangerously-skip-permissions` / `--allow-dangerously-skip-permissions`), verifies PID start time via `/proc/<pid>/stat` (Linux) when live, rejects `.` in `PATH`, blocks crash-loop double-resume, refuses when running as disabled root policy or invalid config, and redacts `argv` in broadcast events.
- **Public API**:
  ```python
  @dataclass
  class ResumeIntent:
      pid: int
      timestamp: int
      argv: list[str]
      cwd: str = ""
      need: list[str] = field(default_factory=list)
      pid_start_ticks: int = 0
      verified: bool = False

  @dataclass
  class ResumeTrustRule:
      name: str
      binaries: tuple[str, ...]
      allowed_cwd_roots: tuple[str, ...] = ()
      strip_flags: tuple[str, ...] = ()
      deny_flags: tuple[str, ...] = ()

  def compute_osc7577_mac(body_before_mac: str, token: str) -> str: ...
  def parse_and_verify_osc7577(raw_payload: str, *, token: str, now: float | None = None, last_time: int = 0) -> ResumeIntent | None: ...
  def evaluate_resume_trust(intent: ResumeIntent, rules: list[ResumeTrustRule]) -> tuple[bool, list[str], str]: ...
  # returns (allowed, sanitized_argv, reason)
  ```

#### `src/kore/protocols/binary_wire.py`
```python
WIRE_VERSION = 1
HEADER_FMT = "!BBHQ"
HEADER_SIZE = 12

FTYPE_TERM_DATA = 0x01
FTYPE_TERM_SNAPSHOT = 0x02
FTYPE_TERM_INPUT = 0x03
FTYPE_TERM_RESUME_REQ = 0x04
FTYPE_TERM_RESUME_ACK = 0x05
FTYPE_TERM_SEQ_GAP = 0x06
FTYPE_TERM_APC_EVENT = 0x07
FTYPE_AUDIO_PCM = 0x08

def pack_frame(ftype: int, sub_id: int, seq: int, payload: bytes = b"") -> bytes: ...
def unpack_frame(raw: bytes) -> tuple[int, int, int, int, bytes]: ...  # (version, ftype, sub_id, seq, payload)
def encode_snapshot(cols: int, rows: int, cx: int, cy: int, mode_bits: int,
                    viewport: bytes, scrollback: bytes = b"", *, compress: bool = False) -> bytes: ...
def decode_snapshot(payload: bytes) -> dict[str, Any]: ...
def encode_apc_event(nonce: int, event: dict[str, Any]) -> bytes: ...  # ESC _ kore1;<nonce>;<json> ESC \
def decode_apc_event(raw: bytes, expected_nonce: int) -> dict[str, Any] | None: ...
def generate_apc_nonce() -> int: ...  # secrets.randbits(64)
```

#### `src/kore/protocols/machine_id.py`
```python
def get_machine_id() -> str: ...  # /etc/machine-id -> /var/lib/dbus/machine-id -> kern.hostuuid -> stable hostname hash
def is_shared_filesystem(path: str, *, mounts_path: str = "/proc/mounts") -> bool: ...
def resolve_sharded_state_dir(base_dir: str, *, mounts_path: str = "/proc/mounts") -> str: ...
# When base_dir is on NFS/GPFS/Lustre/CIFS/SMB, returns `<base_dir>/machines/<machine_id>` (mode 0700)
# while keeping shared config files at `<base_dir>/config.json`.
```

#### `src/kore/protocols/entity_ids.py`
```python
def new_entity_id(kind: str) -> str: ...  # e.g. "session:<uuid4_hex[:20]>", "block:...", "node:..."
class EntityRegistry:
    def __init__(self, path: str) -> None: ...
    def ensure(self, kind: str, key: str, *, label: str = "") -> str: ...
    def resolve(self, entity_id: str) -> dict[str, Any] | None: ...
    def key_to_id(self, kind: str, key: str) -> str | None: ...
    def set_label(self, entity_id: str, label: str) -> bool: ...
```

---

### 4.2 `src/kore/backends/native_pty.py` & `router.py` Extensions (Owned by `pty-core-eng`)

1. **`NativePtyTap` & `PtyDaemon` `stream` op (`since_seq` + `seq_gap`)**:
   - `NativePtyTap(..., since_seq: int = 0)` sends `{"op":"stream","session":...,"since_seq":since_seq,"client_id":...}` to `PtyDaemon`.
   - `PtyDaemon` checks `EventRing.events_since(since_seq)`:
     - If `truncated` (`since_seq > 0 and since_seq < ring.base_seq`), sends `{"type":"seq_gap","requested_seq":since_seq,"base_seq":ring.base_seq}` before replaying available ring bytes.
     - Every output event emitted carries its exact monotonic `seq`.
   - **`in_process_tap(session: str, *, since_seq: int = 0, runtime_dir: str | None = None) -> NativePtyTap`**: Factory allowing `server.py` to attach directly to local `PtyDaemon` Unix socket inside the server process (zero `koreops.py tap` subprocess fork!).
2. **Per-Block Ownership Queue (`own_block`)**:
   - Daemon ops: `pty_own_block` (`session`, `client_id`, `action="take"|"request"|"disown"`, `cols`, `rows`), `pty_client_disconnect` (`client_id`, `grace_s=60.0`).
   - Only current queue head's `cols`/`rows` invoke `TIOCSWINSZ`. Disconnected head holds slot for `grace_s` unless preempted by `take`, then hands off to next queued client.
3. **Undo Close (`undoable_for_secs`)**:
   - Daemon op `pty_close` accepts `undoable_for_secs: int = 0` (clamped `0..600`; GUI default `60`). When `> 0`, session transitions to `status = "undoable"`, keeps PTY process + `EventRing` alive until `expires_at`, then reaps via selector timer.
   - Daemon ops: `pty_undo_close` (`undo_id` or `session`) restores `status = "running"`; `pty_list_undoable` returns active grace entries.
4. **Performance & Safety Hardening in `PtyDaemon`**:
   - **Coalescer**: Meta-events (OSC 7501/title/bell) rate-limited/coalesced to `<= 10/s` per session.
   - **Bounded VT Query Reply Queue**: Cap pending write-back queue at `64 KiB` so `cat /dev/urandom` or DA/DSR flood never OOMs.
   - **Opt-in `systemd` cgroup OOM isolation**: When `KORE_PTY_SYSTEMD_SCOPE=1` and `systemd-run --user --scope` is available, wrap spawned PTY command in a per-session transient scope (`kore-pty-<session>.scope`).
   - **Inline `OSC 7501` & `OSC 7577` hooks**: Feed PTY output bytes into `Osc7501Tracker` + `OSC 7577` parser (using per-session secret `KORE_OSC7577_TOKEN` injected into child env) and expose `pty_activity` / `pty_resume_intent` ops.

---

### 4.3 `src/kore/multihost/` (Owned by `multihost-eng`)

#### `src/kore/multihost/reverse_ws.py`
- **Pure-stdlib RFC 6455 WS client + server multiplexer** enabling `kore client --reverse --server <ws(s)://host:8198> --token <KORE_AGENT_TOKEN>` with zero inbound ports on the client node (NAT/firewall friendly!).
- Optional TLS via stdlib `ssl.create_default_context()` (`KORE_AGENT_TLS_CA`, `KORE_AGENT_TLS_CERT`, `KORE_AGENT_TLS_KEY`, `KORE_AGENT_TLS_INSECURE`).
- Multiplexed envelope over `/ws/agent`:
  - `{"t":"agent_hello","node_ip":"...","hostname":"...","token":"...","version":"...","sessions":[...]}`
  - `{"t":"rpc_req","req_id":"...","op":"exec"|"runtime"|"ports"|"upload","params":{...}}` → `{"t":"rpc_res","req_id":"...","ok":true,"result":{...}}`
  - `{"t":"tap_open","stream_id":"...","session":"...","since_seq":0,"window":null,"pane":null}` → `{"t":"tap_frame","stream_id":"...","kind":"r"|"o"|"g"|"h"|"e"|"s","seq":N,"payload":"..."}` + `{"t":"tap_close","stream_id":"..."}`
  - `{"t":"tunnel_open","tun_id":"...","target_host":"127.0.0.1","target_port":3000}` / `tunnel_data` / `tunnel_close` (TCP stream multiplexing for remote port forwarding + `_wview`!).
- **Public Server Hub API**:
  ```python
  class ReverseAgentHub:
      def register_connection(self, node_ip: str, conn: ReverseAgentConn) -> None: ...
      def unregister_connection(self, node_ip: str, conn: ReverseAgentConn) -> None: ...
      def has_node(self, node_ip: str) -> bool: ...
      def list_nodes(self) -> list[dict[str, Any]]: ...
      def rpc(self, node_ip: str, op: str, params: dict[str, Any], *, timeout: float = 30.0) -> dict[str, Any]: ...
      def open_tap(self, node_ip: str, session: str, *, since_seq: int = 0, window: int | None = None, pane: int | None = None) -> Iterator[tuple[str, int, str]]: ...
      def open_tcp_tunnel(self, node_ip: str, target_host: str, target_port: int, *, timeout: float = 10.0) -> ReverseTunnelStream: ...

  def get_reverse_hub() -> ReverseAgentHub: ...  # process-wide singleton
  ```
- **Direct HTTP Keep-Alive Pool (`AgentHttpPool`)**: Thread-safe `http.client.HTTPConnection` / `HTTPSConnection` connection pool replacing unpooled `urllib.request.urlopen()` in `kore-bridge.py` (`max_per_host=8`, auto-retry once on `RemoteDisconnected` / stale keep-alive socket).

#### `src/kore/multihost/ssh_bootstrap.py`
```python
@dataclass
class SshHostConfig:
    alias: str
    hostname: str
    user: str = ""
    port: int = 22
    identity_files: list[str] = field(default_factory=list)
    proxy_jump: str = ""
    proxy_command: str = ""

def parse_ssh_config(path: str = "~/.ssh/config") -> dict[str, SshHostConfig]: ...
def short_control_socket(alias: str, runtime_dir: str) -> str: ...  # guaranteed < 96 bytes (avoids 104B sun_path limit)
def build_bootstrap_plan(ssh_uri: str, *, server_url: str, agent_token: str, reverse: bool = True, offline_tarball: str = "") -> list[str]: ...
def bootstrap_remote_host(ssh_uri: str, *, server_url: str, agent_token: str, reverse: bool = True, dry_run: bool = False, offline_tarball: str = "") -> dict[str, Any]: ...
```

#### `src/kore/multihost/port_tunnel.py`
```python
def list_listening_ports_linux() -> list[dict[str, Any]]: ...  # pure /proc/net/tcp + tcp6 + /proc/<pid>/comm (stdlib)

@dataclass
class TunnelRecord:
    tunnel_id: str
    node_ip: str
    direction: str  # "L" | "R"
    bind_host: str
    bind_port: int
    target_host: str
    target_port: int
    state: str      # "active" | "away" | "orphaned" | "stopped"
    created_at: float
    ephemeral_oauth: bool = False

class PortTunnelManager:
    def create_tunnel(self, node_ip: str, *, direction: str, bind_port: int, target_host: str, target_port: int, ephemeral_oauth: bool = False) -> TunnelRecord: ...
    def close_tunnel(self, tunnel_id: str) -> bool: ...
    def list_tunnels(self) -> list[dict[str, Any]]: ...
    def virtual_ssh_auth_sock(self, session_key: str) -> str: ...  # per-session virtual SSH_AUTH_SOCK path
    def bind_ssh_agent(self, session_key: str, target_sock: str | None) -> bool: ...
```

#### `src/kore/multihost/kore_open.py`
- Injected via `BROWSER=kore-open` (or `python3 .../kore_open.py`) inside Kore sessions.
- Detects OAuth `localhost:<port>` / `127.0.0.1:<port>` redirect parameters, calls server `POST /api/kore/open-url` to spin up an ephemeral reverse/local tunnel and emit `open_url` over WS so the user's local browser opens and completes OAuth, then auto-tears down the tunnel after callback or TTL (`180s`).

#### `src/kore/multihost/device_policy.py`
```python
@dataclass(frozen=True)
class DevicePolicy:
    enforced: bool = False
    allow_remote_access: bool = True
    allow_anonymous: bool = False
    allow_resume_trust: bool = True
    min_version: str = ""
    allowed_nodes: tuple[str, ...] = ()
    error: str = ""  # non-empty => FAIL-CLOSED!

def load_device_policy(path: str | None = None) -> DevicePolicy: ...
# Fail-closed rules: if policy file exists and is a symlink, not owned by root (uid 0 when euid==0 or enforced),
# group/world-writable (mode & 0o022), or invalid JSON/JSONC -> returns DevicePolicy(enforced=True, allow_remote_access=False, error=...).
```

---

## 5. New REST, Agent WS & CLI Endpoints (Owned by `server-proto-eng` + `multihost-eng`)

All `/api/kore/*` endpoints follow existing Kore auth rules (`Authorization: Bearer <WB_TOKEN>` for writes; `?token=` allowed on GET/WS).

| Method & Path | Purpose | Request / Response Shape |
|---|---|---|
| `GET /api/help` | Machine-readable self-describing API catalog (for `kore api` & agents) | `{"ok":true,"protocol_version":3,"version":"...","endpoints":[{method,path,summary,params,returns}], "ws_frames":[...]}` |
| `GET /llms.txt` | Plain-text LLM-optimized Kore usage & API guide (open or token-authed) | `text/plain; charset=utf-8` concise reference for Claude/Codex/AGY/Pi |
| `GET /ws/agent` | Outbound reverse-connected client agent WS (`Authorization: Bearer <KORE_AGENT_TOKEN>`) | RFC 6455 upgrade handled by `ReverseAgentHub` (`multihost/reverse_ws.py`) |
| `GET /api/kore/layout` | Fetch server-persisted workspace layout, theme & keybindings | `?profile=default` → `{"ok":true,"revision":N,"payload":{...}}` |
| `POST /api/kore/layout` | Save workspace layout & broadcast `layout_sync` to other devices | `{"profile":"default","revision":N,"payload":{...}}` → `{"ok":true,"revision":N+1}` |
| `POST /api/kore/upload` | Streaming binary/base64 file upload to remote session `cwd` (bypasses 128 KiB `MAX_ARG_STRLEN`; atomic staging; 2 GiB/term quota; strips BiDi/zero-width chars from filename) | Headers/JSON `{node_ip, name, filename, cwd}` + binary or chunked body → `{"ok":true,"remote_path":"/abs/path","escaped_path":"'/abs/path'","bytes":N}` |
| `GET /api/kore/ports` | Discover listening dev ports on ANY node (`?node_ip=<ip>`, defaults to self) | `{"ok":true,"node_ip":"...","ports":[{"port":3000,"host":"127.0.0.1","process":"node","pid":1234}]}` |
| `GET /api/kore/tunnels` | List active port tunnels across cluster | `{"ok":true,"tunnels":[TunnelRecord...]}` |
| `POST /api/kore/tunnels` | Create or close a port tunnel (`action: "create"|"close"`) | `{"action":"create","node_ip":"...","direction":"L","bind_port":0,"target_host":"127.0.0.1","target_port":3000}` → `{"ok":true,"tunnel":{...}}` |
| `GET /api/kore/undo-close` | List live PTYs currently in undo-close grace window | `{"ok":true,"entries":[UndoableEntry...]}` |
| `POST /api/kore/undo-close` | Soft-close (`action:"close"`) or revive (`action:"restore"`) | `{"action":"restore","undo_id":"undo_..."}` → `{"ok":true,"session":{...}}` |
| `GET /api/kore/activity` | Cross-host aggregated OSC 7501 + hook activity feed (sorted by priority) | `{"ok":true,"records":[ActivityRecord...]}` |
| `POST /api/kore/activity` | Ack/clear/mute an activity record (`action:"ack"|"clear"|"mute"`) | `{"action":"ack","session_key":"...","id":"..."}` → `{"ok":true}` |
| `POST /api/kore/ui-prompt` | Trigger a cross-client `ui_prompt` (`input`/`pick`/`confirm`) and block until first client replies or timeout | `{"mode":"pick","title":"...","options":[...],"timeout_s":60}` → `{"ok":true,"value":"...","cancelled":false,"winner_client_id":"..."}` |
| `POST /api/kore/open-url` | Invoked by `BROWSER=kore-open` on remote node to trigger OAuth auto-tunnel + browser open | `{"node_ip":"...","session":"...","url":"..."}` → `{"ok":true,"tunnel_id":"...","open_url":"..."}` |
| `GET /api/kore/audio` / `POST /api/kore/audio` | Query/toggle remote audio block capability (`AUDIO_PCM 0x08` over WS) | `{"ok":true,"enabled":bool,"codec":"pcm16k_mono"}` |

### New JSON-First CLI Subcommands (`src/kore/cli.py`, Owned by `server-proto-eng`)
Every subcommand supports `--json` for machine consumption and reads `KORE_SERVER_URL` + `KORE_WB_TOKEN` (auto-injected into Kore PTYs alongside `KORE_BLOCK`, `KORE_SESSION`, `BROWSER=kore-open`):
- `kore run [--node IP] [--cwd DIR] [--name NAME] -- <cmd...>` — start command in a session/block, print `entity_id` + `session_key`.
- `kore wait <session> [--timeout S]` — block until session/command exits and forward exit code verbatim.
- `kore capture <session> [--lines N] [--ansi]` — capture viewport + scrollback.
- `kore send <session> <text> [--submit]` — atomic bracketed-paste + optional Enter (serialized under session lock).
- `kore events [--follow] [--after-seq N]` — stream NDJSON control & OSC 7501 events.
- `kore cp <src> <dst>` — atomic file copy (`local -> node:/path` or `node:/path -> local`) via `/api/kore/upload` / fs stream.
- `kore api [list | describe <endpoint> | call <METHOD> <PATH> [JSON]]` — self-describing API client backed by `/api/help`.
- `kore skill setup [--agent claude|codex|opencode|pi|agy|all] [--session-naming]` — idempotently installs Kore agent skill + hooks.
- `kore node add ssh://<host> [--reverse] [--dry-run] [--tarball FILE]` — parses `~/.ssh/config`, previews commands, bootstraps remote agent.
- `kore open <url>` — `BROWSER=kore-open` entry point.

---

## 6. Frontend Shared TypeScript Seams (`term-ux-eng` ↔ `ui-layout-eng`)

These exact interfaces and DOM CustomEvents decouple `term-ux-eng` and `ui-layout-eng` so both compile independently and integrate seamlessly on merge.

### 6.1 `TerminalView` Props (`src/components/terminal/TerminalView.tsx`)
Owned by `term-ux-eng`, rendered by `ui-layout-eng` (`TabGroupPanel.tsx`, `FloatingPanesLayer.tsx`, `QuickTerminalOverlay.tsx`):
```ts
export interface TerminalViewProps {
  nodeIp: string
  name: string
  writable: boolean
  winId: string
  window?: number
  pane?: number
  focused?: boolean
  visible?: boolean          // NEW (default true): when false for >15s, pauses WS sub & resumes via since_seq on return
  mobile?: boolean
  reloadKey?: number
  statusBar?: ReactNode
  cwd?: string               // NEW: target cwd for drag-drop / paste file uploads
  onProgramBgChange?: (bgHex: string | null) => void  // NEW: for Fill-with-program-colors card padding sync
  onActivityEvent?: (records: ActivityRecord[]) => void
}
```
*Backward compatibility*: All new props are optional with safe defaults (`visible = true`).

### 6.2 `kws` Control & Binary Extension (`src/lib/term/kws.ts`)
Owned by `term-ux-eng`, consumed by `ui-layout-eng` (`client-runtime.ts`, `pane/store.ts`):
```ts
// kws maintains full compatibility with existing methods (connected, sub, unsub, subChat, unsubChat, subControl, unsubControl)
// and adds:
export interface KwsV3Api {
  clientId(): string
  protocolVersion(): number
  pingRttMs(): number | null
  sendControl(frame: Record<string, unknown>): boolean
  sendTermInput(id: string, nodeIp: string, name: string, data: string, opts?: { window?: number; pane?: number }): number // returns client_seq
  ownBlock(nodeIp: string, name: string, action: 'take' | 'request' | 'disown', dims?: { cols: number; rows: number }): boolean
  sendBinary(ftype: number, subId: number, seq: number, payload: Uint8Array): boolean
  onBinary(subId: number, handler: (ftype: number, seq: number, payload: Uint8Array) => void): () => void
  forceReconnect(): void
}
```
And `KwsControlHandlers` (`subControl`) continues delivering ALL server control frames (`hello`, `welcome`, `session.bootstrap_ok`, `roster_snapshot`, `roster_update`, `projection_update`, `queue_update`, `command_receipt`, `capabilities`, `activity_update`, `own_block_update`, `undo_close_update`, `ui_prompt`, `ui_prompt_resolved`, `layout_sync`, `open_url`) to `onFrame(frame)`.

### 6.3 Cross-Pane Window CustomEvents (Zero Direct Circular Imports)
Both `term-ux-eng` and `ui-layout-eng` communicate across component boundaries using these typed `window` CustomEvents:

| Event Name | Emitter | Listener | `detail` Payload |
|---|---|---|---|
| `kore:term-search-open` | `ui-layout-eng` (`App.tsx` `⌘F` when terminal focused) | `term-ux-eng` (`TerminalView.tsx` focused instance) | `{ winId?: string }` |
| `kore:term-copy-mode-toggle` | `ui-layout-eng` (`App.tsx` `⇧⌘C` / CommandPalette) | `term-ux-eng` (`TerminalView.tsx` focused instance) | `{ winId?: string }` |
| `kore:term-insert-text` | `ui-layout-eng` (`PathBrowserDialog.tsx` `Option+Enter`) | `term-ux-eng` (`TerminalView.tsx` focused instance) | `{ text: string; winId?: string }` |
| `kore:undo-close-trigger` | `term-ux-eng` (`MobileInput.tsx` Shake-to-Undo) & `ui-layout-eng` (`⌘⇧T`) | `ui-layout-eng` (`App.tsx` / `paneStore`) | `{ undoId?: string }` |
| `kore:activity-open` | `term-ux-eng` / `ui-layout-eng` | `ui-layout-eng` (`ActivityModeDrawer.tsx`) | `{ filter?: 'all' | 'blocked' | 'done' }` |
| `kore:quick-terminal-toggle` | `ui-layout-eng` (hotkey / palette) | `ui-layout-eng` (`QuickTerminalOverlay.tsx`) | `{ nodeIp?: string }` |
| `kore:notify-sound` | `ui-layout-eng` (`activity.ts`) | `term-ux-eng` (`audio-bridge.ts`) | `{ sound: 'attention'|'warning'|'error'|'success'|'ready'|'loading'|'tap'; volume?: number }` |
| `kore:open-command-palette` | *(existing)* | `CommandPalette.tsx` | `undefined` |
| `kore:open-shortcuts-dialog` | *(existing)* | `App.tsx` | `undefined` |

### 6.4 Shared Data Shapes (`ActivityRecord`, `UndoableEntry`, `TerminalThemeMeta`)
```ts
export type ActivityState = 'blocked' | 'error' | 'done' | 'working' | 'idle'
export type ActivityBlockedKind = 'permission' | 'question' | 'auth'

export interface ActivityRecord {
  session_key: string
  node_ip: string
  name: string
  id: string
  state: ActivityState
  kind?: ActivityBlockedKind | ''
  progress?: number | null
  app?: string
  title?: string
  msg?: string
  priority: number
  updated_at: number
}

export interface UndoableEntry {
  undo_id: string
  node_ip: string
  name: string
  entity_id?: string
  label?: string
  provider?: string
  cwd?: string
  closed_at: number
  expires_at: number
  undoable_for_secs: number
}
```

### 6.5 Terminal Settings Export Seam (`src/lib/term/settings.ts` & `themes.ts`)
`term-ux-eng` exports these functions for `ui-layout-eng`'s `SettingsMenu.tsx` and `CommandPalette.tsx`:
- `themeIdGet() / themeIdSet(id: string)`
- `forceThemePaletteGet() / forceThemePaletteSet(on: boolean)`
- `minContrastGet() / minContrastSet(ratio: number)` (default `4.5`, `1` = off)
- `cursorShaderGet() / cursorShaderSet(mode: 'off'|'warp'|'sweep'|'comet'|'blaze'|'gradient')`
- `copySheenGet() / copySheenSet(on: boolean)`
- `predictiveEchoGet() / predictiveEchoSet(on: boolean)`
- `undoableForSecsGet() / undoableForSecsSet(secs: number)` (`0..300`, default `60`)
- `soundVolumeGet() / soundVolumeSet(vol: number)` (`0..1`)
- `listThemes()` & `importThemeText(raw: string, format: 'ghostty'|'itermcolors')` from `@/lib/term/themes`
- `broadcastTerminalSettings()` (existing in `terminal.ts`, extended to propagate theme/contrast/shader/mouse/font live).

---

## 7. Security, Performance & Correctness Invariants Checklist

Every stream MUST verify its changes against these non-negotiable gates before reporting `[done]`:

1. **Zero non-stdlib Python imports** anywhere in `src/kore/`.
2. **OSC 7577 MAC** MUST be suffix-keyed plain SHA-256 (`SHA256(body_before_mac + ":" + token)`), NEVER HMAC-SHA256; trust rules MUST fail closed and strip `--dangerously-skip-permissions`.
3. **APC 64-bit Nonce** MUST be checked on every `TERM_APC_EVENT (0x07)` frame; untrusted PTY stdout MUST NEVER trigger client resize/exit/theme/control actions.
4. **Device Policy (`device_policy.py`)** MUST fail closed on symlink, group/world-writable permissions, or malformed JSON/JSONC.
5. **Two Token Domains Preserved**: `WB_TOKEN` (browser ↔ server) NEVER authorizes `/ws/agent` or client `/exec`; `KORE_AGENT_TOKEN` NEVER authorizes browser `/api/kore/*` writes.
6. **NFS/GPFS Hot-Read Discipline**: Zero synchronous `open()`/`fsync()` to `~/.kore/` on any poll/WS hot path; use `machine_id.resolve_sharded_state_dir()` for shared homes.
7. **Unfocused Pane Full Brightness**: `TabGroupPanel.tsx` and `index.css` MUST NOT apply `opacity < 1` or dimming overlays to unfocused terminal panes; focus cue = uniform `1px currentColor` gliding frame.
8. **Backward Compatibility**: Existing `v2` clients and tests (`test_contracts.py`, `test_transport.py`, `test_orchestration_and_broker.py`, `test_native_pty.py`, `test_fs_api.py`, `test_leakscan.py`) MUST stay green.
9. **Clean Leakscan**: Zero internal domain names, IPs, usernames, or proprietary identifiers committed anywhere in `src/`, `docs/`, or `tests/`.
