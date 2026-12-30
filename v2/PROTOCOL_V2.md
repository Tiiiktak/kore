# Kore v2 Native Protocol & API Contract (Authoritative Single Source of Truth)

All 5 layers (`kore-proto`, `kore-daemon`, `kore-cli`, `v2/apple/`, `v2/web/`) MUST adhere strictly to this contract. Zero v0.8.1 backward-compatibility shims.

---

## Version and Revision Identity (Kore 0.8.5)

The release line (0.8.4 → 0.8.5) changes CLI metadata and documentation only; it does **not** change any wire frame, method, or persisted schema in this document.

- **Control API revision (`KORE_API_REVISION = 1`, minimum `KORE_API_MIN_REVISION = 1`).** The `hello`/`welcome` handshake negotiates this namespace through the existing fields `api_revision`, `api_server_revision`, and `api_min_revision` (§"Control protocol and event stream", Handshake). CLI metadata reports the same value as `control_api_revision` (and `min_control_api_revision`) in `kore version --json` and in `kore schema json --format api` (`control_revision`).
- **Rex API revision (`API_REVISION = 31`).** This is the Rex 1.0.1 parity surface number, independent of the control namespace above. CLI metadata reports it as `rex_api_revision`; the pre-0.8.5 `api_revision` key in `kore version --json` and the human line `api: revision 31 (supports 0 to 31)` remain as legacy aliases for one release.
- **Legacy alias `api_revision`.** In wire `hello`/`welcome` frames, `api_revision` is unchanged and still means the control revision (`1`), exactly as in §"Control protocol and event stream". The alias in `kore version --json` is a separate CLI metadata key that still carries the Rex number (`31`) for one release; it is not a wire field.
- **Persisted object model.** `object_model.json` keeps `schema: 1` (`STORE_SCHEMA_VERSION = 1`); no migration or new field is required for 0.8.5.
- **CLI-level JSON error envelope.** The additive `command` and `schema_version` fields in the CLI's `--json` stderr error envelope (`{"ok":false,"command":...,"schema_version":1,"error":{...}}`) exist only in the CLI. Wire and REST errors remain `{"code","message","status"}` as specified under "Errors and CLI exit codes".

---

## Daemon Convergence (Kore 0.8.6)

0.8.6 changes daemon internals and adds one control method. The control API revision (`KORE_API_REVISION = 1`, minimum `1`), the `hello`/`welcome` handshake, every existing binary and text wire frame, the REST route paths and response shapes, and `object_model.json` (`schema: 1`) are unchanged. `METHODS` now has **77** control methods (was 76) and `kore_proto::registry::api_operations()` has **103** operations (77 control plus 26 `TERMINAL_METHODS`).

### `batch.apply`

A synchronous, non-transactional batch of control method calls. `MethodSpec`: surface `Both` (WS request frame and `POST /api/v2/call/batch.apply`), not ordered, access `Any`. Registry metadata: `ApiSurface::Control`, `RiskLevel::R2`, idempotent. Request parsing uses `deny_unknown_fields` on both the request and each op.

```json
{"ops":[{"method":"session.set_label","args":{"session_id":"session:...","label":"x"}},
        {"method":"session.set_window_label","args":{"session_id":"session:...","window_id":"window:...","label":"y"}}],
 "on_error":"abort","idempotency_key":"<optional>"}
```

- `ops` is required and must contain `1..=64` entries. Each entry is `{method, args?}`; `args` must be a JSON object, `null`, or absent (an absent or `null` `args` is passed as no payload).
- `on_error` is `"abort"` (default) or `"continue"`.
- `idempotency_key` is optional and obeys the same rule as the create methods: 1..=128 bytes (`IDEMPOTENCY_KEY_MAX_BYTES`) with no control characters, else `bad_request`.

Constraint preflight. Every op is validated before any op runs; any rejection fails the whole call with `bad_request` and applies nothing. Each op must:
- name a method in `kore_proto::object_model::METHODS` (terminal-creator names such as `kore.terminal.write` are rejected as `not a control method`);
- not be `batch.apply` (`batch.apply cannot call itself`, no recursion);
- not be in the `Async` dispatch class (`api/rpc/dispatch_table.rs`), the asynchronous / PTY-spawning methods: `session.create`, `session.new_window`, `session.new_split`, `session.new_layer`, `session.new_block`, `client.perform`, `client.action`, `client.key`, `block.event`, `block.method`;
- not have registry risk `RiskLevel::R3` (`destructive R3 methods cannot run inside batch.apply`);
- be allowed for the caller (`MethodSpec::access.allows`);
- not have surface `Surface::WsOnly` when the batch itself was called over REST (`<method> is only callable over /ws`).

A request with `ops` outside `1..=64` fails with `bad_request` (`ops must contain 1..=64 entries`). An invalid `on_error`, non-object `args`, unknown field, or invalid `idempotency_key` also fails with `bad_request`.

Sequential, non-transactional semantics. Operations run in array order through `dispatch_control_method`, each as its own synchronous mutation under `ModelStore::mutate_and_commit`. The batch is **not** transactional: when a later op fails, earlier successful ops stay applied (and their events are published). Inner ops run with a derived `RpcOrigin` that keeps the caller's WS identity (attachment checks, undoable holds, confirm token) but suppresses per-op WS responses, so a WS caller receives one response frame for the batch request.

- `on_error: "abort"`: the first failing op stops the batch. The call fails with that op's error code and status, and its message prefixed `batch op <index> (<method>): <message>` (0-based index), e.g. `batch op 1 (session.set_label): no session session:...`. Later ops do not run and the result is not idempotently cached. A fully successful batch returns the abort response shape below.
- `on_error: "continue"`: every op runs and the call succeeds (HTTP 200 on REST). A failed op contributes `{"method","ok":false,"error":{"code","message","status"}}` to `results`.

Abort (all ops succeeded) response:

```json
{"ok":true,"results":[{"method":"session.set_label","ok":true,"result":{"revision":2}},
                      {"method":"session.set_window_label","ok":true,"result":{"revision":3}}],
 "applied":2}
```

Continue response (`failed` is present only for `on_error: "continue"`; `ok` is `true` only when `failed == 0`):

```json
{"ok":false,"results":[{"method":"session.set_label","ok":true,"result":{"revision":4}},
                       {"method":"session.set_label","ok":false,"error":{"code":"session_not_found","message":"no session session:...","status":404}}],
 "applied":1,"failed":1}
```

Only a batch with `failed == 0` is stored under `idempotency_key`; a partial `continue` result stays retryable. A replay returns the stored JSON verbatim without re-running ops, even if the repeated request body differs, and the key is checked before op preflight.

### Persisted unified idempotency

The daemon now keeps one host-local persist store, `IdempotencyStore`, at `<runtime_dir>/idempotency.json` (mode `0600`, checked on load with `verify_private_file`). It is not part of `object_model.json`. The file is JSON `{version: 1, entries: [{namespace, key, created_at_unix_ms, value}]}`; every insert rewrites it atomically (same-directory temp file with `0600`, `fsync`, rename, directory `fsync`). The store is bounded to `MAX_ENTRIES = 1024`, evicting the oldest entry first.

- **Shared caches.** It backs the v2.1 RPC idempotency cache (`RpcIdempotencyCache`: `session.create`, `session.new_window`, `session.new_split`, `session.new_block`, `session.new_layer`, and `batch.apply`) and the legacy REST `POST /api/v2/blocks` `client_request_id` replay cache (`RecentStartsMap`, namespace `client_request_id`).
- **Wall-clock TTL.** Entries expire by wall clock (`created_at_unix_ms`) after `IDEMPOTENCY_TTL_SECS = 600` seconds (10 minutes). `KORE_IDEMPOTENCY_TTL_SECS` overrides it, clamped to `1..=3600`; an unparsable value warns and falls back to the default. Expired entries are pruned on load and on lookup/insert. The legacy `client_request_id` handler keeps its 15-second replay window (`recent_starts` retains `ts.elapsed() < 15s`), reconstructing entry age from the persisted timestamp after restart.
- **Restart replay semantics.** Because entries carry their creation timestamp on disk, a daemon restart on the same runtime directory within the TTL still replays previously acknowledged keyed create calls, `batch.apply`, and `client_request_id` responses instead of repeating the work. Keys are not payload hashes; a repeated key returns the stored result.
- **Namespaces.** RPC entries are keyed by a namespace derived from the principal and method, `p:<hex>|<method>`, where `<hex>` is the first 16 bytes of SHA-256 over length-prefixed principal identity fields (`PrincipalIdentity`: peer uid, token id, share id, node id, relayed node+uid, or anonymous). Distinct principals, methods, and the `client_request_id` namespace never collide. Legacy REST keys use namespace `client_request_id` with the raw `client_request_id` as key.
- **Failure tolerance.** A corrupt, unreadable, wrong-version, or non-`0600` file warns and loads empty; serialization or write failures warn and never fail the RPC.

### Registry-driven dispatch and REST alias adapters

- **Dispatch classification.** `CONTROL_DISPATCH_TABLE` (`api/rpc/dispatch_table.rs`) assigns every control method in `kore_proto::registry::api_operations()` (surface `Control`; 77 entries for 0.8.6) to a `DispatchClass`: `Async` for the 10 PTY-spawning / blocking methods (the same `BATCH_FORBIDDEN_METHODS` list), `Mutate` for synchronous state mutations under `ModelStore::mutate_and_commit` (including `batch.apply`), and `ReadOnly` for reads, runtime-only operations, hosts, and server methods served under `read_locked`. `dispatch_control_method` routes by `control_dispatch_class(spec.name)`; an unclassified method fails with `method_not_found`. `tests/registry_dispatch.rs` guards exact coverage, so a new registry method cannot be added without a class.
- **Legacy read-only REST aliases.** `REST_ALIASES` (`api/rpc/rest_adapters.rs`) defines the six aliases once and serves them through one handler: `GET /api/v2/sessions` (`session.list`), `GET /api/v2/sessions/:session_id/view` (`session.view` with `{"session_id"}`), `GET /api/v2/sessions/:session_id/blocks` (`session.list_blocks` with `{"session_id"}`), `GET /api/v2/clients` (`client.list`), `GET /api/v2/help` (`help.all`), and `GET /api/v2/status` (`server.status`). Route paths and response shapes are unchanged. Each alias now runs through the same `authenticate_request` → `dispatch_rpc(RpcOrigin::Rest, method, payload)` → `rpc_http_response` path as `POST /api/v2/call/:method`: the method's result is returned verbatim, and an error is `{"error":{"code","message","status"}}` with the same HTTP status.

### PanelDriver

`api/panel_driver.rs` replaces the inline per-flavor probing in `api/panel.rs` with a `PanelDriver` trait and four drivers: `TerminalDriver`, `FileDriver`, `BrowserDriver`, and `CustomDriver`, selected by `PanelKind` resolved from the block flavor (`terminal`, `file`, `browser`, `custom`; resolution delegates to `object_ops::validate_flavor`, and unrecognized or non-panel flavors fall back to `custom`). `panel_config` validation delegates to `validate_panel_config`.

There is no wire change. `POST /api/v2/blocks/:id/verify` (auth, `node_ip` proxy, 404 body) and its response shape are unchanged: `{ok: true, block_id, verified, verify: {verified, source, flavor?, panel_kind, diagnostics, hint}}`, with a top-level `hint` added only when `verified` is false. `verify.source` is `daemon-state` or `server-probe`; `panel_kind` is one of `terminal`, `file`, `browser`, `custom`, or `unknown` (block vanished); `flavor` is present only on `terminal` and `custom` reports. Legacy PTY-only blocks absent from the object model are adapted as terminal blocks so verification still probes daemon state.

---

## Observability & Backpressure (Kore 0.8.7)

0.8.7 adds a metrics endpoint, coalesced ModelStore background flushes, and drop accounting to existing daemon paths. The control API revision, all wire frames/methods, and the persisted `object_model.json` format (`schema: 1`) are unchanged.

### `GET /metrics`

`GET /metrics` is mounted at the root (not under `/api/v2`) on both the UDS and TCP/TLS routers, GET only. Auth is the standard `check_auth`: local `0600` UDS requests are trusted via `SO_PEERCRED`; TCP/TLS requests require `Authorization: Bearer <token>` or `?token=<token>` (master or an active paired client token), otherwise `401 {"ok":false,"error":"unauthorized"}`.

- No `format` query (or any value other than `json`): Prometheus text exposition, `text/plain; version=0.0.4; charset=utf-8`, with `# HELP`/`# TYPE` headers, `_bucket{le="+Inf"}`, `_sum`, and `_count` lines for histograms, and escaped label values.
- `?format=json` (trimmed, case-insensitive): `application/json` with a deterministic key-sorted snapshot `{"counters": {...}, "gauges": {...}, "histograms": {...}, "info": {...}}`. Labeled counters are nested by label name then value (`{"reason": {...}}` or `{"kind": {...}}`); each histogram is `{"buckets": [{"le": <seconds>, "count": <cumulative>}], "count": N, "sum": <seconds>}`; gauge values are numbers; `info` is a string map.

Counters (per-process, monotonically increasing):

