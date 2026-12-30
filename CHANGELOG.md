# Changelog

All notable changes to **kore** are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.8.8] — 2026-12-30

### Added
- **Single OSC 133 parsing path.** `kore_proto::terminal_event` now owns the only OSC 133
  parser/state machine (`Osc133Parser::feed`, `Osc133CommandTracker`): A/B/C/D marks with
  `k=p|r|s|c` prompt kinds, `D` without an exit code, `cmdline=`, `err=`, BEL/ST terminators,
  chunk splits, cursor-aware multi-line input reconstruction (CSI C/D/A/B/E/G/F, DCH, EL,
  backspace/DEL, CRLF vs standalone-CR redraw, bracketed-paste echo de-duplication). `kore-vt`
  feeds raw bytes through it (libghostty semantic-prompt callback removed); `kore-pty` no longer
  scans OSC 133 itself. No fallback heuristic for shells without OSC 133.
- **Command history records + trust/provenance.** Each terminal block keeps a bounded ring
  (200) of `CommandRecord` (`index`, `command`, `cwd` from OSC 7, `started_at_ms`,
  `ended_at_ms`, `duration_ms`, `exit_code`, `running`, `start_seq`/`end_seq` ring watermarks,
  `source: "osc133"`, `untrusted: true`, `trust: "untrusted_terminal_output"`). The
  `command_history` block-method response gains `commands[]` (oldest→newest; omitted when empty)
  and keeps every pre-existing field unchanged. New `kore block commands [BLOCK] [--json]` lists
  the history.
- **Server-side event-driven `block.wait` control method.** New control method (`METHODS` 78,
  `api_operations` 104): request `{session_id, block_id, until: "prompt"|"command_finished"|"exit",
  timeout_ms?}` (default 30000, clamp 1..=300000); subscribes to `PtyManager` semantic events
  (`PromptReady`, `CommandStarted`, `CommandFinished`, `BlockExited`) before reading state, with
  no polling loop; timeout returns `ErrorCode::Timeout` (HTTP 504) `wait timed out after <ms>ms`;
  response carries `event`, `waited_ms`, `command`/`exit_code`/`index`/`duration_ms` as
  applicable plus `untrusted: true`, `trust: "untrusted_terminal_output"`. WS callers receive
  exactly one response frame; classified `Async` in the dispatch table (not batchable).
- **Shell integration.** New `kore shell init [sh|bash|zsh|fish] [--json]` prints idempotent
  OSC 133 + OSC 7 snippets (bash: chained `PROMPT_COMMAND` + `PS0`; zsh: `precmd`/`preexec`
  hooks; fish: prompt/preexec/postexec handlers; POSIX sh: PS1 A/B with documented C/D limits).
  New `v2/docs/SHELL_INTEGRATION.md` documents installation, marks, limitations and verification.
- **Event-driven CLI `kore wait`.** `kore wait --until-prompt` and the new `--until-command`
  call `block.wait` first (long-lived transport client for waits longer than the global
  `--timeout`), falling back to the existing polling loop for `--until-prompt` on older servers;
  `--until-command` fails clearly on servers without `block.wait`.

### Changed
- **Event-driven/CLI surface updates.** New top-level `shell` CLI command (TerminalIo group;
  CLI commands 50); `block commands`; `wait --until-command`; `contract_registry`/goldens
  updated (104 API methods, 50 CLI commands). `v2/PROTOCOL_V2.md` adds the "Semantic Terminal v2
  (Kore 0.8.8)" section; `v2/docs/CLI_PARITY.md` §0 updated. Control API revision, wire frames
  and `object_model.json` schema are unchanged.
- **Single version source bumped to 0.8.8** across `v2/Cargo.toml`/`Cargo.lock`, both web
  `package.json` files, Apple `MARKETING_VERSION`, `README.md` and `CLAUDE.md`.

### Fixed
- **Bracketed-paste/redraw duplicated OSC 133 command text.** Bash/readline echoes a bracketed
  paste once and re-echoes the full line after CR/cursor-forward redraw sequences; the parser
  previously appended both copies (`cmd cmd`). Input capture now reconstructs the line on a
  cursor-aware buffer (redraw overwrites, genuine commands and multi-line pastes preserved).

## [0.8.7] — 2026-12-30

### Added
- **`GET /metrics` + metrics registry.** New `kore-daemon/src/metrics.rs` and `api/metrics.rs`
  expose Prometheus text (`text/plain; version=0.0.4`) and `?format=json` through the standard
  daemon auth (local UDS or bearer/`?token=`). Families: `kore_eventbus_publish_total`,
  `kore_eventbus_publish_recipients_total`, `kore_eventbus_publish_duration_seconds` (histogram),
  `kore_eventbus_dropped_total{reason}`, `kore_outbox_dropped_total{reason}`,
  `kore_longpoll_overflow_total`, `kore_modelstore_mutations_total{kind}`,
  `kore_modelstore_flushes_total{kind}`, `kore_modelstore_flush_duration_seconds` (histogram),
  `kore_modelstore_flush_bytes_total`, `kore_modelstore_flush_revisions_total`,
  `kore_modelstore_flush_coalesced_total`; scrape-time gauges `kore_sessions`, `kore_windows`,
  `kore_blocks`, `kore_clients`, `kore_pty_blocks`; `kore_info{version,commit,dirty}`.
  New `tests/e2e_metrics.rs` verifies auth (401 without credentials), both formats, live gauges
  and RPC-driven counter increments.
- **ModelStore coalesced group commit + flush log.** Background revision flushes now share a
  single in-flight writer per store: requests arriving while a flush is running mark `pending`
  and are folded into one follow-up write (mutation kind `grouped`), while `FlushTracker`
  fencing and synchronous copy-mutate-write-rename-swap rollback are unchanged. A bounded
  256-entry in-memory flush log (`flush_log()`) and `flush_stats()` expose per-flush
  duration/bytes/revisions/coalesced state; every sync/background/shutdown flush is recorded to
  the metrics registry.
- **Per-block PTY locking.** `PtyManager` now keeps `Mutex<HashMap<String, Arc<BlockSlot>>>`
  (`types.rs`) where each block owns its own state mutex: the registry lock is taken only for
  lookup/insert/remove, and VT feed, capture/format/scrollback, viewport snapshots, resize,
  input and checkpoint builds lock only the target block. Blocking `/proc` owner probes, event
  emission, checkpoint file removal and idle-scrollback compression already ran outside the
  lock and remain so. Shim wire protocol, checkpoint format, event ordering, persistence and the
  public `PtyManager` API are unchanged; new `pty_stats()` exposes aggregate/per-block counters
  and deterministic isolation tests (`parked_block_state_lock_does_not_stall_other_blocks`,
  `slow_owner_probe_on_one_block_does_not_block_other_blocks`,
  `saturated_block_input_queue_does_not_block_other_blocks`) guard the behavior.
- **Baseline instrumentation.** `v2/scripts/bench-baseline.sh` snapshots `/metrics?format=json`
  on the isolated daemon and fills the previously `null` `eventbus_publish`, `outbox_drops` and
  `modelstore_write.flush_stats` sections (keeping null + notes when an older binary has no
  `/metrics`). `v2/docs/baselines/README.md` and `v2/PROTOCOL_V2.md` document the new contract.

### Changed
- **EventBus/outbox drop accounting.** `publish()`/`publish_batch()` record publish duration and
  recipients; oversize replacements, 1008 backlog closes and outbox evictions increment
  `kore_eventbus_dropped_total`/`kore_outbox_dropped_total` without changing eviction policy.
- **HTTP long-poll overflow parity with `/ws`.** Transport sessions now close on queue overflow
  with the shared `1008 "event backlog exceeded"` reason (`BACKLOG_EXCEEDED_REASON`), count
  `kore_longpoll_overflow_total` and cleared frames as outbox drops, and preserve
  `PriorityOutbox` `seq_gap(outbox_overflow)` + viewport resync semantics; the 32 MiB queue cap
  and non-overflow protocol shapes are unchanged.
- **Single version source bumped to 0.8.7** across `v2/Cargo.toml`/`Cargo.lock`, both web
  `package.json` files, Apple `MARKETING_VERSION`, `README.md` and `CLAUDE.md`.

## [0.8.6] — 2026-12-30

### Added
- **`batch.apply` control method.** Applies an ordered list of 1–64 synchronous control
  operations in one RPC: `{"ops":[{"method","args"}…],"on_error":"abort"|"continue","idempotency_key"?}`
  (sequential, **not** transactional). Each op is validated up front (control method only, not
  `batch.apply` itself, not one of the 10 async/PTY-spawning methods, not risk `R3`, caller access
  and REST/WS surface rules enforced) and executed through the normal control dispatch. `abort`
  (default) stops at the first failure with `batch op <index> (<method>): …` preserving the
  original error code; `continue` returns per-op `{ok,result|error}` plus `applied`/`failed`.
  Supports `idempotency_key` (only fully successful batches are cached). Inner ops carry a
  response-suppressed origin so a WS caller receives exactly one response frame. `METHODS`
  grows to 77 control methods (103 API operations total); `object_model.json` and the control
  API revision are unchanged.
