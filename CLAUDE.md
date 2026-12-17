# CLAUDE.md

**kore** is a zero-dependency (Python ≥ 3.9 stdlib only, plus an optional C99 PTY shim) multi-node terminal multiplexer and live single-file React workbench. Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [CONTRIBUTING.md](CONTRIBUTING.md) for the full design and contribution model; this file is the fast path for agents working in this repository.

**Keep the Python runtime strictly stdlib-only (`dependencies = []`).**

## Engineering Standards (Mandatory)

1. **Modular Convergence Over Ad-Hoc Branching**:
   - Before adding any feature or bug fix, ask: *"Does this truly require a new conditional branch or provider special-case, or can a small, focused refactor converge it into a unified domain model, wire contract (`src/kore/contracts/schema.py`), capability flag (`ProviderCapabilities`), or provider adapter/driver (`src/kore/providers/`, `src/kore/chat/runtime/`)?"*
   - Never scatter `if provider == ...` checks across orchestration (`orchestration/orchestrator.py`, `orchestration/broker.py`), server routes (`workbench/server.py`), or frontend UI components. Drive behavior from declared capabilities and adapters, keeping `python3 scripts/gen_contracts.py --check` green.
2. **Multi-Agent Runtime E2E Verification Gate**:
   - All architectural and functional changes MUST pass real end-to-end tests across **multiple agent runtimes** (`claude`, `codex`, `agy`, generic `acp`, and `shell`, covering `native-pty`, `tmux`, and `structured` modes)—never validate against a single provider or unit mocks alone.
   - Always run the full verification loop before declaring done:
     - `python3 scripts/gen_contracts.py --check`
     - `python3 -m pytest -q tests --ignore=tests/e2e`
     - `python3 -m pytest -q tests/e2e --ignore=tests/e2e/test_browser.py`
     - Frontend: `cd src/kore/workbench/web && npm run lint && npm run build`
     - `python3 scripts/leakscan --staged` (and `--tree HEAD --no-local` before release)
3. **Isolated tmux Hygiene**:
   - Any test or script that starts or stops an isolated `tmux` server MUST clear `TMUX` and `TMUX_PANE` and pass a dedicated `TMUX_TMPDIR` plus explicit `-L`/`-S` socket. Never run `tmux kill-server` with an inherited `TMUX`.

## Ship Workflow

`scripts/ship` is the definition of done: gates → canary deploy + auto-rollback → publish.
See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for the full gate table and [docs/LESSONS.md](docs/LESSONS.md) for test-backed production lessons. Never bypass `scripts/leakscan` hooks.

## Common Commands

```bash
# Backend (Python stdlib + pytest)
python3 scripts/gen_contracts.py --check
python3 -m pytest -q tests --ignore=tests/e2e
python3 -m pytest -q tests/e2e/test_architecture_e2e.py tests/e2e/test_board_api.py
./kore doctor
./kore daemon status
./kore server --restart

# Frontend (src/kore/workbench/web — React 19 + TS + Tailwind + xterm.js)
cd src/kore/workbench/web
npm run dev     # Vite HMR on :8290, proxies /api,/ws,/vendor -> board :8198
npm run lint    # oxlint
npm run build   # tsc -b && vite build -> single-file dist/index.html
command cp -f dist/index.html ../index.html   # cut over to served bundle
```

## Module Map (v0.8.1)

- `src/kore/cli.py`, `cli_runtime.py`, `cli_cmds/` — 6-group multiplexer CLI (`common`, `layout`, `resources`, `automation`, `cluster`, `internal`), identity-first `TargetResolver`, 5-tier exit codes, `kore daemon`, `kore keymap`.
- `src/kore/backends/shim/kore_pty_shim.c` & `backends/shim_client.py` — Layer-1 C99 crash-isolated PTY shim (0600 UDS + bounded byte ring + pure-Python fallback).
- `src/kore/backends/native_pty.py`, `router.py`, `tmux.py` — Layer-2 `PtyDaemon` (`flock` single-instance, hot reload, dormant/wake, `--undoable` grace holds) and `BackendRouter`.
- `src/kore/protocols/` — `vt_engine.py` (`StdlibVtEngine` + optional `libghostty-vt`), `vt_store.py` (CRC32 `GHOSTSNP` host-local checkpoints), `binary_wire.py` (WS v3 12-byte `!BBHQ` binary codec & APC nonce), `entity_ids.py`, `osc7.py`, `osc7501.py`, `osc7577.py`.
- `src/kore/providers/` — `base.py`, `drivers.py` (unified `ProviderDriver.build_resume_argv`), `session_binder.py` (`SessionBinder` + `ExclusiveClaimTable`).
- `src/kore/agent_integration.py` — Dynamic v2 skill stubs + `SessionStart`/activity hooks for 8 coding agents (`claude`, `codex`, `ducx`, `agy`, `gemini`, `opencode`, `cursor`, `pi`).
- `src/kore/multihost/` — `reverse_ws.py` (`ReverseAgentClient`/`ReverseAgentHub` over `/ws/agent`, `AgentHttpPool`, TLS/mTLS, DNS-rebinding guard), `device_policy.py` (fail-closed `/etc/kore/device-policy.json[c]`), `port_tunnel.py`, `kore_open.py`, `ssh_bootstrap.py`.
- `src/kore/contracts/schema.py` — Single source of truth for `PROTOCOL_VERSION=3`, `API_REVISION=43`, wire types, capabilities, and default keybindings (generated to `web/src/lib/contracts.generated.ts`).
- `src/kore/koreops.py`, `kore-bridge.py`, `kore-agent.py`, `node_runtime.py` — Audited write door + resident read/write/tap children, per-node routing/MCP server, worker agent, and unified node runtime.
- `src/kore/workbench/` — `server.py` (HTTP + WS v3 `/ws/control` & `/ws/data`), `ws_outbox.py` (non-blocking 4-tier priority outbox), `layout_ops.py` (authoritative server-side split tree), `shares.py`, `index.html`, `web/`.

## Critical Gotchas

- **Hot local state vs. network mounts (NFS/GPFS)**: Never run Kore from, or write hot state (`KORE_RUNTIME_DIR`, `VtStore`, SQLite, PTY sockets, hook `agent-state/`) to, NFS/GPFS. One stalled `open()`/`fsync()` blocks `vfork` with the GIL held. Durable state (`~/.kore/sessions.json`) is served from memory and refreshed off-thread with a stale-holder timeout.
- **Execve arg limit (`MAX_ARG_STRLEN` = 128 KiB)**: Remote node commands execute as one `sh -c "<cmd>"` argument. Keep chunked uploads under `kore.fs.put_chunk_bytes` (48 KiB raw) and never construct oversized single `sh()` arguments.
- **Run-by-path scripts**: `kore-bridge.py` and `kore-agent.py` are executed by file path via `runpy.run_path` / subprocess, not imported as Python modules.
- **Two token domains**: Never conflate `WB_TOKEN_FILE` (browser/CLI ↔ workbench) with `KORE_AGENT_TOKEN` (server ↔ worker `/exec` and `/ws/agent`).
- **Frontend cutover**: `npm run build` outputs `web/dist/index.html`; copy it to `src/kore/workbench/index.html` (`command cp -f dist/index.html ../index.html`) so the served bundle and `scripts/ship` G1 gate stay in sync.
- **`docs/LESSONS.md` contract**: `tests/test_lessons.py` verifies every entry in `docs/LESSONS.md` resolves to a real test function; keep its format intact when adding incidents.
