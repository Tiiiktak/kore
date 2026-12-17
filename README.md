<p align="center">
  <img src="docs/assets/kore-banner.svg" alt="kore — Immortal Multi-Node Terminal Multiplexer & Live Agent Workbench" width="960" />
</p>

<p align="center">
  <a href="https://github.com/Tiiiktak/kore/releases/tag/v0.8.1"><img src="https://img.shields.io/badge/version-v0.8.1-6366F1?style=flat-square" alt="Version v0.8.1" /></a>
  <a href="https://www.python.org/"><img src="https://img.shields.io/badge/python-%E2%89%A5%203.9-06B6D4?style=flat-square" alt="Python 3.9+" /></a>
  <a href="pyproject.toml"><img src="https://img.shields.io/badge/runtime%20deps-0%20(stdlib%20only)-10B981?style=flat-square" alt="Zero Dependencies" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-64748B?style=flat-square" alt="MIT License" /></a>
  <a href="https://github.com/Tiiiktak/kore/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Tiiiktak/kore/ci.yml?branch=main&style=flat-square&label=CI" alt="CI" /></a>
</p>

<p align="center">
  <strong>kore</strong> is a zero-dependency multi-node terminal multiplexer and live browser workbench built for developers and AI coding agents. It keeps interactive shells and agent sessions alive across daemon reloads, server restarts, and network drops across one or many Linux/macOS hosts.
</p>

---

## Highlights

- **Immortal Native-PTY with C99 Shim** — Each terminal session runs behind an ultra-minimal, crash-isolated `kore-pty-shim` process (<50 KiB C99 binary, with a transparent pure-Python stdlib fallback) paired with `PtyDaemon` and CRC32-verified host-local `VtStore` checkpoints. Live sessions survive daemon hot-reloads (`kore daemon reload`), OOMs, and server upgrades with zero byte loss; after a full host reboot, sessions resurface as non-destructive dormant snapshots ready to resume on Enter.
- **Multi-Node Multiplexer CLI** — One unified `kore` CLI controls local and remote hosts across 6 command groups: session & pane lifecycle (`new`, `ls`, `run`, `split`, `send`, `send-key`, `capture`, `kill --undoable`), live browser layout RPC (`focus`, `zoom`, `move`, `swap`, `resize`), recursive file copy (`cp -r`), SSH-style port & `SSH_AUTH_SOCK` forwarding (`forward`), NDJSON event streaming (`events`, `wait`), and cluster/GPU fleet telemetry (`status --cluster --gpu`).
- **Live Browser Workbench & Mobile Terminal** — A single-file React + xterm.js workbench served directly by Python's stdlib HTTP/WebSocket v3 server. Features saved per-workspace binary split layouts, unified Chat and Terminal views with live transcript binding, an IDE-grade file browser, a reverse-proxy web preview pane, and a touch-first mobile terminal with an analog arrow joystick and quick-key dock.
- **Zero-Noise AI Agent Auto-Hooks & Dynamic Skills** — First-class `kore skill install` and `SessionStart` / activity hooks across 8 coding-agent harnesses (**Claude Code**, **Codex**, **DUCX**, **Antigravity**, **Gemini CLI**, **OpenCode**, **Cursor**, and **Pi**). Agents automatically receive live terminal identity (`KORE_SESSION`, `KORE_BLOCK`, `KORE_SERVER_URL`), real-time working/blocked/done status badges, and dynamic skill instructions with zero prompt noise.
- **Zero-Dependency Python Stdlib + Single-File UI** — Zero third-party Python runtime dependencies (`dependencies = []`) and a self-contained single-file `index.html` frontend bundle. Installs in seconds with `curl | sh` or `uv tool install`, and joins worker nodes over direct HTTP or NAT-friendly outbound reverse WebSocket (`--reverse`) with zero inbound ports required.
- **Defense-in-Depth Security** — Strict separation between the browser token domain (`WB_TOKEN_FILE`) and the node-agent secret (`KORE_AGENT_TOKEN`), fail-closed `/etc/kore/device-policy.json` enforcement, DNS-rebinding `Host` header guards, audited write allowlist (`dispatch-allowlist.json`), symlink-safe `realpath` file sandboxing, and expiring per-session share links.