- **`PanelDriver` abstraction.** New `kore-daemon/src/api/panel_driver.rs` centralizes per-flavor
  panel behavior (`PanelKind::{Terminal,File,Browser,Custom}`, `resolve`, `validate_config`,
  `verify`) and owns the verification logic formerly inlined in `api_verify_block`. The
  `POST /api/v2/blocks/:id/verify` response shape is unchanged.
- **Registry-driven dispatch table.** New `api/rpc/dispatch_table.rs` classifies every control
  method as `Async`, `Mutate`, or `ReadOnly` (10 / 31 / 36), `dispatch_control_method` routes by
  class, and `tests/registry_dispatch.rs` guards that the table matches
  `registry::api_operations()` exactly.
- **Legacy REST alias adapters.** The six read-only REST aliases
  (`/api/v2/sessions`, `/api/v2/sessions/:id/view`, `/api/v2/sessions/:id/blocks`,
  `/api/v2/clients`, `/api/v2/help`, `/api/v2/status`) now flow through a single adapter table
  (`api/rpc/rest_adapters.rs`) and `dispatch_rpc` with the same auth, access checks and error
  mapping as `POST /api/v2/call/:method`; routes and response shapes are unchanged.

### Changed
- **Split `api/rpc.rs` into `api/rpc/` modules.** The 6646-line monolith is now `mod.rs` (667),
  `remote.rs` (443), `input.rs` (354), `terminal.rs` (1422), `control.rs` (947), `create.rs` (994),
  `client.rs` (806), `projection.rs` (1078) — a pure mechanical split with no behavior change.
- **Unified persisted idempotency.** New `kore-daemon/src/idempotency.rs` backs the create-method
  cache and the legacy `client_request_id` cache with one store persisted to
  `<runtime_dir>/idempotency.json` (0600, temp-file + fsync + atomic rename, 1024-entry cap,
  wall-clock TTL `IDEMPOTENCY_TTL_SECS` = 600s, `KORE_IDEMPOTENCY_TTL_SECS` override clamped
  1..=3600). Entries survive a daemon restart within TTL; corrupt or unsafe files warn and start
  empty. The legacy `client_request_id` replay window remains 15s.
- **Single version source bumped to 0.8.6** across `v2/Cargo.toml`/`Cargo.lock`, both web
  `package.json` files, Apple `MARKETING_VERSION`, `README.md` and `CLAUDE.md`.

### Fixed
- Stale `15s` idempotency comments in the daemon schema/help catalog now state the actual 600s
  TTL; the protocol doc's reconnect retry list includes `batch.apply`.

## [0.8.5] — 2026-12-30

### Added
- **Contract registry (`kore-proto::registry`).** Single pure-data source of truth for the CLI and
  API surface: 102 API operations derived from `object_model::METHODS` (76 control) +
  `TERMINAL_METHODS` (26), each with surface, one-line summary, risk level (`R0`–`R3`), and
  idempotency; 49 visible top-level CLI commands grouped into 7 help groups (`workbench`, `layout`,
  `terminal_io`, `files_transfers`, `automation_agents`, `server_mesh`, `config_diagnostics`)
  with summaries, aliases, and examples. `CONTRACT_SCHEMA_VERSION = 1`.
- **`kore schema` command.** `kore schema json [--format cli|api|mcp|ts|md|skill] [--out FILE]`
  emits the machine-readable contract (`cli`, `api`, `mcp` JSON; `ts` constants; grouped Markdown
  reference; `skill` index); `kore schema check [--json]` verifies registry ↔ clap ↔ MCP drift
  (exit 0 clean, exit 1 drift). New `v2/scripts/contract-check` runs the registry consistency and
  drift tests; CI (`v2-ci.yml`) runs it after the workspace suite.
- **`kore guide [TOPIC] [--json]`.** Offline Markdown handbooks for `browser`, `remote`,
  `workspace`, `policy`, `verify`, `mcp`, `layout`, `panels`, `transport`; bare `kore guide` lists
  topics; unknown topic exits 2.
- **`kore help --json` and grouped help.** Root help is now grouped by registry group and every
  command appends `Group:` and `Examples:`; `kore help --json [COMMAND]` prints the grouped command
  index (`schema_version`, `groups[].commands[]` with `name`, `summary`, `aliases`, `examples`).
  `KORE_AGENT=1` root help uses a grouped compact layout. `block` gains the visible alias `pane`.
  Unknown `kore help <topic>` is now a usage error (exit 2).
- **Rewritten `KORE_SKILL_GUIDE` handbook.** `kore skill show` / agent-injected skill guide is now
  a v0.8.5 decision handbook covering intent disambiguation (`$KORE_BLOCK` vs focused pane),
  `open`/`split` semantics, exit codes, 2FA `--confirm`, `--focus=false`, anti-patterns, recipes
  with exact JSON fields, and the new `guide`/`schema`/`help --json` surfaces.
- **`block set-config --config-json <JSON>`.** Official raw-JSON payload flag (inline, `@file`, or
  `-` stdin). `--json` is now a boolean display flag; the legacy `--json='{...}'` payload form is
  still accepted as a deprecated alias for one release (using both is a usage error).
- **`workspace apply --dry-run` and `--verify`.** `--dry-run` validates the manifest and prints the
  creation plan without creating windows or writing the undo journal; `--verify` probes every
  created block/panel (`POST /api/v2/blocks/:id/verify`), exits 5 with per-block diagnostics on
  failure, and keeps the journal so `kore workspace undo` can remove the created windows.
- **MCP tool schema parity.** MCP tools now expose the clap flags they accept:
  `kore_capture` (`format`, `screen`, `trim`, `unwrap`, `window`), `kore_run` (`shell`,
  `interactive`, `env`, `focus`, `ratio`, `window`, `keep_open`, `wait_timeout`), `kore_wait`
  (`for` with legacy `timeout`, `until_exit`, `poll`, `session`, `window`, validated `until_port`),
  `kore_split` (`up`/`down`, `ratio`, `window`), `kore_open_panel` (`panel_config`, `window`,
  `window_label`, `bounds`, `focus`), `kore_workspace_apply` (`idempotency_key`), `kore_view`
  (`short`). Schema properties are validated against the live clap tree in tests.
- **`KORE_OUTPUT=json` coverage.** Success output now honors `KORE_OUTPUT=json` for `version`,
  `help`, `guide`, `schema check`, `hosts`, `whoami`, `api list/describe`, `actions`, `layout`,
  `pair`, `skill`, `hooks`, and all `config` subcommands.
- **JSON error envelope additive fields.** `--json` / `KORE_OUTPUT=json` stderr envelopes now
  include top-level `command` (invoked command path) and `schema_version`
  (`CONTRACT_SCHEMA_VERSION`) alongside `ok` and `error{code,message,exit_code,retryable}`.
- **`kore version --json` revision split.** Reports `contract_version`,
  `contract_schema_version`, `rex_api_revision` (`API_REVISION = 31`),
  `control_api_revision` / `min_control_api_revision` (`KORE_API_REVISION = 1`), while keeping
  `api_revision` (31) as a one-release legacy alias. The human 4-line `kore version` output is
  unchanged this release.
- **Docs.** `docs/CLI.md` is now marked ARCHIVED (v0.8.1 Python-era) with pointers to
  `kore --help`, `kore help --json`, `kore schema json --format md`, `kore guide`;
  `v2/docs/CLI_PARITY.md` adds the Kore 0.8.5 contract spine (§0); `v2/PROTOCOL_V2.md` documents
  the revision split and CLI-only envelope (no wire changes; `object_model.json` schema stays 1).

### Changed
- **Unified CLI exit codes.** Server-reported `not_found` / `session_not_found` now exit `1`
  (domain error) instead of `3`; exit `3` is reserved for target resolution failures, ambiguous
  targets, and `api call` of an unknown method. `KORE_LEGACY_EXIT_CODES=1` restores the pre-0.8.5
  mapping for one release. Fixed duplicate `target not found: target not found` messages.
- **Workspace undo journal moved host-local.** The journal now lives at
  `$KORE_RUNTIME_DIR/workspace-undo.json` (or `$XDG_RUNTIME_DIR/kore` / `/tmp/kore-v2-<euid>`),
  never in a network-mounted config dir; the legacy `$XDG_CONFIG_HOME/kore/workspace-undo.json` is
  read once as a fallback when the host-local file does not exist yet.
- **Single version source bumped to 0.8.5** across `v2/Cargo.toml`/`Cargo.lock`, both web
  `package.json` files, Apple `MARKETING_VERSION`, `README.md` and `CLAUDE.md`.