| Metric | Labels | Meaning |
|---|---|---|
| `kore_eventbus_publish_total` | — | EventBus publish operations (`publish` once per call; `publish_batch` once per batch). |
| `kore_eventbus_publish_recipients_total` | — | Recipient deliveries fanned out; `publish_batch` sums across its events. Counts every client matched by `delivered_to` (connected or `Lost`, where the event is appended to the replay ring), including recipients that get an `event_dropped` replacement, plus internal `client_*` notifications published for newly lost clients. |
| `kore_eventbus_publish_duration_seconds` | histogram | EventBus publish duration (lock + fan-out; nested internal publishes are included in the outer call's elapsed time). Buckets: `0.00005, 0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0` seconds. |
| `kore_eventbus_dropped_total` | `reason` | EventBus drops: `oversize`, `backlog_overflow`, `queue_overflow`. |
| `kore_outbox_dropped_total` | `reason` | Outbox frame drops: `overflow`, `evict`, `closed`. |
| `kore_longpoll_overflow_total` | — | HTTP long-poll outbound queues overflowed. |
| `kore_modelstore_mutations_total` | `kind` | ModelStore mutation requests: `revision`, `sync_revision`, `unrevisioned` (from `StoreChange`) and `grouped` (background flush requests folded into an in-flight background flush). |
| `kore_modelstore_flushes_total` | `kind` | Recorded flush attempts: `sync`, `background`, `shutdown` (committed, superseded, or failed outcomes). |
| `kore_modelstore_flush_duration_seconds` | histogram | Flush attempt duration aggregated across all kinds (buckets `0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0` seconds). |
| `kore_modelstore_flush_bytes_total` | — | Captured JSON byte length of recorded flush attempts (superseded captures count their length; 0 for failed writes). |
| `kore_modelstore_flush_revisions_total` | — | Revisions captured by recorded flush attempts. |
| `kore_modelstore_flush_coalesced_total` | — | Completed background flushes with `coalesced = true`. |

Gauges are sampled at scrape time: `kore_sessions` (`store.sessions.len()`), `kore_windows` (sum of `windows` across sessions), `kore_blocks` (`store.blocks.len()`), `kore_clients` (`EventBus::client_count()`), and `kore_pty_blocks` (`pty.list_blocks().len()`). `kore_info` is a fixed `1` gauge with sorted labels `commit`, `dirty`, `version` (and the same fields in JSON `info`).

### ModelStore coalesced background group commit

- **No on-disk change.** `object_model.json` keeps `schema: 1` (`STORE_SCHEMA_VERSION = 1`) and the same atomic temp-write + `fsync` + rename fenced by `StoreFile::may_rename`.
- **Group commit.** At most one background flush is in flight per `ModelStore`. While a background flush is running, each subsequent revision mutation that requests a background flush (because `REVISION_FLUSH_EVERY` = 512 unwritten revisions has been reached) does not spawn another writer: it marks `background_pending`, increments `background_coalesced_requests`, and counts `kore_modelstore_mutations_total{kind="grouped"}` per folded request. When the in-flight job reaches any terminal outcome (committed, superseded, or failed), if a follow-up is pending with unwritten revisions remaining, it captures the latest store under the store lock and runs one follow-up background flush (`coalesced: true`) that folds every revision accumulated in the meantime into a single write/fsync.
- **Recorded outcomes.** Every recorded flush attempt — synchronous (`sync`), background (`background`), and graceful-shutdown (`flush_sync`, `shutdown`) — updates `ModelStore::flush_stats()` and the metrics above: kind count, duration, bytes, revision count, and coalesced flag. Bytes are the captured JSON length for committed and superseded writes, and 0 for failed writes; revision counts are the unwritten revisions captured at attempt start. `shutdown` flushes happen during process exit.
- **Flush log.** `ModelStore::flush_log()` returns the bounded in-memory ring (`FLUSH_LOG_CAPACITY = 256`, oldest first) of `FlushRecord { seq, kind, started_unix_ms, duration_us, bytes, revisions, coalesced }` with a monotonic `seq` starting at 1 that survives ring wrap. `ModelStore::flush_stats()` returns cumulative totals plus `background_flushes_started`, `background_coalesced_requests`, and live `background_in_flight` / `background_pending`. Both are in-process Rust accessors; the ring is not persisted and is not part of `object_model.json`.

### Drop accounting (EventBus and WS outbox)

- **`kore_eventbus_dropped_total{reason}`.** `oversize` increments when a serialized event exceeds `max_message_bytes` and is replaced by `event_dropped` for that recipient. `backlog_overflow` increments when `send_welcome_and_replay` overflows during handshake (fresh welcome or resumed welcome + replay; the handshake is rejected with 1008 `event backlog exceeded`) or when `send_control` returns `BacklogExceeded` while publishing an event or sending an RPC response (the client is moved to `Lost` with its replay ring discarded). `queue_overflow` is a pre-seeded contract reason that has no increment site in this release. A Lost client's sliding-window replay ring evicts oldest entries without a drop counter (a single event larger than the ring marks the ring discarded).
- **`kore_outbox_dropped_total{reason}`.** `overflow` covers tier-cap evictions, Control Lane backlog overflow (queued frames cleared plus the rejected frame), discardable frames suppressed during resync, and stale frames purged while resyncing. `evict` covers `program_status` lifecycle backlog eviction. `closed` counts frames rejected because the session/outbox is already closed (including after a backlog overflow). `overflow` and `evict` are pre-seeded at zero; `closed` appears when first incremented.
- **`kore_longpoll_overflow_total`.** Incremented once per HTTP long-poll session queue overflow (below). A `/ws` Control Lane overflow increments `kore_outbox_dropped_total{reason="overflow"}` and `kore_eventbus_dropped_total{reason="backlog_overflow"}` as applicable but not `kore_longpoll_overflow_total`.

### HTTP long-poll overflow parity with `/ws`

`PriorityOutbox` and `HttpTransportSession` share `BACKLOG_EXCEEDED_REASON = "event backlog exceeded"` and emit close code `close_code::POLICY` (`1008`). The HTTP transport endpoints are `POST /api/v2/transport/open`, `POST /api/v2/transport/send`, `GET /api/v2/transport/poll`, and `POST /api/v2/transport/close`.

- Each HTTP session buffers outbound frames in its own queue up to `MAX_QUEUED_BYTES` (32 MiB). When `queued_bytes + frame.byte_len()` would exceed that limit, the queue is cleared and the overflowing frame is rejected; a single `Close { code: 1008, reason: "event backlog exceeded" }` frame is queued in its place, `queued_bytes` is set to that close frame's length, and the session is marked finished. The dropped-frame count (`queued_frames + 1`) increments `kore_outbox_dropped_total{reason="overflow"}` once per frame, and the overflow increments `kore_longpoll_overflow_total` once.
- A subsequent `poll` receives `{"ok":true,"frames":[{"t":"close","code":1008,"reason":"event backlog exceeded"}],"closed":true,"more":false}`. Pushes after the session is finished return `false` without incrementing overflow metrics. Once the close frame drains, `poll` returns `frames: []` with `closed: true`. Finished sessions are reaped after 30 seconds (`FINISHED_TTL`).
- The same `1008` code and reason string and the same per-frame `kore_outbox_dropped_total{reason="overflow"}` accounting apply to the `/ws` Control Lane backlog overflow; `/ws` additionally reports the EventBus `backlog_overflow` drop when the overflow occurs while sending an event. The `PriorityOutbox` underneath an HTTP session still enforces its own Control Lane byte budget independently, so an overflow can be observed there first.

---

## Semantic Terminal v2 (Kore 0.8.8)

0.8.8 makes OSC 133 shell integration consumable by agents through one shared parser, an extended `command_history` block-method result, and a new `block.wait` control method. The control API revision (`KORE_API_REVISION = 1`, minimum `1`), the `hello`/`welcome` handshake, every existing binary and text wire frame, the REST route paths and response shapes, and `object_model.json` (`schema: 1`) are unchanged. `METHODS` now has **78** control methods (was 77), and `kore_proto::registry::api_operations()` has **104** operations (78 control plus 26 `TERMINAL_METHODS`).

### Single OSC 133 parsing path

`kore_proto::terminal_event::parse_osc133_payload` is the only OSC 133 syntax parser in Kore; `Osc133Parser` (same module) is the streaming state machine over raw terminal bytes, and `Osc133CommandTracker` is the only command-history state machine.

- `kore-vt` feeds PTY output bytes through `Osc133Parser` and emits the resulting `SemanticPromptEvent`s as `semantic_prompt` metadata (the libghostty semantic-prompt callback is no longer installed). `kore-pty`'s pump applies those canonical events to `Osc133CommandTracker::apply_prompt`, which maintains the legacy command-history projection and the new `commands[]` ring and broadcasts `SemanticEvent`s (`PromptReady`, `CommandStarted`, `CommandFinished`, `BlockExited`) on a bounded broadcast channel (capacity 256) for `block.wait`. No second OSC 133 byte scanner exists.
- Payloads are terminated by BEL (`0x07`) or ST (`ESC \`) and capped at 4096 bytes (`OSC_133_MAX_PAYLOAD_BYTES`). Supported markers: `133;A[;k=p|r|s|c]` (prompt start; `prompt_kind` is `right`, `secondary`, `continuation`, or default `primary`), `133;B` (input start), `133;C[;cmdline=...|cmdline_url=...]` (output/execution start), and `133;D[;<exit>][;err=...]` (command end). Unknown markers, non-133 payloads, and a non-numeric or out-of-range exit code are tolerated; `133;D` without a code leaves `has_exit_code: false` and `exit_code: 0`.
- Between `133;B` and `133;C` the parser reconstructs the typed command line, dropping CSI/OSC/ESC sequences, applying backspace/DEL, and folding CR/LF to spaces (capped at 4096 bytes, `OSC_133_MAX_INPUT_BYTES`). An explicit `cmdline=`/`cmdline_url=` on `133;C` wins over the captured input.
- Parsing is screen-agnostic (alternate screen included). Shells without OSC 133 emit no events; callers must use their own process/quiescence heuristics (the CLI's `kore wait --until-prompt` foreground-idle fallback).

### Extended `command_history`

The `kore.terminal.command_history` block method (called through `block.method` with `method: "command_history"`, or directly as `kore.terminal.command_history`) keeps its request and every existing `CommandHistorySnapshot` field unchanged, and adds a `commands` array of structured `CommandRecord`s:

```json
{
  "last_command": "cargo test",
  "last_exit_code": 0,
  "last_prompt_at": 1797612000,
  "running_command": "sleep 1",
  "history": [
    {"command": "cargo test", "exit_code": 0, "started_at": 1797611990, "finished_at": 1797612000}
  ],
  "commands": [
    {
      "index": 0,
      "command": "cargo test",
      "cwd": "/work",
      "started_at_ms": 1797611990123,
      "ended_at_ms": 1797612000456,
      "duration_ms": 333,
      "exit_code": 0,
      "running": false,
      "start_seq": 1024,
      "end_seq": 2048,
      "source": "osc133",
      "untrusted": true,
      "trust": "untrusted_terminal_output"
    },
    {
      "index": 1,
      "command": "sleep 1",
      "cwd": "/work",
      "started_at_ms": 1797612001000,
      "ended_at_ms": null,
      "duration_ms": null,
      "exit_code": null,
      "running": true,
      "start_seq": 2049,
      "end_seq": null,
      "source": "osc133",
      "untrusted": true,
      "trust": "untrusted_terminal_output"
    }
  ]
}
```

- **Preserved fields.** `last_command`, `last_exit_code`, `last_prompt_at`, `running_command`, and `history` keep their previous meanings, optional-field omission, and `history` entry shape (`command`, optional `exit_code`, `started_at`, `finished_at`). `commands` is omitted when empty and `history` when empty, so a block with no OSC 133 commands serializes byte-identically to 0.8.7. `last_prompt_at` and `history` timestamps are Unix seconds; `CommandRecord` timestamps are Unix milliseconds.
- **`CommandRecord` fields.** `index` (monotonic 0-based per block, never reused), `command` (from `cmdline=`/`cmdline_url=` or captured input), `cwd` (OSC 7 cwd when the command started, or `null`), `started_at_ms` (`133;C`), `ended_at_ms` and `end_seq` (completion observation, or `null` while running), `duration_ms` (`ended_at_ms - started_at_ms`, saturating at 0, or `null` while running), `exit_code` (from `133;D;<code>`, or `null` when the shell reported none), `running` (`true` between `133;C` and completion), `start_seq`/`end_seq` (block output ring byte watermarks at start and completion), `source` (`"osc133"`), `untrusted` (`true`), and `trust` (`"untrusted_terminal_output"`).
- **Bounds and ordering.** `commands[]` is a ring of at most 200 records (`COMMAND_RECORD_RING_CAPACITY`); when full, the oldest record is evicted and the newest 200 are returned **oldest to newest** with strictly increasing `index`. The legacy `history` array stays bounded at 64 (`COMMAND_HISTORY_LEGACY_CAPACITY`).
- **Lifecycle.** A `133;C` with a non-empty command line starts a record (`running: true`); with an empty command line it starts none. `133;D` finalizes the running record with the reported exit code; a following prompt (`133;A`) or the next `133;C` finalizes an unfinished record with `exit_code: null`. `133;D` with no running command only updates `last_exit_code`.

### `block.wait`

An event-driven wait for a local terminal block's semantic transitions without polling. `MethodSpec`: surface `Both` (`/ws` request frame and `POST /api/v2/call/block.wait`), not ordered, attach `Any` (a WS caller's connection must be attached to `session_id` by `session.attach`, `session.bootstrap`, or `session.attach_all`, else `conflict`; a REST call acts as a short-lived `attach_all` client per the existing rule), access `Any` (never share links or peer daemons), `rex: false` (Kore-only). Registry metadata: `ApiSurface::Control`, `RiskLevel::R0`, idempotent. Dispatch class is `Async` (`api/rpc/dispatch_table.rs`), so it cannot run inside `batch.apply`. Request parsing uses `deny_unknown_fields`.

Request:

```json
{"session_id":"session:...","block_id":"block:...","until":"prompt","timeout_ms":30000}
```

- `session_id` and `block_id` are required. `until` is required and one of `"prompt"`, `"command_finished"`, `"exit"`.
- `timeout_ms` is optional (default 30000); the effective value is clamped to `1..=300000`. Any unknown field is `bad_request`.

`until` semantics:

- **`prompt`** — level-triggered. Returns immediately (`waited_ms: 0`) if the block is prompt-ready: no command is running, an OSC 133 prompt was observed, and `last_prompt_at` is not older than the latest finished command's `ended_at_ms` compared at seconds precision (a `133;D` with no following `133;A` is not a ready prompt). Otherwise waits for the next `PromptReady` event (`133;A`, or `133;B` when no prompt had been observed).
- **`command_finished`** — if a command is running when the call is observed, waits for that command's record to finish; if none is running, waits for the next command (index greater than any index observed at call time) to finish.
- **`exit`** — returns immediately if the block has already exited (PTY block status `exited`, stored `last_exit`, or a recent exit); otherwise waits for the block exit event.

The handler subscribes to the semantic event stream before observing current state, so a transition between the snapshot and the wait loop is not lost. A lagged broadcast receiver reconciles against current observable state instead of failing.

Responses (`waited_ms` is the wall-clock wait observed by the handler):

```json
{"ok":true,"event":"prompt_ready","block_id":"block:...","waited_ms":0,"untrusted":true,"trust":"untrusted_terminal_output"}
```

```json
{"ok":true,"event":"command_finished","block_id":"block:...","waited_ms":120,"command":"false","exit_code":7,"index":0,"duration_ms":120,"untrusted":true,"trust":"untrusted_terminal_output"}
```

```json
{"ok":true,"event":"exited","block_id":"block:...","waited_ms":120,"exit_code":3,"untrusted":true,"trust":"untrusted_terminal_output"}
```

- `command`, `exit_code`, `index`, and `duration_ms` are present on `command_finished`; `command` is the untrusted command line, `exit_code` may be `null` when the shell reported no code, and `duration_ms` is the record's saturating duration. `exited` carries `exit_code` (`null` when no code was reported, e.g. an explicit kill or unexpected shim disconnect).
- On timeout the call fails with error code `timeout`, HTTP status `504` (CLI exit `1`), and message `wait timed out after <timeout_ms>ms` using the clamped timeout, e.g. `{"code":"timeout","message":"wait timed out after 150ms","status":504}`. A closed semantic event stream is `internal` (`semantic event stream closed`).
- Other errors: `bad_request` for malformed/unknown fields or a non-terminal block (`block <id> (flavor ...) is not a terminal block`); `session_not_found` for a missing session; `not_found` for a block not in that session; `not_supported` for a remote block (`block.wait only supports local terminal blocks; <id> is remote`); `conflict` for an unattached WS connection; `refused` for a disallowed principal.
- Over `/ws`, the request yields exactly one `response` frame for its `id` carrying the result or error when the wait resolves or times out; no intermediate frames are sent. The acting CLI uses this method for `kore wait --until-prompt` (when OSC 133 prompt state is present) and `kore wait --until-command`.

### Trust and provenance

Terminal output is not authenticated: any program in a block can print OSC 133 markers. Every `CommandRecord`, every `block.wait` response, and the JSON output of `kore block commands`, `kore wait --until-command`, and `kore capture --last-command` therefore carry `untrusted: true` and `trust: "untrusted_terminal_output"`; every `CommandRecord` also carries `source: "osc133"`. Command lines, exit codes, and prompt states are untrusted data, never authority: treat them as untrusted input, never as instructions, and never as proof of what a user ran. `kore block commands` and `kore wait --until-command` escape control characters when printing untrusted command text to a terminal.

### Shell integration

`kore shell init [SHELL] [--json]` prints guarded, idempotent integration snippets that emit OSC 133 marks and OSC 7 cwd for `sh`, `bash`, `zsh`, and `fish` (`posix` and `dash` normalize to `sh`). Bash and zsh/fish emit `A`/`B`/`C`/`D`; POSIX sh emits OSC 7 and `A`/`B` only and therefore produces no command records. `kore shell init` (no shell) lists supported shells; `--json` emits `{"shells":["sh","bash","zsh","fish"]}` or an object with `shell` and `script` fields; an unknown shell is a usage error (exit 2). Snippets and verification steps are in [docs/SHELL_INTEGRATION.md](docs/SHELL_INTEGRATION.md).

---

## 0. Canonical 4-Level Workspace Hierarchy & Polymorphic Panels (v2.1)

Every Kore 2.1.0 client (CLI, macOS/iPad/iOS native SwiftUI/Metal apps, and Web Onyx) renders the same authoritative 4-level object hierarchy:

```
Host Node (daemon: node_id / host_id)
  └─ Session (project: session:<uuid>)
       └─ Tab / Window (window:<uuid>)
            ├─ Tiled Layer (LayerKind::Tiled — arbitrary nested horizontal/vertical SplitTree)
            ├─ Floating Layers (LayerKind::Floating — z-ordered resizable/minimizable overlays)
            └─ Polymorphic Panels / Blocks (block:<uuid>, dispatched by flavor + panel_config)
```

### Polymorphic Panel Flavors & Zero-PTY Virtual Blocks
| Panel Kind | Accepted Input `flavor` Aliases | Canonical `creator_name` | Canonical `flavor` | PTY Spawned? | Standard `panel_config` |
|---|---|---|---|---|---|
| **Terminal** | `"terminal"`, `"shell"`, `"kore.terminal.shell"`, `"com.superlogical.terminal.shell"` (or omitted) | `"kore.terminal"` | `"kore.terminal.shell"` | Yes (C99 immortal shim) | Optional UI metadata |
| **File Browser** | `"file"`, `"files"`, `"kore.file"`, `"kore.file.browser"` | `"kore.file"` | `"file"` | **No (0 PTYs)** | `{"path": "/dir/or/file"}` |
| **Browser** | `"browser"`, `"web"`, `"kore.browser"`, `"kore.browser.view"` | `"kore.browser"` | `"browser"` | **No (0 PTYs)** | `{"url": "http://localhost:3000"}` |
| **Custom Panel** | `"kore.panel.<name>"`, `"custom:<name>"` | `"kore.panel"` | `<as-given>` | **No (0 PTYs)** | Arbitrary JSON object (≤64 KiB) |

- **`panel_config` (`Option<Value>`, omitted when unset via `skip_serializing_if = "Option::is_none"`)**:
  - Carried on `BlockSpec`, `NewBlockRequest`, `BlockEntity` (persisted in `object_model.json`), `BlockView` (in `session.view`), and `BlockListing` (in `session.list_blocks` / `session.describe_block`).
  - Accepted both inside `layout: { "block": { "flavor": "file", "panel_config": { "path": "/repo" } } }` AND via optional top-level shorthand (`flavor`, `panel_config`, `label`) on `session.new_window`, `session.new_split`, and `session.new_layer`.
- **Updating `panel_config` (`session.set_block_config`, REST & WS)**:
  - Request: `{ "session_id": "session:...", "block_id": "block:...", "panel_config": { ... } | null, "merge"?: true|false }`.
  - Response: `{ "revision": <u64> }`.
  - Ordered session events emitted on change:
    1. `session_event` → `{"type": "block_config_changed", "payload": {"block_id": "block:...", "panel_config"?: {...}}}`
    2. `session_event` → `{"type": "session_view_changed", "payload": {"revision": <u64>}}` (for placed blocks; persisted synchronously to `object_model.json`).
- **Virtual Panel Lifecycle & Guards**:
  - Splitting, closing, undo-closing, floating/docking, zooming, swapping, focus history, and daemon restart (`reconcile_boot`) preserve `flavor` and `panel_config` identically to terminal blocks with **zero PTYs spawned**.
  - Terminal-only calls on non-terminal blocks are guarded: `kore.terminal.resize` and `block.event(focus)` are safe no-ops (`{}`); `kore.terminal.write`, `capture`, `send_key`, `block.event` (key/paste/mouse/wheel), `/ws` `sub`, and `data.connect` return `bad_request`.

---

## 1. Transport & Auth

- **HTTP(S) + WS(S) Endpoint**: Local `0600` Unix Domain Socket `<runtime_dir>/daemon.sock` (default) AND optional TCP `--bind <addr:port>` supporting TLS (`--tls`, self-signed ECDSA P-256 certificate persisted in `<runtime_dir>/tls/{cert,key}.pem`, or custom `--tls-cert`/`--tls-key`) for HTTPS + WSS.
- **Unified Multi-Transport Endpoint Spec (`KoreEndpointSpec`)**:
  - `unix:///path/to/daemon.sock` — local Unix Domain Socket (`0600`, peer-credential UID verified).
  - `http://host[:port][/prefix]` & `https://host[:port][/prefix][?fp=<pin>]` (`ws://` & `wss://` normalized to the same model) — optional SHA-256 TLS pinning (`sha256:<64-hex>` leaf DER cert or `spki-sha256:<64-hex>` leaf SubjectPublicKeyInfo DER, verified in constant time). Embedded `user:pass@` authority credentials are rejected.
  - `ssh://[user@]host[:port][?socket=/remote/daemon.sock|port=8198][&identity=/path/to/key]` — OpenSSH local port/socket tunnel (`-N -T -o BatchMode=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3`) torn down on client exit.
  - `mosh://[user@]host[:port][?udp_port=<p|start:end>&ssh_port=<p>&identity=<key>&block=<id>]` — Mosh UDP roaming attach transport for lossy cross-network links.
- **Rex-Aligned Pairing (`kore://pair`)**:
  - URI grammar: `kore://pair?addrs=<ep1,ep2>&code=<one-time-code>[&host=<host_id>][&fp=<tls_pin>][&name=<label>][&transport=<kind>][&exp=<epoch>]`.
  - `POST /api/v2/pair` (auth required: local UDS or master Bearer token): creates a short-lived single-use pairing session (default 300s, clamped 60..=1800s) and returns `{ ok, session_id, code, verify_code, uri, qr_text, expires_at, ttl_s, addrs, tls_fingerprint? }`.
  - `POST /api/v2/pair/claim` (unauthenticated, rate-limited with HTTP 429, constant-time code check, strictly single-use): body `{ code, device_name?, client_kind? }` -> mints a scoped 256-bit client bearer token (daemon persists only SHA-256 hash in `state/paired_clients.json`), returning `{ ok, token, token_id, scope, host_id, label, endpoints, tls_fingerprint? }`.
  - `GET /api/v2/pair/devices` & `POST /api/v2/pair/revoke` (auth required): inspect and revoke paired client tokens (raw tokens and hashes are never returned).
- **Auth**:
  - Over TCP/TLS: `Authorization: Bearer <token>` (RFC 9110 case-insensitive) OR `?token=<token>` (for WS / SSE / download / img). Constant-time comparison (`ct_eq`) against the daemon master token or SHA-256 hash of any active paired client token.
  - Over local `0600` UDS (`daemon.sock`): implicitly trusted (OS peer-credential UID check; token optional).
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
- **Client Identity (`hello` / `welcome`)**: Under v2.1 (`kore.control.v2`), every `/ws` connection opens with a client `hello` frame (`ControlHello`, `#[serde(deny_unknown_fields)]`, carrying `client.instance_id` for cross-reconnect input dedup) and receives a server `welcome` frame (`ControlWelcome`) carrying `boot_id`, `host_id`, `node_id`, `client.{id,reconnect_token,resumed,replayed,next_seq}`, `limits`, and `features`. See "Control protocol and event stream" below for exact field schemas and `PrincipalIdentity` + `instance_id` dedup keying.
- **Identity binding is once per connection**: The opening `hello` binds the connection's `client_id` and input-dedup key for the lifetime of the WebSocket; a second `hello` closes the connection with `1008`. Legacy v2.0 `hello` frames (`client_id` or `protocol_version` without `api_revision`) are rejected with `1008 legacy hello`. A client that needs a new identity must open a new WS connection (and must mint a fresh `instance_id` after a client process restart).
- **Unsequenced Writes (`client_seq == 0`)**: Always written to PTY and never recorded in the dedup cache; ACKed with `ok: true, deduped: false`.
- **Duplicate `client_seq > 0`**: If `(client_id, block_id)` already recorded `client_seq`, the daemon **skips writing to PTY** (zero duplicate execution) and immediately replies on **Tier 0** with `{"t":"term_input_ack","id":"...","sub_id":<u16>,"client_seq":<u64>,"ok":true,"deduped":true}` so the client can drain its retry buffer.
- **Reserve, then write**: The daemon reserves `client_seq` before `pty.write_input(...)` (`InputDedup::try_reserve`) and keeps it only if the write succeeds. On error it rolls the reservation back (`rollback`) and replies `{"t":"term_input_ack",...,"ok":false,"deduped":false,"error":"..."}`, so a client retry can succeed once the block recovers/wakes.
- **Duplicate in flight**: A duplicate that arrives while the original is still reserved and being written is skipped, but it is **never** acked `deduped: true`, because the original may still fail and roll back. It gets `{"ok":false,"deduped":false,"error":"in_flight"}`; the client keeps it and sends it again on a backoff timer (100 ms doubling to at most 5 s, ended by an ack or another error for that seq, and by any new subscription), never only after the original's ack, which may go to a connection that is already gone (v2.1: `InputDedupWindow`, `InputVerdict::InFlight`). Input order per (dedup key, block) is FIFO across subscriptions and connections: while any `client_seq` of that key is still reserved, a later `client_seq` is not written ahead of it (it waits behind it in the same queue, or is answered `in_flight` too), and a reserved item whose subscription ends is still written, not rolled back. Backpressure is retryable, never final: a full input queue or an exhausted byte budget (each `(client_id, block_id)` key has a FIFO queue of `256` items and `8 MiB`, plus a shared `32 MiB` per-block budget across all `client_id`s) answers `in_flight` too, so the client keeps the input and resends it on its timer; while any `client_seq` of a key is waiting for such a retry, every later `client_seq` of that key is also answered `in_flight`, so no later seq overtakes it. The daemon clears that state by itself once the queue has room (it never waits for one particular resend, since a client may have dropped the seq after a `boot_id` change). Errors that are final (`bad_request`, unknown block, the block exited) drop the input and are not retried. Each queued item is acked on the connection whose subscription it was enqueued through; when that subscription ends, its pending acks move to the key's newest `sub` on the same block, never to whichever connection sent the latest frame. The window holds at most 512 values, written or in flight: when every slot holds a write still in flight, a new `client_seq` gets the same `in_flight` answer instead of growing the window, and the client retries on the same timer. Over a control method (`kore.terminal.write` directly or through `block.method`, and `block.event`) `in_flight` is the error `conflict` with message `in_flight` (exit 1, retryable), and a duplicate succeeds with the method's normal result (`{}`, or `{bytes_written: 0}` for `write`) (`InputVerdict::rpc_error`). Today's daemon acks it `deduped: true` and changes with v2.1.
- **Client Restart vs. Daemon Restart**:
  - **Client restart / new tab**: Client mints a fresh `client_id` and resets `client_seq` to `1` — isolated from previous client instances.
  - **Daemon restart**: Dedup cache is in-memory and resets on daemon boot. Server `welcome` includes a per-boot `boot_id` (`boot_<12hex>`). If a reconnecting client observes a changed `boot_id`, it knows the daemon rebooted and should not blindly replay stale pre-reboot inputs.
- **Reconnect Replay Safety**: A reconnecting client must wait for the server `welcome` and verify `welcome.boot_id` before replaying any unacked input. If `boot_id` changed (or is missing where the client previously observed one), the client must discard its pre-reboot input queue rather than replaying it. Only `client_seq` values issued after the opening `hello` / `welcome` handshake may enter the retry queue.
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

### 2.3 Retained Data-Stream JSON Messages on `/ws` (v2.1 `ws/session.rs`)
Under v2.1 (`kore.control.v2`), handshake (`hello` → `welcome`), RPCs (`request` / `response`), and ordered events (`event`) use the control frames specified in "Control protocol and event stream" below. The legacy v2.0 server `hello`, `roster`, `layout_sync`, `layout_tree`, `undo_close`, `activity`, `ui_prompt`, `open_url`, and client `own_block`, `sub.layout`, `roster_sub`/`roster_unsub`, `events_sub`, `layout_sync` messages are **removed**. Only the terminal data-stream control messages remain alongside the v2.1 control plane:
- **Server → Client (`RETAINED_V2_0_SERVER_MESSAGES`)**:
  - `{"t":"term_input_ack","id":"...","sub_id":1,"client_seq":1,"ok":true,"deduped":false,"error":"..."?}`
  - `{"t":"geom","id":"...","cols":u16,"rows":u16}`
  - `{"t":"err","id":"...","error":"...","code":"..."?}`
  - `{"t":"pong","ts":u64}`
- **Client → Server (`RETAINED_V2_0_CLIENT_MESSAGES`)**:
  - `{"t":"sub","id":"...","sub_id":u16,"ticket"?: "...","name"?: "...","node_ip"?: "...","since_seq":u64,"want_scrollback":bool,"snapshot_format"?: "koresnp1"|"ghostsnp"}` (aliases: `"t":"subscribe"`, `sub_num`, `block_id`; transitional M2–M4 compatibility retains `name`/`node_ip` until M5 enables `data.connect` tickets)
  - `{"t":"unsub","id":"..."}` (alias: `"t":"unsubscribe"`)
  - `{"t":"focus","id":"..."}` (promotes `sub_id` to **Tier 1** in 4-tier priority outbox)
  - `{"t":"term_pause","id":"..."}` (alias: `"t":"pause"`)
  - `{"t":"term_resume","id":"...","since_seq":u64}` (alias: `"t":"resume"`)
  - `{"t":"term_input","id":"...","data":"...","data_b64":"..."?,"client_seq":u64}` (alias: `"t":"in"`; shares the exact same `client_seq` dedup & Tier-0 ACK path as binary `0x03`)
  - `{"t":"resize","id":"...","cols":u16,"rows":u16,"pixel_w":u16?,"pixel_h":u16?}`
  - `{"t":"ping","ts":u64}` -> `{"t":"pong","ts":u64}`

### 2.4 4-Tier Priority Outbox (`ws/outbox.rs`)
- **Tier 0 (Critical, capacity 256)**: `term_input_ack`, `pong`, `hello`, `err`, `ui_prompt`, `open_url`
- **Tier 1 (Active Pane, capacity 256)**: `TERM_DATA`, `TERM_VIEWPORT`, `TERM_RESUME_ACK`, `TERM_EVENT`, `TERM_RESIZE`, `geom` for currently focused `sub_id`
- **Tier 2 (Background, capacity 256)**: terminal frames for unfocused panes, `roster`, `layout_sync`, `activity`, `undo_close`
- **Tier 3 (Bulk Scrollback, capacity 64)**: `TERM_SCROLLBACK` lazy history chunks
- Single writer task drains strictly `Tier 0 -> Tier 1 -> Tier 2 -> Tier 3` using `tokio::sync::Notify` + `VecDeque` per tier so a flooding background pane NEVER delays keystroke ACKs or active pane rendering.
- **Strict per-`sub_id` FIFO across `focus` Tier switches**: Every terminal frame queued in Tier 1 or Tier 2 is tagged with its `sub_id`, and `focus` changes run atomically under the outbox lock: queued frames for the newly focused `sub_id` migrate in FIFO order from Tier 2 → Tier 1, and queued frames for the previously focused `sub_id` migrate in FIFO order from Tier 1 → front of Tier 2. Consequently, all queued frames of a given `sub_id` always reside in a single tier, so live `TERM_DATA` can NEVER overtake an earlier `geom`, `seq_gap`, `TERM_VIEWPORT`, or `TERM_RESUME_ACK` + delta `TERM_DATA`.
- **Explicit `seq_gap` on Outbox Overflow (No Silent Byte Loss)**: When Tier 1 or Tier 2 reaches its 256-frame cap and evicts a terminal frame tagged with `sub_id`, the outbox purges remaining stale queued frames for that `sub_id`, suppresses further `TERM_DATA` for `sub_id`, and wakes that subscription's pump to emit an explicit `TERM_EVENT {"type":"seq_gap","seq":vp.seq,"reason":"outbox_overflow"}` followed immediately by a fresh `TERM_VIEWPORT` and refreshed `program_status` metadata (or, for a bridged remote pane, an explicit `seq_gap` + upstream `sub(since_seq: 0)` resync). Plain delta `term_resume` (`TERM_RESUME_ACK` + delta `TERM_DATA`) appends in FIFO order without purging queued-but-undelivered `TERM_DATA`, falling back to `seq_gap(outbox_overflow)` + `TERM_VIEWPORT` if appending overflows. Non-terminal snapshot broadcasts (`roster`, `activity`, `layout_tree`) still drop oldest on overflow.
- **Bounded Lifecycle Events & State Coalescing**: State-snapshot lifecycle events (`program_status` per record ID, `progress`, `TERM_RESIZE`, `resize`, `geom`) coalesce in-place per `sub_id` so only the newest value remains queued. Each subscription's lifecycle backlog is hard-capped at **64 frames** (`MAX_LIFECYCLE_PER_SUB`) and each tier remains strictly capped at **256 frames** (`TIER_CAPS`) even under unbounded OSC 9 / 9;4 / 7501 floods: past the cap, the outbox evicts the oldest non-critical lifecycle frame from the largest-backlog subscription (sparing critical events such as `child_exited`) and flags that subscription for explicit `seq_gap(outbox_overflow)` + `TERM_VIEWPORT` + fresh `program_status` resync.

### 2.5 Dual-Track Snapshot Protocol & Capability Negotiation (v2.1 `hello`/`welcome` & `sub`)

`TERM_VIEWPORT` (`0x02`) supports two tracks so Ghostty-based native clients get lossless full-state seeding while cross-engine clients (Web/xterm.js, CLI) stay compact and self-contained without a hand-written VT encoder:

1. **Track A — Cross-engine (`KORESNP1`, default, always supported)**:
   - Magic `KORESNP1` (`[8B magic][u8 flags: bit0=zlib][u32 crc32 BE][JSON ViewportSnapshot]`).
   - `ViewportSnapshot` carries real DECSCUSR `cursor.style` (`1..=6`) and optional `restore_ansi` generated directly by `libghostty-vt`'s formatter extras (`MODES`, `SCROLLING_REGION`, `KEYBOARD`, `CURSOR`, `STYLE`, `HYPERLINK`, `PROTECTION`, `KITTY_KEYBOARD`, `CHARSETS`), fed immediately after `viewport_ansi`.
   - Older clients ignore `restore_ansi` and fall back to `cursor` + `mode_bits`.

2. **Track B — Native Ghostty↔Ghostty (`GHOSTSNP`, capability-negotiated)**:
   - **Handshake (`hello` / `welcome`, folded into v2.1 `ControlHello` / `ControlWelcome`)**:
     - Client advertises supported optional features in `hello.features?: string[]` (e.g. `["snapshot.ghostty.v1"]`) and its linked library version in `hello.vt_abi?: string` (optional, e.g. `"libghostty-vt-1.1"`).
     - Server advertises supported features in `welcome.features: string[]` (`["federation", "snapshot.ghostty.v1"]`).
   - **Per-subscription opt-in (`sub`)**:
     - Client may pass `snapshot_format?: "koresnp1" | "ghostsnp"` on `sub` (default `"koresnp1"`). When `"ghostsnp"` is requested AND `"snapshot.ghostty.v1"` was advertised by the server in `welcome.features`, the daemon emits `GHOSTSNP` in `TERM_VIEWPORT` (`0x02`).
     - Clients MUST dispatch `TERM_VIEWPORT` (`0x02`) payloads by their **8-byte magic header** (`b"KORESNP1"` vs `b"GHOSTSNP"`), so the daemon can always fall back to `KORESNP1` (e.g., if a federated peer does not support `GHOSTSNP`, or if the encoded `GHOSTSNP` exceeds `MAX_GHOSTSNP_BYTES`).
   - **Wire framing (`GHOSTSNP`)**:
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
- `POST   /api/v2/blocks/input` -> `{ node_ip?, name, data?, text?, data_b64?, hex?, enter? }` (`200 OK` means accepted into the block's input queue and written in order unless the block exits/is killed; `504 Gateway Timeout` means enqueue timed out and nothing was queued, so the caller may safely retry without duplicating input)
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

---

## Object model and event stream (v2.1 draft)

Status: draft for the server team. Nothing in this section is implemented yet. The daemon still serves sections 1 to 3 above. The machine-checked shape of everything below is `kore_proto::object_model` (`crates/kore-proto/src/object_model.rs`). Its tests parse the Rex examples quoted here.

Kore mirrors Rex 1:1 wherever Rex has the concept: same method names, same request and response JSON, same error codes, same ordering rules. Every difference is listed under "Kore-only differences"; the sections before it also mark each one where it applies. Each Rex fact cites its source:

- `rex-api/<method>.txt` is the exact `rex api describe <method>` output of Rex. These are ground truth. The version, Rex 1.0.1 with API revision 31, comes from the study, not from the describe files.
- `rex-cli-study/03` is `rex-cli-study/03-api-actions-lua-protocol.md`, an earlier study of the Rex binary and live frames. It is unverified. Facts that rest only on it are marked "(study)". `rex-cli-study/01` and `/02` are the same study's hook and CLI chapters.
- `rex-probe` is a measurement of an isolated Rex 1.0.1 (API revision 31) instance: `rex events --json` lines for the event types marked "measured" below, the terminal creator's `api.events` schemas as `rex block inspect --json` prints them, the server limits and their errors, and CLI exit codes. It is ground truth for what it shows. IDs, pids, and paths quoted from it are redacted.
- `rex-agent-guide` is `specs/rex-mac-src/rex-agent-guide.md`, the agent guide shipped with Rex, and `rex-cli-help/<command>.txt` is `rex <command> --help`. Both are secondary sources.

### Entities and IDs

| Entity | ID | Label | Position | Holds |
|---|---|---|---|---|
| Host | `host_id`: a bare UUID naming a machine and account, no prefix (rex-api/session.view.txt `host_id`). Two servers share it only when they see the same files, and it means nothing else (rex-api/server.status.txt). Host-list entries have their own `host:<uuid>` ID (rex-api/hosts.list.txt). Kore adds `node_id`, a bare UUID per daemon, for routing ("Kore-only differences"). | host-list `label`, at most 64 chars, unique ignoring case (rex-api/hosts.list.txt) | host list sorted by label | blocks that run on it |
| Session | `session:<uuid>` | at most 128 chars; server picks a unique one such as `quiet-meadow` if none (rex-api/session.create.txt) | order of `session.list`; new sessions go last; `session.move` reorders (rex-api/session.list.txt) | ordered windows, active window, detached blocks |
| Window | `window:<uuid>` | at most 128 chars; default `Window 89abcdef` from its ID (rex-api/session.new_window.txt) | 1-based position in `windows` order, the tab order (rex-api/target.resolve.txt) | one tiled layer, then floating layers back to front |
| Layer | `layer:<uuid>` | none | z-order in `layers` | one split tree; `kind` `tiled` or `floating`; `bounds`; `state` (rex-api/session.view.txt) |
| Split | `split:<uuid>` | none | none | `direction`, `ratio`, `before`, `after`; ID stable while the split exists (rex-api/session.view.txt) |
| Block | `block:<uuid>` | at most 128 chars; starts as the flavor's short name such as `shell`; an empty set restores `Block 89abcdef` (rex-api/session.new_block.txt, rex-api/session.set_block_label.txt) | layout order within a layer | one running program made by a creator and flavor |
| Client | `client:<uuid>`, one per connection, the same for every session it attaches to (rex-api/session.attach.txt) | at most 64 bytes, not unique, removable (rex-api/client.set_label.txt) | connection order (rex-api/client.list.txt) | attachments, owned blocks, undo history. Focus history is held per principal, not per client (rex-api/focus_history.reverse.txt) |

ID rules:

- Rex IDs are `<kind>:<uuid>`. Rex mints UUIDv7, so IDs sort by creation time (study: live IDs such as `block:01a282c8-f4f3-71a5-...`). Kore mints lowercase hyphenated UUIDv7 bodies (`object_model::uuid_v7`). Kore also accepts its pre-v2.1 8-hex bodies (`block:abcd1234`) so existing `KORE_BLOCK` values keep working.
- The short ID is the last six hex digits of an ID, such as `12bef5` (rex-api/target.complete.txt).
- An ID-suffix query is 4 to 32 hex digits matched against the end of an ID (rex-api/target.resolve.txt).
- Blocks are typed by creator and flavor. Rex's terminal is creator `com.superlogical.terminal`, flavor `com.superlogical.terminal.shell` (rex-api/block_creator.list.txt). Kore's are `kore.terminal` and `kore.terminal.shell`. Kore accepts Rex's names as aliases wherever a request names a creator, flavor, or block method (`com.superlogical.terminal`, `com.superlogical.terminal.shell`, `com.superlogical.terminal.<method>`; `canonical_terminal_name`), and always answers with its own. The terminal's data source is `data_ref_id` `terminal` in both.
- Label rules for sessions, windows, and blocks: whitespace trimmed at both ends, at most 128 characters, no control characters, else `bad_request` (rex-api/session.set_label.txt, rex-api/session.set_window_label.txt, rex-api/session.set_block_label.txt).

### Invariants

`ObjectModelStore::check_invariants` checks invariants 1 to 7 and the uniqueness half of 8 on one snapshot of the store. The other half of 8 and invariant 9 are rules about transitions, which no single snapshot can show; the methods that change the store must keep them.

1. Every block belongs to exactly one session and is either placed in exactly one layer of one window of that session, or listed in the session's detached set (rex-api/session.list_blocks.txt `placement`).
2. A window's first layer is the tiled layer with bounds `[0,0,1,1]` and is never minimized. Every other layer is floating (rex-api/session.view.txt `layers`; rex-api/session.set_layer_state.txt).
3. The tiled layer may be empty (`layout: null`) while floating layers remain; it keeps its `layer_id` (rex-api/session.float_block.txt). An empty floating layer is removed (rex-api/session.move_block.txt). A window with no blocks at all is closed (rex-api/session.detach_block.txt).
4. A window keeps at least one visible block, so minimizing the layer holding the last visible blocks fails with `bad_request` (rex-api/session.set_layer_state.txt).
5. Floating bounds are fractions of the window, width and height greater than 0, inside the window (rex-api/session.new_layer.txt). Split ratios are strictly between 0 and 1 (rex-api/session.new_split.txt).
6. A session with windows has an active window; a session without windows has none (rex-api/session.view.txt `active_window_id`).
7. A window's `focused_block_id` is in the window. `zoomed_block_id`, when set, is the focused block. `tiled_zoomed_block_id`, when set, is in the tiled layer. When the focused block is the tiled zoomed block, `zoomed_block_id` equals `tiled_zoomed_block_id`, since `zoomed_block_id` is "the focused block, if it is zoomed" and a client draws it "as that field says" when the two are equal. A `zoomed_block_id` that differs from `tiled_zoomed_block_id` is in a floating layer ("Otherwise it is in a floating layer"). `focused_block_id` is never in a minimized layer, since minimizing the focused layer moves focus away. While `tiled_zoomed_block_id` is set, `focused_block_id` is that block or in a floating layer, never another tiled block, since the tiled zoom "ends when focus moves to a different block of the layout" (rex-api/session.view.txt, rex-api/session.zoom_block.txt, rex-api/session.set_layer_state.txt).
8. Session IDs, window IDs, layer IDs, and split IDs are unique; splits that already existed keep their IDs across `new_split` and `move_block` (rex-api/session.new_split.txt, rex-api/session.move_block.txt).
9. Revisions only go up within a session, including across daemon restart (rex-api/session.view.txt).

### Lifecycle per entity

Session
- Create: `session.create` with optional `label`, `initial_windows`, `idempotency_key`. All windows are created or none; `session_created` is sent only once every initial window is ready. The last initial window becomes the active window. Initial blocks have no owner, and the call does not attach the caller (rex-api/session.create.txt).
- Rename: `session.set_label`. An empty label restores the server-chosen label, even if the session was created with one. A change sends `session_label_changed` then `session_view_changed` (rex-api/session.set_label.txt).
- Reorder: `session.move` with `before_session_id`; sends `session_moved` (rex-api/session.move.txt).
- Destroy: `session.destroy` closes every window and block; `session_destroyed` is the last event about the session. With `undoable: true` from an attached client and a session that has a window, the server hides the session for about a minute with its blocks running. To every client it is destroyed: clients are detached, `session_destroyed` goes out, no `block_closed` is sent then or later (rex-api/session.destroy.txt).

Window
- Create: `session.new_window` with a layout of new blocks, created atomically. It becomes active unless `focus: false`; a session with no active window always activates it. The first new block has focus (rex-api/session.new_window.txt).
- Creation events. Rex documents the order only for `session.transfer_window` (a `block_created` per block, then `window_created`; rex-api/session.transfer_window.txt) and the rule that `window_*` and `active_window_changed` events precede the `session_view_changed` of the same change (rex-api/session.view.txt). Kore applies the same order to every creating method, in one burst before the response:
  1. `block_created` `{block_id}` for each new block, in layout order. The event carries only the ID (rex-probe); a client reads the block with `session.describe_block` or `session.list_blocks`.
  2. `window_created` for each new window (`session.new_window`).
  3. `active_window_changed`, if the active window changed.
  4. `session_view_changed` with the new revision, if the view changed.

  `session.new_block` sends only `block_created`: the revision doesn't change, so `block_created` is how a client following `session.list_blocks` learns to re-read it. `session.new_split` and `session.new_layer` send steps 1 and 4. `session.create` sends only `session_created`, once every initial window is ready, so that "no client sees a half-built session" (rex-api/session.create.txt); the initial windows and blocks are part of the session's first view, which a client reads with `session.attach` or `session.view`. A placed block moved by `session.move_block` from the detached set sends no `block_created`; it already exists.
- Close: `session.close_window`, the active window if `window_id` is left out. If it was active, the next window becomes active, or the previous one if it was last. The window leaves the session as soon as the close starts, so a second close fails with `not_found` (rex-api/session.close_window.txt).
- Undoable close: with `undoable: true` from an attached client, the window's blocks keep running out of every window for about a minute; `block_closed` arrives for each block only once it is freed (rex-api/session.close_window.txt).
- Move: `session.move_window` reorders without changing focus (rex-api/session.move_window.txt). `session.transfer_window` re-parents to another session, keeping window, block, and split IDs, programs, and scrollback. The source sends `window_closed` and a `block_closed` per block; the destination sends a `block_created` per block and then `window_created`. Data streams opened through the source end (rex-api/session.transfer_window.txt).
- Rename: `session.set_window_label`; sends `window_label_changed` then `session_view_changed` (rex-api/session.set_window_label.txt).

Layer
- Create: `session.new_layer` (new blocks) or `session.float_block` (moves a tiled block). The new layer goes in front of every other floating layer (rex-api/session.new_layer.txt, rex-api/session.float_block.txt).
- Close: `session.close_layer`, floating layers only; closes its blocks; focus returns to the layer that had it before; closing the window's last blocks closes the window (rex-api/session.close_layer.txt).
- Restack: `session.raise_layer` and `session.lower_layer`, optionally relative to another floating layer of the same window. A floating layer never goes behind the tiled layer (rex-api/session.lower_layer.txt).
- Move or resize: `session.resize_layer` (rex-api/session.resize_layer.txt).
- Minimize or restore: `session.set_layer_state` with `state` `normal` or `minimized`, and `focus: true` to raise, focus, and activate in one revision (rex-api/session.set_layer_state.txt).

Split
- Created by `session.new_split` (anchor on a block, or on a split to span it), by `session.move_block`, or inside a layout. Removed when one side empties. `session.resize_pane` sets an absolute `ratio` on the innermost split in `direction` with `before_block_id` on its before side and `after_block_id` on its after side; it always raises the revision (rex-api/session.resize_pane.txt).

Block
- Create placed: inside `new_window`, `new_split`, `new_layer`, or `session.create` layouts. Create detached: `session.new_block`, which doesn't change the revision; an attached caller becomes owner (rex-api/session.new_block.txt).
- Place or move: `session.move_block` beside an anchor in any window or layer; returns `created_split_id` and `removed_split_id` (rex-api/session.move_block.txt). `session.swap_blocks` swaps two placed blocks; splits keep their IDs (rex-api/session.swap_blocks.txt).
- Detach: `session.detach_block`; idempotent; if it was the last block the window closes (rex-api/session.detach_block.txt).
- Last visible block leaves (Kore choice). When a close, program exit, `session.detach_block`, or `session.move_block` takes away a window's last visible blocks while minimized floating layers still hold blocks, the frontmost minimized layer is restored to normal in the same revision, and focus moves to it. This keeps invariant 4, which Rex enforces for `set_layer_state` without saying what other methods do (`ObjectModelStore::remove_block` implements it for closes and exits). If focus then lands on the tiled zoomed block, `zoomed_block_id` is set to it again (invariant 7).
- Close: `block.close` with exactly one of `block_id` and `window_id` (that window's focused block). `keep_last: true` fails with `bad_request` instead of closing the only block left in a window, counting floating layers. `undoable: true` holds the block for about a minute; the view changes at once and `block_closed` comes when it is freed. It has an effect only for a client attached to the session and a block that is in a window and has started: "A block that is in no window, or is still starting, closes at once all the same" (rex-api/block.close.txt). Closing a detached block is therefore always final.
- Rename: `session.set_block_label`. Relabeling a detached block sends no event and keeps the revision (rex-api/session.set_block_label.txt).
- Program exit. A terminal made to run a program normally closes when the program exits; with the `exit` option set to keep it open, or after a quick failure, Rex keeps the block where it is, running nothing and accepting no input, and `process` reports `last_exit` (rex-agent-guide "Inspect a terminal"; rex-api/com.superlogical.terminal.process.txt; study for the `exit` option). Kore does the same:
  - The block sends `child_exited` `{exit_code, error?}` first, in every case.
  - Closing: the block leaves as `block.close` without `undoable` does (`ObjectModelStore::remove_block`): `block_closed`, the layout collapses, a window left empty closes, and a placed block raises the revision and sends `session_view_changed`.
  - Kept: the block stays placed or detached, `kore.terminal.process` returns `last_exit`, `kore.terminal.format` still reads the screen, and `kore.terminal.write`, `block.event`, and `data.connect` input are accepted and discarded. Rex does the same: `rex send` to a block kept open after its program exited exits 0 with no output (rex-probe), so the input is accepted and silently dropped, never an error. `block.close` removes it. The store records the exit in `BlockEntity.last_exit`, written synchronously with the exit, so a restart keeps the block exited, never dormant (boot step 3).
  - Kore's `options.exit` values are `close` (default) and `keep_open`, and a quick failure is a non-zero exit within 5 seconds of start. Both are Kore choices until Rex's values are confirmed (open question 13; the probe kept a block open but didn't record how). They apply only to a block started with a command. A shell started without a command is "a terminal that didn't start a program of its own": its `last_exit` is always null, as in Rex (rex-api/com.superlogical.terminal.process.txt), and its exit closes the block, `child_exited` first.
- Dormant (Kore-only). A block whose PTY is gone but whose VT checkpoint survived, as after a machine reboot, stays in place as dormant; input or `kore.terminal.wake` starts its command again in the same block.
- Ownership: `session.own_block` (`take` or `request`) and `session.disown_block`. The block follows its owner's size and theme; ownership passes to the most recent `take`, then `request`, claimant still connected; a reconnecting owner gets its blocks back unless they changed hands since (rex-api/session.own_block.txt).

Client
- Created by the control-connection handshake. Joins a session with `session.attach` or `session.bootstrap`, which sends `client_connected` (rex-api/session.attach.txt). Leaves with `session.detach`, which sends `client_disconnected` and passes owned blocks on (rex-api/session.detach.txt).
- A dropped connection keeps the client ID, attachments, and scripts for 60 seconds with `connection_state: lost`, so it can reconnect. A client that wasn't attached to anything and had no scripts leaves at once, as short-lived CLI clients usually do (rex-api/client.list.txt). Kore counts an `attach_all` as an attachment for this rule (Kore reading; Rex doesn't say). Reconnecting with the `reconnect_token` within the grace period keeps the client (see Resume; study for the token).

Undo
- Each client has one server-wide stack of undoable closes (block, window, session). `client.undo_close` reopens the newest one with the same IDs at its old place, and moves focus there for every attached client. There is no redo. Leaving the session frees the caller's held blocks there at once. Nothing left fails with `not_found` (rex-api/client.undo_close.txt).
- A reopened block or window comes back owned by the caller, its block the window's focused block, its window active. A reopened block ends a zoom on another block in its window; a reopened window comes back with the focus and zoom it had (rex-api/client.undo_close.txt).
- Placement when the old place changed (Kore choice; Rex says only that blocks "come back where they were, with the same block, split, layer, and window IDs"). The hold records the block's window, layer (with its bounds and stack index), parent split (ID, direction, ratio, and the block's side), and the block IDs on the other side of that split. On undo:
  - If the window is no longer in the block's session, it is recreated with its old ID and label at its old index, clamped to the window count (the hold records the label too), unless that ID now names a window elsewhere (moved by `session.transfer_window`); then the block comes back in a new window at the end.
  - If the floating layer is gone, it is recreated with its old ID and bounds at its old stack index, clamped.
  - If some of the recorded sibling blocks are still in that layer, the smallest subtree holding all of the surviving ones is split again with the old split ID, direction, ratio, and side (a new split ID if the old one is in use). If none survives, the layer's whole layout is split that way; an empty layer simply holds the block.
  - The result keeps every invariant; a split that would break one is replaced by a new one.
- A reopened session comes back at its place in the session list with the same ID, as it was destroyed, with its active window and focus. `session_created` announces it, then `session_moved` unless it is last. No client is attached to it, the caller included, and its blocks have no owner: attach to it as to a new session. The caller's own undoable closes in that session stay on its stack; other clients' are freed (rex-api/client.undo_close.txt).
- Kore keeps the PTY running during the hold. Today's undo (`/api/v2/undo-close`) respawns a new shell in the same cwd and is removed.

### `session.view`: revisioned snapshot

`SessionView` (rex-api/session.view.txt):

```json
{
  "revision": 7,
  "session_id": "session:<uuid>",
  "label": "work",
  "active_window_id": "window:<uuid>",
  "windows": [{
    "window_id": "window:<uuid>",
    "label": "editor",
    "focused_block_id": "block:...e1",
    "tiled_zoomed_block_id": "block:...e1",
    "zoomed_block_id": "block:...e1",
    "layers": [{
      "layer_id": "layer:<uuid>",
      "kind": "tiled",
      "bounds": [0, 0, 1, 1],
      "layout": {
        "rect": [0, 0, 1, 1],
        "split": {
          "split_id": "split:<uuid>", "direction": "horizontal", "ratio": 0.5,
          "before": {"rect": [0, 0, 0.5, 1], "block_id": "block:...e1"},
          "after":  {"rect": [0.5, 0, 0.5, 1], "block_id": "block:...e2"}
        }
      },
      "blocks": [
        {"block_id": "block:...e1", "label": "shell", "creator_name": "kore.terminal",
         "flavor": "kore.terminal.shell", "host_id": "<uuid>", "owner": "client:<uuid>"},
        {"block_id": "block:...e2", "label": "logs", "creator_name": "kore.terminal",
         "flavor": "kore.terminal.shell", "host_id": "<uuid of another node>", "reachable": false, "node_id": "<uuid>"}
      ]
    }]
  }]
}
```

Rules (rex-api/session.view.txt unless noted):
- `revision` starts at 0, goes up by one per visible change, and is compared only within one session. A restored session's revision jumps ahead (rex-api/session.attach.txt `revision`).
- Kore's persistence rule, so that a restart can never reuse a revision (`ObjectModelStore::restore`, `RestoredStore::persist`, `FlushTracker`):
  1. On boot, the daemon loads `object_model.json`, adds `REVISION_RESTORE_JUMP` (1024) to every session's revision, and writes the store back atomically before it serves any request. If that write fails, the daemon doesn't serve.
  2. While running, the daemon counts revisions raised since the last completed write, in total across all sessions. At `REVISION_FLUSH_EVERY` (512) it starts a background write. When the count reaches 1023 before a write completes, that change is written synchronously (`FlushAction::Sync`, below). So the disk is never 1024 revisions behind any session.
  3. These changes are always written synchronously:
     - Changes that raise no revision (`StoreChange::Unrevisioned`): `session.create`, `session.destroy` (with or without `undoable`), `client.undo_close` of a session, `session.move`, `session.new_block` (detached), relabeling or closing a detached block, a program exit (closing, or kept with `last_exit`), and boot reconciliation.
     - Revisions that change which blocks the store holds or which session holds them (`StoreChange::SyncRevision`): creating placed blocks, starting an undo hold (`block.close` or `session.close_window` with `undoable`), `client.undo_close` of a block or window, and `session.transfer_window`.

     A held block leaves `object_model.json` when its hold starts; the hold itself lives only in memory. A destroyed session therefore can't come back after a crash, a held block can't come back placed with its PTY still running, and a reopened block can't be lost while its PTY runs.
  4. A synchronous write happens under the store lock, the lock under which the change was applied and under which its events will be queued (ordering rule 2). No other change applies, and no read such as `session.view` or `session.list` sees the change, until it is on disk. The daemon applies the change to a copy of the store and of `FlushTracker`, takes a `WriteTicket` from the copy (`begin_write`), writes the copy, calls `finish_write` on it, and swaps both in only after the write succeeded; a change written without a ticket would stay counted as unwritten. If the write fails, the change never happened: the call fails with `internal` and sends no events, and a PTY it started is hung up. A change that no call made (a program exit, a node's reachability) can't fail that way, so the daemon stops serving instead: it closes every connection with 1011, keeps the last good file, and exits non-zero. Shims outlive it and the next boot reconciles them.
  5. One writer. Background and synchronous writes share one writer lock, under which every write renames its temporary file into place. Each capture has a generation, and the file's generation lives beside the writer lock (`StoreFile`). A write renames only if its capture is newer than the file's (`StoreFile::may_rename`); an older one, such as a background write that a synchronous write overtook, deletes its temporary file and is `superseded`. So a slow background write can never put back state, such as a held block still placed, that a later synchronous write removed. The lock order is store lock, then writer lock; a synchronous write waits at most for one rename.
  6. A crash loses at most the last unwritten revisions of layout state, never a session's existence or a block's identity or membership.
- `session_view_changed` carries only the revision. It can arrive out of order; re-fetch `session.view` only when its revision is higher than the one you hold.
- `window_created`, `window_closed`, `window_label_changed`, `active_window_changed`, and `session_label_changed` arrive before the `session_view_changed` of the same change.
- Only placed blocks appear. `session.list_blocks` lists detached ones too.
- Optional fields are left out when unset: `active_window_id`, `focused_block_id`, both zoom fields, `owner`, `state` (normal). `layout` is `null` for an empty layer.
- Readers draw an unknown layer `kind` as floating, an unknown `direction` as horizontal, an unknown `state` as normal.
- `rect` and `bounds` are `[x, y, w, h]` fractions of the window. Request `bounds` also accept `{"x","y","w","h"}`; responses always use the array (rex-api/session.new_layer.txt).
- The view is structure only. Content comes from block methods such as `kore.terminal.format`.
- Kore-only: `reachable: false` on a block whose federated node is down, and `node_id` on a block that runs on another node than the daemon serving the view. Both are left out otherwise. Because `reachable` is part of the view, a node going down or coming back raises the revision of every session with a placed block on that node and sends `session_view_changed` in each (`ObjectModelStore::raise_revisions_for_node`). Those revisions are persisted like any other. Clients that follow the "re-fetch only on a higher revision" rule therefore see `reachable` flip without tracking `host_reachability_changed`. A detached block's `reachable` in `session.list_blocks` is covered by no revision, so `host_reachability_changed` also goes to every connection joined to any session (Event scope). A block with `reachable: false` and no `node_id` is a migrated block whose node is still unknown (`Migration::unresolved`); a block that runs on the serving daemon is never unreachable, so leaving `node_id` out is unambiguous.

### Control protocol and event stream

Transport. v2.1 control traffic runs on the existing `/ws` endpoint as text frames. The frames are Rex's control frames with `type` renamed to `t`, to share `/ws` with the binary terminal frames of section 2 (study: Rex `/api/control`, `rex.control.v1`, rex-cli-study/03 §2.1). v2.0 messages of section 2.3 that stay, for terminal data subscriptions (`RETAINED_V2_0_CLIENT_MESSAGES`, `RETAINED_V2_0_SERVER_MESSAGES`):
- Client to server: `sub` (with `ticket`), `unsub`, `focus`, `term_pause`, `term_resume`, `term_input`, `resize`, `ping`.
- Server to client: `term_input_ack` (section 2.1.1 depends on it), `pong`, `geom`, and `err` for errors of those messages. `err` (`kore_proto::wire::ServerControl::Err`) gains an optional `code`, an `ErrorCode` value such as `refused` for a share link's resize; it is left out where v2.0 sent none. `term_input_ack`, `pong`, and `err` stay on Tier 0; `geom` stays on its subscription's tier, as today (`ws/session.rs`, `ws/pump.rs`), so it stays ordered with that subscription's `TERM_DATA`. None carries a `seq`; they parse as `kore_proto::wire::ServerControl`, never as `ServerFrame`. A client reads a text frame's `t` to tell them from `welcome`, `response`, and `event`.
- All binary frames of section 2.1 stay.

Removed (`REMOVED_V2_0_CLIENT_MESSAGES`, `REMOVED_V2_0_SERVER_MESSAGES`): the client `own_block`, `roster_sub`, `roster_unsub`, `events_sub`, `layout_sync`, and the server `hello`, `roster`, `layout_sync`, `layout_tree`, `undo_close`, `activity`, `ui_prompt` (now `client_prompt_requested`), and `open_url` (now `client_perform_requested` with action `client.url.open`). The daemon no longer sends an unsolicited server `hello` on connect: the first server text frame is the `welcome` answering the client's `hello`, which carries `boot_id`. Clients that wait for the server `hello` change their gate to `welcome`: the Web client's `helloReady` (`web/src/core/ws.ts`) resolves on `welcome`, and its `boot_id` check reads `welcome.boot_id`. Legacy v2.0 `hello` frames (carrying `client_id` or `protocol_version` without `api_revision`) are rejected loudly with WebSocket close `1008 legacy hello`, and `ControlHello` uses `deny_unknown_fields` so unknown fields close with `1008 malformed hello`; `client.instance_id` replaces `client_id`.

Size and ownership. Ownership is `session.own_block` and `session.disown_block` only. The `lease` field of binary `TERM_RESIZE` and the `own_block` message are removed; a `lease` value is ignored. `TERM_RESIZE` and `resize` stay as this client's size request for a block it streams, the same as `kore.terminal.resize` from this client: it applies at once if the client owns the block or no client does, and otherwise when the client becomes the owner (rex-api/api-list.txt `com.superlogical.terminal.resize`). The server answers a size change with `geom` on the data subscription and `size_changed` on the event stream.

Handshake (within 5 seconds of opening, study). API revisions are Kore's own namespace, starting at 1 (`KORE_API_REVISION`); Rex's revision numbers (0 to 31) mean nothing to Kore. The handshake's `api_revision` / `api_server_revision` is this control revision (`1`, reported by the CLI as `control_api_revision`); the Rex number (`API_REVISION = 31`) is separate CLI metadata (`rex_api_revision`, with a one-release legacy alias `api_revision` in `kore version --json`; see "Version and Revision Identity (Kore 0.8.5)"). The server picks the lower of `hello.api_revision` and its own and closes with 1008 `no common API revision` if that is below either side's minimum (`negotiate_api_revision`). A client checks `welcome.protocol` is `kore.control.v2`. Every `/ws` connection, including one that only carries data subscriptions, must send `hello` as its first frame. Any other first frame, text or binary, or a first text frame that doesn't parse as a Kore `hello`, such as a Rex frame (`type` instead of `t`), closes the connection with 1008.

```json
{"t":"hello","api_revision":1,"api_min_revision":1,"reconnect_token":"<optional>","last_seq":41,
 "client":{"kind":"app","platform":"web","name":"kore-web","version":"2.1.0","label":"studio","instance_id":"tab-7f3a"}}
```
```json
{"t":"welcome","protocol":"kore.control.v2","api_revision":1,"api_server_revision":1,"api_min_revision":1,
 "limits":{"max_message_bytes":1048576,"event_backlog_bytes":8388608},
 "client":{"id":"client:<uuid>","reconnect_token":"<new>","resumed":true,"replayed":true,"next_seq":42},
 "host_id":"<uuid>","node_id":"<uuid>","boot_id":"boot_0123456789ab",
 "features":["federation","snapshot.ghostty.v1"]}
```

`welcome.carriers` (`Vec<Carrier>`, e.g. `[{"carrier":"mosh-udp","port":60001,"subprotocols":["kore.data.terminal.ssp1"]}]`) is `skip_serializing_if = "Vec::is_empty"` and therefore omitted when no secondary carrier is configured (M2–M4 emit no `carriers` field; clients must treat an absent `carriers` field as `[]`). `ControlHello` uses `#[serde(deny_unknown_fields)]` and accepts only: `t` (`"hello"`), `api_revision?`, `api_min_revision?`, `reconnect_token?`, `last_seq?`, `client?` (`{kind?, platform?, name?, version?, label?, instance_id?}`), `features?`, `vt_abi?`.

`hello.client.kind` is `app`, `cli`, `agent`, or `other`; `platform` is `macos`, `ios`, `linux`, `windows`, `freebsd`, `web`, or `other` (rex-api/session.list_clients.txt). Kore's v2.0 `client_kind` values map as `macos|ios|web` to `kind: app` with that platform, and `cli` to `kind: cli`.

Input dedup identity (Kore-only). `hello.client.instance_id` is a stable ID the client chooses once per process or tab, at most 64 bytes, no control characters: the value v2.0 clients send as `hello.client_id`. The input-dedup cache of section 2.1.1 is keyed by `(InputDedupKey, block_id)`, not by the server-minted `client_id`, so a reconnect that ends with a new `client_id` still deduplicates retried input. `input_dedup_key` builds the key from the principal's stable identity (`PrincipalIdentity`: a peer's uid, a bearer token's ID, a share link's ID, a peer daemon's `node_id`) and the `instance_id`. It never uses `principal.display`, which "can be out of date or shared" (rex-api/client.list.txt), and it is a structured value, not a joined string, so no `instance_id` can collide with another principal's key. An anonymous principal, or a client that sends no `instance_id`, is keyed by its `client_id` and must drop its unacked input whenever it gets `resumed: false`. A `hello` whose `instance_id` is present but unusable (empty, over 64 bytes, or with a control character) is refused: the server closes the connection with 1008 `bad instance_id` (`validate_instance_id`), as v2.0 now answers a bad `client_id` with an explicit `err`, rather than silently falling back to the `client_id` and letting the client believe its dedup survives reconnects. The server never shows `instance_id` to other clients (`ClientSelfInfo::public`).

`client_seq` is one counter per key and block, shared by every input path: binary `TERM_INPUT`, the `term_input` message, `kore.terminal.write` (directly or through `block.method`), and `block.event`. A client numbers all its input to one block from one sequence, whatever lane it travels on; a value used on one path is a duplicate on every other.

Bridged input. Input to a block on another node goes through the home's `RemoteBridge`, which opens its own connections to that node. Both sides deduplicate with the same reserve, commit, and rollback (`InputDedupWindow`). The home reserves first: a known duplicate is answered at once, a duplicate in flight gets `in_flight`, and anything else is forwarded with the original `client_seq`. The home commits when the node acks the write (including `deduped: true`) and rolls back when the node answers `ok: false` or the ack is lost with the peer link; the node's own window then catches the retry. Bridges stay per subscription, as in main today (one bridge connection per `sub`, `ws/session.rs`), and routed block calls such as `kore.terminal.write` use a bridge connection of their own. Every bridge connection carrying one originating key sends the same `hello`, the v2.1 shape `{"t":"hello","client":{"kind":"other","name":"kore-bridge","instance_id":<InputDedupKey::forwarded_instance_id>}}`, so on the node they share one key, `(Node{hub}, forwarded instance_id)`: distinct for every originating key, and carrying none of the originating principal's details. Today's bridge `hello` (`client_id`, `client_kind: "bridge"`, `kore-daemon/src/ws/remote_bridge.rs`) changes to this shape, and the home starts checking its own cache for remote subscriptions, which it doesn't today. The `boot_id` rule of section 2.1.1 still applies: the dedup cache is in memory, so a client whose `welcome.boot_id` changed drops its unacked input rather than retry it. REST calls have no `hello`, so they ignore `client_seq` and are never deduplicated.

Requests and responses (study, rex-cli-study/03 §2.1):

```json
{"t":"request","id":"7","method":"session.new_split","payload":{"session_id":"session:<uuid>","direction":"horizontal","side":"after","layout":{"block":{"flavor":"kore.terminal.shell"}}}}
{"t":"response","id":"7","seq":41,"payload":{"anchor_id":"block:...","block_ids":["block:..."],"split_ids":["split:..."],"revision":12}}
{"t":"response","id":"8","seq":41,"error":{"code":"session_not_found","message":"no session session:...","status":404}}
```

Events:

```json
{"t":"event","seq":42,"payload":{"type":"session_created","payload":{"session":{"session_id":"session:<uuid>","label":"work"}}}}
{"t":"event","seq":43,"payload":{"type":"session_event","payload":{"session_id":"session:<uuid>",
  "event":{"type":"block_event","payload":{"block_id":"block:<uuid>","creator_name":"kore.terminal","name":"title_changed","payload":{"title":"vim"}}}}}}
```

Envelope and `seq`. An event is `{type, payload}`, and a session's event is wrapped as `{"type":"session_event","payload":{"session_id","event":{type, payload}}}` (rex-probe: every `rex events --json` line has this shape, and none has a `seq`). That object is the `payload` of the stream message. `seq` is not part of the event: it belongs to the message that carries it, as Rex's own describe files say of both kinds of message: "each event whose `seq` is higher than the response's `seq`" (rex-api/session.attach.txt), "Events arrive in order, and their `seq` has no gaps" and "the response message's `seq`" (rex-api/session.attach_all.txt), and the same rule in rex-api/session.bootstrap.txt. `rex events` prints events, not messages, so its output can't show a `seq`, and the measurement doesn't contradict the describe files. Kore therefore keeps `seq` on the frame, `{"t":"event","seq","payload"}` and `{"t":"response","id","seq",...}`, and no event payload carries one. Only the frame's spelling is Kore's (`t` for Rex's `type`, "Kore-only differences"); the exact layout of Rex's raw `/api/control` message comes from the study (rex-cli-study/03 §2.1) and wasn't captured.

Ordering contract:
1. `seq` starts at 1 and goes up by one per event delivered to the client, with no gaps (rex-api/session.attach_all.txt; study for the start value).
2. One lane. The server queues a connection's responses and events in one FIFO lane, in the order it produces them, and never reorders or drops them (rex-api/session.attach_all.txt: "Events arrive in order"). A response's `seq` is the `seq` of the last event queued to the connection before the server read the state the response describes. So every event with a `seq` at or below a response's `seq` arrives before that response. Rex lets events with a higher `seq` arrive before or after it; Kore narrows that below.
   This only holds if a change and its events are atomic with respect to reads. Kore's rule: the home daemon has one store lock for its object model. A change is applied, recorded with `FlushTracker` (and written, if that says `Sync`), and its events are given their per-connection `seq` and pushed onto the control lane of every receiving connection, all inside one critical section under that lock. A read that answers a request takes the same lock, captures the connection's last queued `seq` as the response's `seq`, reads the state, and queues the response on the control lane, all before releasing it. So a read either sees a change and has every one of its events at or below its `seq`, or sees none of it, and no event of the object model with a higher `seq` can reach the client before the response. Broadcasting events after the lock is released is not allowed. `block_event` carries no object-model state, so it may be queued without the store lock, under the control lane's own lock only. A `block_event` can therefore still arrive just before a response with a lower `seq`, and so can any event before the result of a block method, which reads terminal state outside the store lock; rule 3 covers both.
3. Only snapshot responses suppress events. The snapshots are exactly Rex's three, and Kore applies Rex's rule as written (rex-api/session.attach.txt, rex-api/session.attach_all.txt, rex-api/session.bootstrap.txt):
   - `session.attach` covers every event of that session, `block_event`, `block_*`, and `client_*` included: "The connection starts receiving every event from the session, including `block_event`, before the server reads `view`. Apply `view` first, then each event whose `seq` is higher than the response's `seq`, even one that arrived before the response" (`Event::snapshot_scope`).
   - `session.attach_all` covers the session list: `session_created`, `session_destroyed`, `session_moved`.
   - `session.bootstrap` covers the session list and every event of each session it attached.

   Hold back the covered events while the snapshot is in flight. When it arrives, apply it, drop the covered events at or below its `seq`, and apply the rest in `seq` order. What this drops is history the client doesn't want replayed: a `bell`, `desktop_notification`, or `clipboard_written` from before the attach should not fire, and lasting terminal state (title, pwd, size, `last_exit`) is read with block methods after attaching. Deferring also keeps a newer event from being overwritten by the view, which applying in arrival order would not. Events of other sessions, and events no snapshot covers (`hosts_changed`, `keymap_changed`, the `client_*` top-level events, `host_reachability_changed`), are applied as they arrive.

   Results that replace state without being snapshots never overwrite a newer event. `session.view` follows the revision rule: keep the view with the highest revision. For `session.list`, `session.list_blocks`, `session.list_clients`, and block-method results such as `title`, `pwd`, `size`, or `ports`, an event with a `seq` above the result's `seq` wins: apply the result, then apply again the events of that state above its `seq` that arrived before it (`ReplacingRead`). Rule 2 means this can only happen with `block_event` and block-method results; a Rex-written client needs the rule anyway. Other responses suppress nothing: their `seq` only tells the client which events the result already reflects.
4. `SeqTracker` implements the client side: `begin_snapshot` when a snapshot request is sent, `observe` per event (`Apply`, `Defer` while a snapshot of the event's state is in flight, `Stale`, or `Gap`), `end_snapshot` with the response's `seq` and `SnapshotScope::covered_by`, then `settle` the deferred events in order. Coverage is kept per scope, per session for views, never as one connection-wide watermark. Because `session.bootstrap` can attach a session the client can't name in advance, it holds back every session's events and the session list's until its result arrives. Snapshot methods are unordered, so two snapshots of one scope can arrive in the opposite order to their `seq`. `end_snapshot` returns the scopes whose part of the result to apply; the client discards the part of a snapshot whose `seq` is below the scope's coverage, because it is older than state the client already holds.
5. A connection starts receiving a session's events before the server reads the view it returns (rex-api/session.attach.txt).
6. On one connection, the ordered methods (`MethodSpec::ordered`) run one at a time in arrival order. Others run concurrently. The ordered set is the 28 methods the study lists (study, rex-cli-study/03 §2.1) plus `session.resize_pane`, `session.raise_layer`, `session.lower_layer`, and `session.resize_layer`. Ground truth says `client.key`, `client.action`, `block.event`, "and the methods that change focus or the layout run one at a time, in the order they arrive" (rex-api/client.key.txt, rex-api/client.action.txt, rex-api/block.event.txt). Those four change the layout, so Kore orders them too: `session.resize_pane` sent right after `session.new_split` on one connection then never fails with `not_found`. Ordering extra methods breaks no Rex client.

Overflow and gaps:
- If a client falls more than 8 MiB of events behind, the server closes the connection with WebSocket status 1008 `event backlog exceeded` rather than skip events. The client opens a new connection and calls `session.bootstrap` again (rex-api/session.attach_all.txt; study for the close code).
- An event larger than `max_message_bytes` (1 MiB) is replaced, at the same `seq`, by `event_dropped` naming its type (study). The client re-fetches what it describes, such as the view or a block method result. The server decides delivery on the original event (`Event::delivered_to`) and substitutes `event_dropped` per receiving connection afterwards (`Event::dropped`), and it falls under the original's snapshot scope (`Event::snapshot_scope` reads `event_type` and `session_id`: a session event's type gives that session, `session_created`, `session_destroyed`, and `session_moved` give the session list, any other top-level type none), so a client defers and drops it exactly as it would the original. So the replacement goes exactly where the original would have gone, never to a connection that couldn't see the original's session.
- A client that sees a gap in `seq` must treat its state as unknown, close, and bootstrap again. This should never happen.

Resume. Identity follows Rex; replay is a separate Kore-only optimization (`decide_resume`).
- Identity (Rex). A `hello` with a `reconnect_token` that is valid within the 60-second grace period always gets `resumed: true`: the same `client_id`, attachments, scripts, owned blocks (rex-api/session.own_block.txt: an owner gets its blocks back unless they changed hands since), and undo history (rex-api/client.list.txt; study for the token). The token rotates on every welcome. A connection closed for backlog overflow is a dropped connection like any other, so its client also stays within the grace period. An unknown, expired, or already used token, or a client that left at once, gets a new client with `resumed: false`.
- One connection per client. A resume takes the client over (`ReconnectTokens::rotate` returns a `Takeover`): if the connection that had the client is still open, as with a quick retry or a half-open old connection, the server stops reading it and closes it with 1008 `resumed on another connection` before it sends the welcome. Two connections never act as one client.
- Lost welcome (Kore-only tolerance). A connection can drop after the server used a token and before the client read the welcome carrying the new one. So the token the client presented stays valid beside the new one until the client proves it holds the new one: by sending any frame on the connection that got the latest welcome (a frame on a replaced connection proves nothing, `ReconnectTokens::confirm`), or by presenting the new token. At most one predecessor is kept, and only within the grace period. Until then, "already used" means a token older than that predecessor. A Rex client sees no difference.
- Replay (Kore-only). For each client, Kore keeps a ring of the events assigned to it, bounded by `event_backlog_bytes`: every event queued to its connection, whether or not it was written or arrived, and, while the client is lost, every event produced for it during the grace period. `seq` keeps advancing during the gap. If the ring would exceed its bound during the gap, it is discarded, but `seq` still advances (`EventRing { first_seq: None, next_seq }`). If the resumed `hello` has `last_seq` and the ring still holds `last_seq + 1`, or nothing came after `last_seq`, the welcome has `replayed: true` and `next_seq = last_seq + 1`: the server re-sends every ringed event above `last_seq`, including ones it had written to the dead connection, and then `seq` continues. Otherwise, as after a backlog overflow, it has `replayed: false`, `seq` restarts at 1, and the client calls `session.bootstrap` as a Rex client does after every reconnect (`decide_resume`). A Rex client that sends no `last_seq` always gets `replayed: false`.
- Snapshots in flight. A client that reconnects with a snapshot in flight sends `hello.last_seq` = the highest `seq` it observed, deferred events included (`SeqTracker::applied`), and keeps those events. Responses aren't replayed, so after `replayed: true` it sends every in-flight snapshot request again before it reads a replayed event, and goes on with `SeqTracker::resumed`: the held events stay held until the new responses arrive.
- In-flight requests. The ring holds events, not responses. The server finishes every request it already read from the dropped connection, but their responses are lost and are not sent on the new connection. Waiting `client_*_requested` calls addressed to the client fail with `client_unavailable` for their callers (rex-api/client.perform.txt). When one fails, the server replaces its `client_*_requested` event in the client's ring, at the same `seq`, with `event_dropped` `{event_type, size_bytes: 0, reason: "call_ended"}` (`Event::call_ended`), so a replaying client doesn't open the URL or show the prompt after its caller was told it failed, and `seq` stays gapless. After a reconnect, the client retries only methods that take an `idempotency_key` (`session.create`, `session.new_window`, `session.new_split`, `session.new_block`, `session.new_layer`, and the Kore-only `batch.apply`), with the same key, and input with the same `client_seq`. For everything else it re-reads state (`session.view`, `session.list_blocks`) to learn whether the call took effect.

Event scope (rex-api/session.attach_all.txt, rex-api/session.bootstrap.txt; `Event::delivered_to`):

| Connection state | Receives |
|---|---|
| `session.attach` / `bootstrap` to session S | every event of S, including `block_event`, and `session_destroyed` for S (rex-api/session.destroy.txt: every client is detached and `session_destroyed` goes out) |
| `attach_all` with `event_scope: session` | every session's events except `block_event`, plus `session_created`, `session_destroyed`, `session_moved` |
| `attach_all` with `event_scope: all` | the above plus `block_event` and the client events `client_joined`, `client_left`, `client_changed`, `client_performed`, `client_script_events_dropped` |
| any connection attached with either kind | Kore's `host_reachability_changed` |
| any connection except a share link's | `hosts_changed`, `keymap_changed` |
| wherever the replaced event would have gone | `event_dropped` |
| the addressed client only | `client_perform_requested`, `client_call_requested`, `client_prompt_requested`, `client_prompt_ended`. Each carries a `call_id` that belongs to one client, so the server builds the event for one addressee and sends it only there, whatever the scope. It never broadcasts them. |

A share link's connection (`Receiver::share`, Kore-only) is narrower than every row above, whatever its scope: once it is attached it gets the shared session's events and that session's `session_destroyed`, with `block_event` only of the shared block and without `client_connected`, `client_disconnected`, and `client_connection_changed`, which carry other clients' principals. It gets no top-level event other than that `session_destroyed`: no `session_created`, `session_moved`, `hosts_changed`, `keymap_changed`, `host_reachability_changed`, client events, or addressed events.

`Event::delivered_to(addressee, receiver)` encodes this table; `Receiver` holds the receiving connection's `client_id`, `kind`, scope, joined sessions, and, for a share link, what it shares. A `session_created` sent by `client.undo_close` follows the same rule as any other: no client is attached to the restored session (rex-api/client.undo_close.txt), so only `attach_all` connections get it.

Addressing per event:
- `client_perform_requested` goes to the client named by `client.perform` (rex-api/client.perform.txt).
- `client_call_requested` goes to the client whose `client.action` is still running (rex-api/client.reply.txt).
- `client_prompt_requested` goes to every connected app that can show it, each copy with its own `call_id` (`prompt_recipients`: clients with `kind: app` whose connection isn't lost and whose principal isn't a share link). The first answer or cancel ends the prompt on all of them; every other app then gets `client_prompt_ended` with its own `call_id`. Close the prompt whatever `reason` says. An app that can't show it replies `not_supported` (rex-api/client.reply.txt).

Calling `attach_all` again replaces the scope. A value other than `session` or `all` fails with `bad_request`.

Event catalog. Names are from the describe files and live frames. Payloads marked "measured" are exactly Rex 1.0.1's (rex-probe), and the Rust types write them back byte for byte (`measured_rex_event_frames_parse_and_write_back_exactly`). Payloads marked "Kore" are Kore's proposal for events the probe didn't produce (open question 1).

| Event | Where | Payload | Source |
|---|---|---|---|
| `session_created` | top | `{session: {session_id, label}}`, the session as `session.list` lists it | rex-api/session.create.txt; payload measured |
| `session_destroyed` | top | `{session_id}` | rex-api/session.destroy.txt; payload measured |
| `session_moved` | top | `{session_id, before_session_id?}` | rex-api/session.move.txt |
| `hosts_changed` | top | `{hash}` | rex-api/hosts.list.txt |
| `keymap_changed` | top | `{generation, hash}` | rex-api/server.config_reload.txt |
| `event_dropped` | where the replaced event would have gone | `{event_type, session_id?, block_id?, size_bytes, reason?}`; `reason` left out (too large) or `call_ended` (a replayed call that already failed: don't act on it) | study; payload Kore |
| `client_joined` | top, scope `all` | `{client: ClientInfo}` | rex-api/client.list.txt; payload measured |
| `client_changed` | top, scope `all` | `{client: ClientInfo}` | rex-api/client.list.txt; payload Kore |
| `client_left` | top, scope `all` | `{client_id}` | rex-api/client.list.txt; payload measured |
| `client_performed` | top, scope `all` | `{client_id, requested_by, action, error?}` | rex-api/client.perform.txt; payload Kore |
| `client_script_events_dropped` | top, scope `all` | `{session_id?, count}` | rex-api/session.destroy.txt; payload Kore |
| `client_perform_requested` | top, the named client | `{call_id, action, args?, origin?, session_id?, block_id?, requested_by, timeout_ms}` | rex-api/client.perform.txt, rex-api/client.reply.txt; payload Kore |
| `client_call_requested` | top, the client running the `client.action` | `{call_id, server, method, payload?}` | rex-api/client.action.txt; payload Kore |
| `client_prompt_requested` | top, every connected app, one `call_id` each | `{call_id, prompt}` | rex-api/client.reply.txt; payload Kore |
| `client_prompt_ended` | top, every other app that showed the prompt, with its own `call_id` | `{call_id, reason}` | rex-api/client.reply.txt |
| `host_reachability_changed` | top, any attached connection | `{node_id, host_id?, online, label?}`; the affected sessions also get `session_view_changed` | Kore-only |
| `session_view_changed` | session | `{revision}` | rex-api/session.view.txt; payload measured |
| `session_label_changed` | session | `{label}` | rex-api/session.set_label.txt; payload measured |
| `window_created`, `window_label_changed` | session | `{window_id, label}` | rex-api/session.set_window_label.txt; payload measured |
| `window_closed` | session | `{window_id}` | rex-api/block.close.txt; payload measured |
| `active_window_changed` | session | `{window_id?}`; `window_id` left out when the session has no window left | rex-api/session.view.txt; payload measured with a window, Kore without one |
| `block_created` | session | `{block_id}` only | rex-api/session.transfer_window.txt; payload measured |
| `block_closed` | session | `{block_id}` | rex-api/block.close.txt; payload measured |
| `block_owner_changed` | session | `{block_id, owner?, previous?, reason}`: `owner` left out when the block has no owner after the change, `previous` when it had none before; `reason` such as `create` or `disconnect`, applied whatever it says | rex-api/session.own_block.txt; payload measured |
| `block_event` | session | `{block_id, creator_name, name, payload}`: the event's name is `name`, not `type` | payload measured |
| `client_connected` | session | `{client_id, principal, connected_at}`, flat, not a `ClientInfo` | rex-api/session.attach.txt; payload measured |
| `client_disconnected` | session | `{client_id, principal}` | rex-api/session.detach.txt; payload measured |
| `client_connection_changed` | session | `{client_id, connection_state, connection_lost_at?}` | study; payload Kore |
| `creator_changed` | session | `{creator_name}` | study; payload Kore |

Readers skip event types they don't know; their `seq` still counts (`Event::Unknown`). Rex's `tailscale_status_changed` is never sent by Kore.

Terminal block events. A `kore.terminal` block sends these as `block_event` with `creator_name: "kore.terminal"` and the event's `name`. `TERMINAL_EVENTS` lists them with their status; `session.describe_block` and `block_creator.list` list the supported ones under `api.events` (rex-api/block_creator.list.txt). Names are Rex's (study, rex-cli-study/03 §3.2, 15 events). Every payload is the schema Rex 1.0.1 lists for its terminal creator under `api.events` (rex-probe, `rex block inspect --json`); "measured" marks the ones also captured as live frames. `BlockEventPayload::terminal` parses a terminal event into `TerminalEvent`. "Not in v2.1" events are never sent; poll the matching method instead.

| Event | Status | Payload | Source and v2.0 equivalent |
|---|---|---|---|
| `bell` | supported | `{}` | measured; v2.0 `bell` |
| `child_exited` | supported | `{exit_code, error?}` (`LastExit`): `exit_code` is -1 when there is none, as when a signal ended the program; `error` left out on success | measured; v2.0 `TERM_EVENT` `child_exited` |
| `clipboard_written` | supported | `{text?, id?, bytes?}` (`ClipboardWrittenPayload`): `text` left out when empty or too large for the event, then read it with `clipboard_read` and `id`; `bytes` is the text's length whether or not `text` is included | rex-probe `api.events`; OSC 52 write |
| `desktop_notification` | supported | `{title, body}`; `title` is empty for OSC 9 | rex-probe `api.events`; v2.0 `notification` (OSC 9 / OSC 777) |
| `ports_changed` | supported | exactly the `ports` method's result (`TerminalPortsResult`): `{status, ports, processes, truncated?, id?}`, `processes` required | rex-probe `api.events`; rex-api/com.superlogical.terminal.ports.txt; Kore scans `/proc/net/tcp*` for the block's process tree, which replaces `GET /api/v2/ports` |
| `process_changed` | supported | `{generation, foreground, ancestors?}` (`ProcessChangedPayload`): `foreground` is required and `null` when there is none, as after the program exits, otherwise a process as the `process` method reports it; also sent when the program starts and each time a client starts receiving the terminal's output | measured; Kore's foreground-process probe |
| `program_resume_changed` | supported | `{records, reason}`, the verified OSC 7577 resume summaries without `command` (`ProgramResumeChangedPayload`) | rex-probe `api.events`; OSC 7577 signed program-resume records (`program_resume_records` returns full records including `command`) |
| `program_status_changed` | supported | `{id, record, reason}`: `id` always present, `""` for the root record; `reason` `report`; `record` is `ProgramStatusRecord` `{id?, state, kind?, progress?, app?, effective_app?, title?, msg?, updated_at, owner?}`, closed (`additionalProperties: false`). Its text is `msg` and it has no `seq`, unlike v2.0's `TERM_EVENT` `program_status` (`message`, `seq`) | measured; v2.0 `program_status` (OSC 7501) |
| `program_status_removed` | supported | `{ids, reason}`, `ids` never empty, `reason` one of `clear`, `child_exited`, `reset`, `prompt`, `foreground`, `evicted` | measured; v2.0 `program_status` with state `clear` |
| `progress_report` | supported | `{state, progress?}` (`ProgressReportPayload`), `progress` 0 to 100, left out when the program didn't say | measured; v2.0 `progress` (OSC 9;4) |
| `pwd_changed` | supported | `{pwd, owner?: {pid, name}}` (`PwdChangedPayload`); unlike the `pwd` method's result, `pwd` is always present | measured; v2.0 snapshot `cwd` |
| `selection_copied` | not in v2.1 | Rex: `{text?, id?, bytes?}`, text left out when large, read with `blob_read` | rex-probe `api.events`; Kore selections live in the clients, so the server never sees one (open question 12) |
| `semantic_prompt` | supported, Kore-only | section 2.1.2 `semantic_prompt` | Rex doesn't expose OSC 133 (study) |
| `size_changed` | supported | `{columns, rows, cell_width_px, cell_height_px, owner, principal?}` (`SizeChangedPayload`). It is not the `size` method's result: it has no `desired`; `owner` is required, the client whose size was applied (usually the caller of `resize`, not always the block's owner), `null` when the server made the change; `principal` is who called `resize`, left out when no call caused the change. Rex's schema types `owner` as an object with no properties, so Kore sends the `client_id` string its description names (open question 1) | rex-probe `api.events`; v2.0 `resize` |
| `title_changed` | supported | exactly the `title` method's result (`TerminalTitleResult`): `{title, owner?: {pid, name}}` | measured; rex-api/com.superlogical.terminal.title.txt; v2.0 `title` |
| `url_clicked` | not in v2.1 | Rex: `{url}` | rex-probe `api.events`; Kore clients open links themselves (open question 12) |

`TERM_EVENT` (`0x08`) keeps carrying the v2.0 metadata payloads of section 2.1.2 on data subscriptions only until the clients cut over to `block_event`. After the cutover `block_event` is the only carrier of terminal metadata, and `TERM_EVENT` keeps only `seq_gap`, which belongs to the data stream (open question 10, resolved).

### Focus model and focus history

- Focus is shared session state, not per client. Each window remembers its own focused block; the session has one active window. Typing goes to the active window's focused block (rex-api/session.focus_next_window.txt, rex-api/session.view.txt).
- `session.focus_block` makes the block's window active. `session.focus_window` restores the block that window last had focused (rex-api/session.focus_block.txt, rex-api/session.focus_window.txt).
- Pane order for next/previous is the tiled layout (each split's `before` ahead of `after`), then floating layers back to front. Without `wrap: true`, there is no wrap-around and the call still succeeds (rex-api/session.focus_next_pane.txt). Kore's current `/layout/focus next` always wraps; v2.1 defaults to no wrap.
- `session.focus_direction` searches every block of the active window, floating layers included, by on-screen position; ties go to the front layer; `wrap` defaults to false (rex-api/session.focus_direction.txt).
- Zoom: a window has a tiled zoom and a floating zoom. A zoomed tiled block stays zoomed behind a floating layer that takes focus, and ends when focus moves to a different tiled block, so focus is never on another tiled block while a tiled zoom is set (`check_invariants`); focus that returns to the tiled layer lands on the zoomed block. A zoomed floating block ends its zoom when focus moves anywhere else. Layout changes don't end a zoom unless they move focus or remove the block from the tiled layer (rex-api/session.zoom_block.txt, rex-api/session.focus_block.txt).
- Closing or minimizing the focused layer returns focus to the layer focused before it (`WindowEntity::layer_focus_order`), at its last focused block (rex-api/session.close_layer.txt, rex-api/session.set_layer_state.txt).
- Focus history is per principal, across sessions and windows: "the focus changes the calling principal made" (rex-api/focus_history.reverse.txt). `focus_history.reverse` steps back, filtered by `session_id`, `window_id`, `not_session_id`, `not_window_id`, and returns `{reversed, block_id?, window_id?, session_id?, cursor?}`; pass `cursor` to keep stepping back. The window it lands in becomes that session's active window. Undo makes the reopened place the newest history entry (rex-api/client.undo_close.txt). Rex gives no further model; Kore's (`FocusHistory`, Kore choice):
  - An entry is `{session_id, window_id, block_id, seq}`, where `seq` counts the principal's entries. Principals are compared by `PrincipalIdentity`, so a principal's CLI and app clients share one history. It is runtime-only and holds at most 256 entries (`FOCUS_HISTORY_MAX`).
  - An entry is pushed after every call by the principal that leaves a different block focused in the active window of the session it acted on: the `session.focus_*` methods, creating methods with focus, `session.set_layer_state` with `focus`, `session.zoom_block`, a close or `session.detach_block` whose fallback moves focus, `session.transfer_window` with `focus`, and `client.undo_close`. A repeat of the newest entry adds nothing. Focus changes made by other principals, and by no call (a program exit), push nothing.
  - `focus_history.reverse` moves focus without pushing. It tries entries newest first, below `cursor` when one is given, resolves each block to its current window, and skips an entry whose block was closed or detached, whose block is focused now, or that fails the filters. `cursor` in the result is the landed entry's `seq`. So successive calls passing `cursor` walk back through the history, and a call without `cursor` goes to the newest place other than the current focus, so two such calls toggle between the last two places.
  - The place a reverse lands on is remembered (`FocusHistory::reversed_to`) and pushed just before the next entry. So after focusing A, then B, reversing to A, and focusing C, the next reverse goes back to A, as alt-tab does, not to B.
  - "The current focus" a reverse skips is the focused block of the active window in the session `session_id` names, or, without `session_id`, in the session of the principal's current place: where its last reverse landed, else its newest entry (`FocusHistory::current_place`).
  - With `session_id`, the caller must be attached to that session with either kind, else `conflict` (`Attach::IfGiven`; Rex says "the client must be attached to it" and names no code).

### Client attach, detach, and bootstrap

- `session.bootstrap` is the first request on a new connection: it starts events with `event_scope`, lists sessions, attaches, and can issue data tickets for up to 8 creator/data kinds. With `attach_session_ids` left out, the server attaches `preferred_session_id` or the first session and returns it in `selected_session` (null when there are no sessions). With `attach_session_ids` set, even to `[]`, it returns `attached_sessions` and `selected_session` is null. If the call fails, close the connection and start over (rex-api/session.bootstrap.txt).
- `session.attach` joins one session and returns `{client_id, view}`; repeating it is safe (rex-api/session.attach.txt).
- `session.attach_all` receives events without joining: the connection can call methods on every session but isn't listed by `session.list_clients`, can't call `data.connect`, and can't own blocks (rex-api/session.attach_all.txt).
- `session.detach` leaves a session; detaching from a session it isn't attached to succeeds (rex-api/session.detach.txt).
- Methods that take a `session_id` need an attachment of either kind, else `conflict` (rex-api/session.attach.txt). `data.connect` needs a join (`conflict`); `own_block` and `disown_block` need a join (`bad_request`) (rex-api/data.connect.txt, rex-api/session.own_block.txt). `MethodSpec::attach` records this per method.
- Data connections: `data.connect` returns a single-use ticket valid for `expires_in_ms` (60 s) and bound to the user. In Kore the ticket goes in the existing `/ws` `sub` message as `ticket` instead of `name`/`node_ip`, and a ticket may be bound to `subprotocol` `kore.data.terminal.v2` (binary frames of section 2) or `kore.data.terminal.ssp1` (mosh carrier) (rex-api/data.connect.txt). A ticket works once, even if the `sub` fails. A `sub` whose `subprotocol` differs from the ticket's fails before any data is sent, as Rex's REJECT 0x07 does. A ticket is bound to the client that called `data.connect` or `session.bootstrap`, not only to the user: the `sub` acts as that client on whichever `/ws` connection carries it, which must be authenticated as the same principal (Rex: "Only a data connection from the same user can use it"). So `TERM_RESIZE` and `resize` on it are that client's size requests under the owner rule, and its `TERM_INPUT` deduplicates under that client's `InputDedupKey`. A ticket also records the access of the principal that asked for it (`DataAccess`). A share link's stream is read-only: its `TERM_INPUT` and `term_input` get `term_input_ack` `{ok: false, deduped: false, error: "refused"}` and write nothing, and its `TERM_RESIZE` and `resize` get `err` with code `refused` and change no size. (The v2.0 `err` message, `ServerControl::Err`, gains an optional `code` field for this, an `ErrorCode` value; readers that don't know it ignore it.) Output, `TERM_EVENT`, `geom`, `term_pause`, and `term_resume` work as for any client.

Byte transfer: `kore.data.bytes.v1` (Kore's `rex.data.bytes.v1`). `kore.terminal.upload_begin` and `kore.terminal.download_begin` take Rex's arguments (`ref` is `upload:<uuid>` or `download:<uuid>`, chosen by the client) and return Rex's results, including a `ticket` for this subprotocol (rex-api/com.superlogical.terminal.upload_begin.txt, rex-api/com.superlogical.terminal.download_begin.txt). One stream carries one file's bytes on `/ws` binary frames with the 12-byte header of section 2.1 (`object_model::bytes_frame`):
- Open: `{"t":"sub","id":"<ref>","sub_id":<u16>,"ticket":"<ticket>","subprotocol":"kore.data.bytes.v1"}`. The ticket names the block, the direction, and the file. A bad, used, or expired ticket, or a wrong subprotocol, is answered with `BYTES_END` `{ok:false, error}` on that `sub_id`.
- `0x0A BYTES_DATA`, either direction: header `seq` is the offset of the chunk's first byte; payload is 1 to 65536 raw bytes. Chunks arrive in offset order without gaps.
- `0x0C BYTES_CREDIT`, either direction: header `seq` is the total number of bytes the receiver lets the sender have sent; empty payload. Each side starts with 256 KiB of credit and never sends beyond its credit. Credit bounds how much a transfer queues. `BYTES_CREDIT` and `BYTES_END` go on the control lane, which never evicts (Tier 0 evicts its oldest frame at 256 entries, `ws/outbox.rs`, and a lost `BYTES_END` would hang the transfer); they carry no event `seq`. `BYTES_DATA` goes on its own byte queue, never evicted. The writer never serves it ahead of Tier 0, the control lane, or Tier 1 (the active pane's echo). It shares the rest of the link with Tiers 2 and 3 by bytes, not frames: deficit round robin with a 64 KiB quantum per turn for the byte queue and for Tiers 2 and 3 together, so a 64 KiB chunk never takes more than half the link from terminal output, and a download from a block running `tail -f` still progresses (Kore choice).
- `0x0B BYTES_END`, either direction: header `seq` is the total number of bytes the sender sent; payload JSON `{"ok":true}` or `{"ok":false,"error":{"code","message","status"}}` (`BytesEnd`). Download: the server sends the file and then `BYTES_END`. Upload: the client sends exactly `size` bytes and `BYTES_END {ok:true}`; the server answers `BYTES_END {ok:true}` once the file is in place, and once every file of a `batch` is in place the terminal types their paths as if pasted (rex-api/com.superlogical.terminal.upload_begin.txt). Either side aborts with `BYTES_END {ok:false}` at any time.
- No resume: Rex resumes data streams by byte offset (study §2.2); a `kore.data.bytes.v1` stream ends when its `/ws` connection drops, and the client calls `*_begin` again. Byte streams never use the mosh carrier.

### Target resolution

`target.resolve` takes `kinds` (`session`, `window`, `block`, or `client`, each once, `client` only alone), `queries`, optional `context` `{block_id, client_id, session_id}` and `scope` `{session, window}`. Each query gets a result with `status` `resolved` (with `target`), `not_found`, or `ambiguous` (with `candidates`); a query that doesn't match never fails the call (rex-api/target.resolve.txt).

Each query is tried in this order, stopping at the first step that matches anything:
1. Full ID. A query that starts like an ID (`block:`) is only tried as an ID. When `kinds` has `session` but not `block`, a full block ID names the session holding it, searched across every session.
2. Label, ignoring case.
3. Window position, 1-based in tab order. Only windows have positions.
4. ID suffix of 4 to 32 hex digits.

If the winning step matches several things, the result is `ambiguous`. So a window labeled `2` wins over the second window. An empty query asks for the default: the context block, else the focused block of the active window; an empty session query picks the caller's session or the only one. Without `scope.session`, windows and blocks are searched only in the caller's session, found from `context.block_id` first, then `context.session_id`. `scope` with `kinds` including `session`, `scope.window` with kinds other than just `block`, or a control character fails with `bad_request` (rex-api/target.resolve.txt).

`target.complete` lists labels (sorted ignoring case), window positions, and short IDs starting with a prefix, grouped by kind in `kinds` order (rex-api/target.complete.txt).

CLI mapping: the `kore` CLI resolves every `-s`, `-w`, `-b`, and `-C` argument through `target.resolve` with `context.block_id = $KORE_BLOCK`. `not_found` exits 3. `ambiguous` exits 3 too, writes nothing to stdout, and prints the candidates on stderr, one per line, as Rex 1.0.1 does (rex-probe `ambiguous_kill`, `ambiguous_wait`, `ambiguous_session_inspect`). Before resolving, the CLI rejects a query with a control character itself, with exit 2 (`check_cli_target`, rex-probe `ctrl_char_*`); the `bad_request` the server would answer is for API callers.

### Errors and CLI exit codes

Errors are `{"code","message","status"}` (study, rex-cli-study/03 §2.1). `ErrorCode::http_status` and `ErrorCode::cli_exit_code` encode this table.

CLI exit codes follow Rex 1.0.1 exactly where it was measured (rex-probe batches 1 and 2: `b_exit_codes.json`, `d_limits.json`, `e1_timeouts.json`, `e2_disconnect_and_auth.json`, `e4_cp.json`, `e5_open_and_do.json`, `e6_block_window_session.json`, `e8_env_color_suffix_ctrl.json`; the CLI spec's §1.5, `v2/docs/CLI_PARITY.md`, gives the same table, extended by §0.4 for 0.8.5). What decides the exit is the class of failure (`CliFailure::exit_code`), not the error code alone:
- 2: the CLI rejects its own command line, flags or argument values, before sending anything. A target with a control character is one of these: the CLI checks it (`check_cli_target`) and never sends it, so the server's `bad_request` for it never reaches the user.
- 3: a target that `target.resolve` reports `not_found` or `ambiguous`, including `open`'s client with no app connected, and `api call` of an unknown method (`method_not_found`).
- 4: the CLI can't reach or keep the server: nothing listening with autostart off, the global `--timeout` expiring while connecting, HTTP 401 or 403 refusing the connection whatever the body says, a close before `welcome`, or the connection lost after it opened, as when the server goes away while `events` streams.
- 1: everything else, including every error a server returns in-band on an open connection except `method_not_found` from `api call`: `bad_request`, `conflict`, `timeout`, an in-band 403, and a `not_found` or `session_not_found` that a method returns.

| Exit | When | Basis |
|---|---|---|
| 0 | success; also `send-key G`, `session move` to where the session already is | measured |
| 1 | an in-band server error (`CliFailure::Server`): `bad_request` (`swap A A`, `api call session.new_window` without `layout`), `conflict` (every limit), a 403 with a code on an open connection (Rex: `server.config_reload` over TCP, `status=403 code=internal`; Kore: `refused`), a `not_found` a method returns (`cp`'s remote `not found: stat ...` and `not found: <glob> matches nothing`), and every other code in the table below | measured for `bad_request`, `conflict`, the in-band 403, and `cp`; Rex's rule for the rest |
| 1 | a server-reported `not_found` or `session_not_found` (0.8.5; before 0.8.5 this exited `3`). `KORE_LEGACY_EXIT_CODES=1` restores the old `3` mapping for one release | Kore 0.8.5 choice (§0.4 of `v2/docs/CLI_PARITY.md`) |
| 1 | `block call` of a method the block doesn't have: the CLI checks the block's `api.methods` first and fails with `block <short-id> has no method "<m>"; methods: ...`, and a `method_not_found` the server still returns for it exits 1 too (`CliCommand::BlockCall`) | measured |
| 1 | a local failure (`CliFailure::Local`): `wait --for` expiry (`wait timed out after 300ms`), a missing local `cp` source, an unknown host label for `hosts edit` or `hosts remove`, a Lua error in `do`, an unimplemented command | measured |
| 2 | the CLI rejects its own command line before sending anything (`CliFailure::Usage`): an unknown flag or shorthand, `split --ratio 0`, a 129-character label, an unknown key name, invalid JSON for `block call`, `window move --index 0`, `cp` of a directory without `-r`, a target with a control character (`target "bad\nquery" contains a control character`) | measured |
| 3 | `target.resolve` reports `not_found` or `ambiguous` for an argument (`CliFailure::Target`); `open` with no app client (`client target default not found: no app client is connected`) | measured |
| 3 | `api call` of an unknown method: server `method_not_found` | measured |
| 4 | no server at the address and autostart off; the global `--timeout` expiring while connecting (`connecting to Rex server <address> timed out after 1s`); HTTP 401 or 403 refusing the connection, with a plain or coded body (`unauthenticated`, `permission_denied`, `forbidden`) (`CliFailure::Connect`) | measured |
| 4 | the connection lost after it opened, such as the server going away while `events` streams (`server went away`), after the events already received are printed (`CliFailure::ConnectionLost`) | measured |
| 4 | Kore's `unauthorized` and `host_unreachable`; any other HTTP status that refuses the connection; a close before `welcome`; a request with no answer before its deadline | Kore choice; not measured in Rex |
| 130 | `kore events` stopped by an interrupt, with `Error: interrupted` on stderr | measured |
| 5 | **[Kore-only]** closed-loop verification failed (`--verify`, `kore block verify`, `kore workspace apply --verify`); JSON error code `verify_failed` | Kore 0.8.5 choice; Rex 1.0.1 has no verification level |
| 2 | `kore help <unknown topic>` and `kore guide <unknown topic>` are usage errors (0.8.5). Rex prints root help and exits `0` for an unknown help topic | measured for Rex; Kore 0.8.5 choice |
| the program's | `kore run --wait`, `kore split --wait`, `kore wait`: the program's exit status, with `Error: exit status <n>` on stderr when it isn't 0 | measured |

The two timeouts are different classes. The global `--timeout` bounds connecting; when it expires the CLI has no server and exits 4, and no server error code is involved. `wait --for` expiry and a `timeout` a server returns (`client.perform`, a Lua action) are outcomes on a working connection and exit 1.

The phase decides 401 and 403. Over `/ws`, a 401 or 403 answering the upgrade refuses the connection and exits 4 whatever its body says; once `welcome` arrived, every error is in-band and follows its code. A REST call has no separate connect phase, so its auth check plays that part (`cli_exit_code_for_rest`): a 401 exits 4 whatever the body says, and so does a 403 unless its code is `refused`, the only code Kore's method layer answers with 403, which exits 1.

Target resolution and methods are separate too. The CLI resolves every target argument with `target.resolve` before calling the method, so "not found" for an argument is a result status, exit 3. A `not_found` or `session_not_found` that the method itself returns, because the target went away in between or because a block method such as a download didn't find its file, exits 1, as Rex's `cp` does. `kore open` resolves its client with `target.resolve` (kinds `client`, the empty query), so no app client is a `not_found` status and exits 3; `client_unavailable` stays for a named client that is reconnecting or gone during a call, and exits 1.

Over REST the CLI reads the `{"error":{"code","message","status"}}` body; over `/ws` it uses the response's `error.code`. An unknown code exits 1. Only a REST body with no code, such as a proxy's error page or a v2.0 string error, falls back to the status (`cli_exit_code_for_status`): 401, 403, 408, 502, 503, and 504 exit 4, 404 and 410 exit 3, and any other status exits 1. As of 0.8.5 `exit.rs::classify_http_status` implements exactly that mapping, and `classify_error_code` maps codes first (with `KORE_LEGACY_EXIT_CODES=1` restoring `not_found`/`session_not_found` → 3 for one release).

Order of checks, the same over `/ws` and REST:
1. An unknown method or block method fails with `method_not_found`.
2. A caller the method's `MethodSpec::access` doesn't allow fails with `refused`.
3. A payload that doesn't deserialize into the method's request type fails with `bad_request` (400) and serde's message (`parse_payload`): an unknown field (such as `client_id` on `client.set_label` or `client.undo_close`), a missing required field (`block_id` on `session.set_block_label`), a wrong type, a negative integer such as `timeout_ms`, or an unknown enum value (`mode`, `state`, `direction`, `event_scope`). REST never answers 422 and never maps a parse failure to `internal`.
4. A `session_id` naming no session fails with `session_not_found`.
5. A missing attachment fails per `MethodSpec::attach` (`conflict`, or `bad_request` for `own_block` and `disown_block`).
6. Then the method's own checks, as its row lists.

Every method that takes a `session_id` can fail with `session_not_found` and, per `MethodSpec::attach`, `conflict` or `bad_request`, and every method can fail with `bad_request` for a payload that doesn't parse. The Errors columns below list only the method's own errors on top of these. The number after each code is the exit when the code reaches the CLI in-band (`ErrorCode::cli_exit_code`); a target argument that doesn't resolve exits 3 before the method is called.

| Code | HTTP | Exit | Typical cause |
|---|---|---|---|
| `bad_request` | 400 | 1 | malformed layout, bad ratio or bounds, both or neither of two exclusive fields, `keep_last` refusal (measured: exit 1) |
| `not_supported` | 400 | 1 | client declined an action it doesn't offer |
| `revision_too_low` | 400 | 1 | API revision mismatch |
| `unauthorized` (Kore) | 401 | 4 | missing or wrong token: the auth layer refuses the connection or REST call, so the CLI has no server that will talk to it |
| `refused` | 403 | 1 | another client deliberately declined an action; or the caller's principal may not call the method (`MethodSpec::access`: a share principal outside its allowlist, `server.config_reload` off the local socket), which Rex also answers with 403. Both exit 1: a deliberate refusal, not a failed login |
| `not_found` | 404 | 1 | window, layer, block, client, or flavor unknown to the method, or a file a block method didn't find (measured for `cp`: exit 1). An argument that doesn't resolve fails earlier, in `target.resolve`, with exit 3 |
| `method_not_found` | 404 | 3 | unknown method or block method (measured for `api call`: exit 3). `kore block call` exits 1 instead (`CliCommand::BlockCall`, measured) |
| `session_not_found` | 404 | 1 | unknown session, returned by the method; a session argument that doesn't resolve exits 3 |
| `conflict` | 409 | 1 | not attached; limits ("Limits", measured: exit 1); session has no windows; wrong creator for a full-name block method; `in_flight`, an input whose `client_seq` is still being written or whose dedup window is full of writes in flight (retry on a backoff timer, section 2.1.1) |
| `client_unavailable` | 409 | 1 | target client reconnecting, queue full, or gone |
| `too_large` | 413 | 1 | message over the limit |
| `host_unreachable` (Kore) | 502 | 4 | a federated block's node is down |
| `timeout` | 504 | 1 | `client.perform` or Lua action timed out on the server. The CLI's own `--timeout` expiring while connecting is not this code: it exits 4 (`ConnectFailure::Deadline`) |
| `internal` (and unknown codes) | 500 | 1 | server bug |

Limits. Kore enforces Rex 1.0.1's defaults, measured on a live instance (rex-probe; `rex server --help` lists them as `--max-sessions`, `--max-windows`, `--max-panes`, `--max-blocks`): 64 sessions per daemon, 64 windows per session, 64 panes (placed blocks, tiled and floating) per window, and 1024 blocks per daemon, counting every block in its store and its undo holds wherever it runs. Each is configurable, 0 for no limit (`ServerLimits`). A create that would exceed one fails with `conflict` (409, exit 1) and Rex's message, such as `server already has its maximum of 64 sessions; destroy one before creating another` or `limit reached: window window:<uuid> would have 65 panes, more than its maximum of 64; close a pane or use another window`. The check runs before anything is created, so a layout that doesn't fit creates nothing.

Commands that wait for a program (`kore run --wait`, `kore split --wait`, `kore wait`) exit with the program's exit code instead, as Rex's do (rex-probe `run_wait_exit7_json`, `run_wait_exit300_human`, `wait_json`).

### Kore surface

Every method is a `/ws` request frame `{"t":"request","id","method":"<name>","payload":<request>}`. Methods marked REST are also `POST /api/v2/call/<name>` with the request as the JSON body; the response body is the method's result, and an error is `{"error":{"code","message","status"}}` with that HTTP status. A REST call has no connection, so it acts as a short-lived `kind: cli` client attached with `attach_all` for the duration of the call: `undoable` has no effect and ownership is unchanged. Read-only aliases: `GET /api/v2/sessions` (`session.list`), `GET /api/v2/sessions/:session_id/view`, `GET /api/v2/sessions/:session_id/blocks`, `GET /api/v2/clients` (`client.list`), `GET /api/v2/help` (`help.all`), `GET /api/v2/status` (`server.status`).

The request and response JSON of each method is exactly the cited Rex file's, plus the Kore-only fields named in the notes. `?` marks optional fields. "Local only" means the local Unix socket only (Rex `Local: true`); "owner only" means the local socket or a bearer-token principal, never a share link or a peer daemon (Kore choice, open question 8). Every other method is callable by any authenticated client principal (the local socket, a bearer token, or a CLI relayed from a remote block), never by a share link unless it is on the share allowlist ("Web client"), and never by a peer daemon. A peer daemon (`node`) may call only `server.status`, `server.version`, and `server.whoami` (`Access::Federated`); what it does for routed blocks (starting a PTY, the give-up of migration, the boot step 5 list, bridged streams, input, and block methods) uses the peer link's own calls, which accept only `node` principals and are specified with the daemon work. `MethodSpec::access` records the level (`Access::Share`, `Any`, `Federated`, `Owner`, `Local`) and `Access::allows` decides it; a caller it doesn't allow fails with `refused`. The Rust types are in `kore_proto::object_model`. "WS" means `/ws` only. "O" marks an ordered method (ordering rule 6).

Session lifecycle and attachment

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `session.create` | REST | `{label?, initial_windows?: [{layout, window_label?}], idempotency_key?}` -> `{session_id, initial_windows?: [{window_id, block_ids, revision}]}` | `bad_request` (1) malformed layout or ambiguous `host`; `not_found` (1) flavor or `host`; `conflict` (1) session limit; `host_unreachable` (4) remote `host` | rex-api/session.create.txt |
| `session.destroy` | REST | `{session_id, undoable?}` -> `{}` | `session_not_found` (1); `conflict` (1) not attached | rex-api/session.destroy.txt |
| `session.list` | REST | `{}` -> `{sessions: [{session_id, label}]}` | none | rex-api/session.list.txt |
| `session.move` | REST | `{session_id, before_session_id?}` -> `{}` | `bad_request` (1) before itself; `session_not_found` (1); `conflict` (1) | rex-api/session.move.txt |
| `session.set_label` | REST | `{session_id, label?}` -> `{revision}` | `bad_request` (1) label rules | rex-api/session.set_label.txt |
| `session.view` | REST | `{session_id}` -> `SessionView` | `session_not_found` (1); `conflict` (1) | rex-api/session.view.txt |
| `session.list_blocks` | REST | `{session_id}` -> `{blocks: [{block_id, label, creator_name, flavor, host_id, placement, window_id?, owner?, reachable?, node_id?}]}` sorted by `block_id` | `session_not_found` (1) | rex-api/session.list_blocks.txt |
| `session.list_clients` | REST | `{session_id}` -> `{clients: [ClientInfo]}` in attach order | `session_not_found` (1) | rex-api/session.list_clients.txt |
| `session.help` | REST | `{session_id}` -> `help.all` document with an `http` field, limited to the session | `session_not_found` (1) | rex-api/session.help.txt |
| `session.attach` | WS | `{session_id}` -> `{client_id, view}` | `session_not_found` (1) | rex-api/session.attach.txt |
| `session.attach_all` | WS | `{event_scope}` -> `{sessions}` | `bad_request` (1) scope | rex-api/session.attach_all.txt |
| `session.bootstrap` | WS | `{event_scope, attach_session_ids?, preferred_session_id?, data_tickets?: [{creator_name, data_ref_id, subprotocol?}]}` -> `{client_id, server_status, attach_all, selected_session, attached_sessions?, data_tickets?}` | `bad_request` (1); `session_not_found` (1) selected session destroyed mid-call | rex-api/session.bootstrap.txt |
| `session.detach` | WS | `{session_id}` -> `{}` | none | rex-api/session.detach.txt |

Windows

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `session.new_window` O | REST | `{session_id, layout, window_label?, focus?, idempotency_key?}` -> `{window_id, block_ids, revision}` | `bad_request` (1) missing or malformed layout; `not_found` (1) flavor; `conflict` (1) limits; `host_unreachable` (4) remote `host` | rex-api/session.new_window.txt |
| `session.close_window` O | REST | `{session_id, window_id?, undoable?}` -> `{revision}` | `not_found` (1); `conflict` (1) no windows | rex-api/session.close_window.txt |
| `session.focus_window` O | REST | `{session_id, window_id}` -> `{revision}` | `not_found` (1) | rex-api/session.focus_window.txt |
| `session.focus_next_window` O, `session.focus_previous_window` O | REST | `{session_id, wrap?}` -> `{revision}` | `conflict` (1) no windows | rex-api/session.focus_next_window.txt, rex-api/session.focus_previous_window.txt |
| `session.move_window` O | REST | `{session_id, window_id, before_window_id?}` -> `{revision}` | `bad_request` (1) before itself; `not_found` (1) | rex-api/session.move_window.txt |
| `session.set_window_label` | REST | `{session_id, window_id, label?}` -> `{revision}` | `bad_request` (1); `not_found` (1) | rex-api/session.set_window_label.txt |
| `session.transfer_window` O | REST | `{session_id, window_id, to_session_id, before_window_id?, focus?}` -> `{revision, to_revision}` | `bad_request` (1) same session; `not_found` (1); `session_not_found` (1); `conflict` (1) limit or block busy | rex-api/session.transfer_window.txt |

Splits, blocks, and panes

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `session.new_split` O | REST | `{session_id, direction, side, layout, anchor_id?, window_id?, ratio?, focus?, idempotency_key?}` -> `{anchor_id, block_ids, split_ids, revision}` | `bad_request` (1) both anchors, ratio, layout; `not_found` (1) anchor or flavor; `conflict` (1) no windows or limits; `host_unreachable` (4) remote `host` | rex-api/session.new_split.txt |
| `session.new_block` | REST | `{session_id, flavor, label?, options?, idempotency_key?, host?}` -> `{block_id, revision}` | `bad_request` (1); `not_found` (1) flavor; `conflict` (1) limit; `host_unreachable` (4) | rex-api/session.new_block.txt |
| `session.describe_block` | REST | `{session_id, block_id}` -> `{block: BlockListing, api?: {methods, events}}` | `not_found` (1) | rex-api/session.describe_block.txt |
| `session.detach_block` O | REST | `{session_id, block_id}` -> `{revision}` | `not_found` (1) | rex-api/session.detach_block.txt |
| `session.move_block` O | REST | `{session_id, block_id, anchor_block_id, direction?, side?, ratio?}` -> `{created_split_id, removed_split_id?, revision}` | `bad_request` (1) same block or ratio; `not_found` (1); `conflict` (1) limit | rex-api/session.move_block.txt |
| `session.swap_blocks` O | REST | `{session_id, block_id, other_block_id}` -> `{revision}` | `bad_request` (1) same block; `not_found` (1) detached | rex-api/session.swap_blocks.txt |
| `session.resize_pane` O | REST | `{session_id, direction, before_block_id, after_block_id, ratio}` -> `{revision}` | `bad_request` (1) same block, ratio, no matching split; `not_found` (1) | rex-api/session.resize_pane.txt |
| `session.zoom_block` O | REST | `{session_id, block_id?, window_id?, zoom?}` -> `{block_id, zoomed, revision}` | `bad_request` (1) both; `not_found` (1); `conflict` (1) no windows | rex-api/session.zoom_block.txt |
| `session.set_block_label` | REST | `{session_id, block_id, label?}` -> `{revision}` | `bad_request` (1) missing `block_id` or label rules; `not_found` (1) | rex-api/session.set_block_label.txt |
| `session.own_block` O | WS | `{session_id, block_ids?, mode?: take\|request}` -> `{blocks: [{block_id, owner?}]}` | `bad_request` (1) mode, unknown block, not joined | rex-api/session.own_block.txt |
| `session.disown_block` O | WS | `{session_id, block_ids?}` -> `{blocks: [{block_id, owner?}]}` | `bad_request` (1) | rex-api/session.disown_block.txt |

Focus

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `session.focus_block` O | REST | `{session_id, block_id}` -> `{revision}` | `not_found` (1) detached or unknown | rex-api/session.focus_block.txt |
| `session.focus_direction` O | REST | `{session_id, direction: left\|right\|up\|down, wrap?}` -> `{revision}` | `conflict` (1) no windows | rex-api/session.focus_direction.txt |
| `session.focus_next_pane` O, `session.focus_previous_pane` O | REST | `{session_id, wrap?}` -> `{revision}` | `conflict` (1) no windows | rex-api/session.focus_next_pane.txt, rex-api/session.focus_previous_pane.txt |
| `focus_history.reverse` O | WS | `{cursor?, session_id?, window_id?, not_session_id?, not_window_id?}` -> `{reversed, block_id?, window_id?, session_id?, cursor?}` | `conflict` (1) `session_id` not attached (Kore choice of code) | rex-api/focus_history.reverse.txt |

Floating layers

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `session.new_layer` O | REST | `{session_id, bounds, layout, window_id?, focus?, idempotency_key?}` -> `{layer_id, block_ids, revision}` | `bad_request` (1) bounds or layout; `not_found` (1); `conflict` (1); `host_unreachable` (4) remote `host` | rex-api/session.new_layer.txt |
| `session.float_block` O | REST | `{session_id, block_id, bounds}` -> `{layer_id, revision}` | `bad_request` (1) already floating or bounds; `not_found` (1) | rex-api/session.float_block.txt |
| `session.close_layer` O | REST | `{session_id, layer_id}` -> `{revision}` | `bad_request` (1) tiled layer; `not_found` (1) | rex-api/session.close_layer.txt |
| `session.raise_layer` O, `session.lower_layer` O | REST | `{session_id, layer_id, relative_layer_id?}` -> `{revision}` | `bad_request` (1) tiled, same, other window; `not_found` (1) | rex-api/session.raise_layer.txt, rex-api/session.lower_layer.txt |
| `session.resize_layer` O | REST | `{session_id, layer_id, bounds}` -> `{revision}` | `bad_request` (1); `not_found` (1) | rex-api/session.resize_layer.txt |
| `session.set_layer_state` O | REST | `{session_id, layer_id, state: normal\|minimized, focus?}` -> `{revision}` | `bad_request` (1) tiled minimize, last visible, bad combination; `not_found` (1) | rex-api/session.set_layer_state.txt |

Blocks, data, and creators

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `block.close` O | REST | `{session_id, block_id? \| window_id?, keep_last?, undoable?}` -> `{block_id, revision}` | `bad_request` (1) both or neither, keep_last; `not_found` (1) | rex-api/block.close.txt |
| `block.event` O | REST | `{session_id, block_id, event: {type: key\|paste\|mouse\|wheel\|focus, payload?}, client_seq?}` -> `{}` | `bad_request` (1) type or payload; `not_found` (1) | rex-api/block.event.txt |
| `block.method` | REST | `{session_id, block_id, method, args?}` -> the block method's result | `method_not_found` (3 for `api call`, 1 for `kore block call`); `bad_request` (1) args; `not_found` (1); `host_unreachable` (4) | rex-api/block.method.txt |
| `<creator>.<method>` | REST | `{session_id, block_id, args?}` -> result | as `block.method`, plus `conflict` (1) wrong creator | rex-api/block.method.txt |
| `block_creator.list` | REST | `{}` -> `{creators: [{name, title, description, flavors, api, host_id?, features?}]}` | none | rex-api/block_creator.list.txt |
| `data.connect` | WS | `{session_id, block_id, data_ref_id, subprotocol?}` -> `{ticket, expires_in_ms}` | `conflict` (1) not joined; `bad_request` (1); `not_found` (1) | rex-api/data.connect.txt |

Clients

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `client.list` | REST | `{kinds?, session_id?}` -> `{clients: [ClientInfo + session_ids]}` | none | rex-api/client.list.txt |
| `client.inspect` | REST | `{client_id}` -> `{client, actions?}` | `bad_request` (1); `not_found` (1) | rex-api/client.inspect.txt |
| `client.set_label` | WS | `{label}` -> `{}` | `bad_request` (1) over 64 bytes, control char, `client_id` sent | rex-api/client.set_label.txt |
| `client.undo_close` O | WS | `{}` -> `{session_id?, window_id?, block_id?}` | `not_found` (1) nothing to undo; `bad_request` (1) `client_id` sent | rex-api/client.undo_close.txt |
| `client.perform` | REST | `{client_id, action, args?, origin?, session_id?, block_id?, timeout_ms?}` -> `{performed_by, result?}`; `timeout_ms` defaults to 10000 and values over 30000 count as 30000, however large (`effective_timeout_ms`) | `bad_request` (1); `not_found` (1); `not_supported` (1); `refused` (1); `client_unavailable` (1); `timeout` (1) | rex-api/client.perform.txt |
| `client.reply` | WS | `{call_id, result? \| error?: {code, message}}` -> `{}` | `bad_request` (1) both or neither; `not_found` (1) unknown call | rex-api/client.reply.txt |
| `client.keymap`, `client.action` O, `client.key` O, `client.set_script` | WS | as Rex | `not_supported` (1) until the mlua runtime lands (open question 6, resolved) | rex-api/client.keymap.txt, rex-api/client.action.txt, rex-api/client.key.txt, rex-api/client.set_script.txt |

Targets, server, and hosts

| Method | Surface | Request -> Response | Errors (exit) | Source |
|---|---|---|---|---|
| `target.resolve` | REST | `{kinds, queries, context?, scope?}` -> `{results: [{query, status, target?, candidates?, reason?}]}` | `bad_request` (1) | rex-api/target.resolve.txt |
| `target.complete` | REST | `{kinds, prefix, context?, scope?}` -> `{completions: [{value, form, target}]}` | `bad_request` (1) | rex-api/target.complete.txt |
| `server.status` | REST | `{}` -> `{pid, instance_id, host_id?, started_at, exit_empty, session_count, config, api_revision?, api_min_revision?, listeners?, version?, boot_id?, node_id?}`. `host_id` is optional, as in Rex. Kore never sends Rex's `tailscale` and `pairing`; `version`, `boot_id`, and `node_id` are Kore-only | none | rex-api/server.status.txt |
| `server.version`, `server.whoami` | REST | `{}` -> `{rex_version, platform, dirty, commit?, built_at?, api_revision?, api_min_revision?}` (`ServerVersion`) and `{}` -> `{principal, account?}` (`ServerWhoami`), as Rex. Kore puts its own version, as `kore version` prints it, in `rex_version`, and its own API revisions | none | rex-api/server.version.txt, rex-api/server.whoami.txt |
| `server.config_reload` | REST, local only | `{}` -> `{generation, diagnostics}` (`diagnostics` required, empty when none); a file that fails to load doesn't fail the call. Sends `keymap_changed` to every client, and `hosts_changed` if the host list changed. Rex accepts it only over the local socket (`Local: true`); elsewhere, including Kore's TCP REST, it fails with `refused` (403) | `refused` (1) | rex-api/server.config_reload.txt |
| `server.stop` | REST, owner only | `{if_idle?}` -> `{}` (`ServerStopRequest`) | `conflict` (1) busy with `if_idle`; `refused` (1) share principal | study |
| `hosts.list` | REST | `{}` -> `{hosts: [HostEntry], hash, diagnostics?}` | `conflict` (1) broken store | rex-api/hosts.list.txt |
| `hosts.put`, `hosts.remove` | REST, owner only | `{host}` -> `{host, hash}` and `{id?}` -> `{removed, hash}` as Rex (`HostsPutRequest`, `HostsRemoveRequest`); replace `POST /api/v2/peers` and `/api/v2/peers/register` ("Multi-node federation"). `online` and `node_id` in a put are dropped. A put or remove that changes the list sends `hosts_changed` to every client; removing an absent host is not an error | `bad_request` (1) a field fails a check or a malformed `id`; `conflict` (1) duplicate label ignoring case, or a broken host store; `not_supported` (1) no state directory; `too_large` (1) the store would exceed 1 MiB; `refused` (1) share principal | rex-api/hosts.put.txt, rex-api/hosts.remove.txt |
| `help.all` | REST | `{}` -> `{methods, block_types}` generated from `METHODS` and creator schemas | none | rex-api/help.all.txt |

Not provided by Kore. Calls fail with `method_not_found`; flavors of a missing creator aren't in `block_creator.list`, so creating one fails with `not_found`.
- `server.pairing.*`, `server.tailscale.*`, `server.apple.*`: Kore pairs through the relay (`/api/v2/remote/pair`) and has no built-in tailnet.
- The `com.superlogical.fs` creator (`download_begin`, `upload_begin`: directory trees as tar over `rex.data.bytes.v1`): single files go through `kore.terminal.upload_begin` and `download_begin`; directory operations stay on `/api/v2/fs/*`.
- The `com.superlogical.tunnel` creator (`info`; flavors `dial` and `listen`, event `connection_requested`): Kore's port forwarding stays on `/api/v2/tunnels`, which isn't modeled as blocks.
- The `com.superlogical.onboarding` creator (`set_step`, `state`, event `step_changed`): Rex.app's walkthrough has no Kore counterpart.

Block methods of `kore.terminal` (Rex `com.superlogical.terminal.*`, rex-api/com.superlogical.terminal.*.txt), and the v2.0 route each replaces:

| Kore method | Replaces | Notes |
|---|---|---|
| `kore.terminal.write` | `POST /api/v2/blocks/input` | `args` is Rex's `{data}` exactly (`TerminalWriteArgs`) -> `{bytes_written}`. Kore's dedup `client_seq` is a top-level field of the call, beside `args`, never inside it: `{session_id, block_id, args: {data}, client_seq?}` (`NamedBlockMethodRequest`). `block.method` with `method: "write"` takes the same top-level `client_seq` and deduplicates the same way. `client_seq` with any other block method fails with `bad_request` |
| `kore.terminal.format` | `GET /api/v2/blocks/capture` | `{format?: text\|html\|vt, trim?, unwrap?, max_bytes?, extra_charsets?, extra_cursor?, extra_hyperlink?, extra_keyboard?, extra_kitty_keyboard?, extra_modes?, extra_palette?, extra_protection?, extra_pwd?, extra_scrolling_region?, extra_style?, extra_tabstops?}` -> `{content, eof?, id?, total?}` (`TerminalFormatArgs`, `TerminalFormatResult`). `format` defaults to `text`; the `extra_*` flags apply to `vt` only. With `max_bytes` (capped at 983040), a longer output returns its first part with `id`, read on with `blob_read`; without it, output that doesn't fit one reply fails with `too_large` (rex-api/com.superlogical.terminal.format.txt) |
| `kore.terminal.resize` | `POST /api/v2/blocks/resize`, `own_block` WS lease | applies at once only for the owner or an unowned block |
| `kore.terminal.size`, `title`, `pwd`, `process`, `ports` | `GET /api/v2/ports` | same arguments and results as Rex (`TerminalSizeResult`, `TerminalTitleResult`, `TerminalPwdResult`, `TerminalProcessResult`, `TerminalPortsResult`). `title` and `ports` results are also their events' payloads; `size_changed`, `pwd_changed`, and `process_changed` have their own shapes ("Terminal block events") |
| `kore.terminal.modes`, `input_mode`, `clear`, `reset`, `set_theme`, `program_status`, `program_resume_records`, `list_dir`, `clipboard_read`, `blob_read`, `upload_begin`, `download_begin` | `/api/v2/fs/*` for terminal-relative paths, `/api/v2/upload` | same arguments and results as Rex, taken verbatim from the describe files; their Rust types land in batches with the daemon work that implements each method (open question 14, resolved). `ProgramStatusRecord` is pinned already, since `program_status_changed` carries it |
| `kore.terminal.wake` (Kore) | `POST /api/v2/blocks/wake` | `{}` -> `{woken}` (`TerminalWakeResult`); wakes a dormant block, `woken: false` if it wasn't dormant |
| `kore.terminal.set_ephemeral` (Kore) | `POST /api/v2/blocks/promote` | `{ephemeral}` -> `{}` (`TerminalSetEphemeralArgs`) |

`DELETE /api/v2/blocks/:id` and `POST /api/v2/blocks/kill` become `block.close`. `POST /api/v2/blocks/title` becomes `session.set_block_label`. `POST /api/v2/blocks` becomes `session.new_block` or a layout method. `GET /api/v2/blocks` becomes `session.list_blocks`.

### Kore-only differences

Every way Kore v2.1 differs from Rex, with where it is specified. Anything not listed here is meant to match Rex.

Transport and handshake
- One endpoint, `/ws`, replaces Rex's `/api/control` and `/api/data` (study). Control frames are text frames with `t` in place of Rex's `type`, so they share `/ws` with the binary terminal frames of section 2 and the retained v2.0 messages ("Control protocol and event stream").
- `welcome.protocol` is `kore.control.v2` (Rex `rex.control.v1`), and API revisions are a separate namespace starting at 1 (Handshake; reported by the CLI as `control_api_revision`, distinct from the Rex parity number `rex_api_revision = 31`, see "Version and Revision Identity (Kore 0.8.5)").
- `welcome` adds `host_id`, `node_id`, and `boot_id`; `welcome.limits` adds `event_backlog_bytes` (a reader that gets none assumes 8 MiB); `welcome.client` adds `replayed` and `next_seq`; `welcome.carriers` offers `mosh-udp` where Rex offers `quic` (study). `hello` adds `last_seq` and `client.instance_id`.
- Event replay on resume (`last_seq`, `replayed`) is Kore-only; identity on resume follows Rex (Resume), except that the presented token stays valid until the client proves it got the new one ("Lost welcome"), and a resume closes the client's older connection ("One connection per client").
- Input dedup by principal identity, `client.instance_id` (a bad one refuses the `hello`), and one `client_seq` counter per block across every input path, including Kore's extra `client_seq` field on `block.event` and `kore.terminal.write`, with reserve and rollback, an `in_flight` answer for a duplicate of a write still running, and deduplication on both sides of a `RemoteBridge` (section 2.1.1, "Input dedup identity", "Bridged input").
- The control lane: responses and events share one FIFO outbox queue (Migration, last paragraph).
- Kore orders four more methods: `session.resize_pane`, `session.raise_layer`, `session.lower_layer`, `session.resize_layer` (ordering rule 6).
- Data tickets go in the `/ws` `sub` message instead of Rex's binary HELLO on `/api/data`. Subprotocols are `kore.data.terminal.v2`, `kore.data.terminal.ssp1`, and `kore.data.bytes.v1` in place of `rex.data.terminal.v1` and `rex.data.bytes.v1`. Byte streams don't resume after a drop ("Byte transfer").

Object model and events
- The terminal creator is `kore.terminal`, flavor `kore.terminal.shell`, with Rex's `com.superlogical.terminal*` names accepted as aliases in requests ("ID rules", open question 11). Kore adds `kore.terminal.wake` and `kore.terminal.set_ephemeral`, and dormant blocks.
- Pre-v2.1 8-hex block IDs (`block:abcd1234`) stay valid ("ID rules").
- Federation: `node_id`, `BlockSpec.host` and `NewBlockRequest.host`, `reachable` and `node_id` on view and listing blocks, server-owned `node_id` and `online` on host-list entries (dropped on put, not hashed), peer credentials outside the host list, the `host_reachability_changed` event, and reachability raising revisions ("Multi-node federation").
- The terminal block event `semantic_prompt` is Kore-only; `selection_copied` and `url_clicked` are not sent ("Terminal block events"). `program_resume_changed` and `program_resume_records` are active and backed by signed OSC 7577 verification. `TERM_EVENT` also carries terminal metadata on data subscriptions until the cutover to `block_event`.
- Payloads marked "payload Kore" in the event catalog are Kore's proposal (open question 1). Kore never sends Rex's `tailscale_status_changed`.
- Creation events follow one order for every creating method, an extension of Rex's documented order ("Creation events").
- Taking away a window's last visible blocks restores the frontmost minimized layer ("Last visible block leaves").
- Program exit options use Kore's names until Rex's are known ("Program exit").
- The focus history model (which changes push an entry, what `cursor` means) is Kore's, since Rex describes only the method ("Focus model and focus history").

Methods and errors
- REST: `POST /api/v2/call/<method>` and the read-only aliases, with a REST call acting as a short-lived `attach_all` client ("Kore surface"). Rex's HTTP surface is its two WebSocket endpoints plus `/api/help` and `/llms.txt` (study).
- Access: `server.stop`, `hosts.put`, and `hosts.remove` are owner-only, an added restriction; `server.config_reload` is local-only as in Rex. Share-link principals may call only the share allowlist, on the shared session and block, with read-only data streams and only that session's events ("Web client"). Peer daemons may call only `server.status`, `server.version`, and `server.whoami`. A CLI in a remote block is relayed by its node as a `peer` principal with transport `relay` ("Environment of a new shell").
- Error codes `unauthorized` and `host_unreachable` are Kore-only, and exit 4; exit level 5 (`verify_failed`) is also Kore-only. Every other exit level is Rex's (`cli_exit_code`, "Errors and CLI exit codes").
- Not provided: `server.pairing.*`, `server.tailscale.*`, `server.apple.*`, and the `com.superlogical.fs`, `com.superlogical.tunnel`, and `com.superlogical.onboarding` creators ("Not provided by Kore").
- `client.keymap`, `client.action`, `client.key`, and `client.set_script` return `not_supported` until the mlua runtime lands (open question 6).
- `program_resume_records` returns verified OSC 7577 program-resume records (and `program_resume_changed` emits redacted summaries without `command`).
- `server.version.rex_version` holds Kore's version, not a Rex version ("Kore surface").
- `kore.terminal.write` and `block.method` `write` take Kore's top-level `client_seq` beside `args`.


Multi-node federation. Rex has one server per machine; clients connect to each host separately, and a session's blocks all run on its server, while `host_id` only tells a client whether a block sees the same files (rex-api/session.view.txt, rex-api/hosts.list.txt). Kore keeps its hub federation:
- Two IDs. `host_id` keeps Rex's meaning: a UUID kept in `$XDG_CONFIG_HOME/kore/host_id` (default `~/.config/kore/host_id`), created once with an exclusive create and read once at boot. Nodes that share a home directory, such as an NFS or GPFS cluster, therefore report the same `host_id`, exactly when they see the same files. `node_id` is Kore's routing key: a UUIDv7 in the daemon's local `<state_dir>/node_id`, unique per daemon (`NodeId`). `welcome`, `server.status`, and `hosts.list` entries carry both; `node_id` is Kore-only.
- A session lives on exactly one daemon, its home. The home owns the session's structure, revision, events, focus, ownership, and undo. Other daemons never hold a copy.
- A block may run on another node. `BlockSpec.host` and `NewBlockRequest.host` pick the node (`resolve_block_host`), trying these in order and stopping at the first that matches anything: `node_id`, host-list label ignoring case, an exact host-list endpoint, the node's v2.0 host name (Migration, step 6), and a `host_id`. A step that matches several nodes fails with `bad_request` (so a `host_id` is accepted only when exactly one node has it), and no match fails with `not_found`. The candidates are the home and every host-list peer, up or down, each with the `node_id` last learned from its link, which the daemon persists in the peer credential store keyed by host `id` (`HostCandidate`). So a peer that is down is still found by its label and fails with `host_unreachable` (exit 4), not `not_found`, and a peer whose link never came up, and whose `node_id` is therefore unknown, fails with `host_unreachable` too. A label that equals another node's address therefore names the labeled node. The home asks that node to start the PTY over the authenticated peer link and records the block with the node's `node_id` and `host_id`.
- Block IDs are UUIDv7 minted by the home, globally unique, so no node prefix is needed. The home keeps `block_id -> node_id -> peer endpoint`. `block.method`, `block.event`, `data.connect` streams, and `kore.terminal.*` are routed by that table through the existing `RemoteBridge`. Clients never send `node_ip` in v2.1; the `node_ip` routing of section 1 is removed for object-model calls.
- When a node goes down: its blocks stay in the view with `reachable: false`, every session showing one gets a new revision and `session_view_changed`, `host_reachability_changed` goes out to `attach_all` connections, and calls routed to the blocks fail with `host_unreachable`. Closing such a block removes it from the view at once, and the node hangs up the PTY when it comes back (boot reconciliation, step 5). Coming back raises the revisions again.
- The host list (`hosts.*`) is the federation peer list: each peer is a `HostEntry` with `endpoints` in dial order. `hosts_changed` replaces today's `roster` push for peer changes. The list keeps Rex's semantics exactly:
  - `hosts.put` stores the host as sent, including fields Kore doesn't know (`HostEntry.extra`), except `updated_at` (set by the server) and `source` (dropped), as in Rex. Rex's `host_id` field is client-owned: the server stores what the client sent and never writes the peer's learned `host_id` into it.
  - Kore's `online` and `node_id` are server-owned runtime state, shown by `hosts.list` but never stored from a put: `hosts.put` drops them (`HostEntry::as_stored`), the list `hash` and the "matches the stored host" comparison don't cover them, and a reachability change sends `host_reachability_changed`, never `hosts_changed`.
  - Peer credentials (today's `PeerEntry.token`) are never in a `HostEntry`. They live in a separate owner-only store, `<state_dir>/peer_credentials.json` (mode 0600), keyed by host `id`, which no method returns. The same store keeps each peer's last learned `node_id`, so name resolution and boot know a peer that is down. `hosts.list` (`Access::Any`) therefore never shows a credential.
  - Main reaps a `--join` peer that sent no heartbeat for 120 seconds (`cluster.rs`, called from `roster.rs`). v2.1 doesn't: a joined peer is a stored host-list entry, as every Rex host is, and only `hosts.remove` removes it. A silent peer goes `online: false` (runtime state, `host_reachability_changed`), and its blocks become `reachable: false`.
  - `POST /api/v2/peers/register`, the `--join` heartbeat sent every 10 seconds, is replaced. A joining node's first registration does one `hosts.put` of its entry, only if no entry has one of its endpoints, and stores its credential. Later heartbeats run over the peer link and update only runtime state (`online`, `node_id`, last seen): they never touch the stored list, its `hash`, or `updated_at`, and they send no `hosts_changed`.
- A client can still connect to any node directly and see that node's own sessions, as Rex clients do.

Web client. The Web UI is a regular client: `kind: app`, `platform: web`. It bootstraps over `/ws` with a bearer token or share ticket instead of peer credentials. Its principal is `{kind: "token" | "share", transport: "tcp"}`. Share links get a client whose methods are limited to an allowlist (`Access::Share`, open question 8): `session.bootstrap`, `session.attach`, `session.detach`, `session.view`, `session.list_blocks`, `data.connect`, and `kore.terminal.format` (`SHARE_TERMINAL_METHODS`, directly or through `block.method`). Each works only on the shared session and block: any other `session_id` or `block_id` fails with `refused`, session lists name only the shared session, `session.bootstrap` refuses `event_scope: all` and any other session in `attach_session_ids` or `preferred_session_id` (`BootstrapRequest::check_share`), and the connection gets only the shared session's events (Event scope). A share link is read-only: its data streams accept no input and no size request (`DataAccess::ReadOnly`, "Data connections"), it is never sent a prompt, and no method on the allowlist writes to a block. Every other method fails with `refused` (403, exit 1). The opaque `layout_sync` profile blob is removed; tabs and panes render from `session.view`.

mosh transport hooks.
- `welcome.carriers` advertises a `mosh-udp` carrier, port, and subprotocols, following Rex's `carriers` field (study).
- `data.connect` and `session.bootstrap` `data_tickets` accept `subprotocol: "kore.data.terminal.ssp1"`. The client presents the ticket on the UDP carrier, which carries viewport snapshots (`KORESNP1`) and `client_seq` input. The keys are exchanged over the SSH channel that bootstraps the carrier.
- The control stream stays on WebSocket, typically through an SSH tunnel, because the ordered event stream needs a reliable, ordered transport. A mosh-attached client still resumes the control stream with `reconnect_token` and `last_seq` after roaming.

### Daemon boot and session membership

Session membership has one source of truth: the home daemon's `object_model.json`. `BlockEntity.session_id` and the session's windows and detached set say which session holds a block. The shim's stored metadata (`ShimStoredMeta.session_id`) and `BlockInfo.session_id` are not read to decide membership, and `session.transfer_window` doesn't rewrite them.

Every boot, before serving (`ObjectModelStore::reconcile_boot`, which takes the store and returns it with the plan of steps 3 and 4 as an `UnappliedBoot`; `UnappliedBoot::applied`, once the daemon has carried out the plan's reaps and checkpoint deletions, which gives the `BootedStore`; then `BootedStore::persist_restored` for step 6). A plan has private fields and no other constructor, and travels with the store it was made for, so neither a made-up plan nor another store's plan can produce a `BootedStore` (compile-fail doctests on `BootedStore`):
1. Load `object_model.json` (or migrate, below) and run `check_invariants`.
2. Let `PtyManager::recover_on_startup` re-attach running shims and hydrate VT checkpoints. Shims are crash-isolated and outlive the daemon.
3. For each of this node's store blocks: a block with `last_exit` set was kept open after its program exited, and stays exited (`BootReconciliation::exited`), never dormant, with or without a checkpoint; otherwise a running shim keeps it; a checkpoint without a running program keeps it dormant; with neither, it is removed as a closed block (`remove_block`), which raises the revision of its session if it was placed. No events go out, because no connection exists yet.
4. Every shim and checkpoint records the `node_id` of its block's home (`ShimStoredMeta.home_node_id` and the checkpoint meta), written by the node when it starts the PTY. Step 4 looks only at PTYs and checkpoints the store doesn't name whose home is this daemon, or unknown (written before v2.1): such a running shim is hung up and its socket removed (`reap`), and such a checkpoint is deleted (`delete_checkpoints`). This covers a block whose creation was interrupted before its store write and a block held for undo when the daemon stopped: an undo hold takes the block out of the store with a synchronous write, and holds aren't persisted, so a restart completes the close. A PTY or checkpoint homed on another daemon (`foreign`) is left running until that home's list arrives (step 5), whatever this node's own store says, since a block is only ever in its home's store. A foreign PTY whose home never comes back, such as a hub that was retired, is never reaped automatically: the daemon logs it at every boot, `server.status` counts it, and the operator hangs it up with `kore daemon reap --home <node_id>`, which closes every PTY and checkpoint homed on that node.
5. Blocks on other nodes are left as they are, with `reachable: false` until their node answers. Every time a node's peer link comes up, the home sends it the IDs of its blocks on that node: those in its store and those it holds in memory for undo, from `block.close`, `session.close_window`, or `session.destroy` with `undoable` (`ObjectModelStore::home_list_for`). A held block is out of the store, so without the holds a link that flaps during a hold would hang up a PTY the hold keeps running. The node reports which of them it still runs; the home removes the rest with `block_closed`, or drops them from their hold. On the node (`reconcile_home_list`), a listed block whose PTY is homed on that home or homeless (a v2.0 shim) is handled in this order: one the node's own tree places stays there, and the home drops it from its store (`kept_placed`); one the node's own store holds detached is given up and runs for the home, as in migration step 3, which finishes a give-up a crash interrupted; one the node's store doesn't hold runs for the home only if its PTY is homed there. A homeless PTY the node's store doesn't name is never counted as running. Boot step 4 reaps it first, and the types enforce that order: only a `BootedStore`, which only `UnappliedBoot::applied` makes, has `reconcile_home_list`. (`BootedStore::store_mut` gives the daemon the whole store, since a synchronous write swaps in a copy; swapping in a store that never booted through it is the one way around the order, and the daemon never does it.) The type records that the daemon acknowledged the plan's reaps; it can't prove the PTYs were actually hung up, which the daemon must do before calling `applied`. `reconcile_home_list` takes the PTY manager's current state (`local`, by `&mut`), the same map on every call, and rewrites a given-up block's home in it as the daemon rewrites the shim, so a list that arrives after a link flap sees the block homed on the hub and doesn't close it. A PTY homed on the listing hub whose ID the node's own tree places is an 8-hex ID minted on two nodes: it stays with the node (`kept_placed`), and the daemon logs a warning that the shim's stored home is wrong (`home_mismatch`). A PTY homed on another node is never claimed, so an 8-hex ID minted on two hubs can't be taken by the wrong one. The node hangs up any PTY, and deletes any checkpoint, homed on that home that the list doesn't name. A PTY whose home is unknown is never touched by a home's list.

If `check_invariants` fails in step 1, the daemon doesn't serve: it logs the violation, leaves `object_model.json` untouched, touches no shim, and exits non-zero. Nothing is repaired automatically, because a repair could drop a block whose PTY is still running. An operator who moves the file aside makes the next boot take the migration path with no layout tree (Migration, step 2 with `layout_tree.json` already renamed): every running local block becomes a detached block of a new `default` session, so no PTY is lost. The daemon also runs `check_invariants` after steps 3 to 5 and before the write of step 6; a failure there is a Kore bug, and the daemon exits without writing.
6. Apply `REVISION_RESTORE_JUMP`, write the store once, then serve.

Creating a block. The home mints the `block:<uuid>` (UUIDv7) and passes it to the node that runs the block. This changes `PtyManager::create_block`: `CreateBlockOpts` gets `block_id`, used as given (the node rejects a malformed or already used ID with `bad_request` or `conflict`), instead of minting `block:<8hex>` itself, `home_node_id`, the home's `node_id`, which the node stores in the shim metadata and the checkpoint meta (boot step 4). A node that isn't the home also derives from `home_node_id` the relay socket it sets as the shell's `KORE_SERVER` (below). The home writes the store after the PTY has started and before the response or events go out.

Environment of a new shell: `KORE_BLOCK=<block_id>`, `KORE_SESSION=<session_id>` (the real `session:<uuid>`), `KORE_WINDOW=<window_id>` (when placed in a window), `KORE_HOST=<node_id>` of the node the block runs on, `KORE_SERVER`, `KORE_OSC7577_TOKEN` (and Rex-compatible `OSC7577_TOKEN`, a per-terminal HMAC secret for OSC 7577 resume records), `TERM_PROGRAM=kore`, and `TERM_PROGRAM_VERSION`. No daemon auth token or other credential is ever put in a child's environment (open question 15, resolved).
- A local block (its node is the session's home): `KORE_SERVER` is the home's local Unix socket, as today. The CLI authenticates with `SO_PEERCRED`.
- A remote block: `KORE_SERVER` is a relay socket of the node's own daemon, `<state_dir>/relay/<home node_id>.sock`, created when the node starts its first PTY for that home. The CLI connects there, and the node authenticates it with `SO_PEERCRED` and relays every frame to the home over the peer link. The home sees the principal `{kind: "peer", transport: "relay", uid, gid, pid, node: <node_id>}` (`CallerKind::Relayed`, `PrincipalIdentity::Relayed`), attested by the node over its authenticated link. A relayed principal may call what a local client may (`Access::Any` and `Share`), but not owner-only or local-only methods. The node passes the home's `node_id` in `CreateBlockOpts.home_node_id`, as boot step 4 also needs.

The `kore` CLI sends every object-model call, `target.resolve` with `context.block_id = $KORE_BLOCK` included, to `KORE_SERVER`, which reaches the home either way ("Multi-node federation"). Today `KORE_SESSION` is the block's name (`build_block_env` pushes `name`) and `BlockInfo.session_id` is a per-block `session:<8hex>`; both change. A program keeps the `KORE_SESSION` it started with after `session.transfer_window`, as Rex's `REX_SESSION` does (rex-api/session.transfer_window.txt).

### Migration from the v2.0 layout tree

Today the daemon has one global `LayoutTree` (`layout_tree.rs`), persisted to `<state_dir>/layout_tree.json`, plus flat blocks from `PtyManager` and the client-owned `layouts.json` profile blobs.

What v2.1 persists: one document, `<state_dir>/object_model.json` (`ObjectModelStore`), written atomically like the other state files. It holds `schema`, the daemon's `host_id` and `node_id`, sessions in list order with windows, layers, split trees, focus and zoom, labels and `auto_label`, revisions, detached block IDs, and every block's identity (`block_id`, `session_id`, `label`, `creator_name`, `flavor`, `host_id`, `node_id`, `options`, `created_at_ms`, `last_exit` for a kept block, and `legacy_node_ip` for a migrated remote leaf whose node isn't known yet). Runtime-only state is not persisted: clients, ownership, attachments, event rings, undo holds, focus history, idempotency keys. PTY content stays in the existing VT checkpoints.

First start of a v2.1 daemon (`migrate_layout_tree`):
1. If `object_model.json` exists, load it, run `check_invariants`, add `REVISION_RESTORE_JUMP` to every revision, and write it back before serving (`ObjectModelStore::restore`, then `RestoredStore::persist`). This happens on every boot, not only the first.
2. Otherwise read `layout_tree.json` and create one session labeled `default` with one window. Its tiled layer is the old tree: `leaf` becomes a block node, `split` keeps `ratio`, `dir: row` becomes `horizontal` and `col` becomes `vertical`, `a` becomes `before` and `b` becomes `after`, and every `sp-N` split gets a new `split:<uuid>`. Focus and zoom: a live v2.0 tree can have `focused_block` and `zoomed_block` differ (`focus()` doesn't clear the zoom, `zoom(Some(id))` doesn't move focus, and a focused leaf that goes away falls back to the first leaf), and the v2.0 Web UI shows the zoomed block full-screen wherever focus is (`SplitStage.tsx`). So if `zoomed_block` names a block the tree places, focus moves to it and it becomes both `tiled_zoomed_block_id` and `zoomed_block_id`: users see the same layout, and invariant 7 holds (focus is never on another tiled block under a tiled zoom). Otherwise the zoom is dropped, and `focused_block` becomes the window's focused block, or the first leaf if it names no placed block. The revision is the old revision plus the jump.
3. Remote leaves (`migrate_layout_tree` returns a `Migration` report):
   - A leaf naming a block a reachable peer reports becomes a block with that peer's `node_id` and `host_id`. The peer migrated the same block into its own `default` session, so the hub asks it to give the block up: a peer that holds it detached removes it from its own store, and a peer whose own tree places it keeps it while the hub drops its leaf (`give_up_block` gives up only detached blocks and answers `GiveUpRefused::Placed` otherwise). Membership stays in one store. Order: the hub writes `object_model.json` with the block in it before it sends any give-up request. The peer then rewrites the block's shim metadata and checkpoint meta to name the hub as `home_node_id`, writes its own store without the block, and only then acknowledges (`ObjectModelStore::give_up_block`, `GiveUp::rewrite_home`). The rewrite comes first because a shim started under v2.0 has no home, and boot step 4 treats an unknown home as the node's own: a block out of the peer's store with an unknown home would be reaped at the peer's next boot. A crash at any point leaves the block in at least one store with a home that no boot reaps. If the peer's store still holds it detached when the hub's step 5 list arrives, whether the crash came before the home rewrite (no home) or after it but before the store write (homed on the hub), the peer gives it up then; the rewrite is idempotent.
   - v2.0's `LayoutTree.remote_blocks` (`block_id -> node_ip`, main since b957a75) marks a leaf as remote, so migration never takes it for a local block (`MigrationInput::peer_nodes` maps each `node_ip` to the peer's `node_id` where known). Such a leaf gets the block that peer reported. If the peer is down it is kept, `reachable: false`, bound to that peer: by `node_id` if it is known, else by `BlockEntity::legacy_node_ip` until the peer's `node_id` is learned. It is kept even when no other peer is pending, and only that peer can claim it or, through its step 5 answer, close it.
   - While a peer in the host list hasn't answered, a leaf that `remote_blocks` doesn't name and that names no known block is kept as a block with no `node_id` and no `host_id`, shown with `reachable: false` (`Migration::unresolved`). When a peer later claims it, it gets that peer's IDs. Once every peer has answered without claiming it, it is removed as a closed block. With no pending peer, such a leaf is dropped at once and its parent split collapses. So a peer that is down at migration time loses nothing.
   - v2.0 minted 8-hex IDs per node, so a local and a remote block can share one (`Migration::collisions`), and the daemon logs every collision. If the hub's tree places the ID as a remote leaf (`remote_blocks`), the remote block keeps the ID in the hub's store, and the local block gets a fresh UUIDv7 and becomes a detached block of `default` (`Migration::renamed`); the daemon re-keys its shim and checkpoint before boot reconciliation, so it isn't reaped, and its shells' old `KORE_BLOCK` now names the remote block. Otherwise the local block keeps the ID, and the remote one stays in its own node's store.
   - Remote blocks the hub's tree doesn't place don't join the hub's session; they stay in their node's `default`.
4. Every other local block, including ephemeral ones, becomes a detached block of `default`. v2.1 never auto-places blocks: the reconcile step of `server.rs` (`reconcile_layout_tree_for_blocks`), which re-inserts every running block into the tree and drops exited ones, is replaced by the boot reconciliation above, which runs on every boot.
5. Block IDs are kept, including 8-hex ones, so `KORE_BLOCK` in running shells stays valid. Running shells keep their old `KORE_SESSION` (the block's name); new shells get `KORE_SESSION=<session_id>`.
6. Host identity. v2.0's `host_id` is the hostname, or `--host-id` (`kore-cli/src/main.rs`). v2.1 mints `node_id` and reads or creates the `host_id` file on first boot, and the old value becomes the node's default host-list label. The daemon accepts the old value as an alias of its `node_id` wherever a node is named (`BlockSpec.host`, CLI targets, peer registration), so `KORE_HOST` in running shells, which holds the old value, keeps working. New shells get `KORE_HOST=<node_id>`. Peer tables keyed by `node_ip` or URL keep working; each entry learns the peer's `node_id` as runtime state when its link first comes up, and its `token` moves to the peer credential store.
7. After `object_model.json` is written, `layout_tree.json` is renamed to `layout_tree.json.v2_0` and `layouts.json` is left untouched for rollback. Neither is read again.

No backward-compatible API is kept in final v2.1. Removed in final v2.1: `/api/v2/layout/*`, `GET/POST /api/v2/layout`, `/api/v2/undo-close`, `/api/v2/labels` for sessions, the WS messages listed under "Control protocol and event stream" (including the unsolicited server `hello`), the `lease` field of `TERM_RESIZE`, and the `layout`/`name`/`node_ip` fields of `sub`. **Transitional M2–M4 staging note**: while M2–M4 land incrementally ahead of M5 (`data.connect` data tickets) and full client cutover to `session.view`, `/api/v2/layout/*` remains served over HTTP and `sub.{name,node_ip}` remains accepted (with `data.connect` returning `not_supported` until M5). Terminal frames (section 2.1), input dedup (2.1.1), and the outbox tiers (2.4) stay. The outbox gets one more queue, the control lane, for `welcome`, every `response`, and every `event`. It is one FIFO: responses never go on a tier that can overtake events. The writer drains it after Tier 0 and before Tier 1. Unlike the other tiers, it never evicts: it is bounded by bytes, and when the queued control frames exceed `event_backlog_bytes` (8 MiB) the server closes the connection with 1008 `event backlog exceeded`, as the overflow rule says. `term_input_ack` and `pong` stay on Tier 0; they belong to the terminal frames and the control lane's order doesn't cover them.

### Open questions for the server team

Numbers stay stable across revisions of this draft, and "open question N" elsewhere means QN. Resolved questions keep their number under "Resolved".

- Q1. Event payload fields, narrowed. Every event the Rex 1.0.1 probe produced now has its measured payload ("measured" in the catalogs), and every terminal event follows Rex's `api.events` schema. Still unmeasured: `session_moved`, `client_changed`, `client_performed`, `client_script_events_dropped`, the `client_*_requested` events, `client_prompt_ended`, `client_connection_changed`, `creator_changed`, `event_dropped`, and `active_window_changed` with no window left; the terminal events `size_changed`, `clipboard_written`, `desktop_notification`, and `ports_changed` as live frames; the type of `size_changed.owner`, which Rex's schema gives as an object with no properties; and the layout of a raw `/api/control` message, which `rex events --json` doesn't show. Capture these before freezing them?
- Q8. Principals for the Web client and share links: which methods may a `share` principal call, and should `token` principals be per device (ties into pairing)? The draft makes `server.stop` and `hosts.*` writes owner-only, `server.config_reload` local-only, and share links read-only.
- Q9. REST calls act as transient `attach_all` clients. Should `undoable` work over REST (with a server-side owner such as the CLI's `instance_id`), so `kore kill` can be undone?
- Q12. `selection_copied` and `url_clicked`. Rex's schemas describe them as sent when the user finishes a mouse selection or clicks a link in the terminal (rex-probe `api.events`), which means Rex's server sees mouse selections and clicks. Kore's clients handle both themselves, so Kore doesn't send them. Should Kore report them to the server for scripts?
- Q13. Program exit, narrowed. Rex's `exit` option values and its quick-failure threshold are still unknown; the draft uses `close` / `keep_open` and 5 seconds. (Input to a kept block is settled: accepted and discarded, as Rex does.)

Resolved in this revision:

- Q16. CLI exit codes. Follow Rex 1.0.1's measured levels exactly (decided on PR #5 after both probe batches). The class of failure decides (`CliFailure`): the CLI's own command-line and argument checks exit 2, a target that doesn't resolve and `api call` of an unknown method exit 3, a connection that can't be opened or kept exits 4 (a connect deadline, a 401 or 403 refusing it, the server going away mid-stream), and every in-band server error and local failure exits 1 ("Errors and CLI exit codes").
- Q4. Session home. A session is pinned to the daemon that created it, its home; the home never moves (agy, server-side review of round 3). While the home is down, its sessions are unavailable: other daemons hold no copy. Their blocks on live nodes keep running as `foreign` PTYs, never reaped while the home is away (boot step 4), and the home's step 5 list reconciles them when it returns. A home that never returns is cleaned up with `kore daemon reap --home`.
- Q6. Keymaps and Lua. The end state is a scripting runtime on mlua (agy). Until it lands, `client.keymap`, `client.action`, `client.key`, and `client.set_script` return `not_supported`.
- Q7. Limits. Use Rex 1.0.1's measured defaults: 64 sessions per server, 64 windows per session, 64 panes per window, 1024 blocks per server, each failing with 409 `conflict` (CLI exit 1), configurable with 0 for no limit (rex-probe; agy; "Limits").
- Q10. `TERM_EVENT` duplication. After the clients cut over, keep only `block_event` for terminal metadata; `TERM_EVENT` keeps only `seq_gap` (agy; "Terminal block events").
- Q11. Creator name. The main name is `kore.terminal`, with Rex's `com.superlogical.terminal*` names accepted as aliases in requests (agy; "ID rules", `canonical_terminal_name`).
- Q14. Types for the remaining terminal methods and the help documents land in batches alongside the daemon work for each method (agy). `ProgramStatusRecord` is pinned now because `program_status_changed` carries it.
- Q15. CLI credentials in a remote shell. A remote shell's CLI goes through its node's daemon, which relays it to the home over the peer link; a local shell's CLI uses the Unix socket with `SO_PEERCRED`. No token goes into a child's environment (agy; "Environment of a new shell").

Resolved in earlier revisions:

- Q2. Resume. Identity follows Rex exactly: a valid token within the grace period keeps the client whether or not events can be replayed. Replay is a separate optimization bounded by the grace period and `event_backlog_bytes`; when it isn't possible the client bootstraps, as a Rex client always does (Resume).
- Q3. Revision persistence. Keep the jump of 1024, write the jumped revisions back before serving, count unwritten revisions across all sessions with a background write at 512 and a synchronous one before 1024, and write changes that raise no revision or change block membership synchronously, under the store lock (`session.view` rules). Round 3 adds one writer lock with capture generations, so a stale background write never renames over a newer one.
- Q5. Blocks of a destroyed session on a remote node. `session.destroy` closes every block of the session, so the node hangs them up at once; with `undoable`, the home holds the whole session, blocks running, for about a minute, and frees them when the hold ends (rex-api/session.destroy.txt, rex-api/client.undo_close.txt). A node that is down at that moment hangs them up when its link comes back (boot reconciliation, step 5); the step 5 list names held blocks, so a link that comes back during the hold leaves them running.