---

## Visual Showcase

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/assets/workbench-desktop.png" alt="Kore Split-Pane Desktop Workbench" width="100%" />
      <br />
      <sub><strong>Split-Pane Workbench</strong> — Multi-pane terminals, project-grouped sidebar, and live agent status</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/assets/workbench-overview.png" alt="Kore Multi-Node Fleet Overview" width="100%" />
      <br />
      <sub><strong>Fleet Overview</strong> — Multi-node health, session states, and host metrics in one view</sub>
    </td>
  </tr>
  <tr>
    <td align="center" colspan="2">
      <img src="docs/assets/workbench-mobile.png" alt="Kore Mobile Terminal with Touch Joystick and Quick-Key Dock" width="320" />
      <br />
      <sub><strong>Mobile Terminal</strong> — Touch arrow joystick, quick-key dock, and responsive workspace switcher</sub>
    </td>
  </tr>
</table>

---

## Architecture

Kore separates durable terminal ownership, stateful VT emulation, and live UI/CLI multiplexing into clean, crash-isolated layers:

```mermaid
flowchart LR
    subgraph Clients["Clients"]
        Web["Browser Workbench / Mobile UI"]
        CLI["kore CLI / MCP / AI Agents"]
    end

    subgraph ControlPlane["Workbench Server (Python stdlib)"]
        HTTP["REST API & Auth Fence"]
        WS["WS v3 (/ws/control & /ws/data) + 4-Tier WsOutbox"]
        Layout["LayoutOps & Client Action RPC"]
        Ops["koreops Write Door & Allowlist"]
        RevHub["ReverseAgentHub (/ws/agent)"]
    end

    subgraph Nodes["Local & Remote Worker Nodes"]
        Agent["kore-agent (Direct HTTP or Outbound Reverse WS)"]
        Daemon["PtyDaemon + VtEngine + SessionBinder"]
        Shim["C99 kore-pty-shim (0600 UDS + Byte Ring)"]
        VtStore["Host-Local VtStore (GHOSTSNP Checkpoints)"]
        Child["Shell / AI Agent + SessionStart Auto-Hooks"]
    end

    Web <--> HTTP
    Web <--> WS
    CLI <--> HTTP
    CLI <--> WS
    HTTP --> Layout
    HTTP --> Ops
    WS --> Layout
    Ops --> Agent
    Ops --> Daemon
    RevHub <--> Agent
    Agent <--> Daemon
    Daemon <--> Shim
    Daemon --> VtStore
    Shim <--> Child
    Child -. "kore CLI & OSC/Hooks" .-> HTTP
```

- **Local and remote symmetry:** The central server node is also a worker. Every operation routes uniformly per node—locally via `PtyDaemon` (or `tmux`) on the server host, and over persistent HTTP keep-alive or outbound `/ws/agent` reverse WebSockets on remote worker nodes.
- **Hot vs. durable storage:** High-frequency state (sockets, `VtStore` checkpoints, logs, agent state, ledgers) stays strictly on host-local disk (`KORE_RUNTIME_DIR`, default `/tmp/kore-<uid>`), keeping shared NFS/GPFS home directories completely off the hot path.

Read the complete protocol and subsystem specification in **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

---

## Quick Start

### 1. Install and launch on a single machine

Requires **Python ≥ 3.9** and `curl` or `wget` (optional: `gcc`/`cc` to auto-compile the C99 `kore-pty-shim`, and `tmux` if you also manage legacy tmux sessions).

```bash
curl -fsSL https://raw.githubusercontent.com/Tiiiktak/kore/main/install.sh | sh
kore
```

`kore` (equivalent to `kore server`) mints local secrets under `~/.kore/`, starts the workbench server in the background, installs agent hooks, and prints a one-click tokenized URL plus the join command for additional nodes.

Alternative install methods:

```bash
# Via uv tool
uv tool install git+https://github.com/Tiiiktak/kore@v0.8.1

# From a local clone (no install required)
git clone https://github.com/Tiiiktak/kore && cd kore
./kore doctor
./kore
```

