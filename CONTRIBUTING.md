# Contributing to kore

Thanks for contributing to **kore**. Kore is intentionally lightweight and **zero-dependency at runtime** (`dependencies = []`, Python ≥ 3.9 stdlib only, plus an optional pure-C99 PTY shim with a Python fallback). Please keep the runtime dependency-free.

## Repository Layout

```text
kore/
├── install.sh                      POSIX sh one-line installer (CI lints with sh/dash)
├── kore                            Clone-and-run CLI launcher (stdlib only)
├── pyproject.toml                  Hatchling build config (`kore` + `kore-open` scripts)
├── scripts/
│   ├── gen_contracts.py            Generates TypeScript contracts from schema.py
│   ├── leakscan                    Secret/private-info gate (pre-commit, pre-push, CI)
│   ├── deploy                      Canary + atomic symlink switch + auto-rollback
│   └── ship                        End-to-end gated test -> deploy -> publish pipeline
├── docs/
│   ├── ARCHITECTURE.md             System, Immortal PTY, WS v3, federation & security spec
│   ├── CLI.md                      Full 6-group CLI reference
│   ├── DEVELOPMENT.md              Dev, test, leakscan, deploy & release workflow
│   └── LESSONS.md                  Production incidents enforced by tests/test_lessons.py
├── tests/                          Unit, contract, security, CLI & E2E suites
└── src/kore/
    ├── cli.py, cli_runtime.py      Unified multiplexer CLI & identity-first resolver
    ├── cli_cmds/                   6 command groups (common, layout, resources, automation, cluster, internal)
    ├── backends/                   BackendRouter, PtyDaemon, tmux, shim_client, shim/kore_pty_shim.c
    ├── protocols/                  VtEngine, VtStore, binary_wire, entity_ids, OSC parsers
    ├── providers/                  ProviderDriver registry & SessionBinder
    ├── chat/                       ChatEvent v1 parsers, transcript binding & structured runtimes
    ├── orchestration/              EventBroker & Orchestrator
    ├── multihost/                  ReverseAgentHub/Client, AgentHttpPool, DevicePolicy, tunnels
    ├── contracts/schema.py         Single source of truth for wire contracts & keybindings
    ├── agent_integration.py        Dynamic v2 skills & SessionStart/activity hooks (8 agents)
    ├── koreops.py                  Audited write door + resident read/write/tap children
    ├── kore-bridge.py              Per-node routing engine + MCP-over-stdio server
    ├── kore-agent.py               Worker node agent (direct HTTP/HTTPS & --reverse WS)
    ├── node_runtime.py             Unified local/remote node runtime facade
    ├── dispatch-allowlist.json     Web/CLI write policy config (no restart required)
    └── workbench/                  server.py, ws_outbox.py, layout_ops.py, shares.py, index.html, web/
```

> **Note on run-by-path scripts:** `kore-bridge.py` and `kore-agent.py` are executed by file path (`runpy.run_path` / subprocess), not imported as regular Python modules. Do not rename them without updating path defaults across `cli.py`, `koreops.py`, `workbench/server.py`, and `workbench/state.py`.

## Development & Verification Loop

### Backend & Contracts

```bash
./kore doctor                                                   # preflight environment
python3 scripts/gen_contracts.py --check                        # verify TS contracts match schema.py
python3 -m pytest -q tests --ignore=tests/e2e                   # fast unit, CLI, PTY & contract tests
python3 -m pytest -q tests/e2e --ignore=tests/e2e/test_browser.py  # isolated server + multi-runtime E2E
```

### Frontend (`src/kore/workbench/web`)

```bash
cd src/kore/workbench/web
npm ci
npm run lint                                                    # oxlint
npm run build                                                   # tsc -b && vite build -> dist/index.html
command cp -f dist/index.html ../index.html                     # update single-file bundle served by server.py
```

### Packaging & Leakscan

```bash
python3 scripts/leakscan --staged                               # check staged changes
python3 scripts/leakscan --tree HEAD --no-local                 # generic public-release scan
uv build                                                        # build wheel + sdist
uvx --from ./dist/*.whl kore doctor                             # verify all packaged data files ship
```

## Core Invariants

1. **Modular convergence over ad-hoc branching**: Converge provider differences into `src/kore/contracts/schema.py`, `ProviderCapabilities`, and `src/kore/providers/` rather than scattering `if provider == ...` checks across routes or UI components.
2. **Local/remote transport symmetry**: Every node operation routes per node—locally on the server host, or over pooled HTTP/HTTPS / outbound `/ws/agent` reverse WebSocket on worker nodes—returning the same contracts and binary tap streams.
3. **Two distinct token domains**:
   - `WB_TOKEN_FILE` (browser/CLI ↔ workbench server; also authenticates API requests)
   - `KORE_AGENT_TOKEN` (server ↔ worker agent `/exec` and `/ws/agent`)
   Never conflate them: a workbench token can never register a worker or invoke `/exec`, and an agent token can never drive a workbench endpoint.
4. **Host-local hot state**: Keep high-frequency state (`KORE_RUNTIME_DIR`, `VtStore`, PTY sockets, SQLite, logs, hook `agent-state/`) off shared NFS/GPFS mounts.
5. **Fail-closed security boundaries**: Path sandboxes (`KORE_FS_ROOTS`/`KORE_FS_DENY`), `DevicePolicy` (`/etc/kore/device-policy.json[c]`), and write allowlists must always fail closed on invalid configuration.

## Pull Requests & Branch Hygiene

- CI validates `py_compile`, unit tests, isolated E2E + fault-injection tests, `scripts/leakscan --tree HEAD --no-local`, POSIX shell lint on `install.sh` and `service.sh`, JSON validation of `dispatch-allowlist.json`, wheel packaging smoke, and headless Chromium E2E tests.
- Keep commits clean and free of private IPs, credentials, internal hostnames, or local home paths. Use `10.0.0.x` placeholders in docs and tests.
- Public releases live on `main` and are tagged `vX.Y.Z` matching `src/kore/__init__.py` (`__version__`). Pushing a tag triggers `.github/workflows/release.yml`, which builds and attaches the wheel and sdist to the GitHub Release.