### Fixed
- **`kore events` / `kore wait` lost the first SIGINT under load.** Long-running select loops
  recreated `tokio::signal::ctrl_c()` on every iteration, so a signal arriving between the event
  branch returning and the next `select!` could be dropped (worst case: `kore events` ignored the
  first Ctrl-C and only exited on a second signal). All loops (`events`, `attach` stream, `wait`,
  `server logs --follow`, `login-server`, `forward new -L`) now register one persistent
  `tokio::signal::unix::Signal` for their lifetime.
- **`--format` parse error message.** `kore schema json --format <bad>` no longer prints the
  capture-only hint `want text, html, or vt`; that message is scoped to `kore capture`.

## [0.8.4] — 2026-12-29

### Added
- **Baseline + golden harness (no CLI/daemon/wire behavior change).** New golden tests snapshot
  CLI help, success/error JSON shapes and exit codes (`v2/crates/kore-cli/tests/contract_golden.rs`)
  and daemon protocol constants / `object_model.json` v1 wire shapes
  (`v2/crates/kore-daemon/tests/wire_golden.rs`), with `KORE_UPDATE_GOLDEN=1` to regenerate.
- **Bounded baseline bench.** `v2/scripts/bench-baseline.sh` runs an isolated daemon and records
  CLI/RPC latency, daemon RSS, mutation latency, and a 15-terminal soak into
  `v2/docs/baselines/baseline-0.8.3-p0.json` (metrics requiring new instrumentation are recorded
  as `null` with a reason).
- **Reproducible static-musl release build.** `v2/scripts/build-release.sh` builds
  `libghostty-vt` for musl when needed, builds the CLI with `x86_64-unknown-linux-musl` via a zig
  CC/AR/linker wrapper, pins the embedded workbench HTML to the committed
  `src/kore/workbench/index.html`, sets deterministic build metadata
  (`KORE_BUILD_COMMIT`/`TIME`/`DIRTY`, `SOURCE_DATE_EPOCH` support in `kore-proto/build.rs`),
  asserts a static ELF, and writes a JSON manifest (version, commit, dirty, built_at, target,
  sha256, size, embedded-UI hash, tool versions). `v2/rust-toolchain.toml` pins the toolchain.
- **Install rollback + probes.** `v2/scripts/install-v2.sh` gains `--dry-run`, `--rollback`, a
  `kore.prev` backup on swap, and an optional post-restart health/version probe that restores
  `kore.prev` on failure. `v2/scripts/rollback-drill.sh` exercises the swap/rollback flow in an
  isolated temp directory.
- **CI gates.** `.github/workflows/v2-ci.yml` adds a canonical web workbench job (lint, test,
  build, and `dist/index.html` byte-equality against `src/kore/workbench/index.html`) and a
  static-musl release job, alongside the existing Rust workspace and frozen `v2/web` jobs.
- **ADR 0001** (`docs/adr/0001-kore-084-baseline.md`): canonical UI = `src/kore/workbench/web`,
  `v2/web` frozen pending feature port; version line stays on 0.8.x; control vs Rex revision
  names split; wire/shim/snapshot formats frozen; hub-first rollout with per-node rollback.

### Changed
- **Deterministic workbench embed.** `kore-daemon/build.rs` now embeds the committed
  `src/kore/workbench/index.html` by default (or an explicit `KORE_V2_WEB_HTML` path) and fails
  the build if it is missing or empty instead of silently serving placeholder HTML.
- **Single version source bumped to 0.8.4** across `v2/Cargo.toml`/`Cargo.lock`, both web
  `package.json` files, Apple `MARKETING_VERSION`, `README.md` and `CLAUDE.md`.
- Removed host-specific `/var/lib/dshok-hot` library/zig hardcodes from `kore-vt/build.rs`,
  `kore-proto/build.rs` (env-driven discovery only) and `v2/scripts/build-libghostty-vt.sh`.

## [0.8.3] — 2026-12-26

### Added
- **Closed-loop panel verification (`--verify`, `kore block verify`, exit 5).** New daemon endpoints
  `POST /api/v2/blocks/:id/verify` and `GET|POST /api/v2/blocks/:id/telemetry`. Verification is
  authoritative on the server: browser panels are probed over HTTP (2xx, non-empty HTML body, SSRF
  checks), file panels check path existence/non-emptiness, terminal panels check running state;
  client-reported console/page/request errors from the bounded telemetry ring fail verification
  too. CLI: `kore block verify [BLOCK] [--json]` and `kore open --flavor ... --verify` return
  exit `5` with diagnostics on failure.
- **Semantic terminal reads & waits.** `kore capture --last-command` returns the most recent OSC 133
  command's output with `untrusted: true`; `kore wait` gains `--until-port`, `--until-match`,
  `--until-prompt` (OSC 133 with heuristic fallback marked `confidence: "heuristic"`), `--until-exit`
  and `--poll`. `kore block inspect --json` now includes `shell_state`, `foreground_process`,
  `listening_ports`, `telemetry`, and `command_history`.
- **Declarative workspace orchestration (`kore workspace apply|snapshot|diff|undo`).** `apply -f -`
  creates tabs from a JSON manifest with per-tab idempotency keys, rolls back (closes) created
  windows on failure and reports residuals; `snapshot` exports the live layout as a manifest;
  `diff` compares a manifest against the live layout; `undo` closes what the most recent `apply`
  created (bounded undo journal in `~/.config/kore/workspace-undo.json`).
- **Native MCP stdio server (`kore mcp`).** Speaks JSON-RPC 2.0 over stdio (`initialize`,
  `tools/list`, `tools/call`, `ping`) and exposes `kore_ls`, `kore_run`, `kore_send`,
  `kore_capture`, `kore_wait`, `kore_block_ls`, `kore_block_inspect`, `kore_block_verify`,
  `kore_split`, `kore_view`, `kore_open_panel`, `kore_workspace_apply`, `kore_workspace_snapshot`.
- **`--dry-run` impact plans & risk levels.** `kore kill --dry-run`, `kore session kill --dry-run`,
  `kore window close --dry-run`, `kore block close --dry-run` print the resolved targets with a
  coarse risk level (`R0`–`R3`) without executing.
- **Structured CLI errors & Agent-friendly output.** `--json` / `KORE_OUTPUT=json` failures emit a
  structured error envelope on stderr; `BrokenPipe` (`| head`) exits cleanly with 0; `KORE_AGENT=1`
  yields a compact `--help`.
- **SessionStart hook sibling health.** The L0 runtime context now includes a `siblings=` line with
  sibling block status and panel telemetry health.
- **Browser panel telemetry reporting** from the v2 web workbench (`BrowserView`) to
  `/api/v2/blocks/:id/telemetry` on load/error.
- **HTTP long-poll fallback transport for WebViews without WebSocket.** New daemon endpoints
  `POST /api/v2/transport/open`, `POST /api/v2/transport/send`, `GET /api/v2/transport/poll`
  (bounded long-poll) and `POST /api/v2/transport/close` drive the exact same v2.1 session
  engine (`run_ws_session_bounded` + `PriorityOutbox`) as `/ws`, with sessions bound to the
  authenticated principal and capped/TTL-swept. The workbench web client automatically falls
  back to this transport when `WebSocket` is unavailable or the first handshake never opens
  (e.g. the 如流/Infoflow in-app browser), keeping terminals, input, resize, layout and control
  events fully functional.

### Changed
- Create-RPC idempotency TTL extended from 15s to 600s.

### Fixed
- **Mobile workbench hardening.** The mobile terminal dock no longer overlays the terminal: the
  pane shrinks by the `visualViewport` keyboard inset so the cursor stays visible above the soft
  keyboard, and dock keys no longer force the keyboard open. Header, dock and block-switcher touch
  targets are 40px; the drawer header respects the top safe area; the undo banner no longer
  overlaps the bottom dock/switcher; double safe-area padding is removed when a bottom bar exists.
  Landscape phones (short viewport + coarse pointer) now use the mobile shell, `setMobileTab`
  navigation to the projects/overview home surface is fixed, and the dead `mobileTab` store state
  was removed.
- **Mobile transport & clipboard.** Resuming the app from the background probes/reconnects the
  WebSocket immediately instead of waiting for the 45s watchdog; copy/paste falls back to
  `execCommand` on plain-HTTP LAN origins where `navigator.clipboard` is unavailable.
- **PWA icons.** Real PNG icons (`icon-192.png`, `icon-512.png`, `apple-touch-icon.png`) are
  embedded and served by the daemon, fixing iOS home-screen icons and Chrome installability.
- **Mobile access in browsers without WebSocket.** The workbench no longer shows
  "Connection timeout" forever in in-app browsers that block WebSocket handshakes: after the
  first failed WebSocket attempt it switches to the HTTP long-poll transport and remembers the
  preference, and the initial handshake probe is shortened to 4s.

## [0.8.1] — 2026-12-18

