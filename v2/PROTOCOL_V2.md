# Kore v2 Native Protocol & API Contract (Authoritative Single Source of Truth)

All 4 layers (`kore-proto`, `kore-daemon`, `kore-cli`, `web/`) MUST adhere strictly to this contract. Zero v0.8.1 backward-compatibility shims.

---

## 1. Transport & Auth

- **HTTP + WS Endpoint**: TCP `--bind 0.0.0.0:8198` (default) AND local `0600` Unix Domain Socket `<runtime_dir>/daemon.sock`.
- **Auth**:
  - Over TCP: `Authorization: Bearer <token>` (RFC 9110 case-insensitive) OR `?token=<token>` (for WS / SSE / download / img). Constant-time comparison (`ct_eq`).
  - Over local `0600` UDS (`daemon.sock`): implicitly trusted (OS file-mode auth; token optional).
- **Multi-Host Routing**: Any endpoint accepting `node_ip` (query param or JSON field) transparently proxies to the matching online peer in `ClusterRegistry` when `node_ip` is non-empty and `!= self_ip`.

---

## 2. Unified Binary WebSocket Protocol (`/ws`)

Single WS endpoint `/ws` serving Web UI, CLI, and future native iOS/macOS clients.

### 2.1 12-Byte Big-Endian Binary Header (`!BBHQ`)
`[u8 version=1][u8 ftype][u16 sub_id BE][u64 seq BE][payload...]`

| `ftype` | Name | Direction | Payload |
|---|---|---|---|
| `0x01` | `TERM_DATA` | S → C | Raw PTY UTF-8/VT bytes (`seq` = monotonic byte offset) |
| `0x02` | `TERM_VIEWPORT` | S → C | `KORESNP1` binary snapshot (`[8B magic "KORESNP1"][u8 flags: bit0=zlib][u32 crc32 BE][payload]`). Payload is JSON `ViewportSnapshot` (compact: `size`, `cursor` with real DECSCUSR `style` 1..6, `mode_bits`, `seq`, `scrollback_lines`, `title`, `cwd`, `viewport_ansi`, `scrollback_ansi=""`, and optional libghostty-generated `restore_ansi` state trailer). Trailing blank rows are trimmed! When negotiated (see §2.5), `TERM_VIEWPORT` may carry native `GHOSTSNP` instead of `KORESNP1`. |
| `0x03` | `TERM_INPUT` | C → S | Raw keystroke bytes (`seq` = `client_seq` for at-most-once dedup & ACK; see §2.1.1). Server replies immediately on **Tier 0** with JSON `{"t":"term_input_ack","id":"<sub_id_str>","sub_id":<u16>,"client_seq":<u64>,"ok":true,"deduped":false}`. |
| `0x04` | `TERM_RESIZE` | C ↔ S | JSON `{"cols":u16,"rows":u16,"pixel_w":u16,"pixel_h":u16,"lease":"take"|"request"|"disown"}` |
| `0x05` | `TERM_RESUME_ACK` | S → C | Header `seq` = authoritative resume watermark `u64`; JSON payload `{"resumed":true,"cols":u16,"rows":u16,"delta_bytes":usize}`. When `delta_bytes == 0`, no delta `TERM_DATA` follows and clients may advance `last_seq = header.seq`; when `delta_bytes > 0`, a single `TERM_DATA` frame carrying `delta_bytes` with the same `header.seq` immediately follows, so clients MUST NOT advance `last_seq` ahead of that `TERM_DATA` frame. |
| `0x06` | `TERM_SCROLLBACK` | S → C | JSON `{"start_line":usize,"total_lines":usize,"lines":[...ansi strings...]}` |
| `0x07` | `TERM_SCROLLBACK_REQ` | C → S | JSON `{"before_line":usize|null,"count":usize}` (default 200, max 2000) |
| `0x08` | `TERM_EVENT` | S → C | JSON lifecycle events (`child_exited`, `session_dormant`, `session_woken`, `seq_gap`, `title`, `resize`, `theme`) or terminal metadata events (`program_status`, `semantic_prompt`, `notification`, `progress`); see §2.1.2 |
| `0x09` | `PING` / `PONG` | C ↔ S | 8-byte monotonic timestamp |