### 2. Join additional worker machines

Run the join command printed by `kore` (or copied from the workbench **Add Machine** dialog) on any worker host:

```bash
# Direct mode (mutual TCP reachability on :8198 and :8199)
kore client --server <server-ip>:8198 --token <agent-token>

# NAT / firewall mode (outbound persistent WebSocket, zero inbound ports on worker)
kore client --server <server-ip>:8198 --token <agent-token> --reverse
```

Check fleet health and GPUs at any time:

```bash
kore status --cluster --gpu
```

---

## CLI & Agent Multiplexer

Inside any Kore terminal, `kore` resolves the active pane automatically via identity-first precedence (`KORE_BLOCK` > `KORE_SESSION` > sole session), while `-S <host>` targets any remote node cleanly.

| Group | Essential Commands | Purpose |
|---|---|---|
| **Common** | `new`, `ls`, `run`, `split`, `send`, `send-key`, `capture`, `kill`, `open`, `cp`, `forward`, `do`, `adopt` | Create/drive terminals, split panes, copy files (`-r`), forward ports, execute UI actions |
| **Layout** | `focus`, `zoom`, `move`, `swap`, `resize` | Mutate live browser split trees and PTY dimensions from any terminal |
| **Resources** | `session`, `window`, `block`, `client` | Full CRUD inspection, renaming, reordering, and `--undoable` close restoration |
| **Automation** | `events`, `wait`, `api`, `actions`, `prompt` | Stream unbuffered NDJSON events, block on exit/state, call self-describing REST APIs, show HITL modals |
| **Cluster & Server** | `whoami`, `status`, `daemon`, `hosts`, `node`, `server`, `config`, `keymap`, `down`, `doctor`, `upgrade`, `mcp`, `ops` | Inspect identity, fleet/GPU status, hot-reload `PtyDaemon`, manage nodes and config |
| **Agent Enablement** | `skill`, `hook`, `terminfo`, `completion`, `version` | Install dynamic skills/hooks, compile `xterm-kore` terminfo, generate shell completions |

### Enable AI Agent Skills & Hooks

Install the dynamic v2 skill stub and `SessionStart` / activity hooks across detected agents with one command:

```bash
kore skill install                   # auto-detect and configure installed agents
kore skill status                    # inspect skill & hook state per agent
kore skill install --agent claude --agent codex --agent agy
```

Supported harnesses: **Claude Code** (`claude`), **Codex** (`codex`), **DUCX** (`ducx`), **Antigravity** (`agy`), **Gemini CLI** (`gemini`), **OpenCode** (`opencode`), **Cursor** (`cursor`), and **Pi** (`pi`).

See **[docs/CLI.md](docs/CLI.md)** for the full flag reference, exit codes, key-chord syntax, and examples.

---

## Documentation Index

| Document | Contents |
|---|---|
| **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)** | 3-layer Immortal Native-PTY, multi-node federation & reverse WS, WS v3 & `WsOutbox`, live layout RPC, security model |
| **[docs/CLI.md](docs/CLI.md)** | Complete 6-group CLI reference, target resolution, 5-tier exit codes, `daemon`, `keymap`, `cp`, `forward`, `skill` & hooks |
| **[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md)** | Local dev loop, contract generation, multi-agent E2E gates, `leakscan`, canary deploy, and release workflow |
| **[docs/LESSONS.md](docs/LESSONS.md)** | Production incidents paired with enforced regression tests |
| **[CHANGELOG.md](CHANGELOG.md)** | Release history and `v0.8.1` highlights |
| **[CONTRIBUTING.md](CONTRIBUTING.md)** | Code layout, engineering standards, routing/token invariants, and PR checklist |
| **[LICENSE](LICENSE)** | MIT License (plus bundled xterm.js MIT notices) |

---

## License

<img src="docs/assets/kore-logo.svg" alt="kore logo" width="20" align="absmiddle" /> **kore** is released under the MIT License — see [LICENSE](LICENSE). Bundles xterm.js under its own MIT license.