### Added
- **3-Layer Immortal Native-PTY (`kore-pty-shim`, `PtyDaemon`, `VtStore`).** Added a crash-isolated
  pure-C99 per-session PTY holder (`src/kore/backends/shim/kore_pty_shim.c`, `<50 KiB` binary,
  `0600` Unix socket, bounded monotonic byte ring, with transparent pure-Python fallback) paired
  with `ShimTransport`, persistent `flock`-guarded `PtyDaemon` hot-reload (`kore daemon reload`),
  and CRC32-verified host-local `GHOSTSNP` checkpoints (`VtStore`). Live terminals survive daemon
  reloads, server upgrades, and OOM kills with zero byte loss; sessions whose shim is gone after a
  reboot materialize as non-destructive **dormant** snapshots with Enter-to-wake in-place resume via
  unified `ProviderDriver.build_resume_argv()` across ChatView, TerminalView, and Overview.
- **Unified 6-Group Multi-Node Multiplexer CLI.** Expanded `kore` into a complete zero-dependency
  multiplexer CLI with identity-first target resolution (`KORE_BLOCK > KORE_SESSION > sole-session`,
  `-S HOST` context isolation) and 5-tier exit codes (`0`..`4`):
  - **Common**: `new`, `ls`/`list`, `run` (`--split`, `--wait` exit-code pass-through), `split`,
    `send` (safe bracketed-paste & `--submit`), `send-key` (structured key chords), `capture`
    (`text|ansi|vt|html|json`, `--trim`, `--unwrap`), `kill --undoable [SECS]`, `open`/`kore-open`,
    `cp -r` (tar.gz streaming with traversal/symlink validation), `forward` (`-L`/`-R`, auto-port
    `open`, `share`, virtual `ssh-agent`), `do`, `adopt`.
  - **Layout**: `focus`, `zoom`, `move`, `swap`, `resize` driving the authoritative server-side
    binary split-tree engine (`layout_ops.py`) and broadcasting `layout_sync` live to browsers.
  - **Resources & Automation**: `session` (incl. `undo-close`), `window`, `block`, `client`,
    `events --follow` (unbuffered NDJSON over `/ws/control` with HTTP fallback), `wait`,
    `api list|describe|call`, `actions`, and `prompt` (`input|pick|confirm` HITL modals).
  - **Cluster & Tools**: `whoami`, `status --cluster --gpu`, `daemon status|reload|restart|stop`,
    `hosts`, `node`, `server`, `config check|reload`, `keymap`, `terminfo` (`xterm-kore` + OpenSSH
    guard), `completion` (`bash|zsh|fish`).
- **Dynamic v2 Agent Skills & Zero-Noise Auto-Hooks (8 Harnesses).** Added `kore skill` and
  `kore hook` (`src/kore/agent_integration.py`) supporting **Claude Code**, **Codex**, **DUCX**,
  **Antigravity**, **Gemini CLI**, **OpenCode**, **Cursor**, and **Pi** with ownership-marked v2
  skill stubs, `SessionStart` identity injection, and host-local activity hooks running under
  `python3 -I`.
- **Server-Side `VtEngine`, WS v3 Binary Framing & 4-Tier `WsOutbox`.** Added a pure-stdlib
  VT100/xterm emulator (`StdlibVtEngine`, with optional `libghostty-vt` `ctypes` acceleration),
  immutable entity IDs (`session:`/`window:`/`block:`/`node:`/`tunnel:`), 12-byte `!BBHQ` WS v3
  binary framing (`TERM_DATA`, viewport-first `TERM_SNAPSHOT` with 128 MiB zlib bomb guard,
  lossless resume, 64-bit nonce APC anti-spoofing), and a dedicated 4-tier priority WebSocket
  writer (`PRIO_CRITICAL`, `PRIO_FOCUSED_TERM`, `PRIO_BACKGROUND_TERM`, `PRIO_CONTROL_EVENTS`)
  with vectorized big-int RFC 6455 XOR masking and `TCP_USER_TIMEOUT` socket hardening.
- **Outbound Reverse WebSocket Federation & Fail-Closed Device Policy.** Added `--reverse` worker
  mode (`ReverseAgentClient` / `ReverseAgentHub` over `/ws/agent`) requiring zero inbound worker
  ports, `AgentHttpPool` keep-alive + optional TLS/mTLS, DNS-rebinding `Host` validation, and
  fail-closed `/etc/kore/device-policy.json[c]` enforcement.
- **Universal `SessionBinder` & Official Brand Assets.** Converged transcript binding across
  `native-pty` and `tmux` with `ExclusiveClaimTable` collision prevention and `user > llm >
  first_prompt > cwd` title cascading; added 126 crisp SVG icons across the workbench plus new
  public SVG logo/banner assets and documentation (`docs/ARCHITECTURE.md`, `docs/CLI.md`).
- **Mobile Terminal Redesign.** Rebuilt the mobile terminal experience with a touch analog arrow
  joystick, quick-key dock, responsive workspace/overview switcher, and improved Light Mode and
  accessibility polish.

### Changed
- **Single Source of Truth Contracts & Local-SSD SQLite Store.** Locked `PROTOCOL_VERSION = 3` and
  `API_REVISION = 43` in `src/kore/contracts/schema.py` (with automated TypeScript generation via
  `scripts/gen_contracts.py`), paired with a host-local SQLite `EventStore` and non-blocking
  `EventBroker`.
- **Workbench IA & Deploy Hot-Reload.** Converged workbench settings, dormant session UX, and
  `scripts/deploy` to hot-reload `PtyDaemon` in place while keeping live terminal shims intact.

### Fixed
- **Dual-pane WebGL atlas garbling & scrollback loss.** Resolved terminal renderer atlas
  corruption, HiDPI clipping, resize thrashing, and scrollback truncation across split panes.
- **PtyDaemon split-brain & shutdown noise.** Prevented concurrent daemon races with persistent
  `flock` locking and silenced benign `SIGTERM` tap teardown logs.
- **Security, write-policy & remote dormant hardening.** Hardened symlink/traversal checks across
  `kore cp -r`, `VtStore`, `kore-pty-shim`, remote dormant wake env propagation, write-allowlist
  enforcement, and over 140 deep-audit backend, CLI, and frontend edge cases.

## [0.8.0] — 2026-12-12

### Added
- **Decoupled runtime & ephemeral Native PTY.** Added `BackendRouter` and `NativePtyManager` so
  split/quick terminals launch fresh, upgrade-surviving native PTY shells without requiring tmux,
  with one-click promotion (`固定到侧栏`) into persistent workspaces.
- **Workspace-First tabless workbench & T3-style Projects.** Replaced top tab bars with saved
  per-workspace split layouts (`kore.workbench.v2`), atomic whole-stage workspace switching,
  project-grouped sidebar with pinning and inline quick-launch (`+ Agent` / `>_ Terminal`), and
  single-row 40px pane headers with T3-style visual split SVG controls and a rounded `[对话 | 终端]`
  capsule toggle.
- **T3-style Multi-Agent Profile Registry.** Configurable per-agent profiles (`binary`, `args`,
  `env`, default runtime/view) stored in `/api/kore/config` (`agent_profiles`) with presets for
  Claude Code, Antigravity, Codex, and custom Codex builds (e.g. DUCX), wired end-to-end across
  tmux, Native PTY, and structured runtimes (including Codex App-Server).
- **IDE-grade FileBrowser & Arc/T3 WebBrowser.** Rebuilt `FilesView` with resizable/collapsible
  tree, color-coded icons, hidden-files toggle, create/rename/delete modals, Markdown preview/source
  toggle, and inline editor (`⌘S`); rebuilt `BrowserView` with history, bookmarks, smart web/dev
  port discovery via `/api/kore/ports`, no-reload Desktop/Tablet/Mobile viewports, and proxy/direct
  toggle.
- **Rich Chat Composer & Floating Top-Corner HUD.** Added drag/drop & `⌘V` image/file uploads,
  unified `+` add-context popover (local upload + searchable `@` project file mentions), semantically
  accurate `/` slash command menu (Claude / AGY / Codex), AGY `swarm` & `ArtifactMetadata` parsing,
  one-click Chat-to-Files links, and a floating Chat Canvas top-corner HUD housing binding provenance,
  foreground process alerts, `ContextUsageRing`, and unified view/handoff options.
- **Unified Creation Hub (`LaunchDialog`) & Settings System panel.** Consolidated `新建会话`,
  `接管会话`, and `添加机器` into a single segmented modal with shared machine pills, and merged
  version/upgrade/rollback/proxy controls directly into Settings → `系统`.

### Changed
- **Kore Soft Onyx design language.** Standardized radii, matte popover/dialog surfaces, rounded
  pill controls, `450ms` Onyx tooltips, OLED dark/light theme parity, mobile bottom-sheet Settings,
  and quiet signal-only sidebar/header indicators (hiding resting gray dots unless `busy`, `waiting`,
  `done`, or `dead`).

### Fixed
- **Accurate Antigravity & Codex context usage.** Computed single-turn live context % against each
  model's true window (e.g. Gemini 1M) instead of cumulative multi-turn sums over 200K.