### 2.1.1 `TERM_INPUT` (`0x03` & `"term_input"`) Deduplication & ACK Contract
- **Scope**: Daemon maintains an in-memory bounded cache keyed by **`(client_id, block_id)`** (sliding window of the last **512** `client_seq` values per key, up to **4,096** keys, **5-minute** idle TTL; purged immediately when the block is killed).
- **Client Identity (`hello`)**: Each new WS connection starts with an ephemeral random `ws_<12hex>` ID. To enable **cross-reconnect deduplication**, clients generate one stable `client_id` per running client process/tab and send `{"t":"hello","client_id":"<id>","client_kind":"macos|ios|web|cli"}` immediately after WS open (before `sub` / `TERM_INPUT`). `RemoteBridge` forwards `hello.client_id` to peer nodes so remote-bridged inputs deduplicate identically.
- **Identity binding is once per connection**: The first valid `hello` supplying a `client_id`/`reconnect_token` (or the first stateful subscription/input/resize on the connection) binds both the session `client_id` and the input-dedup identity (`dedup_client_id`, echoed in the server `hello`). A bare `{"t":"hello"}` probe without `client_id` before any subscription/input echoes the current identity without consuming the one-time bind. Later `hello` frames after binding are identity probes and cannot re-key input dedup or resize-lease ownership. A client that needs a new identity must open a new WS connection (and must mint a fresh `client_id` after a client process restart). If an existing connection legitimately changes identity via its first `hello`, the daemon disowns leases tied to the previous identity and tears down old subscriptions before rebinding.
- **Unsequenced Writes (`client_seq == 0`)**: Always written to PTY and never recorded in the dedup cache; ACKed with `ok: true, deduped: false`.
- **Duplicate `client_seq > 0`**: If `(client_id, block_id)` already recorded `client_seq`, the daemon **skips writing to PTY** (zero duplicate execution) and immediately replies on **Tier 0** with `{"t":"term_input_ack","id":"...","sub_id":<u16>,"client_seq":<u64>,"ok":true,"deduped":true}` so the client can drain its retry buffer.
- **Failed PTY Write**: Only **successful** `pty.write_input(...)` calls record `client_seq` in the dedup cache. On error, daemon replies `{"t":"term_input_ack",...,"ok":false,"deduped":false,"error":"..."}` and leaves `client_seq` unrecorded so client retries can succeed once the block recovers/wakes.
- **Client Restart vs. Daemon Restart**:
  - **Client restart / new tab**: Client mints a fresh `client_id` and resets `client_seq` to `1` — isolated from previous client instances.
  - **Daemon restart**: Dedup cache is in-memory and resets on daemon boot. Server `hello` includes a per-boot `boot_id` (`boot_<12hex>`). If a reconnecting client observes a changed `boot_id`, it knows the daemon rebooted and should not blindly replay stale pre-reboot inputs.
- **Reconnect Replay Safety**: A reconnecting client must wait for the server `hello` and verify `boot_id` before replaying any unacked input. If `boot_id` changed (or is missing where the client previously observed one), the client must discard its pre-reboot input queue rather than replaying it. The first `hello` on a fresh connection binds the stable `client_id`; only `client_seq` values issued after that bind may enter the retry queue.
- **Resume Gap**: If `since_seq` is evicted from the 4 MiB ring or is ahead of the daemon's current `head_seq` (for example after a shim/daemon restart), the daemon sends a single `TERM_EVENT` `{"type":"seq_gap","seq":<new_head>,"reason":"since_seq_unavailable"}` immediately before a full `TERM_VIEWPORT` snapshot on the same outbox tier (strict FIFO within tier). The client must discard its previous terminal state upon receiving `seq_gap` and replace it with the immediately following `TERM_VIEWPORT` snapshot before applying further `TERM_DATA`.

