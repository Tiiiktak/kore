# <img src="assets/kore-logo.svg" alt="kore" width="28" align="absmiddle" /> Kore CLI Reference

> **ARCHIVED — legacy v0.8.1 Python-era CLI reference.** This page documents the historical Python `kore` CLI (`src/kore/cli.py`, `cli_cmds/`, `kore-bridge.py`, `koreops.py`) plus a v2.1-era snapshot added later. It is kept for historical context and links only; do not treat its command list as the current interface. The shipping CLI is the native Rust `kore` in [`v2/`](../v2/) (`v2/crates/kore-cli`), and its current refusal/exit behavior is specified in [`v2/docs/CLI_PARITY.md`](../v2/docs/CLI_PARITY.md).
>
> For the current CLI, run one of the generated entry points instead of relying on this file:
>
> - `kore --help` (grouped help, 7 command groups) and `kore <COMMAND> --help`
> - `kore help --json` (machine-readable grouped command index)
> - `kore schema json --format md` (generated Markdown contract reference; also `cli`, `api`, `mcp`, `ts`, `skill`)
> - `kore guide <topic>` (offline workflow guides: `browser`, `remote`, `workspace`, `policy`, `verify`, `mcp`, `layout`, `panels`, `transport`)
>
> Wire and method contracts live in [`v2/PROTOCOL_V2.md`](../v2/PROTOCOL_V2.md).

---

The native Rust `kore` v2.1 CLI is a multi-node workspace multiplexer, live polymorphic panel layout controller, and AI agent toolkit speaking the unified v2.1 control & data protocol (`kore.control.v2`) over local `0600` UDS, HTTPS/WSS, SSH, Mosh, and Relay transports.

---

## Unified 4-Level Hierarchy & Polymorphic Panels (v2.1)

Kore exposes the canonical `Host Node → Session (Project) → Tab (Window) → Panel (Block)` model directly in the CLI (`kore tab` aliases `kore window`; `kore panel` aliases `kore block`):

| Command | Synopsis & Polymorphic Panel Options |
|---|---|
| `kore view` | `kore view [SESSION] [--all] [--json]` — Print the `Host Node → Session → Tab → Panel` hierarchy with each panel's `flavor` and `panel_config`. |
| `kore open` | `kore open --flavor <terminal\|file\|browser> [--path DIR] [--url URL] [--floating] [--bounds x,y,w,h] [-s SESSION] [--label L] [--json]` — Open a polymorphic panel as a new Tab or floating layer (zero PTYs for `file`/`browser`). Without `--flavor`/`--path`/`--url`, retains Rex parity `kore open URL\|FILE...`. |
| `kore split` | `kore split [--direction\|--split left\|right\|up\|down\|above\|below] [--flavor <terminal\|file\|browser>] [--path DIR] [--url URL] [--ratio PCT] [-b BLOCK] [-s SESSION] [--json]` — Split any pane horizontally or vertically into a `terminal`, `file`, `browser`, or custom panel. |
| `kore block set-config` | `kore block\|panel set-config [BLOCK] [--path DIR] [--url URL] [--config JSON] [--json ['{...}']] [--merge] [--clear]` — Update a panel's persisted `panel_config` via `session.set_block_config` and sync all connected clients. |
| `kore window\|tab new` | `kore window\|tab new [LABEL] [--flavor <terminal\|file\|browser>] [--path DIR] [--url URL] [-s SESSION]` — Create a new Tab with any panel flavor. |
| `kore block\|panel new` | `kore block\|panel new [FLAVOR] [--path DIR] [--url URL] [-s SESSION] [--label L]` — Create a detached polymorphic panel (defaults to `terminal`). |

```bash
# Open a File panel tab, split right with a Browser panel, split down with a Terminal
kore open --flavor file --path /workspace
kore split --direction right --flavor browser --url http://localhost:3000
kore split --direction down --flavor terminal
kore block set-config <browser_block_id> --url http://localhost:5173
kore view --all
```

---

## Global & Cluster Identity Flags

Global flags may appear before or after the subcommand:

| Flag | Description |
|---|---|
| `-S, --host TARGET` | Target a cluster host label, IP, or external server URL; clears inherited `KORE_BLOCK`/`KORE_SESSION` context |
| `-s, --session TARGET` | Target a session by immutable ID (`session:<hex>`), name, or suffix |
| `-b, --block TARGET` | Target a block (pane); defaults to `$KORE_BLOCK` |
| `-w, --window TARGET` | Target a window (tab) by ID, 1-based index, or label |
| `-C, --client TARGET` | Target a connected browser or CLI client |
| `--json` | Emit machine-readable JSON (compact when piped to non-TTY) |
| `-q, --quiet` | Emit IDs only, one per line |
| `--short`, `--no-short` | Truncate hex IDs (default) or print full immutable IDs |
| `--timeout DUR` | RPC timeout (e.g. `10s`, `500ms`, `2m`; default `15s`) |
| `--color WHEN` | ANSI color mode: `auto` \| `always` \| `never` (honors `NO_COLOR` / `FORCE_COLOR`) |
| `-v, --verbose` | Diagnostic traces on `stderr` (repeatable) |
| `-V, --version` | Print Kore version, protocol version, and API revision |

Cluster identity flags (pass before `server`, `client`, `mcp`, `ops`, or `doctor`):

| Flag | Environment Variable | Purpose |
|---|---|---|
| `--agents-file PATH` | `KORE_AGENTS_FILE` | Client-agent registry path (`node_ip -> url`) |
| `--agent-token TOK` | `KORE_AGENT_TOKEN` | Server ↔ worker shared secret |
| `--prefix PREFIX` | `KORE_BRIDGE_PREFIX` | Legacy tmux session prefix (default: `kore-`) |
| `--node-ip IP` | `KORE_NODE_IP` | Override this node's advertised IP |

---

## Identity-First Target Resolution

When a command operates on a terminal or session without an explicit positional target or `-b`/`-s` flag, Kore resolves the target in strict deterministic order:

1. **Explicit flags / positional target** (`-b`, `-s`, or positional ID/name)
2. **`$KORE_BLOCK`** (injected automatically into every Kore terminal pane)
3. **`$KORE_SESSION`** (injected automatically into every Kore session)
4. **Sole session** (when exactly one live session exists on the target host)

Passing `-S <host>` (a remote host alias, IP, or server URL) automatically clears inherited `$KORE_BLOCK` and `$KORE_SESSION` so local pane identity never leaks into remote host commands.

Multi-target destructive commands (`kore kill`, `kore swap`) perform **atomic pre-resolution**—every target is resolved before any mutation is dispatched.

---

## 5-Tier Exit Codes

Every command returns a stable, scriptable exit code:

| Code | Constant | Meaning |
|---|---|---|
| `0` | `EXIT_OK` | Command succeeded (for `kore wait` / `kore run --wait`, passes through child exit code `% 256`) |
| `1` | `EXIT_ERR` | Runtime error, refused policy action, or cancelled `kore prompt confirm` |
| `2` | `EXIT_USAGE` | Invalid CLI syntax, unknown flag, or malformed JSON/duration argument |
| `3` | `EXIT_NOT_FOUND` | Target session, block, window, host, or local path does not exist |
| `4` | `EXIT_UNREACHABLE` | Server/node unreachable, connection error, or authentication failure (`401`/`403`) |

---

## Command Groups

### 1. Common Commands