- **Dialog & popover long-text overflow.** Hardened `DialogContent` (`grid-cols-1`, `[&>*]:min-w-0`,
  `overflow-x-hidden`), `PopoverContent`, `DirPicker`, `CopyLine`, and all modals so long unbroken
  paths, hostnames, and tokens wrap or truncate with zero horizontal overflow.
- **Mobile iOS zoom & view persistence.** Prevented iOS auto-zoom on input focus (`16px` mobile
  input font) and preserved last-used Chat/Terminal view when re-entering sessions.

## [0.7.2] — 2026-12-07

### Changed
- **Unified single-sidebar shell & minimal bottom-left footer.** Removed the redundant far-left
  icon rail (`AppRail`), cramped right-side monitor/inspector sidebar (`InspectorSidebar`), and
  floating bottom terminal drawer (`FloatingTerminalDrawer`), consolidating workspace navigation
  into a single collapsible `SessionSidebar` with an integrated `工作台 | 总览` header switcher,
  inline `⌘K` search, and a two-row bottom-left footer (`SettingsMenu` + shortcuts, and a bordered
  cluster health/version + `+ 添加机器` bar).
- **Harmonized 16px typography & proportional scale.** Restored standard `16px` root font-size
  (`1rem = 16px`), aligned header chrome (`44px`), tabs and segmented controls (`30px`,
  `13–13.5px`), sidebar rows (`48–50px`, `14px`/`12px`), chat column width (`768px`), and the
  chat composer (`736px`, `14.5px` input, `32px` controls) with crisp `16px` icon sizing across
  the workbench.
- **Clearer split-pane focus & collapsed-sidebar spacing.** Added focus border/ring emphasis and
  unfocused header dimming (`data-unfocused-split-group`) for multi-pane splits, plus a dynamic
  top-left safe spacer in `TabGroupHeaderStrip` when the left sidebar is collapsed.

### Fixed
- **Split-pane cross-group tab hijacking.** Scoped `paneStore` deduplication (`DedupeScope`:
  `'group' | 'all'`) so actions explicitly targeting a split pane (such as opening `终端 · <name>`
  from the right split landing page or per-pane `+` popover) always open inside that target pane
  and never mutate or hijack a sibling split pane's active Chat tab.

## [0.7.1] — 2026-12-06

### Added
- **Full multi-harness Chat parity (Antigravity, Claude Code, Codex).** Extended `ChatEvent v1`
  with first-class `agent_message` (subagent/teammate inter-agent communication) and `plan_review`
  events, plus structured line-numbered diff `hunks`, `duration_ms`, `exit_code`, `media`,
  `web_results`, `mcp_server`, and live subagent `current_tool` progress.
  - **Antigravity**: parses `SYSTEM_MESSAGE` subagent completions and `task-*` background task
    wakeups, auto-backgrounded `run_command` tasks, `CHECKPOINT` / `<CONTEXT_SUMMARY>` compaction
    notices, normalized PascalCase tool keys and unified diffs for `edit_file`/`write_file`,
    `send_message` / `manage_task` / `manage_subagents` lifecycle updates, `GENERIC.media`, Swarm
    `members.json` discovery, and ACP `child_update` / `plan` / `interaction_*` dialect support.
  - **Claude Code**: parses `<teammate-message>` (including structured JSON protocol payloads such
    as `idle_notification`) and `SendMessage`, promotes `toolUseResult.backgroundTaskId` commands
    to tracked background tasks, prefers real line-numbered `structuredPatch` and `bashEditDiff`
    hunks, supports `EnterPlanMode`/`ExitPlanMode` plan reviews, `<bash-input>` and local slash
    command outputs, `scheduled_task_fire`, `TaskStop`, `turn_duration`, image attachments, and
    live stream child tool activity.
  - **Codex**: adds `update_plan` task lists, `*** Begin Patch` / `patch_apply_end` / `FileChange`
    diffs, `spawn_agent`/`send_message`/`SubAgentActivity`/`CollabAgentToolCall` subagents and
    child rollout discovery, `item_completed` decoding with turn-scoped deduplication, shell JSON
    output unwrapping, `view_image` media, `mcp_tool_call_end`, and `<skill>` noise stripping.
- **Native Codex structured runtime.** Added a pure-stdlib `codex app-server` JSON-RPC 2.0 runtime
  (`codex_app_server.py`) integrated into `StructuredSessionManager` with streaming deltas, diffs,
  approvals, user-input questions, and turn interruption.
- **Chat UX & keyboard-first navigation.** Added `AgentMessageRow`, `PlanReviewCard`,
  `MediaGallery`, per-turn `TurnDiffRollup`, turn elapsed timing, `content-visibility: auto`
  virtualization for long histories, a keyboard shortcuts cheatsheet (`⌘/` / `?`), workspace/tab
  shortcuts (`Alt+1–9`, `Alt+W`, `⌘⇧[`/`]`, `⌘⇧M`), and WAI-ARIA arrow-key tablist roving focus.

### Fixed
- **Remote subagent history HTTP 404 on older client agents.** Added `chat_subagent_history` and
  bounded subagent discovery to the remote 404 compatibility fallback probe in `koreops.py`, with
  `allow_sidechain=True` and strict path validation.
- **Message truncation across harnesses.** Fixed Claude `SendMessage` selecting the 50-char
  `content` preview over the full `message` body, removed 240-char chopping on
  `scheduled_task_fire`/`agents_killed` details, upgraded `NoticeRow` so long/multi-line notices
  expand cleanly on click, raised result/output caps to 32 KiB, and deduplicated repeated file
  headers in multi-edit Antigravity diffs.
- **Codex `turn_aborted` classification.** Emits a quiet `interrupted` notice instead of a red
  error banner.

## [0.7.0] — 2026-12-06

### Added
- **Multi-tab pane workbench.** Rebuilt the workspace around a dynamic split-pane tab engine with
  an icon rail, machine-grouped session sidebar, right-side inspector (Files / Preview / Node),
  floating terminal drawer, and drag-to-split layout across Chat, Terminal, Browser, and Files tabs.
- **Unified in-place Chat & Terminal view.** Each session opens as a single tab with an in-place
  `对话 | 终端` segmented switcher that retains both views warm without duplicating tabs or dropping
  terminal connections; side-by-side split remains one click away.
- **Structured Agent Chat runtime & Native PTY daemon.** Added a normalized `ChatEvent` protocol
  supporting both tmux-hosted sessions (Claude Code, Antigravity) and structured runtimes (ACP /
  stream-json) with reverse tail-first history pagination, live WebSocket incremental streaming,
  and a host-local native PTY daemon for direct sessions.
- **Process-authoritative session binding & subagent isolation.** Main sessions bind directly via
  live pane PID and hook provenance (`BindingBadge`) while excluding sidechain subagent logs from
  the main conversation stream; subagents appear in a dedicated `SubagentDock` with an isolated
  slide-up `SubagentSheet` viewer, alongside `TaskListCard`, `BackgroundTaskRow`, `QuestionCard`,
  `NoticeRow`, and `ContextUsageRing`.

### Changed
- **Production UI/UX/UE overhaul.** Bundled Geist Variable (Latin subset), unified 38px chrome
  headers and elevated light/dark segmented pill tokens, aligned `TmuxStatusBar` into a dark
  terminal bar, synced Toast and xterm themes dynamically with the theme store, auto-collapsed
  redundant sidebars in Overview and narrow (`< 1200px`) desktop viewports, added sidebar cold-load
  skeletons and offline retry banners, and removed 22 obsolete legacy window-manager files.
- **Tail-first chat loading.** Switching to Chat mode loads the newest messages immediately from
  the tail of the transcript and paginates older turns on demand, keeping large multi-MB sessions
  responsive.

### Fixed
- **HiDPI / Retina (`DPR ≠ 1`) terminal clipping.** `auto` renderer mode now uses the crisp DOM
  renderer when `devicePixelRatio !== 1` (preventing 2× WebGL glyph scaling and right-edge
  clipping on Retina displays and mobile devices) while keeping WebGL on 1× displays.
- **WebSocket chat cursor stability.** `chat_sub` now waits for initial tail history and sends live
  `{offset, inode, after_seq}` cursors (with same-inode monotonic guards in the store), preventing
  stale byte-0 replay beneath recent messages.
- **Structured session lifecycle.** Stopping a structured session cleanly terminates its child
  process across process boundaries, persists its ended state, and removes it from active rosters.
- **Visual & overlay regressions.** Self-contained `.kore-pulse` rings (`position: relative`) so
  working status dots never escape to the viewport, fixed inactive-tab `visibility` leakage,
  prevented portaled sidebar dropdowns from displacing on hover, fixed `SessionCard` 3rd-line
  clipping, and positioned `SettingsMenu` cleanly beside the left rail.

## [0.6.2] — 2026-12-01

### Fixed
- **Terminals no longer reattach on their own while their session is alive.** The live-stream tap
  treated tmux's `%unlinked-window-close` — sent to every control client whenever a window in
  any *other* session closes — as "this session is gone", so busy hosts saw reconnects every
  minute or two. Only `%exit` ends a stream now.