### 2.2 Mode Bits (`ViewportSnapshot.mode_bits` — u32 bitmask)
- `1 << 0` (`0x01`): `ALT_SCREEN`
- `1 << 1` (`0x02`): `CURSOR_VISIBLE`
- `1 << 2` (`0x04`): `MOUSE_ANY`
- `1 << 3` (`0x08`): `BRACKETED_PASTE`
- `1 << 4` (`0x10`): `APP_CURSOR_KEYS`
- `1 << 5` (`0x20`): `FOCUS_EVENTS`
- `1 << 6` (`0x40`): `SYNC_OUTPUT`
- `1 << 7` (`0x80`): `CANONICAL_ECHO`
- `1 << 8` (`0x100`): `MOUSE_SGR`
- `1 << 9` (`0x200`): `AUTO_WRAP`
- `1 << 10` (`0x400`): `KITTY_KEYBOARD`

### 2.1.2 Terminal Metadata Events (`TERM_EVENT`, `0x08`)

Terminal metadata is produced by `libghostty-vt` while feeding PTY output and
forwarded after the corresponding `TERM_DATA` frame. The binary frame header
`seq` (and JSON `seq`) is the PTY byte watermark at which the event was
observed. Every metadata payload also contains `block_id` and `at` (the
observation timestamp in Unix seconds, matching `record.updated_at` for
`program_status`).

`program_status` (OSC 7501):
```json
{"type":"program_status","block_id":"block-1","at":1797612000,"seq":1024,"record":{"id":"build/test","state":"working","kind":"none","progress":42,"app":"cargo","title":"tests","message":"Running","updated_at":1797612000,"seq":1024}}
```
`state` is `idle|working|done|blocked|error|clear`; `kind` is `none|permission|question|auth`; `progress` is `0..100` or `-1`. A `clear` record removes the given id and descendants, and an empty id clears all records.

`semantic_prompt` (OSC 133):
```json
{"type":"semantic_prompt","block_id":"block-1","at":1797612000,"seq":1088,"kind":"command_end","prompt_kind":"primary","has_exit_code":true,"exit_code":0,"command":"cargo test","error":""}
```
`kind` is `prompt_start|input_start|output_start|command_end`; `prompt_kind` is `primary|right|continuation|secondary`.

`notification` (OSC 9 / OSC 777):
```json
{"type":"notification","block_id":"block-1","at":1797612000,"seq":1120,"source":"osc9","title":"","body":"Build finished"}
```
`source` is `osc9` or `osc777`. `libghostty-vt` normalizes both protocols to title plus body; Kore classifies an empty title as OSC 9 and a non-empty title as OSC 777.

`progress` (OSC 9;4):
```json
{"type":"progress","block_id":"block-1","at":1797612000,"seq":1152,"state":"set","progress":64}
```
`state` is `remove|set|error|indeterminate|pause`; `progress` is `0..100` or `-1`.

### 2.3 Control JSON Messages (WS Text Frames — 1:1 with `kore_proto::wire::{ClientControl, ServerControl}` and `ws/session.rs::handle_text`)
- **Server → Client (`ServerControl`)**:
  - `{"t":"hello","version":"2.0.0-alpha.1","host_id":"...","node_ip":"...","proto":2,"client_id":"...","dedup_client_id":"...","boot_id":"boot_..."}` (`dedup_client_id` is the input-dedup identity bound by the first valid client `hello`; for local clients it equals `client_id`)
  - `{"t":"term_input_ack","id":"...","sub_id":1,"client_seq":1,"ok":true,"deduped":false,"error":"..."?}`
  - `{"t":"roster","data":{...roster_json...}}`
  - `{"t":"layout_sync","profile":"default","revision":u64,"payload":{...}}`
  - `{"t":"layout_tree","tree":{...}}`
  - `{"t":"undo_close","items":[...]}`
  - `{"t":"activity","records":[...]}`
  - `{"t":"ui_prompt","id":"...","title":"...","message":"...","kind":"info"|"confirm"|"input"}`
  - `{"t":"open_url","url":"..."}`
  - `{"t":"geom","id":"...","cols":u16,"rows":u16}`
  - `{"t":"err","id":"...","error":"..."}`
  - `{"t":"pong","ts":u64}`
