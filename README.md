<p align="center">
  <img src="docs/assets/kore-banner.svg" alt="Kore v2 — Native Rust Multi-Node Terminal Multiplexer" width="960" />
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-v2.1.0-6366F1?style=flat-square" alt="Version v2.1.0" />
  <img src="https://img.shields.io/badge/rust-1.78%2B%20%7C%20static%20musl-F97316?style=flat-square" alt="Rust Static musl" />
  <img src="https://img.shields.io/badge/clients-macOS%20%7C%20iOS%20%7C%20Web%20%7C%20CLI-10B981?style=flat-square" alt="macOS iOS Web CLI" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-64748B?style=flat-square" alt="MIT License" /></a>
</p>

<p align="center">
  <strong>The native Rust multi-node workspace multiplexer for AI agents and engineers.</strong><br />
  Unified <code>Host Node → Session → Tab → Polymorphic Panel (terminal / file / browser)</code> architecture across Rust daemon, CLI, Web Onyx, and native macOS/iPad/iOS apps with immortal C99 PTYs, zero-PTY virtual panels, and bilingual <code>zh-Hans</code>/<code>en</code> craft.
</p>

---

## Verified Benchmarks

Measured on multi-host Linux deployments running the static `musl` release binary (`kore` v2):

| Metric | Kore v2 Result | Notes |
|---|---|---|
| **Local TTFF (Time to First Frame)** | **`0.44 ms`** | Direct `0600` UDS + native Rust VT engine |
| **Cross-Host Viewport Snapshot** | **`338 B`** | `KORESNP1` zlib-compressed binary frame with trailing blank-row trim |
| **Daemon Memory Footprint (RSS)** | **`6.8 – 9.1 MB`** | Idle-to-active multi-pane Rust `kore-daemon` |
| **Deployment Footprint** | **`13 MB`** | Single static `x86_64-unknown-linux-musl` binary (Daemon + Relay + CLI + embedded Web UI) |
| **Hot-Restart Data Durability** | **`0 bytes lost`** | Live immortal C99 PTY shims survive daemon upgrades and restarts intact |

---

## Architecture

Kore v2 converges the control plane, terminal emulation, binary WebSocket transport, and CLI into a single Rust workspace while isolating PTY ownership in minimal C99 shims:

```mermaid
flowchart LR
    Clients["Web / CLI / Future Apple"]
    Relay["kore-relay (Stateless Edge Relay)"]
    Daemon["kore-daemon (4-Tier Outbox + UDS + LayoutTree + Tunnels + Notify)"]
    Shim["C99 Immortal PTY Shim (0600 UDS + Ring Buffer)"]
    Child["Interactive Shells & AI Coding Agents"]

    Clients <-->|"Unified WS v2 (/ws) & REST (/api/v2/*)"| Relay
    Clients <-->|"Direct TCP or Local 0600 UDS"| Daemon
    Relay <-->|"Outbound Persistent WS"| Daemon
    Daemon <-->|"Zero-Loss Reattach"| Shim
    Shim <--> Child
```

- **Unified 4-Level Polymorphic Object Model (`Host Node → Session → Tab → Panel`)**: Every Tab (Window) holds an authoritative tiled `SplitTree` plus floating layers whose Panels (Blocks) can be `terminal` (PTY-backed), `file` (zero-PTY remote file browser/editor), `browser` (zero-PTY embedded preview), or custom `kore.panel.*` panels—all sharing split, float/dock, zoom, undo-close, focus history, and live `session.set_block_config` sync across macOS, iOS, Web, and CLI.
- **4-Tier Priority Outbox (`ws/outbox.rs`)**: Strictly drains `Tier 0` (keystroke ACKs, `pong`, errors) → `Tier 1` (active focused pane) → `Tier 2` (background panes, control events, view updates) → `Tier 3` (lazy scrollback chunks) so noisy background builds never stall interactive typing.
- **Immortal C99 PTY Shims**: Each terminal block runs behind a crash-isolated C99 shim with host-local `VtStore` checkpoints. Restarting `kore-daemon` preserves every live shell, agent, and virtual panel (`file`/`browser`) with zero dropped bytes.
- **Zero-Token Local UDS & Zero-Keychain macOS Auth**: Local CLI and macOS apps discover `<runtime_dir>/daemon.sock` (`0600` OS peer-UID auth) and sync remote tokens via `0600` files in `~/.config/kore/hosts.json` without macOS Keychain prompts.

See **[v2/PROTOCOL_V2.md](v2/PROTOCOL_V2.md)** for the full binary WebSocket (`!BBHQ` + `KORESNP1`) and `/api/v2/*` REST contract.

---