- `KORE_FS_DENY` / `KORE_FS_ROOTS`: a non-absolute entry used to be silently dropped, weakening
  the deny list. The file browser now refuses everything until the value is fixed.
- README: extra roots are writable when the allowlist's `fs` ops are enabled.

## [0.6.1] — 2026-12-01

### Fixed
- **Sessions no longer flicker out when the state directory's mount stalls.** The roster
  re-opened `sessions.json` on every poll; on a network mount one stalled `open()` parked the
  resident read agent until its watchdog killed it. The registry is now served from memory and
  refreshed off-thread (a refresh stuck on a dead mount is abandoned, never blocks a caller).
- **The new-session directory picker could list `.ssh` / `.aws` / `.gnupg` / `.kore` under any
  `cwd_roots` entry other than the caller's own home.** Secret directory names are now denied
  wherever they appear while that picker is active.
- When a terminal stream ends on its own, the reason is written to the server log, and
  read/write-agent log lines are timestamped.

### Added
- `KORE_FS_ROOTS` / `KORE_FS_DENY`: extra browsable roots and extra denied directories for the
  file browser, read on each node (contributed by Junpeng Yang).
- The dashboard can be served under a reverse-proxy sub-path (contributed by Junpeng Yang).
- Development tooling: `scripts/ship` (gated test → deploy → publish), `scripts/deploy`
  (canary, atomic switch, auto-rollback), `scripts/leakscan` (blocks internal details from
  being committed or pushed), an isolated end-to-end suite with fault injection, and
  `docs/DEVELOPMENT.md` / `docs/LESSONS.md`.

### Changed
- Removed internal hostnames, paths and proxy details from docs and comments.

## [0.6.0] — 2026-11-09

### Added
- **Terminal share links.** Any session can mint a narrow, expiring, revocable capability for
  *one* session — created from the window's share menu. Two scopes: `read` (watch the live
  screen) and `chat` (also send the agent a one-line message and get its reply, through the
  same audited write door as the board's own `send`). A share opens a stripped page at
  `/s/<token>` for people; agents use the link as an API (`GET /api/share/<token>` for its
  capabilities, `/read` for the screen, `POST /api/share/<token>/send`). Each link is its own
  random token (only its hash is stored), scoped to one session, with a 1h/24h/7d lifetime and
  a per-link chat rate limit — never the board token. Every share message is audited with the
  originating link.
- **Unified notification module** — browser (Notification API) + sound, edge-triggered on the
  需要你 / 刚完成 transitions, with per-event toggles in settings.
- **Workspace tab grouping** — bucket the tab strip by machine or by user-defined groups,
  with collapsible headers in both the top bar and the side rail.
- **Click-through directory picker** for the new-session / files flows, plus an animated
  tab-group collapse.
- **`kore doctor` network-filesystem check** — warns when the install dir or the runtime dir
  sits on NFS/GPFS (where a stalled `open()` freezes the board).
- **KPI tiles are now a state filter** on the overview (click 需回复 / 运行中 / 刚完成), and the
  `⌘K` palette gained jump-to-next-需要你/刚完成, rename, end-session, and theme commands.
- **`sysinfo_gpu` setting** (default off) — the overview only runs `nvidia-smi` when asked.

### Changed
- **All hot state moved to a host-local runtime dir** (`KORE_RUNTIME_DIR`, default
  `/tmp/kore-<uid>`): board/client logs, pid/run files, the `ccops/` ledgers, the agent
  registry, and the hooks' `agent-state/`. `~/.kore` now holds only durable state (tokens,
  labels, config, the session registry). The board, every child process, and the Claude hooks
  all start from local disk with `python3 -I`. This is the structural fix for the NFS freezes.
- **One session-state palette** (`--st-*`): dots, card tags, KPI tiles and tab badges all read
  the same tokens, so a state never changes colour by location.
- **Settings split** — version / upgrade / rollback / proxy moved out of the popover into a
  dedicated 版本与升级 dialog; the popover keeps the everyday display + notification prefs.
- **One new-session flow** shared by the overview dialog and an empty window's launcher;
  creating from the overview no longer auto-opens a workspace.
- **listen() backlog raised 5 → 128** on the board and the agent, so concurrent page loads and
  heartbeats no longer overflow it into dropped SYNs.
- **Roster is stale-while-revalidate** — an expired cache is served at once and refreshed in
  the background, so a slow sweep never blocks a poll.

### Fixed
- **NFS stalls froze the entire board.** Under Python 3.10, a child spawned while the parent
  held any NFS fd made `vfork` wait with the GIL held; the board ran from, and logged to, a
  network home. Moving code and hot state to local disk (above) removes every such fd.
- **Claude hooks timed out at 30s and held up the prompt** — a leading empty `PYTHONPATH` entry
  put the NFS cwd on `sys.path`, so each hook import stat()ed NFS. Hooks now run `python3 -I`,
  self-limit to ~2s, and no-op (exit 0) when their script is missing.
- **Copy button did nothing over plain-http** (no secure context → no `navigator.clipboard`):
  fall back to `execCommand`, with the textarea placed inside the dialog to dodge its focus trap.
- **The add-a-machine one-liner was truncated** — commands now wrap in full, and there is a
  combined install-and-join line.
- **New-session / adopt dialogs reset every ~6s** as the roster polled; they now reset only on
  open.
- **A wedged `nvidia-smi` stalled the overview metrics sweep** — GPU querying is now opt-in.

## [0.5.6] — 2026-10-26

### Added
- **Native tmux windows & panes.** A session is no longer pinned to its active pane. The status
  bar lists the session's tmux windows as clickable tabs; selecting a window with multiple panes
  mirrors the *whole* window — every pane laid out by tmux's own geometry — instead of a single
  pane. Split dividers are draggable (→ `tmux resize-pane`) with a live preview line. Overview
  cards surface each session's live command, cwd, and a "N 窗口 · N 分屏" badge.
- **tmux-style status bar** along the bottom of each terminal: session name, window tabs, clock.
- **Keyboard-driven tmux management (leader menu).** Press `⌃⇧A` over a focused terminal for a
  tmux-prefix-style menu — `c` new window, `s`/`v` split, `r` rename, `&` kill, `0–9` jump to a
  window. The same actions, with their shortcuts, are listed in the `⌘K` palette and the window
  title's switcher. All management runs through the audited write door as a new `manage` verb
  (window/pane are independently validated integer fields, never folded into the session name).

### Changed
- **One downleveled front-end for every browser.** The CSS that old in-app WebViews (an embedded in-app WebView =
  Chrome 97) can't parse — `@layer`, `oklch()`, `color-mix()`, nesting — is now flattened at
  build time into the single shipped `index.html`. A modern browser renders it identically
  (verified side by side), so the previous modern/legacy split and the server-side UA sniffing
  are gone.
- **The mobile key row sits below the tmux status bar**, pinned to the soft keyboard, instead of
  under it.

## [0.5.5] — 2026-10-26

### Changed
- **New-window launcher redesign.** The empty-window picker is now a titled, left-aligned
  card: 终端/浏览器/文件 as a left tab bar, sectioned content, uniform control sizes, and
  ↑/↓ + Enter to open from the session list. It's top-anchored so switching tabs doesn't make
  it jump, and it rides up (instead of leaving a big blank) in a short pane such as the bottom
  of an up/down split. You can now start a session on a chosen machine even when the workspace
  has no sibling terminal — the old "回总览新建" dead-end is gone.
- **The window title is its own quick-switch popover.** Clicking a pane's title opens a slim
  switcher (already-open / same-machine sessions first, a filter, plus 网址 and 文件) instead
  of reusing the full launcher.
- **A workspace reads as one card.** Split panes are tiled inside a single rounded card
  divided by 1px hairline sashes (brighten on hover/drag), not separate cards with gaps; the
  per-pane active frame was dropped. Pane-header buttons now have theme-independent hover
  feedback, and the title / close hovers use iOS-style concentric corners at the card's
  corners.

### Added
- **Hover tooltips on non-obvious icons** via a small `Hint` wrapper over the shadcn Tooltip
  (instant). Universally understood icons (close, refresh…), text-labeled buttons, and touch
  controls are intentionally left without one.

### Fixed
- **`--bad-bg` was referenced but never defined**, so close / 结束 session / 关闭工作区 hovers
  silently fell back to grey instead of a soft red. Added the light/dark token and pointed
  those destructive controls at it.

## [0.5.4] — 2026-10-26

### Added
- **Upgrade & restart from the dashboard.** Settings shows the installed build with 检查更新
  (TTL-cached `GET /api/kore/latest`, proxy-aware) and a two-step 升级并重启. Each machine on
  the overview can be restarted or upgraded from a confirm popover — the server drives it on a
  client over the agent `/exec` fence with a fixed, `setsid`-detached command, WB-gated by a
  node-shaped `confirm` plus a `kore.node_actions` policy toggle and an audit row. A
  "重启中… → 已重启 ✓" badge watches the agent's `started_at` to confirm it really bounced.
  Pinned install / rollback and an **upgrade proxy** (for intranet nodes that can't reach
  github.com; saved to `~/.kore/config.json`, 0600) live under 设置 → 高级.
