# CLAUDE.md

kore — a small, **stdlib-only** (no third-party runtime deps) tmux-session dashboard +
engine. `CONTRIBUTING.md` has the module layout, the two token domains, the routing
contract, and the release model — read it; this file is the fast path for common tasks.
Keep the runtime stdlib-only.

## Engineering Standards (Mandatory)

1. **Modular Convergence Over Ad-Hoc Branching**:
   - Before adding any feature or bug fix, STOP and ask: *"Does this truly require a new conditional branch or provider special-case, or can a small, focused refactor converge it into a unified domain model, wire contract (`src/kore/contracts/schema.py`), capability flag (`ProviderCapabilities`), or provider adapter/driver (`src/kore/providers/`, `src/kore/chat/runtime/`)?"*
   - Never scatter `if provider == ...` checks across orchestration (`orchestrator.py`, `broker.py`), server routes (`server.py`), or frontend UI components. Drive behavior from declared capabilities and adapters, keeping a single source of truth (`scripts/gen_contracts.py --check` must stay green).
2. **Multi-Agent Runtime E2E Verification Gate**:
   - All architectural and functional changes MUST pass real end-to-end tests across **multiple agent runtimes** (`claude`, `codex`, `agy`, generic `acp`, and `shell`, covering `structured`, `tmux`, and `native-pty` modes) — never validate against a single provider or unit mocks alone.
   - Always run the full verification loop before declaring done: `scripts/gen_contracts.py --check`, unit tests, `tests/e2e/test_architecture_e2e.py` + `tests/e2e/test_board_api.py`, frontend `npm run lint && npm run build`, and `scripts/leakscan --staged`.

## Ship it

`scripts/ship` is the definition of done: gates → deploy (canary, auto-rollback) → publish.
Read `docs/DEVELOPMENT.md` (method) and `docs/LESSONS.md` (every incident, each tied to a test).
Never push anything that has not passed `scripts/leakscan`; hooks enforce it, don't bypass them.

## Commands

Backend (Python, stdlib + pytest):
```bash
python -m pytest -q tests     # all tests: routing, fs sandbox, dashboard/status guards
./kore doctor                 # preflight the environment
./kore server --restart       # (re)start the local board (self node), applying config
```

Frontend — `src/kore/workbench/web` (React + TS + Tailwind + shadcn/ui):
```bash
cd src/kore/workbench/web
npm run dev     # Vite HMR on :8290, proxies /api,/ws,/vendor → board :8198
npm run build   # tsc -b && vite build → ONE self-contained dist/index.html
npm run lint    # oxlint
```
Cutting a frontend change over to the served board is a copy:
`npm run build && cp -f dist/index.html ../index.html`.

## Architecture (full layout in CONTRIBUTING.md)

- `koreops.py` — the write door + resident **read / write / tap child processes**. Writes
  MUST run in the resident write agent: bridge keeps per-session locks in module globals, so
  a second process would stop serializing concurrent sends. File-browser reads/writes run a
  **fixed `python3 -I` script on the node** (`_FS_SCRIPT` / `_FS_WRITE_SCRIPT`); path policy
  (roots = session cwds + `$HOME` + `KORE_FS_ROOTS`; deny `~/.ssh`, key files, `/proc`, `KORE_FS_DENY`…) is enforced there,
  after `realpath`, because only the node knows what a symlink resolves to.
- `kore-bridge.py` — the engine; `sh(node_ip)` routes per node (self = local subprocess,
  else HTTP `/exec` on the client agent). Also an MCP-over-stdio server.
- `workbench/server.py` — dashboard HTTP server: serves one `index.html` + `/vendor/xterm`
  + the `/api/kore/*` read/write/fs endpoints (Bearer required for writes; `?token=` ok for
  reads/SSE).
- `workbench/web/` — the React dashboard; `vite-plugin-singlefile` inlines JS+CSS into one
  `index.html`, so the Python server stays unchanged (deploy = copy one file).

## Gotchas

- **A node command goes out as one `sh -c "<cmd>"` string → a single execve arg, capped at
  MAX_ARG_STRLEN (128 KiB), not the 2 MB total ARG_MAX.** The fixed fs-write script chunks
  uploads to stay under it (`kore.fs.put_chunk_bytes`, 48 KiB raw); never build a bigger
  single argument to `sh()`.
- **Never run kore from, or write hot state to, an NFS/GPFS mount.** One `open()`/`fsync()`
  there can stall for minutes (measured: 253s), and under Python 3.10 a child spawned while
  the parent holds any NFS fd freezes the whole board (`vfork` waits with the GIL held).
  The split: code + `KORE_RUNTIME_DIR` (logs, pid/run, `ccops/` ledgers, `agents.json`,
  hook `agent-state/`; host-local, default `/tmp/kore-<uid>`) vs `KORE_STATE_HOME`
  (`~/.kore`: tokens, labels, config, `sessions.json` — durable, read at start/on change).
  `kore doctor` warns if the install or runtime dir is on a network fs. Run the board from a local-disk
  install (`kore doctor` checks), not from a network-mounted dev checkout; edits in that
  checkout only go live once reinstalled (see docs/DEVELOPMENT.md).
- The hyphenated scripts (`kore-bridge.py`, `kore-agent.py`) are run BY PATH, not imported —
  see CONTRIBUTING.md before renaming.
- `dispatch-allowlist.json` (`kore` section) IS the write policy — editing it is config, not
  code (CI validates it as JSON).
- Frontend is NOT cut over by the build alone: the served board uses `workbench/index.html`;
  update it by copying the fresh `dist/index.html` over.