| Command | Synopsis & Key Options |
|---|---|
| `new` | `kore new [NAME] [-w LABEL] [--node HOST] [--cwd DIR] [--provider NAME] [--runtime native-pty\|tmux\|structured] [-- CMD...]` — Create a new session/workspace with one terminal block. Tokens after `--` are executed as the command. |
| `ls`, `list` | `kore ls [-A\|--all] [--provider NAME] [--state STATE] [-l\|--long]` — List sessions across the local node or entire cluster. |
| `run` | `kore run [--split DIR] [--ratio PCT] [--wait] [--provider NAME] [--cwd DIR] [-- CMD...]` — Launch a command in a new block. `--wait` blocks until child exit and returns `exit_code % 256`. |
| `split` | `kore split [right\|left\|above\|below] [--ratio PCT] [--focus] [-- CMD...]` — Split a new pane beside the current or targeted block (defaults `right`). |
| `send` | `kore send [TARGET] [TEXT] [--submit] [--raw]` — Send exact literal bytes to a terminal (reads `stdin` when `TEXT` is omitted). Multi-line or >64 B payloads are safely bracketed-paste wrapped unless `--raw`; `--submit` appends Enter (`CR`) atomically. |
| `send-key` | `kore send-key [--action press\|release\|repeat] KEY...` — Send structured key chords (`enter`, `tab`, `esc`, `ctrl+c`, `shift+tab`, `alt+b`, `up`/`down`/`left`/`right`, `[KeyQ]`). |
| `capture` | `kore capture [TARGET] [--lines N] [--format text\|ansi\|vt\|html\|json] [--ansi] [--screen] [--trim] [--unwrap]` — Capture live viewport or scrollback (default 200 lines). |
| `kill` | `kore kill TARGET... [--undoable [SECS]] [--force] [--async]` — Kill one or more sessions. `--undoable [SECS]` (default `60`) holds the live PTY in a grace window restorable via `kore session undo-close restore`. |
| `open` | `kore open TARGET...` — Open URLs (auto-tunneling `localhost` ports) or local files on the connected browser/client (`kore-open` wrapper also installed). |
| `cp` | `kore cp [-r\|--recursive] [--progress] SOURCE... DEST` — Atomic file copy and gzip-tar recursive directory sync between local host and Kore nodes (`HOST:/path` or `:path` with `-S`). Validates tar archives against path traversal and escaping symlinks. |
| `forward`, `fwd` | `kore forward <new\|open\|share\|ssh-agent\|ls\|close>` — Manage SSH-style `-L` local and `-R` remote port forwards, auto-discover listening ports on a block (`kore forward open`), expose local ports to a remote session (`share`), or bind virtual `SSH_AUTH_SOCK` forwarding (`ssh-agent`). |
| `do` | `kore do <ACTION> [KEY=VALUE ...]` — Execute a server action, block method, or live browser client action (see `kore actions`). |
| `adopt` | `kore adopt [NAME... \| --all]` — Bring unmanaged tmux sessions on this machine under Kore management without restarting them. |

#### Examples

```bash
# Split a pane to the right, run tests, and wait for its exit code
kore split right --wait -- pytest -q

# Send a command to a named session and capture clean trimmed output
kore send -s api-server "git status" --submit
kore capture -s api-server --lines 50 --trim

# Copy a directory recursively to a remote GPU worker
kore cp -r ./configs gpu-worker:/workspace/configs

# Auto-discover a dev server port in the current pane and forward it locally
kore forward open --url-only
```

---

### 2. Layout Commands

Layout commands mutate the authoritative server-side binary split tree (`POST /api/kore/layout/op`) and broadcast `layout_sync` to every connected workbench (working headless as well):

| Command | Synopsis |
|---|---|
| `focus` | `kore focus <left\|right\|up\|down\|next\|prev\|INDEX\|BLOCK> [--wrap] [--pane]` — Move focus by direction, 1-based workspace index (`--pane` for 1-based pane index), or explicit block ID. |
| `zoom` | `kore zoom [BLOCK] [--on\|--off]` — Toggle or set zoom on a pane. |
| `move` | `kore move [BLOCK] <right\|left\|above\|below> ANCHOR [--ratio PCT]` — Reposition a live pane beside an anchor without restarting its process. |
| `swap` | `kore swap BLOCK_A BLOCK_B` — Atomically swap two panes in place. |
| `resize` | `kore resize [BLOCK] [left\|right\|up\|down] [STEP] [--ratio PCT] [--delta N] [--balance] [--cols C] [--rows R]` — Adjust split ratios, equalize splits (`--balance`), or resize a terminal PTY directly. |

---

### 3. Resource Commands

| Command | Subcommands |
|---|---|
| `session` | `new`, `ls`/`list`, `inspect [TARGET]`, `rename [SESSION] LABEL`, `move [SESSION] --before\|--after\|--index`, `kill`, `undo-close [ls\|restore ID]` |
| `window` | `new`, `ls`/`list`, `inspect`, `focus`, `move`, `rename`, `close` |
| `block` | `new`, `ls`/`list`, `inspect`, `focus`, `types`, `send`, `send-key`, `capture`, `zoom`, `move`, `swap`, `stream`, `call`, `rename`, `close` |
| `client` | `ls`/`list`, `inspect` (connected browser/CLI clients), **or** `kore client --server <host:port> --token <tok> [--reverse] [--foreground]` to join this machine as a worker node |