- **Client → Server (`ClientControl`)**:
  - `{"t":"hello","client_id":"...","client_kind":"macos"|"ios"|"web"|"cli","protocol_version":2}` (optional; binds stable `client_id` for cross-reconnect dedup; server replies with updated `hello`)
  - `{"t":"sub","id":"...","sub_id":u16,"node_ip":"...","name":"...","since_seq":u64,"want_scrollback":bool}` (aliases: `"t":"subscribe"`, `sub_num`, `block_id`)
    - `layout:true` on `sub` also pushes the current authoritative `layout_tree` snapshot; when `name` is empty or `"__layout__"`, this creates a layout-only request without subscribing to a terminal block (`node_ip` must be omitted or local).
  - `{"t":"unsub","id":"..."}` (alias: `"t":"unsubscribe"`)
  - `{"t":"focus","id":"..."}` (promotes `sub_id` to **Tier 1** in 4-tier priority outbox!)
  - `{"t":"term_pause","id":"..."}` (alias: `"t":"pause"`)
  - `{"t":"term_resume","id":"...","since_seq":u64}` (alias: `"t":"resume"`)
  - `{"t":"term_input","id":"...","data":"...","data_b64":"..."?,"client_seq":u64}` (alias: `"t":"in"`; shares the exact same `client_seq` dedup & Tier-0 ACK path as binary `0x03`)
  - `{"t":"own_block","node_ip":"...","name":"...","action":"take"|"request"|"disown","cols":u16,"rows":u16,"pixel_w":u16,"pixel_h":u16}`
  - `{"t":"resize","id":"...","cols":u16,"rows":u16,"pixel_w":u16?,"pixel_h":u16?}`
  - `{"t":"roster_sub"}` / `{"t":"roster_unsub"}`
  - `{"t":"layout_sync","profile":"default"?,"payload":{...}}`
  - `{"t":"events_sub"}` (for CLI `kore events`: streams block lifecycle + roster + activity events)
  - `{"t":"ping","ts":u64}` -> `{"t":"pong","ts":u64}`

### 2.4 4-Tier Priority Outbox (`ws/outbox.rs`)
- **Tier 0 (Critical, capacity 256)**: `term_input_ack`, `pong`, `hello`, `err`, `ui_prompt`, `open_url`
- **Tier 1 (Active Pane, capacity 256)**: `TERM_DATA`, `TERM_VIEWPORT`, `TERM_RESUME_ACK`, `TERM_EVENT`, `TERM_RESIZE`, `geom` for currently focused `sub_id`
- **Tier 2 (Background, capacity 256)**: terminal frames for unfocused panes, `roster`, `layout_sync`, `activity`, `undo_close`
- **Tier 3 (Bulk Scrollback, capacity 64)**: `TERM_SCROLLBACK` lazy history chunks
- Single writer task drains strictly `Tier 0 -> Tier 1 -> Tier 2 -> Tier 3` using `tokio::sync::Notify` + `VecDeque` per tier so a flooding background pane NEVER delays keystroke ACKs or active pane rendering.
- **Strict per-`sub_id` FIFO across `focus` Tier switches**: Every terminal frame queued in Tier 1 or Tier 2 is tagged with its `sub_id`, and `focus` changes run atomically under the outbox lock: queued frames for the newly focused `sub_id` migrate in FIFO order from Tier 2 → Tier 1, and queued frames for the previously focused `sub_id` migrate in FIFO order from Tier 1 → front of Tier 2. Consequently, all queued frames of a given `sub_id` always reside in a single tier, so live `TERM_DATA` can NEVER overtake an earlier `geom`, `seq_gap`, `TERM_VIEWPORT`, or `TERM_RESUME_ACK` + delta `TERM_DATA`.
- **Explicit `seq_gap` on Outbox Overflow (No Silent Byte Loss)**: When Tier 1 or Tier 2 reaches its 256-frame cap and evicts a terminal frame tagged with `sub_id`, the outbox purges remaining stale queued frames for that `sub_id`, suppresses further `TERM_DATA` for `sub_id`, and wakes that subscription's pump to emit an explicit `TERM_EVENT {"type":"seq_gap","seq":vp.seq,"reason":"outbox_overflow"}` followed immediately by a fresh `TERM_VIEWPORT` (or, for a bridged remote pane, an explicit `seq_gap` + upstream `sub(since_seq: 0)` resync). Non-terminal snapshot broadcasts (`roster`, `activity`, `layout_tree`) still drop oldest on overflow.