## Visual Showcase

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/assets/workbench-desktop.png" alt="Kore Split-Pane Desktop Workbench" width="100%" />
      <br />
      <sub><strong>Split-Pane Workbench</strong> — Native-PTY terminals, project/host sidebar, and live agent status</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/assets/workbench-overview.png" alt="Kore Multi-Node Fleet Overview" width="100%" />
      <br />
      <sub><strong>Fleet Overview</strong> — Real-time multi-host health, CPU/GPU telemetry, and session roster</sub>
    </td>
  </tr>
  <tr>
    <td align="center" colspan="2">
      <img src="docs/assets/workbench-mobile.png" alt="Kore Mobile Terminal" width="320" />
      <br />
      <sub><strong>Mobile Terminal</strong> — Touch arrow joystick, quick-key dock, and responsive pane switching</sub>
    </td>
  </tr>
</table>

---

## Quick Start

### 1. Build or Install the Single Binary

```bash
# Build static release binary from source
cd v2 && cargo build --release --bin kore

# Install to ~/.local/bin/kore (or pass --system for /usr/local/bin/kore),
# install agent skills/hooks, and hot-restart kore daemon with zero PTY loss
./v2/scripts/install-v2.sh --binary v2/target/release/kore
```

### 2. Start a Local Daemon

```bash
kore daemon --bind 0.0.0.0:8198
```

`kore daemon` prints its generated Bearer token (persisted at `<runtime_dir>/token` with `0600` permissions), opens `<runtime_dir>/daemon.sock`, and serves both `/api/v2/*` and the embedded Web Workbench.

### 3. Local Zero-Token CLI (Auto-UDS)

On the daemon host, `kore` auto-discovers `<runtime_dir>/daemon.sock` with no `-S` or `-T` flags required:

```bash
kore new --name build --cwd /workspace
kore split --dir right --name logs
kore send build "cargo test" --enter
kore focus left
kore layout
```

### 4. Multi-Host Federation (`--join`)

Join worker hosts directly into a primary daemon so every CLI and Web operation routes transparently by `--node <HOST_IP>`:

```bash
# On each worker host
kore daemon --bind 0.0.0.0:8198 \
  --join http://<HOST_IP>:8198 \
  --token <KORE_TOKEN> \
  --label gpu-worker-1
```

### 5. Outbound NAT Traversal (`kore relay`)

When a host sits behind a firewall or NAT with no inbound ports, run the stateless edge relay on a reachable node and connect daemons outbound:

```bash
# On the edge relay server
kore relay --bind 0.0.0.0:8199 --token <RELAY_TOKEN>

# On any NAT-ed worker host
kore daemon --bind 127.0.0.1:8198 \
  --relay ws://<RELAY_HOST>:8199 \
  --relay-token <RELAY_TOKEN>
```

### 6. Production systemd Supervision

Ready-to-use systemd unit templates are provided in `v2/scripts/`:

- **[v2/scripts/kore-daemon.service](v2/scripts/kore-daemon.service)** — uses `KillMode=process`, `Restart=always`, `LimitNOFILE=65536`, `RuntimeDirectory=kore`, and `EnvironmentFile=-/etc/kore/daemon.env` so `systemctl restart kore-daemon` never kills live immortal C99 PTY shims.
- **[v2/scripts/kore-relay.service](v2/scripts/kore-relay.service)** — hardened stateless edge relay unit loading `EnvironmentFile=-/etc/kore/relay.env`.

---

## REX-Class CLI Command Reference

Global flags: `-S, --server <alias|url|unix://...>`, `-T, --token <KORE_TOKEN>` (env `KORE_TOKEN`), `--json`.