---

### 4. Automation & Introspection

| Command | Synopsis & Behavior |
|---|---|
| `events` | `kore events [-f\|--follow] [--after-seq N] [--types T1,T2] [--all] [--node IP] [--name SESS] [--limit N] [--max-events N]` — Streams unbuffered NDJSON events over `/ws/control` with transparent HTTP polling fallback. Intentionally server-wide unless `-s` or `--name` is passed. |
| `wait` | `kore wait [TARGET] [--for DUR] [--state exited\|idle\|done\|blocked] [--interval SEC]` — Event-driven wait over WS + fallback poll. Returns child exit code on `exited`. |
| `api` | `kore api <list\|describe [FILTER]\|call METHOD PATH [JSON\|@file\|-]>` — Self-describing REST client backed by `/api/help` (with offline schema fallback). Supports inline JSON, `@path/to/file.json`, and `-` (`stdin`). |
| `actions` | `kore actions [-C CLIENT]` — Lists available server actions, connected browser client actions, and block methods with argument schemas. |
| `prompt` | `kore prompt <input\|pick\|confirm> --title TITLE [--message TEXT] [--default VAL] [--option VALUE:LABEL] [--timeout DUR]` — Displays a cross-client Human-in-the-Loop modal on the browser workbench and returns the user's response (exit `1` if cancelled/declined). |

---

### 5. Cluster, Host & Server Management

| Command | Synopsis & Behavior |
|---|---|
| `whoami` | `kore whoami [--json]` — Verifies live terminal identity (`session_id`, `block_id`, `session_key`), backend/provider, server version/API revision, and online cluster node count. |
| `status` | `kore status [--cluster\|--all] [--gpu]` — Without flags, prints local server/client status and dashboard link. With `--cluster` and/or `--gpu`, renders a unified multi-node fleet dashboard combining node reachability, versions, CPU/RAM/disk metrics, NVIDIA GPU utilization/VRAM, active sessions, and tunnels. |
| `daemon` | `kore daemon [status\|reload\|restart\|stop] [--kill-sessions] [--timeout SEC]` — Manages the host-local `PtyDaemon`. `status` reports PID, `flock` state, `kore-pty-shim` mode/binary, and `libghostty-vt` availability. `reload` hot-reloads `PtyDaemon` in place while keeping every shim and child process alive (`0` dropped sessions). `stop` detaches and preserves shims by default unless `--kill-sessions` is passed. |
| `hosts` | `kore hosts <list\|add\|edit\|remove\|check\|pause\|resume>` — Manage cluster and remote host definitions. |
| `node` | `kore node <add\|join\|pause\|resume\|upgrade\|restart>` — Manage worker nodes, print join commands, or trigger remote agent restart/upgrade. |
| `server` | `kore server [start\|status\|stop\|restart\|logs\|install\|uninstall] [-r\|--restart]` — Manage the local workbench server, follow logs (`logs -f`), or generate/install systemd/launchd service units. |
| `config` | `kore config <get\|set\|check [PATH]\|reload>` — Read, mutate, reload, or validate JSONC configuration, fail-closed `DevicePolicy`, and resume trust rules. |
| `keymap` | `kore keymap [--category CAT] [--platform auto\|mac\|linux\|win]` — Offline-safe table of default and user-overridden workbench keybindings and key modes. |
| `down` | `kore down` — Stop the local Kore server and/or worker client agent. |
| `doctor` | `kore doctor` — Environment preflight checking Python version, local-disk vs. NFS/GPFS paths, `tmux` version, `kore-pty-shim` compiler, skills, and `xterm-kore` terminfo. |
| `upgrade` | `kore upgrade [--version vX.Y.Z] [--check]` — Upgrade Kore in place across `install.sh`, `git` clone, and `uv tool` installs. |
| `mcp` | `kore mcp` — Run the MCP-over-stdio server (`kore-bridge.py`; `stdout` is strictly protocol JSON). |
| `ops` | `kore ops ...` — Direct engine/write-door CLI (`koreops.py`). |