- **The overview is a dashboard.** Full-width, a KPI row (总会话 / 需回复 / 运行中 / 机器), a
  flat look (shadows dropped), flexible card columns with the session name emphasized and its
  original prefixed name shown, a terminal glyph in place of the colored tile, per-machine
  system metrics (负载 / 内存 / 磁盘 / GPU via a light `GET /api/kore/sysinfo` on its own
  cadence) and a "版本落后" badge. The whole page scrolls as one (mobile-friendly).
- **First-paint loader.** The HTML→JS gap now shows the brand mark with a pure-CSS pixel wave
  (and the themed background) instead of a white flash; torn down when React mounts.
- **Favicon + a shared `BrandMark`.** The brand mark is one component reused by the top-bar
  logo (hover sweep), the terminal connecting loader, and the favicon.
- **Split button hovers open.** Hovering a window's split button floats out 左右/上下分屏
  (no click needed); a direction that lacks room is disabled.
- **The new-window picker follows the workspace.** When the workspace already holds a
  terminal, the empty-window picker shows a "联动 ‹session›·‹机器›" banner and leans toward
  it: same-machine sessions first, a "在 ‹机器› 新建会话" shortcut (started in the sibling
  terminal's current directory and filled into the window once it appears), and the files tab
  defaults to that machine with an "打开当前终端目录" shortcut. The current directory comes
  from the session's live `pane_current_path` (via the fs roots), not the stale create-time
  value.

### Fixed
- **"需要你" was laggy.** The dashboard polled the 120s-cached cluster roster, so a waiting
  session could take ~2 min to light up — worse for client sessions, which keep no hook file
  and rely on the pane scraper that only runs inside that scan. The cluster sweep is ~0.25s on
  a healthy fleet, so its TTL is now 6s (was 120s) and the poll 6s (was 10s): "需要你" surfaces
  within seconds for every session.
- **An actively-working session could show idle.** A frozen hook record (stuck at
  `SessionStart`) was trusted over a clearly-busy pane; the scraper may now correct a stale
  `idle → busy` (in addition to the existing `idle → waiting` menu upgrade).
- **Agent restart was invisible.** The register door read `started_at` / `pid` but never
  stored them, and a "preserve" line pinned the first value — so a restart could never be
  confirmed. They are stored now and the agent's reported value is trusted (last-known only as
  a fallback), which also drives the overview's restart confirmation and version column.
- **Terminal recovery.** A tap drop after data (a server/agent restart) now re-subscribes with
  backoff instead of freezing on "对面结束了", and the version string rides the roster poll so
  it refreshes itself after an upgrade+restart.
- **"需要你" didn't clear when handled.** Opening a waiting session, or typing into it, now
  optimistically clears its blink until the next roster read reconciles.
- **tmux target matched by prefix.** `has_session` used `tmux has-session -t <name>`, which
  matches by PREFIX — so creating `kore-test` was wrongly refused as "already exists" (it hit
  an existing `kore-test-hook`), and `send`/`stop` could act on the wrong session. Now an
  exact `-t =<name>` target (with a regression test).
- A failed `start` (name taken, node unreachable, …) now surfaces its real error in the
  new-window picker instead of hanging silently on "启动中…".

## [0.5.3] — 2026-10-25

### Added
- **Motion pass.** State changes animate instead of hard-cutting: overview↔session
  cross-fade (the stage eases in), a window scale-fades in when opened, workspace tabs and
  status dots transition their colours, and the top↔left tab-bar switch eases its nav in.
  Everything is ≤240ms and disabled under `prefers-reduced-motion`.

### Fixed
- Closing a workspace's last window now returns to the overview (or the next workspace)
  instead of leaving an empty "new window" page in place.

## [0.5.2] — 2026-10-25

### Added
- **Terminal connecting animation.** While a pane connects, the terminal shows the kore
  brand mark with a diagonal "pixel wave" (each sub-pixel breathes offset by its position,
  looping a light sweep across the mark), a Claude-tint glow, and a faint "Connecting…" —
  instead of a blank dark box. Delayed 0.3s so a fast local connect never flashes it, and
  torn down on the first real frame.

## [0.5.1] — 2026-10-25

### Added
- **New dashboard frontend.** The hand-written single-file board was rebuilt as a
  React + TypeScript + Tailwind + shadcn/ui app, still served as one self-contained
  `index.html` (deploy stays a copy). It brings a multi-window workspace (split
  terminals / browser / files), an xterm terminal over a multiplexed WebSocket (with the
  SSE feed as fallback), a reverse-proxy **browser window** (scoped, expiring wview ticket;
  the proxied page runs CSP-sandboxed), a ⌘K command palette, and a mobile layout.
- **File browser.** Browse a node's session cwds + `$HOME` (lazy tree, syntax-highlighted
  preview) and manage files: new folder, rename, delete (hard `rm`, two-step confirm),
  unlimited chunked upload, download, and image preview. All path policy is enforced on the
  node by a fixed `python3 -I` sandbox script — never leaves the session roots / `$HOME`,
  refuses `~/.ssh`, `~/.kore`, key/token files and `/proc`,`/sys`,`/dev`. Every write runs
  through the same write-agent + audit pipeline as the tmux verbs (gated by `kore.fs` in the
  allowlist), keyed by path.
- **Add existing tmux sessions.** `kore adopt` lists the tmux sessions on this machine that
  do not carry the prefix; `kore adopt <name>` (or `--all`) renames them into it
  (`work` → `kore-work`) — the programs inside keep running and attached terminals stay
  attached. The dashboard's **+ 已有 session** does the same for every machine (server and
  clients), through the gated `adopt` write (`POST /api/kore/adopt`, audited like other
  writes) and the read-only `GET /api/kore/unmanaged`.
- **One tab per machine** above the session list ("全部" plus each node), remembered per
  browser; the node count pill now only appears when something is wrong.
- The dashboard remembers its layout across reloads: open session tabs and the active one
  (reopened if it still exists), top/left tab bar, the selected machine tab.

### Changed
- Session icons are the Claude Code logo in white (drawn as exact SVG pixels, truly
  centered) on a colored tile picked from the session name; machines have no icon, and their
  nickname is edited by clicking the machine name. The custom fruit/animal icon set is gone.
- The brand mark (top-left) and the browser favicon are one vector SVG — square, crisp,
  theme-aware (`--claude`); the tab-side toggle sits to the right of the "kore" wordmark.
- No element is outlined on just one side (separators became spacing or tinted blocks) —
  an owner design rule the new frontend carries forward.

## [0.5.0] — 2026-10-23

### Added
- **Sessions are grouped by machine.** Each node gets a header — `server` (this host) or
  `client`, its name, hostname, IP and session count — and its own color as a stripe on
  every row and as a ring around the session's icon in the tabs. Machines that have joined
  but have no sessions yet are listed too.
- **Icons and nicknames.** A set of small 2-line ASCII icons (fruits and animals, drawn
  with the same quadrant block characters as the kore logo) on a light background. Every
  session and machine gets one automatically from its name (FNV-1a hash → icon + background,
  the same on every device). Click the icon to set a nickname and/or pick another icon;
  labels are stored on the server (`~/.kore/labels.json`, `POST /api/labels`), so every
  device shows the same names. Tabs, the terminal title and the node picker use them.
- **Tabs on the top or on the left.** A button at the top right moves the session tabs into
  a left sidebar and back (remembered per browser). Wide screens only; phones keep the top bar.

## [0.4.1] — 2026-10-23

### Fixed
- **The dashboard titlebar showed `v?`.** server.py runs as a script, where the `kore`
  package is importable only when installed into site-packages (`uv tool`), so from a clone
  or an install.sh install the version import failed and fell back to `?`. The version is
  now read from the package's `__init__.py` by path; a test guards it.

## [0.4.0] — 2026-10-23

### Added
- **"+ 添加机器" in the dashboard.** Shows the install line and the exact `kore client …`
  join line (each with a copy button), the network requirements, and every machine that has
  joined: online / offline / joined-but-unreachable, with the reason. Backed by a new
  read-only `GET /api/join` (WB token).

### Changed
- **`kore client` runs in the background** and only returns once the server has accepted
  the machine. Before starting anything it checks that the server is reachable and that the
  token is right (a typo never stops a working client), then waits for the first
  registration and reports whether the server can connect back to this machine's agent.
  `--foreground` keeps the old attached behaviour.
- `kore status` / `kore down` cover both roles on a machine (server and/or client).
- The client agent listens on a **fixed default port, 8199** (falls back to a free port when
  taken), so the firewall rule for "server → client" is predictable.
- Runtime files are per host (`server-<host>.pid`, `client-<host>.log`, …): `~/.kore` is often
  on shared storage, and a pid written on one machine must never be signalled from another.