### 2.5 Dual-Track Snapshot Protocol & Capability Negotiation (Draft — aligns with v2.1 `hello`/`welcome` & `sub`)

`TERM_VIEWPORT` (`0x02`) supports two tracks so Ghostty-based native clients get lossless full-state seeding while cross-engine clients (Web/xterm.js, CLI) stay compact and self-contained without a hand-written VT encoder:

1. **Track A — Cross-engine (`KORESNP1`, default, always supported)**:
   - Magic `KORESNP1` (`[8B magic][u8 flags: bit0=zlib][u32 crc32 BE][JSON ViewportSnapshot]`).
   - `ViewportSnapshot` carries real DECSCUSR `cursor.style` (`1..=6`) and optional `restore_ansi` generated directly by `libghostty-vt`'s formatter extras (`MODES`, `SCROLLING_REGION`, `KEYBOARD`, `CURSOR`, `STYLE`, `HYPERLINK`, `PROTECTION`, `KITTY_KEYBOARD`, `CHARSETS`), fed immediately after `viewport_ansi`.
   - Older clients ignore `restore_ansi` and fall back to `cursor` + `mode_bits`.

2. **Track B — Native Ghostty↔Ghostty (`GHOSTSNP`, capability-negotiated, draft)**:
   - **Handshake (`hello` / `welcome`, aligned with PR #5's `ControlHello` / `ControlWelcome`)**:
     - Client advertises supported optional features in `hello.features?: string[]` (e.g. `["snapshot.ghostty.v1"]`) and its linked library version in `hello.vt_abi?: string` (optional, e.g. `"libghostty-vt-1.1"`).
     - Server advertises supported features in `welcome.features: string[]` (already present in PR #5 `ControlWelcome.features`, e.g. `["federation", "snapshot.ghostty.v1"]`).
   - **Per-subscription opt-in (`sub`)**:
     - Client may pass `snapshot_format?: "koresnp1" | "ghostsnp"` on `sub` (default `"koresnp1"`). When `"ghostsnp"` is requested AND `"snapshot.ghostty.v1"` was advertised by the server in `welcome.features`, the daemon may emit `GHOSTSNP` in `TERM_VIEWPORT` (`0x02`).
     - Clients MUST dispatch `TERM_VIEWPORT` (`0x02`) payloads by their **8-byte magic header** (`b"KORESNP1"` vs `b"GHOSTSNP"`), so the daemon can always fall back to `KORESNP1` (e.g., if a federated peer does not support `GHOSTSNP`, or if the encoded `GHOSTSNP` exceeds `MAX_GHOSTSNP_BYTES`).
   - **Wire framing (`GHOSTSNP`, draft)**:
     - `[8B magic "GHOSTSNP"][u8 flags: bit0=zlib][u32 crc32 BE][u32 meta_len BE][JSON meta][raw ghostty_snapshot_encode_alloc bytes]` (zlib, when set, wraps `[u32 meta_len BE][JSON meta][raw ghostty bytes]`).
     - `JSON meta`: `{"seq":u64,"scrollback_lines":usize,"scrollback_base_line":u64,"scrollback_epoch":u64,"mode_bits":u32,"title":string,"cwd":string,"ghostty_vt_version":string}` (carries Kore-level metadata such as `CANONICAL_ECHO`, `seq`, and monotonic scrollback coordinates that `ghostty_snapshot` does not model).
     - **Size budget & scrollback**: To preserve fast TTFF over WAN/mobile, `GHOSTSNP` is bounded by `MAX_GHOSTSNP_BYTES` (default `512 KiB` compressed); if a block's serialized `GHOSTSNP` exceeds that cap (e.g. huge scrollback with images), the daemon falls back to `KORESNP1` + lazy `TERM_SCROLLBACK` pagination automatically (unless a future `libghostty` viewport-only snapshot flag becomes available).

### 2.6 Monotonic Scrollback Coordinates (`scrollback_base_line` & `scrollback_epoch`)

Because the daemon's VT scrollback buffer is bounded (default `10,000` lines), raw 0-based ring indices shift whenever `libghostty-vt` prunes old pages or reflows wrapped lines on horizontal resize. To keep lazy scrollback pagination (`TERM_SCROLLBACK_REQ` / `TERM_SCROLLBACK`) aligned with client-side VT scrollback:

- **`scrollback_epoch: u64`** (non-zero, JS-safe `<= 2^52 - 1` monotonic namespace unique across daemon lifetimes/crashes): Incremented whenever existing line indices become invalid — specifically on horizontal resize (`cols` change causing reflow), `CSI 3 J` (clear scrollback, including when combined with alt-screen exit in one write), `RIS` / `reset()`, checkpoint `restore_snapshot()`, or a single burst exceeding `max_scrollback` that evicts the entire previous ring. Rows-only resizes (including a grow that temporarily pulls all scrollback lines into the active viewport) preserve the epoch and anchor.
- **`scrollback_base_line: u64`** (starts at `0`, resets to `0` when `scrollback_epoch` increments): The monotonic 0-based line index of the oldest scrollback line currently retained in the daemon's ring within `scrollback_epoch`. Tracked in O(1) via a single `GhosttyTrackedGridRef` anchored to the newest primary scrollback row: whenever `libghostty-vt` prunes `k` lines from the top of its page list, `scrollback_base_line` advances by exactly `k`.
- **Coordinate invariant**: Within a given `scrollback_epoch`, every retained line lives at an immutable monotonic index in `[scrollback_base_line .. scrollback_base_line + scrollback_lines)`.
  - **`ViewportSnapshot`** (`KORESNP1` JSON): carries `scrollback_lines`, `scrollback_base_line`, and `scrollback_epoch`.
  - **`ScrollbackRequest`** (`0x07` JSON): `{"before_line": usize | null, "count": usize, "epoch"?: u64}`.
    - **Modern clients (`epoch` supplied)**: `before_line` is a monotonic absolute index (`null` = `base_line + total_lines`, i.e., newest tail). If `epoch` differs from the daemon's current `scrollback_epoch`, the daemon replies with `lines: []` and the current `epoch`/`base_line`/`total_lines` so the client immediately detects epoch drift and invalidates cached pages. The reply `ScrollbackChunk` carries absolute `start_line` (`base_line <= start_line <= base_line + total_lines`), `base_line`, and `epoch`; paging stops when `start_line <= base_line`.
    - **Legacy clients (`epoch` omitted)**: both request `before_line` and reply `start_line` operate in the relative `0..=total_lines` ring coordinate space (`base_line: 0`, `epoch: 0`), so feeding a legacy page's `start_line` back as the next `before_line` walks cleanly down to `0` without clamping to the tail even after `base_line > 0`.
  - **`ScrollbackChunk`** (`0x06` JSON): `{"start_line": usize, "total_lines": usize, "base_line": u64, "epoch": u64, "lines": string[]}` where `lines[i]` is line `start_line + i` (monotonic absolute when `epoch > 0`, relative `0..total_lines` when `epoch == 0`). Because `TERM_SCROLLBACK` travels on Tier 3 (`Bulk`), modern clients MUST ignore delayed chunks with `chunk.epoch < current_epoch`.

---

## 3. Native Rust v2 REST API (`/api/v2/*`)

No legacy `confirm` field required. Clean JSON `{ "ok": true, ... }` or `{ "ok": false, "error": "..." }`.

### Cluster & Host
- `GET  /healthz` -> `{ ok, version, host }`
- `GET  /api/v2/host` -> `HostInfo`
- `GET  /api/v2/roster` -> `{ ok, sessions, nodes, prefix: "kore-", version, labels, stale, fetched_at, session_count, unreachable_nodes }`
- `GET  /api/v2/sysinfo` -> `{ ok, at, nodes: { [ip]: { load1, load5, load15, cpus, mem_total_kb, mem_avail_kb, disk_used_kb, disk_total_kb, gpus, kore_version } } }`
- `GET  /api/v2/join` -> `{ ok, enabled, server, command, install, clients }`
- `GET  /api/v2/peers` -> `{ ok, peers }`
- `POST /api/v2/peers` -> `{ action: "add"|"remove", url, node_ip?, label?, token? }`
- `POST /api/v2/peers/register` -> peer heartbeat registration
- `POST /api/v2/labels` -> `{ kind: "node"|"session", key, name, icon? }`
- `POST /api/v2/host/pause` -> `{ node_ip, paused }`
- `GET  /api/v2/ports?node_ip=...` -> `{ ok, node_ip, ports: [{ port, bind, pid, process }] }`
- `GET  /api/v2/latest` -> `{ ok, current, latest, outdated, source }`
- `GET  /api/v2/capabilities` -> `{ ok, runtime: "native-pty", providers: [...] }`

### Blocks (Terminals)
- `GET    /api/v2/blocks` -> `{ ok, blocks: [BlockInfo] }`
- `POST   /api/v2/blocks` -> `{ node_ip?, name?, cwd?, provider?, command?, binary?, extra_args?, env?, model?, runtime_mode?, ephemeral?, client_request_id? }` -> `{ ok, state: "done", name, session, node_ip, cwd, runtime: "native-pty", ephemeral, entity_id, block }` (15s idempotency on `client_request_id`!)
- `DELETE /api/v2/blocks/:id` -> kills local block
- `POST   /api/v2/blocks/kill` -> `{ node_ip?, name }` (remote-aware, pushes undo-close entry)
- `POST   /api/v2/blocks/wake` -> `{ node_ip?, name }` (remote-aware)
- `POST   /api/v2/blocks/promote` -> `{ node_ip?, name }` (remote-aware, sets `ephemeral=false`)
- `POST   /api/v2/blocks/input` -> `{ node_ip?, name, data?, text?, data_b64?, hex?, enter? }`
- `POST   /api/v2/blocks/resize` -> `{ node_ip?, name, cols, rows, pixel_w?, pixel_h? }`
- `GET    /api/v2/blocks/capture?node_ip=&name=&lines=200&ansi=0&screen=0` -> `{ ok, output, text, lines, cols, rows, cursor_x, cursor_y }`

### Filesystem & Uploads
- `GET  /api/v2/fs/roots?node_ip=&cwd=0|1` -> `{ ok, roots }`
- `GET  /api/v2/fs/list?node_ip=&path=&hidden=0|1&cwd=0|1` -> `{ ok, entries: [{ name, kind, size, mtime, target?, broken? }] }`
- `GET  /api/v2/fs/read?node_ip=&path=` -> `{ ok, path, content, size, truncated }`
- `GET  /api/v2/fs/readb?node_ip=&path=&offset=0&len=65536` -> `{ ok, data, len, size, offset, eof }`
- `GET  /api/v2/fs/search?node_ip=&root=&q=&limit=30` -> `{ ok, items }`
- `POST /api/v2/fs/mkdir` -> `{ node_ip?, path }`
- `POST /api/v2/fs/rename` -> `{ node_ip?, path, dst }` (also accepts `new_path` / `to`)
- `POST /api/v2/fs/delete` -> `{ node_ip?, path }`
- `POST /api/v2/fs/upload` -> `{ node_ip?, path, data_b64, offset?, append? }`
- `POST /api/v2/upload` -> raw binary or JSON `data_b64` up to 64 MiB -> `{ ok, remote_path, escaped_path, size }`

### Real Tunnels, Notifications, Remote Relay, Broadcast
- `GET  /api/v2/tunnels` -> `{ ok, tunnels: [{ id, listen_port, target_host, target_port, node_ip, active, bytes_tx, bytes_rx, created_at }] }`
- `POST /api/v2/tunnels` -> `{ action: "create"|"delete", id?, listen_port?, target_host?, target_port?, node_ip? }`
- `GET/POST /api/v2/config` -> platform config (agent_profiles, notifications, remote, proxy)
- `GET  /api/v2/notify/history` -> `{ ok, history, enabled }`
- `POST /api/v2/notify/test` -> `{ channel_id?, title?, body? }` -> actually dispatches HTTP webhook and records result!
- `GET  /api/v2/remote/status` -> `{ ok, running, connected, relay_url, host_id, label }`
- `POST /api/v2/remote/config` -> update `relay_url`, `relay_token`
- `POST /api/v2/remote/start` -> dynamically starts outbound `relay_client` task!
- `POST /api/v2/remote/stop` -> stops live outbound `relay_client` task!
- `POST /api/v2/remote/pair` -> mints single-use 15m `/pair?code=...` redemption URL
- `GET  /pair?code=...` -> redeems single-use code -> redirects to `/?token=...`
- `POST /api/v2/ui-prompt` -> broadcasts `ui_prompt` to all connected WS clients
- `POST /api/v2/open-url` -> broadcasts `open_url` to all connected WS clients

### State, Shares, WView, Activity, Undo, Telemetry, Audio
- `GET/POST /api/v2/layout`
- `GET/POST /api/v2/undo-close`
- `GET/POST /api/v2/activity`
- `GET/POST /api/v2/telemetry`
- `GET/POST /api/v2/audio`
- `GET/POST /api/v2/shares`, `POST /api/v2/shares/revoke`, `GET /s/:token`, `GET /api/v2/share/:token`, `GET /api/v2/share/:token/read`, `GET /api/v2/share/:token/export`
- `GET /api/v2/wview-ticket`, `ANY /api/v2/wview/:ticket/:b64`, `ANY /api/v2/wview/:ticket/:b64/*rest`

### Authoritative Layout Tree (`/api/v2/layout/*`)
Server-owned binary split tree (`{ revision, root: Leaf{block_id} | Split{id, dir:"row"|"col", ratio, a, b}, focused_block, zoomed_block }`). Every mutation broadcasts `{"t":"layout_tree","tree":...}` on Tier 2 to all connected `/ws` clients and stays synced with block create/kill.
- `GET  /api/v2/layout/tree` -> `{ ok, tree }`
- `POST /api/v2/layout/split` -> `{ block_id?, dir?: "right"|"down"|"left"|"up", ratio?: 0.5, new_block_id?, cwd?, name?, node_ip? }` (auto-spawns a PTY block if `new_block_id` omitted, returning `created_block`) -> `{ ok, block_id, created_block?, tree }`
- `POST /api/v2/layout/focus` -> `{ target }` (`block_id` or `left|right|up|down|next|prev`) -> `{ ok, focused_block, tree }`
- `POST /api/v2/layout/zoom` -> `{ block_id? }` (toggles zoom on target or `focused_block`) -> `{ ok, zoomed_block, tree }`
- `POST /api/v2/layout/move` -> `{ block_id, target_block_id, dir?: "right"|"down"|"left"|"up" }` -> `{ ok, tree }`
- `POST /api/v2/layout/swap` -> `{ block_a, block_b }` -> `{ ok, tree }`
- `POST /api/v2/layout/resize` -> `{ block_id?, dir?, delta?, ratio? }` (adjusts nearest matching ancestor split ratio clamped `[0.1, 0.9]`) -> `{ ok, tree }`