---

### 6. Agent Enablement & Tools

#### Dynamic v2 Skills & Zero-Noise Auto-Hooks (`kore skill` / `kore hook`)

```bash
kore skill status [--agent ID] [--project]
kore skill install [--agent ID|all] [--project] [--dry-run] [--force] [--session-naming=false]
kore skill uninstall [--agent ID|all] [--project] [--dry-run]
kore skill show [--session-naming=false]
```

Kore installs a lightweight **v2 skill stub** (containing an ownership marker so `uninstall` removes only Kore-managed files) that points agents to `kore __internal skill` for always-fresh instructions, alongside `SessionStart` and activity hooks (`kore __internal session-start` / `kore __internal hook`) that run under `python3 -I` with zero NFS/GPFS writes on the hot path.

| Agent ID | Harness | Skill Install Path (User Scope) | Hook Support |
|---|---|---|---|
| `claude` | Claude Code | `~/.claude/skills/kore/SKILL.md` | `SessionStart` + activity (`settings.json` / project `.claude/settings.local.json`) |
| `codex` | Codex | `~/.agents/skills/kore/SKILL.md` | `SessionStart` + activity (`~/.codex/hooks.json`, user scope) |
| `ducx` | DUCX | `~/.agents/skills/kore/SKILL.md` + `~/.ducx/skills/kore/SKILL.md` | `SessionStart` + activity (`~/.ducx/hooks.json`, user scope) |
| `agy` | Antigravity (AGY) | `~/.gemini/config/skills/kore/SKILL.md` | `SessionStart` + activity (`~/.gemini/antigravity-cli/hooks.json`) |
| `gemini` | Gemini CLI | `~/.gemini/skills/kore/SKILL.md` | `SessionStart` + activity (`settings.json` / project `.gemini/settings.json`) |
| `opencode` | OpenCode | `~/.agents/skills/kore/SKILL.md` | Skill only (no command hooks) |
| `cursor` | Cursor | `~/.cursor/skills/kore/SKILL.md` | `SessionStart` + activity (`hooks.json` / project `.cursor/hooks.json`) |
| `pi` | Pi | `~/.agents/skills/kore/SKILL.md` | Skill only (no command hooks) |

#### Terminfo & Shell Completions

```bash
# Compile xterm-kore terminfo and install OpenSSH downgrade guard
kore terminfo status
kore terminfo setup [--entry-only] [--system] [--dry-run]
kore terminfo host install <ssh-host>

# Generate shell completions
kore completion bash   # or zsh | fish
```

---

## Key Environment Variables

| Variable | Default | Purpose |
|---|---|---|
| `KORE_STATE_HOME` | `~/.kore` | Durable state: tokens, `config.json`, `labels.json`, `sessions.json` |
| `KORE_RUNTIME_DIR` | `/tmp/kore-<uid>` | Host-local hot state: PTY sockets, `VtStore`, logs, SQLite, `agents.json`, `agent-state/` |
| `KORE_AGENT_TOKEN` | *(minted)* | Server ↔ worker shared secret (also used for `--reverse` `/ws/agent`) |
| `KORE_AGENT_REVERSE` | `0` | Set to `1` to default worker agents to outbound `--reverse` WS mode |
| `KORE_AGENT_TLS_CA` / `_CERT` / `_KEY` | *(empty)* | Optional TLS/mTLS certificates for server ↔ worker transport |
| `KORE_PTY_SHIM` | `1` | Set to `0` to disable detached `kore-pty-shim` and use direct kernel PTYs |
| `WB_HOST` / `WB_PORT` | `0.0.0.0` / `8198` | Workbench HTTP/WS server bind host and port |
| `WB_TOKEN_FILE` | `~/.kore/wb.token` | Workbench browser/CLI auth token file (`0600`) |
| `KORE_FS_ROOTS` | *(empty)* | Colon-separated extra absolute directories allowed in FileBrowser / `kore cp` |
| `KORE_FS_DENY` | *(empty)* | Colon-separated extra absolute directories denied everywhere (fail-closed if relative) |