### Fixed
- **A client could silently fail to join or drop out.** The agent crashed if the very first
  registration failed, kept retrying a rejected token forever, ran only while its terminal
  stayed open, and never learned that the server could not reach it back. Each of these is
  now reported (and a rejected token stops the agent).
- The server probes a client's agent when it registers (`reachable` in the reply), so
  "joined but unreachable" is visible in the CLI and the dashboard.

## [0.3.5] — 2026-10-23

### Changed
- The mobile input-box toggle is a simple, larger line keyboard icon (rounded frame, one
  row of key dots, a space bar) instead of the pencil from 0.3.4.

## [0.3.4] — 2026-10-23

### Changed
- The mobile input-box toggle is a larger icon instead of the ⌨ glyph.
- `kore doctor` adds a non-warning note on tmux 3.0.x: fine for kore, while 3.1+ is nicer
  when one session is attached from several terminals at once.

### Fixed
- Tapping **Ctrl** in the mobile key bar highlighted the input-box toggle instead of Ctrl
  (the Ctrl state lookup matched the first modifier-styled button).

## [0.3.3] — 2026-10-23

### Changed
- **The window follows whoever is using it.** v0.3.2 made an attached terminal always win,
  which left the dashboard stuck at the terminal's size. Now, while the dashboard has focus
  it fits the window to the browser; when it loses focus (you switch to your own
  `tmux attach`, another window or tab) the window is released to tmux and your terminal
  gets its size back; returning to the dashboard fits it again. Emulates tmux 3.1's
  `window-size latest` on every version (release = `set-option -w -u`).
- **Mobile input box appears on demand.** The native compose box (for IME / voice input) is
  hidden by default; tap the terminal or the new ⌨ key in the key bar to show it. It hides
  itself when it loses focus while empty (a half-written draft stays).

### Added
- **tmux upgrade guidance.** `kore doctor` warns when tmux is older than 3.0, says which
  feature degrades, and prints upgrade commands for this machine (apt / dnf / yum / apk /
  pacman / zypper / Homebrew, conda-forge when available, or building from source). `kore`
  prints a one-line note at startup on an old tmux. Old tmux still works — this is guidance,
  not a requirement.

## [0.3.2] — 2026-10-23

### Fixed
- **Your own terminal was clipped after opening a session in the dashboard.** The
  browser resizes the far tmux window to fit its box, which makes tmux pin that window's
  `window-size` to `manual`; the "release" sent on close wrote `window-size latest`, a value
  tmux < 3.1 does not know, so the pin was never undone and `tmux attach` from a real
  terminal showed the browser's geometry. Now:
  - the window is released right after every resize by **unsetting** the window option
    (`set-option -w -u`), which restores the user's own tmux default on every version;
  - while a real terminal is attached, the browser does **not** resize the window at all —
    your terminal decides the size and the dashboard adapts to it.
- Already-pinned sessions can be released by hand with
  `tmux set-option -w -u -t <session> window-size`.

### Changed
- Broader tmux compatibility instead of hard requirements: typing from the dashboard falls
  back to `send-keys -l` where `send-keys -H` (tmux 3.0+) is missing, and on tmux < 2.9
  (no `resize-window`) the dashboard simply shows the window at its own size.
  `kore doctor` reports the tmux version and which feature degrades, as a warning.

## [0.3.1] — 2026-10-23

### Added
- **One-line install:** `curl -fsSL https://raw.githubusercontent.com/Tiiiktak/kore/main/install.sh | sh`.
  Needs only Python ≥ 3.8 and curl/wget (kore is stdlib-only — no pip, no uv). Installs the
  latest release under `~/.local/share/kore`, a `kore` launcher in `~/.local/bin`, and adds
  that dir to PATH when needed. Options: `--version vX.Y.Z`, `--no-modify-path`,
  `--uninstall`.
- `kore upgrade` recognizes an install.sh install and upgrades it by re-running the
  installer; it can find the latest release without git.

### Changed
- **Bare `kore` starts the server** (same as `kore server`) — install, then just run `kore`.
- The server banner prints the install one-liner next to the join command, for machines
  that don't have kore yet.

## [0.3.0] — 2026-10-23

Initial public release. kore manages Claude Code sessions running in tmux across one or
more machines, from a web dashboard or as MCP tools, with an explicit server/client model.

### Architecture
- **Explicit server/client model.** Start the central node with `kore server` — it is also
  a worker, so a single machine needs nothing else. Add machines with
  `kore client --server <ip:port> --token <tok>`. The engine routes **per node** with no
  switch and no configuration: the server's own host runs commands locally with
  `subprocess`, and every client is reached over HTTP through its stdlib agent.
- **Join by pasting a printed command.** `kore server` mints an agent token
  (`~/.kore/agent.token`, 0600) and prints a `kore client …` join line (k3s / tailscale
  style). A client reports in by POSTing its record to the server's register door every
  heartbeat; within the agent TTL its node appears in the roster. There is no shared-file
  registry and no assumption of shared storage.
- **Two token domains.** The WB token (browser ↔ dashboard, also the one-click share-link
  token) and the agent token (`KORE_AGENT_TOKEN`: server ↔ client, the client-join secret
  and the `/exec` fence) are separate. A browser token can never reach a node; an agent
  token can never drive a pane.
- **Stdlib only.** No third-party runtime dependencies.

### CLI
- Commands: `kore server`, `kore client`, `kore down`, `kore status`, `kore upgrade`,
  `kore mcp`, `kore ops`, `kore doctor`. Bare `kore` prints help.
- `kore server --restart` applies new config to a running board. `kore upgrade` updates in
  place (git clone fast-forward, or `uv tool` reinstall); `--version vX.Y.Z` pins a tag,
  `--check` only compares. For a private repo, export `KORE_GITHUB_TOKEN`.

### Dashboard
- **Multi-session tabs.** An OpenCode-style titlebar carries the kore wordmark, a
  horizontal session-tab strip, and a version pill. Opening a session from the roster adds
  a tab; several stay open and you switch between them. A pinned **Home** tab returns to the
  roster; **+** jumps to Home and expands the new-session form. One live terminal is reused
  (the `MAX_STREAMS` budget is unchanged). Per-tab close (×) detaches without killing;
  killing stays the explicit red button on the roster row.
- Live xterm.js terminal into any pane over SSE (keystrokes, resize, scroll), plus a
  low-latency byte stream (tmux control mode). Token-authed; every endpoint but
  `/api/health` requires the WB token, and writes additionally demand a Bearer header and a
  `confirm` that names the node + session.

### Packaging
- hatchling build, MIT license, console-script `kore`. GitHub Actions for CI (multi-version
  `py_compile`, the routing tests, a packaging smoke that installs the wheel and asserts the
  data files ship) and a tag-triggered Release that builds the wheel + sdist.

[0.8.1]: https://github.com/Tiiiktak/kore/releases/tag/v0.8.1
[0.8.0]: https://github.com/Tiiiktak/kore/releases/tag/v0.8.0
[0.7.2]: https://github.com/Tiiiktak/kore/releases/tag/v0.7.2
[0.7.1]: https://github.com/Tiiiktak/kore/releases/tag/v0.7.1
[0.7.0]: https://github.com/Tiiiktak/kore/releases/tag/v0.7.0
[0.6.2]: https://github.com/Tiiiktak/kore/releases/tag/v0.6.2
[0.6.1]: https://github.com/Tiiiktak/kore/releases/tag/v0.6.1
[0.6.0]: https://github.com/Tiiiktak/kore/releases/tag/v0.6.0
[0.5.6]: https://github.com/Tiiiktak/kore/releases/tag/v0.5.6
[0.5.5]: https://github.com/Tiiiktak/kore/releases/tag/v0.5.5
[0.5.4]: https://github.com/Tiiiktak/kore/releases/tag/v0.5.4
[0.5.3]: https://github.com/Tiiiktak/kore/releases/tag/v0.5.3
[0.5.2]: https://github.com/Tiiiktak/kore/releases/tag/v0.5.2
[0.5.1]: https://github.com/Tiiiktak/kore/releases/tag/v0.5.1
[0.5.0]: https://github.com/Tiiiktak/kore/releases/tag/v0.5.0
[0.4.1]: https://github.com/Tiiiktak/kore/releases/tag/v0.4.1
[0.4.0]: https://github.com/Tiiiktak/kore/releases/tag/v0.4.0
[0.3.5]: https://github.com/Tiiiktak/kore/releases/tag/v0.3.5
[0.3.4]: https://github.com/Tiiiktak/kore/releases/tag/v0.3.4
[0.3.3]: https://github.com/Tiiiktak/kore/releases/tag/v0.3.3
[0.3.2]: https://github.com/Tiiiktak/kore/releases/tag/v0.3.2
[0.3.1]: https://github.com/Tiiiktak/kore/releases/tag/v0.3.1
[0.3.0]: https://github.com/Tiiiktak/kore/releases/tag/v0.3.0