| Category | Command | Description |
|---|---|---|
| **Terminals** | `kore new [--name N] [--cwd DIR] [--node IP] [--ephemeral] [-- CMD...]` | Create a persistent (or ephemeral) native-PTY block |
| | `kore ls [--node IP]` (`list`) | List terminal blocks, sizes, agent status, and CWD |
| | `kore run [--wait] [--name N] [--cwd DIR] [--node IP] -- CMD...` | Spawn a command block (`--wait` streams output and propagates exit code) |
| | `kore attach <target> [--node IP] [--relay-host HOST_ID]` | Interactive raw TTY attach over unified WS v2 (`Ctrl-]` to detach) |
| | `kore send <target> [text] [--enter\|--submit] [--raw] [--node IP]` | Send text or stdin payload to a block |
| | `kore send-key <target> <keys...> [--node IP]` | Send named keys (`Enter`, `Esc`, `Tab`, `Up`/`Down`, `C-c`, `M-x`) |
| | `kore capture <target> [--lines 200] [--ansi] [--screen] [--node IP]` | Capture rendered screen or scrollback buffer |
| | `kore wake <target> [--node IP]` / `kore kill <target> [--node IP]` | Wake a dormant checkpointed block or terminate a block |
| **Polymorphic Panels** | `kore open --flavor <terminal\|file\|browser> [--path DIR] [--url URL] [--floating]` | Open a polymorphic panel Tab or floating layer (zero PTYs for `file`/`browser`) |
| | `kore split [--direction left\|right\|up\|down] [--flavor <terminal\|file\|browser>] [--path DIR] [--url URL]` | Split any pane horizontally or vertically with any panel flavor |
| | `kore block\|panel set-config [BLOCK] [--path DIR] [--url URL] [--config JSON] [--merge]` | Update a panel's persisted `panel_config` via `session.set_block_config` |
| | `kore view [SESSION] [--all] [--json]` | Inspect the `Host Node → Session → Tab → Panel` hierarchy with flavors & config |
| **Layout Tree** | `kore layout [--json]` | Print the authoritative server-side split tree |
| | `kore split [--dir right\|down\|left\|up] [--ratio 0.5] [--target B] [--new-block B] [--cwd DIR] [--name N] [--node IP]` | Split a pane in the authoritative tree (auto-spawns a block unless `--new-block` is given) |
| | `kore focus <target>` | Focus a `block_id` or directional/cycle target (`left\|right\|up\|down\|next\|prev`) |
| | `kore zoom [block]` | Toggle zoom on a block (defaults to focused block) |
| | `kore move <block> <target> [--dir right\|down\|left\|up]` | Move a block next to another block in the split tree |
| | `kore swap <block_a> <block_b>` | Swap two blocks in-place inside the split tree |
| | `kore resize [block] [--dir right\|down\|left\|up] [--delta 0.05] [--ratio 0.5]` | Resize a split border by relative delta or explicit ratio |
| **Files & Tunnels** | `kore cp :remote/path local/path [--node IP]` | Download or upload (`local :remote`) files via chunked `/api/v2/fs/*` |
| | `kore forward [list \| add <port> <host:port> \| rm <id>] [--node IP]` (`fwd`) | Manage live TCP port forwards on the target host |
| | `kore open <url>` | Broadcast an `open_url` action to connected Web clients |
| **Automation** | `kore events` | Stream live WS v2 `events_sub` NDJSON events until `Ctrl-C` |
| | `kore wait <target> [--timeout SECS] [--node IP]` | Block until a terminal exits and return its child exit code |
| | `kore api <METHOD> <PATH> [--data JSON]` | Invoke any `/api/v2/*` endpoint directly |
| **Fleet & Agents** | `kore hosts [list \| add <alias> <url> \| rm <alias> \| default <alias>]` | Manage `~/.config/kore/hosts.json` and inspect connected cluster/relay hosts |
| | `kore whoami` | Show resolved server, transport source, `KORE_BLOCK`, and host info |
| | `kore skill [show \| status \| install]` | Print, inspect, or install agent `SKILL.md` and `SessionStart` hooks |
| **Servers** | `kore daemon [options]` / `kore relay [--bind ADDR]` | Run the native Rust daemon or stateless edge relay |

---

## Agent Auto-Hooks & Skill Integration

Every shell spawned by Kore v2 receives `KORE_BLOCK`, `KORE_HOST`, and `KORE_SERVER` automatically. Running a single command configures **Claude Code**, **Codex**, and **Gemini CLI**:

```bash
kore skill install   # atomically writes SKILL.md & merges SessionStart hooks
kore skill status    # inspect skill & hook state across Claude, Codex, and Gemini
```

- **Non-destructive hook merge**: `kore skill install` merges `kore skill hook-env` into `hooks.SessionStart` (`~/.claude/settings.json`, `~/.codex/hooks.json`, `~/.gemini/settings.json`) while preserving all existing user hooks and refusing to overwrite malformed JSON or dangling symlinks.
- **Zero-noise context**: When an agent starts inside a Kore pane (`KORE_BLOCK` set), `kore skill hook-env` injects a concise 4-line terminal identity & CLI cheat sheet (`ls`, `new`, `run --wait`, `send`, `capture`, `split/focus/zoom/move/swap/resize/layout`, `cp`, `forward`, `wait`). Outside Kore, it exits silently with zero output.

---

## Roadmap

- **Phase 1 (Current — v2.0.0-alpha.1)**: Native Rust `kore-daemon`, `kore-relay`, `kore-cli`, C99 immortal PTY shims, 4-Tier WS v2 outbox, `KORESNP1` viewports, authoritative `LayoutTree`, real TCP tunnels, outbound relay, and lean native-PTY Web Workbench.
- **Phase 2 (Next — Native Apple Clients)**: Native **iOS and macOS SwiftUI + GhosttyKit** apps connecting directly to the same unified `/ws` binary protocol (`KORESNP1`, `TERM_SCROLLBACK_REQ`, 4-Tier Outbox, and live `layout_tree` sync) with hardware-accelerated Metal rendering and Continuity across desktop and mobile.

---

## License

<img src="docs/assets/kore-logo.svg" alt="kore logo" width="20" align="absmiddle" /> **Kore** is released under the MIT License — see [LICENSE](LICENSE).
