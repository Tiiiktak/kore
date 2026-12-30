# Kore v2 CLI Parity Specification (Rex 1.0.1) & Contract Reference

This document is the authoritative **Rex 1.0.1 parity specification** for **Kore v2** (`kore`), a re-implementation of the **Rex** (`rex`) terminal multiplexer and agent workbench, plus the human-readable pointer to the generated contract reference. Agents drive the entire user surface through this CLI; therefore every command, subcommand, flag, default, targeting rule, output format, `--json` schema, and exit code is specified to match Rex verbatim except where explicitly marked **[Kore-only]** (multi-node federation across hosts, mosh transport, bearer tokens/relay) or explicitly overridden by the Kore 0.8.5 contract below.

**Current reference (Kore 0.8.5, generated from source):**
- Source of truth: `v2/crates/kore-proto/src/registry.rs` (CLI commands/groups, API operation metadata, `CONTRACT_SCHEMA_VERSION = 1`) and `v2/crates/kore-cli/src/main.rs` (clap tree).
- `kore --help` / `kore <COMMAND> --help` — grouped help (7 groups) from the same registry.
- `kore help --json [COMMAND]` — machine-readable grouped command index (`schema_version`, `groups[].commands[]` with `name`, `summary`, `aliases`, `examples`).
- `kore schema json --format md` — generated Markdown reference; `cli`, `api`, `mcp`, `ts`, `skill` formats are also available. `kore schema check [--json]` exits `0` when registry/clap/MCP agree and `1` on drift.
- `kore guide <topic>` — offline workflow handbooks for `browser`, `remote`, `workspace`, `policy`, `verify`, `mcp`, `layout`, `panels`, `transport`.
- `v2/PROTOCOL_V2.md` — wire/protocol contract; `docs/CLI.md` — archived v0.8.1 Python-era reference (not current).

The current 0.8.5 contract is specified in [§0](#0-kore-085-contract-spine). The per-command sections that follow (§1–§3) are the Rex 1.0.1 parity specification and measurement record, kept verbatim except where updated below.

**Ground truth sources referenced:**
- Rex CLI `--help` corpus: `research/rex-cli-help/*.txt` (`_index.txt`, 114 unique command help pages; crawler enum artifacts under `hosts check ...` and `skill status ...` excluded)
- Rex Server Control API descriptions: `research/rex-api/*.txt` (`rex api describe` output)
- Rex Agent Guide: `specs/rex-mac-src/rex-agent-guide.md`
- Current Kore CLI implementation: `kore-cli-spec/v2/crates/kore-cli/src/{main.rs,commands.rs,layout_cmds.rs,net_cmds.rs,hosts.rs,exit.rs,skill.rs,hooks.rs,client.rs,ws.rs}`
- Rex 1.0.1 probe: 86 commands (`a_commands.json`), 24 error and edge cases (`b_exit_codes.json`), raw event frames (`c_events.json`) and limit checks (`d_limits.json`), run on an isolated Rex 1.0.1 server (linux_amd64, API revision 31) with its own state directory and socket. A second batch on the same kind of isolated instance covers timeouts (`e1_timeouts.json`), disconnects and HTTP authentication (`e2_disconnect_and_auth.json`), `forward` (`e3_forward.json`), `cp` (`e4_cp.json`), `open` and `do` (`e5_open_and_do.json`), `block`/`window`/`session` edge cases (`e6_block_window_session.json`), `server`, `config`, `hosts`, `terminfo` and `skill` (`e7_server_config_hosts_tools.json`), and environment, `--color`, ID-suffix case and control characters (`e8_env_color_suffix_ctrl.json`), with the exit codes collected in `e_summary.json`. The probe captured stdout, so stdout was presumably not a terminal (`do -e` printed one-line JSON, which Rex documents for redirected output).

Where Rex `--help` and `rex-api` are silent on an implementation detail, this specification states **"unspecified in help"** and proposes the Rex-consistent behavior.

Facts taken from the probe are cited as **"(measured: rex 1.0.1 probe, `<file>:<entry>`)"**. In quoted probe output, IDs, PIDs, timestamps, paths and host names are replaced with placeholders (`<uuid>`, `<short-id>`, `<pid>`, `<state-dir>`, `<host>`). Anything neither documented nor measured is marked **"(unverified: derive from live rex)"** or **"(unverified: derive from live rex --json output)"**; treat those items as open. Facts marked "verified live" were checked against rex 1.0.1 using only `--help`, `help`, `version` and `api describe`.

---

## 0. Kore 0.8.x Contract Spine

This section records the CLI contract introduced in 0.8.5 and extended through 0.8.8. It is additive to the Rex 1.0.1 parity rules below; where the two conflict, this section and the generated schema describe current Kore behavior.

### 0.1 Grouped Help (7 groups)

Root help is grouped from `kore_proto::registry::CliGroup` (`group_order()`). The machine-readable index (`kore help --json`) and `kore schema json` emit the same grouping.

| Group label | Top-level commands |
| --- | --- |
| Workbench | `session`, `window` (alias `tab`), `block` (aliases `panel`, `pane`), `client`, `new`, `ls` (alias `list`), `view`, `kill`, `open`, `events`, `wait` |
| Layout | `split`, `focus`, `zoom`, `move`, `swap`, `resize`, `layout` |
| Terminal I/O | `run`, `attach`, `send`, `send-key`, `capture`, `wake`, `shell` |
| Files & Transfers | `cp`, `forward` (alias `fwd`) |
| Automation & Agents | `actions`, `do`, `workspace`, `mcp`, `skill`, `hooks`, `acp` |
| Server & Mesh | `daemon`, `relay`, `api`, `pair`, `server`, `login-server`, `hosts`, `whoami` |
| Config & Diagnostics | `config`, `keymap`, `completion`, `terminfo`, `version`, `help`, `guide`, `schema` |

Canonical aliases are `tab` → `window` and `panel`/`pane` → `block`; `list` → `ls` and `fwd` → `forward` remain accepted. Aliases are listed in `kore help --json` and `kore schema json --format cli`.

`kore help [--json] [TOPIC...]`:
- `kore help` (or `kore help <path>`) prints help for the root or named command path.
- `kore help --json` prints `{"schema_version":1,"groups":[{"group","label","commands":[{"name","summary","aliases","examples"}]}]}`. With a top-level `COMMAND` topic the document keeps only that command's group and that command.
- An unknown topic is a usage error: exit `2` (Rex prints root help and exits `0`; this difference is intentional).
- `KORE_AGENT=1` selects compact, grouped help; `KORE_AGENT=0` or `--help` selects the full help.

### 0.2 `kore guide` and `kore schema`

| Command | Behavior |
| --- | --- |
| `kore guide [TOPIC] [--json]` | Omit topic to list topics. Topics: `browser`, `remote`, `workspace`, `policy`, `verify`, `mcp`, `layout`, `panels`, `transport`. `--json` emits `{"topics":[{"name","summary"}]}` when no topic is given, or `{"topic","summary","markdown"}` for a topic; an unknown topic is a usage error (exit `2`). Guides are offline Markdown — no server required. |
| `kore schema json [--format cli\|api\|mcp\|ts\|md\|skill] [--out PATH]` | Emit the deterministic contract schema. Default format is `cli`. `api` includes `control_revision` (`KORE_API_REVISION = 1`) and `rex_api_revision` (`API_REVISION = 31`). `--out` writes the file instead of stdout. |
| `kore schema check [--json]` | Verify the registry, clap command tree, and MCP tool schemas agree. Clean: exit `0` (`contract check ok: N CLI commands, M API methods, K MCP tools`). Drift: lists problems, exit `1`. `--json` emits `{ok, schema_version, cli_commands, api_methods, mcp_tools}` or `{ok:false, errors}`. |

### 0.3 Version and revision split

`kore version [--json]` reports the contract version and two separate revision numbers:

| Field (JSON) | Value | Meaning |
| --- | --- | --- |
| `kore_version`, `contract_version` | `APP_VERSION` | CLI/contract package version |
| `contract_schema_version` | `1` | `CONTRACT_SCHEMA_VERSION` of `kore schema` / `kore help --json` documents |
| `control_api_revision` | `1` | `KORE_API_REVISION` — the control API revision negotiated by the `hello`/`welcome` handshake |
| `min_control_api_revision` | `1` | `KORE_API_MIN_REVISION` |
| `rex_api_revision` | `31` | `API_REVISION` — the Rex 1.0.1 parity/API surface number |
| `api_revision` | `31` | **Legacy alias** of `rex_api_revision`, retained for one release (pre-0.8.5 output) |
| `protocol` | `2` | `PROTOCOL_VERSION` |
| `platform`, `commit`, `built_at`, `dirty`, `vt_engine` | build metadata | Unchanged |

Human `kore version` keeps the 0.8.4-compatible lines (`kore <version>`, `commit:`, `built:`, `api: revision 31 (supports 0 to 31)`) for one release; the JSON output is canonical. `-V/--version` remains disabled to match Rex (`unknown flag: --version`, exit `2`).

### 0.4 Unified exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success. |
| `1` | Server/domain/runtime error: `bad_request`, `conflict`, `not_supported`, `revision_too_low`, `refused`, `internal`, `timeout`, `too_large`, `client_unavailable`, **server-returned `not_found` and `session_not_found`**, `wait --for` expiry, policy/verification-script failures, local failures, MCP tool failure. |
| `2` | CLI usage error: unknown flag/subcommand, malformed JSON/duration, invalid argument value, control character in a target, unknown `help`/`guide` topic. |
| `3` | Target not found or ambiguous during CLI-side target resolution; `method_not_found` (e.g. `api call` of an unknown method). |
| `4` | Server unreachable, connect-time timeout, authentication/authorization failure (`401`/`403`), unknown `-S` host, connection lost mid-stream (`unauthorized`, `host_unreachable`). |
| `5` | Closed-loop verification failed (`--verify`, `kore block verify`, `kore workspace apply --verify`); JSON error code `verify_failed`. |
| `130` | Interrupted streaming command (`kore events`, `Ctrl-C`); JSON error code `interrupted`. |
| child status | `kore run --wait`, `kore split --wait`, and `kore wait` pass through the child exit code modulo `256` (negative/unknown → `1`). |

`KORE_LEGACY_EXIT_CODES=1` (also `true`/`yes`, case-insensitive `TRUE`) restores the pre-0.8.5 mapping for one release: a **server-returned** `not_found` / `session_not_found` exits `3` instead of `1`. CLI target-resolution failures and `ambiguous`/`method_not_found` stay at `3` either way.

### 0.5 JSON error envelope

In `--json`/`KORE_OUTPUT=json` mode, CLI errors are written to stderr as one JSON object:

```json
{"ok":false,"command":"kore block verify","schema_version":1,
 "error":{"code":"verify_failed","message":"...","exit_code":5,"retryable":false}}
```

`code` is derived from the exit code (`usage`, `not_found`, `unreachable`, `verify_failed`, `interrupted`, otherwise `runtime`); `retryable` is true for `1`/`4`. `command` (invoked command path) and `schema_version` (`CONTRACT_SCHEMA_VERSION = 1`) are additive 0.8.5 fields — they are CLI-envelope-only and do not change wire error objects `{code,message,status}`.

### 0.6 Panel config canonical flags

`kore block|panel set-config [BLOCK]` accepts `--path DIR`, `--url URL`, `--config-json JSON` (inline JSON, `@file`, or `-` for stdin), `--config JSON` (alias `--panel-config`), `--merge`, `--clear`, and `--json` (display mode). The legacy `--json='{...}'` payload is accepted as a deprecated alias for `--config-json`; passing both is a usage error.

### 0.7 Semantic terminal CLI surfaces (Kore 0.8.8)

0.8.8 adds OSC 133 shell integration and event-driven semantic waits. These surfaces are additive; §0.1 gains `shell` in Terminal I/O, and the existing `block` and `wait` flags remain valid.

| Command | Flags / arguments | Behavior |
| --- | --- | --- |
| `kore shell init [SHELL] [--json]` | optional positional `SHELL`: `sh`, `bash`, `zsh`, `fish` (`posix` and `dash` normalize to `sh`; names are trimmed, case-insensitive); `--json` | Print the guarded OSC 133 + OSC 7 integration snippet for one shell. Omit `SHELL` to list supported shells and usage. `--json` emits `{"shells":["sh","bash","zsh","fish"]}` (list) or `{"shell":"<canonical>","script":"<snippet>"}` (one shell). No server required; unknown shells are a usage error (exit `2`). |
| `kore block commands [BLOCK] [-s SESSION] [-w WINDOW] [--json]` | optional `BLOCK` (defaults to caller/focused block), `-s/--session`, `-w/--window`, `--json` | List OSC 133 command records from the block's `command_history` block method. Human output is a table `INDEX COMMAND EXIT DURATION` with control characters in the command line escaped. `--json` (or `KORE_OUTPUT=json`) emits `{"ok":true,"block_id":"...","commands":[...],"untrusted":true,"trust":"untrusted_terminal_output"}`; each record carries `index`, `command`, `cwd`, `started_at_ms`, `ended_at_ms`, `duration_ms`, `exit_code`, `running`, `start_seq`, `end_seq`, `source`, `untrusted`, and `trust`. Empty history prints `no commands recorded`. |
| `kore wait ... --until-command` | `--until-command` with the existing `target`, `-s/--session`, `-w/--window`, `--for` (alias `--wait-timeout`), `--json`, `--poll` flags | Wait for an OSC 133 command completion through the server-side `block.wait` control method (`until: "command_finished"`). `--json` emits `{"block_id":"...","event":"command_finished","command":"...","exit_code":N,"waited_ms":N,"untrusted":true,"trust":"untrusted_terminal_output"}`; human output prints the sanitized command line and `exit code: <N>` (or `unknown`). Timeout exits `1`; a server without `block.wait` fails with `server does not support block.wait; upgrade the server`. |
| `kore wait ... --until-prompt` | existing `--until-prompt` with `--for`, `--json` | Uses `block.wait` (`until: "prompt"`) when OSC 133 prompt state is present and keeps the existing `{"matched":"prompt","confidence":...,"block_id":"...","elapsed_ms":N}` JSON shape where `confidence` is `"osc133"` or `"heuristic"`. Shells without OSC 133, and servers without `block.wait`, keep the existing polling fallback (OSC 133 check, then foreground-idle heuristic with `confidence` `"heuristic"`). |

The underlying control method is `block.wait`: request fields `session_id`, `block_id`, `until` (`prompt`, `command_finished`, or `exit`), and optional `timeout_ms`; expiry returns the `timeout` error (`504`, message `wait timed out after <timeout_ms>ms`). It is an `Async`-class, non-batched, Kore-only method requiring session attachment over `/ws`; see `v2/PROTOCOL_V2.md` §"Semantic Terminal v2 (Kore 0.8.8)". Raw calls remain available through `kore api call block.wait`, and the shell snippets and integration verification steps are in `v2/docs/SHELL_INTEGRATION.md`.

---

## 1. Global Conventions, Environment, Targeting, Output, and Exit Codes

### 1.1 Global Options

Every Rex command inherits the following global options (verbatim from `research/rex-cli-help/rex.txt`):

| Flag | Value Type | Default | Semantics |
| --- | --- | --- | --- |
| `-S, --server SERVER` | `string` | *(unset)* | Help text: "connect to SERVER, a host's label or a server address (a value with a port is always an address)". The agent guide adds: pass the host's **full** label (`dev` does not select `devbox`), place `-S` before the command, and Rex ignores `$REX_BLOCK` with `-S`. `unix://PATH` is accepted (measured: rex 1.0.1 probe, `b_exit_codes.json:unreachable_ls`), and so is `http://127.0.0.1:PORT` for a server started with `--extra-listen http://...` and `--allow-anonymous` (measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:http_anon_ls`). Other address schemes (`https://`, `tailnet://`, `ssh://`): (unverified: derive from live rex). |
| `-C, --client CLIENT` | `string` | *(unset)* | Help text: "act on client CLIENT, given as a label or ID". Client queries also accept an ID suffix (`target.resolve`). The agent guide places `-C CLIENT` before the command. |
| `--autostart` | `bool` | `true` | "start a missing local server (default true)". |
| `--timeout DURATION` | `duration` | `10s` | "limit each connection and nonstreaming request to DURATION". Per `rex_events.txt`, `rex_wait.txt` and `rex_hosts_check.txt` it does not limit event streaming; for `hosts check` it is each host's answer budget. It does not bound `wait`: `rex --timeout 1s wait BLOCK` ran for about 5 s until the block ended and exited `0` (measured: rex 1.0.1 probe, `b_exit_codes.json:timeout_global_1s_on_wait`). It does bound connecting: with the server stuck, `rex --timeout 1s ls` and `rex --timeout 1s session inspect SESSION` each gave up after about 1.05 s with `Error: connecting to Rex server unix://<state-dir>/server.sock timed out after 1s; increase --timeout: context deadline exceeded`, nothing on stdout, and exit `4` (measured: rex 1.0.1 probe, `e1_timeouts.json:global_timeout_1s_ls`, `global_timeout_1s_session_inspect`). Expiry of a request after the connection is up was not isolated (unverified: derive from live rex). |
| `--color WHEN` | `enum` (`auto`, `always`, `never`) | `auto` | "set color WHEN to auto, always, or never". With `--color always` the `Error:` prefix on stderr is bold red (`\x1b[1;31mError:\x1b[0m`); with `--color never` it is plain. Human tables are not colored: `rex --color always ls` printed the same bytes as `--color never` (measured: rex 1.0.1 probe, `e8_env_color_suffix_ctrl.json:color_always_err`, `color_never_err`, `color_always_ls`, `color_never_ls`). How `auto` decides (TTY, `NO_COLOR`) is (unverified: derive from live rex). |
| `-v, --verbose` | `count` (repeatable) | `0` | "increase diagnostic verbosity (repeatable)". Documented effects: `server run`/`server start` log at `debug` when `-v` is given without `--log-level`; `open -v` shows which app was used and why; `forward new` prints nothing while it works unless `-v` is given. |
| `-h, --help` | `bool` | — | Help for the command (verified live: `rex help` exits `0`). |

Rex has **no** `--version` flag and **no** global `--json`. Verified live against rex 1.0.1: `rex --version` fails with `Error: unknown flag: --version` and exits `2` (measured: rex 1.0.1 probe, `b_exit_codes.json:flag_double_dash_version`). Version is the `rex version` subcommand; `--json` is defined per command.

**Kore-only options** (**[Kore-only]**):

| Flag | Value Type | Default | Exists in kore-cli | Semantics |
| --- | --- | --- | --- | --- |
| `-T, --token TOKEN` | `string` | env `KORE_TOKEN`, else the host entry's token | yes (`main.rs`, `global = true`) | **[Kore-only]** Bearer token for HTTP(S)/WS connections (optional over the local `0600` UDS). |
| `--node IP` | `string` | host entry `node_ip` | yes, per subcommand only (not global) | **[Kore-only]** Peer node IP in multi-node federation. Proposal: promote to a global flag. |
| `--transport MODE` | `enum` (`auto`, `ws`, `mosh`, `ssh`) | `auto` | **no** (proposal) | **[Kore-only]** Transport override for remote interactive links. |
| `--mosh-port RANGE` | `string` | *(unset)* | **no** (proposal) | **[Kore-only]** UDP port or `START:END` range for `--transport=mosh`. |

**Current Kore CLI status for global options (`main.rs`):**
- Has: `-S, --server`, `-C, --client`, `-T, --token` (**[Kore-only]**), `--autostart`, `--timeout`, `--color`, `-v, --verbose` (all `global = true`, grouped under `Global options:`).
- Matches Rex: `-V, --version` is disabled (`disable_version_flag = true`, rejecting `--version` with exit `2` and `Error: unknown flag: --version`), and there is no global `--json` flag (`--json` is defined per subcommand).
- `wait` uses `--for DURATION` (keeping `--wait-timeout` only as a hidden/legacy alias) so global `--timeout` never collides with wait duration.

---

### 1.2 Environment Variables (`REX_*` → `KORE_*` Mapping)

Kore v2 uses `KORE_*` as primary variables. Proposal (not implemented; kore-cli reads no `REX_*` variable): read `REX_*` as a lower-priority fallback only when the corresponding `KORE_*` variable is unset.

Kore status: kore-cli currently reads only `KORE_BLOCK`, `KORE_SERVER`, `KORE_RUNTIME_DIR`, `KORE_HOST`, `KORE_TOKEN` and the daemon variables (`KORE_HOST_ID`, `KORE_LABEL`, `KORE_RELAY_URL`, `KORE_RELAY_TOKEN`, `KORE_JOIN_URL`). `KORE_SESSION`, `KORE_CLIENT`, `KORE_CONFIG`, `KORE_TERM` and `KORE_BROWSER` are **missing**.

| Rex Variable | Kore Variable | Set By | Semantics |
| --- | --- | --- | --- |
| `REX_BLOCK` | `KORE_BLOCK` | Server (inside terminal PTY) | Full ID of the terminal pane (agent guide: "Rex sets `REX_BLOCK` when it opens a terminal"). Your session is the one that holds `$REX_BLOCK`. Ignored with `-S`. If the session context says Rex can't tell which pane you're in, don't rely on it. |
| `REX_SESSION` | `KORE_SESSION` | Server (inside terminal PTY) | Sent as `context.session_id`. Per `target.resolve.txt`, it is used only when `block_id` is left out or no longer names an open block. In the probe's `REX_SESSION` cases, with two sessions on the server, `rex window ls` without `-s` listed one session's windows instead of failing as ambiguous, and `rex ls` and `rex new` behaved as usual (measured: rex 1.0.1 probe, `e8_env_color_suffix_ctrl.json:rex_session_ls`, `rex_session_window_ls`, `rex_session_new`; the file records the entry names but not the environment, so the value used is not recorded). Who sets it and its exact value: (unverified: derive from live rex). |
| `REX_CLIENT` | `KORE_CLIENT` | User / environment | Default client when `-C/--client` is omitted (`rex_actions.txt`, `rex_client_inspect.txt`, `rex_do.txt`, `rex_open.txt`). |
| `REX_SERVER` | `KORE_SERVER` | Server (inside terminal PTY) or user | Default server when `-S` is omitted. In a Rex terminal it names the server the terminal belongs to (`rex_server_stop.txt`). The agent guide says not to set it, and "if that address doesn't answer, Rex uses this machine's server without an error". `server stop` and `server logs` act on the server it names but never on another machine. `hosts` ignores both `--server` and `REX_SERVER` (`rex_hosts.txt`). |
| `REX_CONFIG` | `KORE_CONFIG` | User / environment | Config file path. Otherwise `rex/init.lua` in the config directory: `$XDG_CONFIG_HOME/rex` or `~/.config/rex` on macOS and Linux, `%AppData%\rex` on Windows (`rex_config.txt`). Kore maps `rex` to `kore` in these paths. |
| `REX_RUNTIME_DIR` | `KORE_RUNTIME_DIR` | User / service manager | Documented only as the default of `login-server --runtime-root` (`$REX_RUNTIME_DIR`, else `/run/rex`, or `/var/run/rex` on FreeBSD). Other uses: (unverified: derive from live rex). Kore uses `KORE_RUNTIME_DIR/daemon.sock` as the first UDS candidate. |
| `REX_TERM` | `KORE_TERM` | Server environment / user | Overrides the `TERM` value assigned to new terminals (e.g. `xterm-256color` as off switch; `auto` uses automatic `xterm-kore` / `xterm-rex` detection). |
| `REX_BROWSER` | `KORE_BROWSER` | Server environment | Set to `off` in server environment to prevent terminals from defaulting `BROWSER=kore-open` (`rex-open`). |
| `BROWSER` | `BROWSER` | Server (if unset) / user | Used by `forward open` (colon-separated commands with `%s` placeholder for URL) and set to `rex-open` (`kore-open`) in terminals unless already set or `REX_BROWSER=off`. |
| `SSH_AUTH_SOCK` | `SSH_AUTH_SOCK` | Server (per-terminal) / user | Read by `forward ssh-agent` (unless `--agent` is given); set per-terminal by server so `forward ssh-agent` can dynamically route agent requests. |
| `XDG_CONFIG_HOME` | `XDG_CONFIG_HOME` | OS / user | Base directory for default config (`$XDG_CONFIG_HOME/kore/init.lua`). |
| `CLAUDE_CONFIG_DIR`, `CODEX_HOME` | *(same)* | Agent runtime | Named in the `skill` help as locations used when finding agent config directories. |
| *(none)* | `KORE_TOKEN` | User / environment | **[Kore-only]** Default bearer token for `-T, --token` (exists). |
| *(none)* | `KORE_HOST` | Server (inside PTY) | **[Kore-only]** Host identifier read by `whoami` and `__internal session-start` (exists). |
| *(none)* | `KORE_HOST_ID`, `KORE_LABEL` | Daemon env | **[Kore-only]** Daemon host identity and display label for `kore daemon` (exists). |
| *(none)* | `KORE_RELAY_URL`, `KORE_RELAY_TOKEN`, `KORE_JOIN_URL` | Daemon env | **[Kore-only]** Relay and peer-federation join configuration for `kore daemon` (exists). |
| *(none)* | `KORE_MOSH_BIN`, `KORE_MOSH_PORTS` | User / daemon env | **[Kore-only]** Proposal, not implemented: mosh binary path and UDP port range. |

**Server resolution precedence.** Rex: `-S`, then `REX_SERVER`, then this machine's server (started if missing unless `--autostart=false`). The exact discovery order beyond that is (unverified: derive from live rex). With `--autostart=false` and nothing listening at the address, Rex prints `Error: no Rex server is running at <path>, and autostart is disabled` to stderr and exits `4`, for `ls`, `whoami` and `whoami --json` alike, with nothing on stdout (measured: rex 1.0.1 probe, `b_exit_codes.json:unreachable_ls`, `unreachable_whoami`, `unreachable_whoami_json`). Kore today (`hosts.rs::resolve_target`):
1. `-S, --server` as a `hosts.json` alias, else as a raw URL. Sets `explicit_server = true`, which drops inherited `KORE_BLOCK`.
2. `KORE_SERVER`.
3. The first connectable local UDS: `$KORE_RUNTIME_DIR/daemon.sock`, `$XDG_RUNTIME_DIR/kore/daemon.sock`, then fixed `/tmp/kore-v2-*` paths.
4. **[Kore-only]** The default host in `~/.config/kore/hosts.json`.
5. `http://127.0.0.1:8198`.

Kore has no autostart.

---

### 1.3 Target Resolution Rules

Rex delegates all resource resolution to the server-side `target.resolve` API (`research/rex-api/target.resolve.txt`), passing caller `context` (`block_id` from `REX_BLOCK` unless `-S` was given, `session_id` from `REX_SESSION`, `client_id` from `-C`/`REX_CLIENT`), `kinds`, `scope`, and `queries`.

#### Resource ID Formats
- Session: `session:<uuid>`
- Window: `window:<uuid>`
- Block: `block:<uuid>`
- Client: `client:<uuid>`
- Split: `split:<uuid>` (API-level, e.g. `session.new_split` anchor)
- Layer: `layer:<uuid>` (API-level, e.g. `session.new_layer` / `resize_layer`)
- Host: `host:<uuid>` (`hosts.list` / `hosts.put` / `hosts.remove`)

#### Four-Step Matching Precedence (`target.resolve.txt`)
For any non-empty query string, the server evaluates four steps in strict order and **stops at the first step that produces ≥ 1 match**:
1. **Full ID:** Exact match on `<kind>:<uuid>`. A query beginning with a known ID prefix (`session:`, `window:`, `block:`, `client:`) is **only** tried as a full ID (never falls through to label/position/suffix).
   - **Block-to-session exception:** When `kinds` includes `session` and does **not** include `block` (and in `scope.session`, i.e., `-s "$REX_BLOCK"`), a full `block:<uuid>` resolves to the session currently holding that open block, searching every session even if `context` names a different one. A closing block does not match; block labels and ID suffixes never resolve to sessions.
2. **Label (case-insensitive):** Exact case-insensitive match against the resource's label.
3. **One-based Window Position:** Only windows have positions. `1` is the first window in its session, in the order Rex.app shows them as tabs. When several sessions are searched, a position can match a window in each one. Because Step 2 runs first, a window labeled `2` wins over the second window.
4. **ID Suffix:** "the end of an ID (4 to 32 hexadecimal digits)". The suffix is matched ignoring case: `rex session inspect` with the last 8 hex digits of a session ID in lower case and in upper case printed the same session and exited `0` both times (measured: rex 1.0.1 probe, `e8_env_color_suffix_ctrl.json:id_suffix_lower`, `id_suffix_upper`). The short IDs that human tables print are the last 6 hex digits of the UUID (for example `4f2a9c`), so they are valid suffix queries (measured: rex 1.0.1 probe, `a_commands.json:ls_human`).

#### Ambiguity and Not-Found Rules
- A query that starts like a full ID (for example `block:`) is only tried as a full ID. It is `not_found` if the ID is malformed, if `kinds` lacks that kind, or if nothing has that ID.
- If the winning step matches more than one resource, or matches resources of different kinds when `kinds` lists several, `target.resolve` returns `status: "ambiguous"` with `candidates`. Candidate fields per `target.resolve.txt`: `kind` and `label` (required), plus `block_id`, `client_id`, `ordinal`, `session_id`, `where`, `window_id`. Rex help for `wait`, `focus` and others says "If a target matches more than one resource, use a full ID." The CLI exits `3`, writes nothing to stdout, and lists the candidates on stderr, one per line as label and `…` plus the short ID (measured: rex 1.0.1 probe, `b_exit_codes.json:ambiguous_session_inspect`, `ambiguous_kill`, `ambiguous_wait`):
  ```
  Error: session target "dup-label" is ambiguous
    dup-label  …<short-id>
    dup-label  …<short-id>
  ```
  The noun names the kinds searched: `session target` for `kill` and `session inspect`, `block, window, or session target` for `wait`.
- If no step matches, the result is `status: "not_found"`. The CLI exits `3` with nothing on stdout (measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_wait`, `not_found_focus`, `not_found_kill`, `not_found_capture`, `not_found_block_inspect`, `not_found_session_inspect`). Stderr names the kinds searched, for example `Error: block or window target "x" not found: no block or window matched` (`wait`, `focus`), `Error: session target "x" not found` (`kill`, `session inspect`), `Error: block target "x" not found` (`capture`, `block inspect`). `rex_forward_new.txt` also documents `3` for "a session that does not exist".
- If a scope (`-s` / `-w`) fails to resolve, every result gets that `not_found` or `ambiguous` status, and `reason` names the failed scope.
- A query that contains a control character never reaches the server: the CLI rejects it as a command-line error and exits **`2`**, with nothing on stdout. A newline, an ESC and a tab each gave `Error: target "bad\nquery" contains a control character` (the character shown escaped, `\n`, `\x1b`, `\t`), then the usage block (measured: rex 1.0.1 probe, `e8_env_color_suffix_ctrl.json:ctrl_char_newline_query`, `ctrl_char_esc_query`, `ctrl_char_tab_query`, all `session inspect`). The API's own `bad_request` for such a query (`target.resolve.txt`) is therefore reached only by callers that bypass the CLI, such as `api call`.
- Without `scope.session`, windows and blocks are searched only in the caller's session (the session holding `context.block_id` if open, else `context.session_id`). This applies to full IDs too, so a block's full ID in another session is `not_found` for a window or block query.
- Block searches include detached blocks (running but not placed in any window). `scope.window` (`-w`) leaves them out.

#### Scoping & Defaulting (`-s`, `-w`, `-b`, `-C`, `REX_BLOCK`)
- **Session scope (`-s, --session SESSION`):**
  - If `-s` is given, `SESSION` resolves as a session query. A full block ID such as `$REX_BLOCK` names the session that holds it.
  - If `-s` is omitted (empty session query): the caller's session (the session holding `context.block_id` if that block is open, else `context.session_id`), else the only session if there is one. With no sessions it is `not_found`; with several it is `ambiguous`.
  - **Commands that don't default to your session** (agent guide): `rex events` and `rex client ls` cover every session, and `rex api call` uses none, unless `-s` names one. Separately, `ls` / `session ls` list all sessions, and `hosts` ignores `-S` and `REX_SERVER`.
- **Window scope (`-w, --window WINDOW`):**
  - If omitted (empty window query): the window that holds `context.block_id`. If that block isn't set or is detached, the active window of the session being searched. If several sessions are searched, it is `ambiguous`.
- **Block target (`-b, --block BLOCK` or a positional block):**
  - If omitted (empty block query): `context.block_id` if that block is among those searched, else the focused block of the window an empty window query would choose. With `-w`, `context.block_id` is ignored and that window's focused block is selected.
  - `run` and `split` document `-b` as "use BLOCK as the split anchor (defaults to focused)". The agent guide uses `rex split -b "$REX_BLOCK"` to split your own pane.
- **Client target (`-C, --client CLIENT`):**
  - Empty client query (`target.resolve`): `context.client_id` (from `-C` / `REX_CLIENT`) if that client is among those searched, else the only client that reported its kind as `app`. No app is `not_found`; several are `ambiguous`. `client inspect` also takes a positional `CLIENT`.
  - `rex open` (`rex_open.txt`) picks, in order: the client `--client` or `REX_CLIENT` names, the client that owns the block `rex open` runs in, the client that owns the focused block of the default window, or the only connected app.
- **Remote server (`-S`):** Rex ignores `$REX_BLOCK` with `-S` (agent guide); name a session on the host with `-s`. Whether `REX_SESSION` is also dropped is (unverified: derive from live rex; the probe's `REX_SESSION` cases did not use `-S`). Kore drops `KORE_BLOCK` when `-S` is given (`hosts.rs::effective_kore_block`).
- **Unknown pane:** If the session context says Rex can't tell which pane you're in, don't rely on `$REX_BLOCK`; pass explicit `-s` and `-b` (agent guide). Kore's `__internal session-start` hook prints this warning when it detects a shared background process host (`hooks.rs`).

---

### 1.4 Output Conventions

| Convention | Specification |
| --- | --- |
| `--json` (per command) | Only commands whose help lists `--json` accept it. Formatting differs by command. `api call` and `block call` help: two-space indentation on a terminal, one line when redirected. With stdout captured, every non-streaming `--json` output the probe ran was two-space indented: `version`, `server status`, `config check`, `hosts list`, `hosts check`, `terminfo status`, `skill status`, `actions`, `api list`, `api describe`, `ls`, `new`, `session ls/inspect/new`, `window new/ls/inspect`, `split`, `run`, `block ls/inspect`, `do`, `client ls/inspect`, `forward ls`, `whoami` (measured: rex 1.0.1 probe, `a_commands.json:*_json`). `do` without `--json` prints its result as one-line JSON; with `--json` it is indented (measured: rex 1.0.1 probe, `a_commands.json:do_eval_human`, `do_eval_json`). `block call`, which has no `--json` flag, printed its result as one line of JSON with stdout captured, as its help says for redirected output (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_call_process`, `block_call_format`). `server start --json`, `config reload --json` and `terminfo host ls --json` were also two-space indented (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:server_start_detached_json`, `config_reload_ok_json`, `terminfo_host_ls_json`). `--json` output uses full IDs. |
| `--json` (streaming) | `events --json`: each line holds the server's event JSON object, compacted onto one line, flushed after every event (`rex_events.txt`). `wait --json`: the payload that ended the wait as one line of JSON, for example `{"exit_code":5,"error":"exit status 5"}` (measured: rex 1.0.1 probe, `a_commands.json:wait_json`); a bad command line writes nothing to stdout (`rex_wait.txt`). |
| `-q, --quiet` | Present on `ls`, `session ls`, `window ls`, `block ls`, `client ls`, `forward ls` and `api list`. `ls -q` prints **full** IDs one per line even though `--short` defaults to `true` (measured: rex 1.0.1 probe, `a_commands.json:ls_quiet`); so does `forward ls -q`, which prints the tunnel blocks' full `block:<uuid>` IDs (measured: rex 1.0.1 probe, `e3_forward.json:forward_ls_quiet`). The `-q` output of `session ls`, `window ls`, `block ls`, `client ls` and `api list`: (unverified: derive from live rex output). |
| `--short` | `show short IDs (--short=false shows full IDs) (default true)` on `ls`, `session ls`, `window ls`, `block ls`, `client ls` and `forward ls` (not on `api list`). A short ID is the last 6 hex digits of the UUID, without the kind prefix (`4f2a9c`); `--short=false` prints `session:<uuid>`; `--json` always uses full IDs (measured: rex 1.0.1 probe, `a_commands.json:ls_human`, `ls_full_id`, `ls_json`). |
| Human tables | Columns are separated by two or more spaces and aligned; the header row is upper case. An empty list prints the header row alone (`ls`, `client ls`, `forward ls`); `hosts list` and `hosts check` instead print `No hosts. Add one with: rex hosts add LABEL ENDPOINT` (measured: rex 1.0.1 probe, `a_commands.json:ls_empty_human`, `client_ls_human`, `forward_ls_human`, `hosts_list_human`). Per-command columns are in each section. |
| Commands with no output | `session rename`, `window rename`, `window close`, `focus`, `zoom`, `zoom --off`, `swap`, `move`, `send`, `send-key`, `kill` and `session kill` print nothing to stdout or stderr on success and exit `0` (measured: rex 1.0.1 probe, `a_commands.json:*_human` entries of those names). So do `block rename`, `block close`, `window move` (with `--index` and with `--to`), `session move`, `forward close --all` and `cp` (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_rename`, `block_close_ok`, `window_move_index1`, `window_move_to_s2`, `session_move_index1`; `e3_forward.json:forward_close_all`; `e4_cp.json:cp_upload_file`, `cp_download_file`). |
| `stderr` | Errors and `-v` diagnostics. Every error line starts with `Error: ` (bold red with `--color always`, §1.1). Command-line errors then print a blank line, `Usage:`, the usage line, and `Run "rex <cmd> --help" for more information.` Server API errors have the form `Error: stream response "control-<n>" failed: <message> (status=<http-status> code=<api-code>)` (measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_unknown_flag`, `bad_arg_swap_same`). Which warnings go to stderr is listed per command where help states it. |

---

### 1.5 Exit Code Table

Rex help, the API docs and the agent guide have no general exit-code table. The table below combines what Rex documents with what the two rex 1.0.1 probe batches measured. The rule it shows:
- `2`: the CLI rejects its own command line before or without contacting the server. This includes checks on argument values, such as a target containing a control character, a malformed `forward` spec, `cp` of a directory without `-r`, invalid JSON for `block call`, and `window move --index 0`.
- `3`: a target that does not resolve (not found or ambiguous), including "no app client" for `open`, and `api call` of an unknown method.
- `4`: the CLI cannot reach or keep the server: nothing listening with autostart off, the global `--timeout` expiring while connecting, HTTP 401 or 403 when the connection is opened, or the server going away during a stream.
- `1`: everything else. That covers server API errors returned on an open connection (`bad_request`, `conflict`, an HTTP 403 with code `internal`), `wait --for` expiry, unimplemented commands, Lua errors, and local failures such as a missing `cp` source or an unknown host label.

| Exit Code | Condition | Source |
| --- | --- | --- |
| **`0`** | Success. | |
| | `rex help` and `rex help <unknown topic>` (prints the root help to stdout). | verified live; measured: rex 1.0.1 probe, `b_exit_codes.json:help_unknown` |
| | `send-key G` (a single upper-case letter is accepted). | measured: rex 1.0.1 probe, `b_exit_codes.json:send_key_upper_G` |
| | `rex --timeout 1s wait BLOCK` when the block ends after about 5 s: the global `--timeout` does not bound `wait`. | measured: rex 1.0.1 probe, `b_exit_codes.json:timeout_global_1s_on_wait` |
| | `session move` to the position the session already has; `terminfo host forget` of a host that is not recorded (prints `<host> was not recorded in <file>`). | measured: rex 1.0.1 probe, `e6_block_window_session.json:session_move_same_pos`; `e7_server_config_hosts_tools.json:terminfo_host_forget_unknown` |
| | `forward new` once `forward close` has closed all its tunnel blocks; `forward open` and `forward share` when the probe stopped them. | measured: rex 1.0.1 probe, `e3_forward.json:forward_new_process`, `forward_open_url_only`, `forward_open_browser_echo`, `forward_share` |
| | `hosts check` "succeeds whatever it finds"; `server start` with a server already running. | `rex_hosts_check.txt`, `rex_server_start.txt` |
| **`1`** | A server API error with HTTP 400 `bad_request`: `swap A A` (`block_id and other_block_id must differ`); `api call session.new_window` or `session.new_split` without `layout`. | measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_swap_same`; `d_limits.json:max_windows_per_session.api_error`, `max_panes_per_window.api_error` |
| | A limit reached: HTTP 409 `conflict` from `new`, `window new`, `split` and `api call session.create` (see §1.6). | measured: rex 1.0.1 probe, `d_limits.json:*.first_failure` |
| | An HTTP 403 returned for one request on an open connection: `config reload` over an anonymous HTTP listener fails with `method "server.config_reload" requires the local Unix socket (status=403 code=internal)`. | measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:http_anon_config_reload` |
| | `wait --for` expiry, human and `--json` alike: `Error: wait timed out after 300ms: context deadline exceeded`, nothing on stdout, target left running. | measured: rex 1.0.1 probe, `e1_timeouts.json:wait_for_300ms_human`, `wait_for_300ms_json`, `wait_block_still_alive` |
| | An unimplemented command: `block new` and `block stream` print `Error: command "rex block new" is not implemented` (or `"rex block stream"`). | measured: rex 1.0.1 probe, `e6_block_window_session.json:block_new_terminal`, `block_stream_2s` |
| | `block call` of a method the block does not have: `Error: block <short-id> has no method "no_such_method"; methods: ...` (unlike `api call`, which exits `3` for an unknown method). | measured: rex 1.0.1 probe, `e6_block_window_session.json:block_call_unknown_method` |
| | A Lua syntax error or runtime error in `do -e`: `Error: -e:1: syntax error near 'then'`, `Error: -e:1: boom runtime`. | measured: rex 1.0.1 probe, `e5_open_and_do.json:do_syntax_error`, `do_runtime_error` |
| | `cp` with a missing local source (`stat <path>: no such file or directory`), a missing remote source (`not found: stat <path>: ...`) or a remote glob that matches nothing (`not found: <pattern> matches nothing`). | measured: rex 1.0.1 probe, `e4_cp.json:cp_missing_local_src`, `cp_missing_remote_src`, `cp_unmatched_glob` |
| | `hosts add` with a label that exists; `hosts edit` or `hosts remove` with a label no host has (`no host has that label: "<label>"`). Host labels are not `target.resolve` targets, so not-found here is `1`, not `3`. | measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_add_dup`, `hosts_edit_not_found`, `hosts_remove_not_found` |
| | `server logs` when no detached log file exists. | measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:server_logs_no_detached_log` |
| | `config check` with an error in the report and `config reload` with an error-level problem, both with `Error: the configuration has errors` on stderr; `keymap` with an error-level problem; `server stop --if-idle` while the server is in use; `wait` when a terminal closes before reporting a child exit, a block closes just as `wait` starts, or Rex cannot determine the child's status. | measured for `config`: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:config_check_bad_human`, `config_check_bad_json`, `config_reload_bad_human`, `config_reload_bad_json`; the rest from `rex_keymap.txt`, `rex_server_stop.txt`, `rex_wait.txt` |
| **`2`** | The CLI rejects its own command line, before or without contacting the server: unknown flag (`ls --no-such-flag`, root `--version`, `forward open --json`, `forward share --json`), unknown shorthand (`resize -s`), `capture --ansi`, `split --ratio 0` (`ratio must be between 1 and 99`), a 129-character `new` label (`label must be at most 128 characters`), an unknown key name for `send-key` (`invalid key "X": unknown key "X"`). Stderr carries the error, then the usage block. With `run --wait` / `split --wait` nothing is written to stdout; with `wait --json` nothing is written to stdout. | measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_unknown_flag`, `flag_double_dash_version`, `bad_arg_ratio_zero`, `bad_arg_label_too_long`, `bad_arg_send_key_unknown`; `a_commands.json:resize_human`, `capture_ansi`; `e3_forward.json:forward_open_json`, `forward_share_json`; `rex_run.txt`, `rex_split.txt`, `rex_wait.txt` |
| | Argument values the CLI checks itself: a target containing a control character (`target "bad\nquery" contains a control character`); a malformed `forward new` spec; `cp` of a directory without `-r` (`<path>: is a directory; copying one needs recursion`); invalid JSON for `block call` (`invalid JSON in argument`); `window move --index 0` (`--index must be a positive integer`); `hosts edit` with no change flag (`give --label, --endpoint or --icon to say what to change`); `server run --extra-listen http://...` without `--allow-anonymous`. Each prints the usage block after the error. | measured: rex 1.0.1 probe, `e8_env_color_suffix_ctrl.json:ctrl_char_newline_query`, `ctrl_char_esc_query`, `ctrl_char_tab_query`; `e3_forward.json:forward_new_bad_spec`; `e4_cp.json:cp_upload_dir_without_r`; `e6_block_window_session.json:block_call_bad_json`, `window_move_bad_index`; `e7_server_config_hosts_tools.json:hosts_edit_missing_flags`; `e2_disconnect_and_auth.json:server_run_tcp_without_allow_anonymous` |
| **`3`** | Target not found: `wait`, `focus`, `kill`, `capture`, `block inspect`, `session inspect`, `forward new -s`, `forward close`, `block rename`, `block close`, `window move`, `session move`. | measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_*`; `e3_forward.json:forward_new_bad_session`, `forward_close_not_found`; `e6_block_window_session.json:block_rename_not_found`, `block_close_not_found`, `window_move_not_found`, `session_move_not_found` |
| | Target ambiguous: `session inspect`, `kill`, `wait`. | measured: rex 1.0.1 probe, `b_exit_codes.json:ambiguous_*` |
| | `open` with no app client connected, for a URL and for a file: `Error: client target default not found: no app client is connected`. | measured: rex 1.0.1 probe, `e5_open_and_do.json:open_url_no_app_client`, `open_file_no_app_client` |
| | `api call` of an unknown method (HTTP 404 `method_not_found`: `netapi: no handler for method "does.not.exist"`). | measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_api_bad_method` |
| | `wait` on a target already closed when it starts; `forward new` when its session is destroyed while it runs. | `rex_wait.txt`, `rex_forward_new.txt` |
| **`4`** | No Rex server at the address and `--autostart=false` (`ls`, `whoami`, `whoami --json`). | measured: rex 1.0.1 probe, `b_exit_codes.json:unreachable_*` |
| | The global `--timeout` expires while connecting (`ls`, `session inspect`): `Error: connecting to Rex server <address> timed out after 1s; increase --timeout: context deadline exceeded`. | measured: rex 1.0.1 probe, `e1_timeouts.json:global_timeout_1s_ls`, `global_timeout_1s_session_inspect` |
| | HTTP 401 when opening the control connection, with a plain-text body or a JSON body carrying code `unauthenticated`: `Error: connecting to Rex server <address>: connecting to API control: server returned 401 Unauthorized: <body>`. | measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:http_401_plain_ls`, `http_401_json_ls` |
| | HTTP 403 when opening the control connection, with a plain-text body or a JSON body carrying code `permission_denied` or `forbidden`: `Error: server refused the connection: <body>`. | measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:http_403_plain_ls`, `http_403_json_ls`, `http_403_api_code_ls` |
| | The server goes away while `events` streams: the events already received stay on stdout, then `Error: server went away: reading API control: ...: EOF`. | measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:events_midstream_server_kill` |
| | `server stop --if-idle` against a server too old to support it. | `rex_server_stop.txt` |
| **`130`** | `events` (human or `--json`) stopped by an interrupt; stderr `Error: interrupted`. | measured: rex 1.0.1 probe, `a_commands.json:events_3s_human`, `events_3s_json` |
| **`5`** | **[Kore-only]** Closed-loop verification failed (`--verify`, `kore block verify`, `kore workspace apply --verify`); JSON error code `verify_failed`. Rex 1.0.1 has no verification level. | Kore choice (§0.4) |
| **child status** | `run --wait` returns the child's status (`exit 7` gives `7`, `exit 44` gives `44`) after writing the creation result to stdout, and prints `Error: exit status <n>` to stderr when it is not `0`. `wait` on a terminal block whose child exited `5` exits `5`, with `Error: exit status 5` on stderr. Rex documents the same for `split --wait`, even when the status matches one Rex uses for its own errors, and reduces `wait` statuses above 255 modulo 256 (the modulo rule was not measured). | measured: rex 1.0.1 probe, `a_commands.json:run_wait_exit7_json`, `run_wait_exit300_human`, `wait_json`; `rex_run.txt`, `rex_split.txt`, `rex_wait.txt` |

**`wait --for` expiry exits `1`.** The first batch's `wait --for 200ms` cases exited `3`, but only because their target block had already ended, so they measured not-found (`b_exit_codes.json:timeout_wait_for_200ms`, `timeout_wait_for_200ms_json`). The second batch waited on a live block: `wait --for 300ms` exited `1` after about 370 ms, with and without `--json`, and the block was still open afterwards (measured: rex 1.0.1 probe, `e1_timeouts.json:wait_for_300ms_human`, `wait_for_300ms_json`, `wait_block_still_alive`).

**The phase decides 401/403.** An HTTP 401 or 403 that refuses the control connection exits `4` whatever the body says. A 403 returned for a single request on a connection that is already open is an ordinary API error and exits `1`.

**Still open** (unverified: derive from live rex): the codes for connection refused or reset with autostart enabled, `--timeout` expiry of a request after the connection is up, HTTP 404/408/410/502/503/504 when connecting, and the API codes no probe triggered (`not_supported`, `revision_too_low`, `refused`, `client_unavailable`, `too_large`, a server-reported `timeout`).

**v2.1 contract choices checked against the measurements** (Tiiiktak/kore#5 at 1513d51). The contract now decides the exit by failure class (`CliFailure::exit_code`); `ErrorCode::cli_exit_code` covers errors the server returns on an open connection. Every row below that was marked **differs** or **missing** against the earlier contract is fixed there:

| Case | Contract exit | Measured Rex exit | Status |
| --- | --- | --- | --- |
| `not_supported`, `revision_too_low`, `refused`, `client_unavailable`, `too_large`, unknown codes | `1` | not triggered | Rex rule, unverified. An unimplemented command exits `1` (`e6_block_window_session.json:block_new_terminal`), consistent with `not_supported` → `1`. |
| `internal` | `1` | `1` for an in-band `status=403 code=internal` (`e2_disconnect_and_auth.json:http_anon_config_reload`) | matches |
| `timeout` from `wait --for` expiry | `1` | `1` (`e1_timeouts.json:wait_for_300ms_human`, `wait_for_300ms_json`) | matches |
| The global `--timeout` deadline while connecting | `4` (`ConnectFailure::Deadline`, no error code) | `4` (`e1_timeouts.json:global_timeout_1s_ls`, `global_timeout_1s_session_inspect`) | matches (fixed in 1513d51) |
| `not_found`, `session_not_found` from target resolution | `3` | `3` (`b_exit_codes.json:not_found_*`, `e6_block_window_session.json:*_not_found`) | matches |
| `not_found` returned by a block method | `1` | `1` for `cp`'s remote `not found: stat ...` and `not found: ... matches nothing` (`e4_cp.json:cp_missing_remote_src`, `cp_unmatched_glob`); `1` for `block call` of a method the block lacks (`e6_block_window_session.json:block_call_unknown_method`). Rex's CLI builds the `block call` message itself from the block's method list, so no server code is involved; the server would answer `method_not_found` (`rex-api/block.method.txt`), which the contract maps to `1` for `block call` and `3` for `api call` | matches (fixed in 1513d51) |
| A query containing a control character | `2` (`check_cli_target`, Rex's exact message) | `2`, rejected by the CLI before any request (`e8_env_color_suffix_ctrl.json:ctrl_char_*`) | matches (fixed in 1513d51) |
| No app client for `open` | `3` (resolved through `target.resolve` with the empty client query; `client_unavailable` stays `1` for a named client that disconnects mid-call) | `3`, a client target not found (`e5_open_and_do.json:open_url_no_app_client`, `open_file_no_app_client`) | matches (fixed in 1513d51) |
| `unauthorized`, `host_unreachable` (Kore-only codes) | `4` | — | Kore choice |
| HTTP 401 or 403 without a code, when connecting | `4` | `4` (`e2_disconnect_and_auth.json:http_401_plain_ls`, `http_403_plain_ls`) | matches |
| HTTP 401 or 403 with a code in the body (`unauthenticated`, `permission_denied`, `forbidden`), when connecting | `4` (a refusal at connect time exits `4` whatever the body) | `4` (`e2_disconnect_and_auth.json:http_401_json_ls`, `http_403_json_ls`, `http_403_api_code_ls`) | matches (fixed in 1513d51). Over REST, which has no connect phase, the contract exits `4` for any 401 and for a 403 unless its code is `refused` (Kore's in-band 403, where Rex sends `internal`; both exit `1`) |
| HTTP 403 with a code, for one request on an open connection | `1` | `1` (`e2_disconnect_and_auth.json:http_anon_config_reload`) | matches |
| Server lost during a stream (`events`) | `4` (`CliFailure::ConnectionLost`) | `4` (`e2_disconnect_and_auth.json:events_midstream_server_kill`) | matches (fixed in 1513d51) |
| Error without a code: HTTP 408, 502, 503, 504 | `4` | not triggered | Kore choice |
| Error without a code: HTTP 404, 410 | `3` | not triggered | Kore choice |
| Error without a code: any other status | `1` | not triggered | Kore choice |

**Kore status (0.8.5, `exit.rs::classify_error`):** Strictly type-driven (`CliExitError`, `HttpStatusError`, `reqwest::Error`, `std::io::Error`) with zero fragile message-substring heuristics: `2` for CLI usage/parse/control-char errors, `3` for CLI target-resolution `not_found`/`ambiguous` and server `method_not_found`, `4` for unreachable/connect-timeout/401/403/mid-stream server drop and unknown `-S` host addresses, `5` for closed-loop verification failure (`verify_failed`), `1` for server/domain/runtime errors (`bad_request`, `conflict`, `internal`, and server-returned `not_found`/`session_not_found`), `wait --for` expiry, missing local `cp` source, and unknown `hosts remove`/`hosts edit` labels, `130` for interrupted `events`, and `exit_code % 256` (with negative/unknown → `1`) for `run --wait`, `split --wait`, and `wait`. Set `KORE_LEGACY_EXIT_CODES=1` to restore the pre-0.8.5 mapping where server-returned `not_found`/`session_not_found` exits `3` for one release (§0.4).

### 1.6 Server Limits

The defaults come from `rex server run --help` (quoted in `d_limits.json:help_defaults`). The probe filled each limit on a fresh server and recorded the first refused request. Every refusal is HTTP 409 with code `conflict`, writes nothing to stdout, and exits `1` (measured: rex 1.0.1 probe, `d_limits.json`).

| Limit | Server flag | Default | Measured | Refused request and stderr message |
| --- | --- | --- | --- | --- |
| Windows per session | `--max-windows N` | `64` | 65th creation attempt refused (`max_windows_per_session`) | `window new`: `limit reached: the session already has its maximum of 64 windows; close one before opening another (status=409 code=conflict)` |
| Panes per window | `--max-panes N` | `64` | 65th pane refused (`max_panes_per_window`) | `split`: `limit reached: window window:<uuid> would have 65 panes, more than its maximum of 64; close a pane or use another window (status=409 code=conflict)` |
| Sessions per server | `--max-sessions N` | `64` | 65th session refused (`max_sessions_per_server`) | `new` and `api call session.create`: `server already has its maximum of 64 sessions; destroy one before creating another (status=409 code=conflict)` |
| Blocks per server, across all sessions | `--max-blocks N` | `1024` | Default not filled; the error shape was measured with `--max-blocks 3`, where the 4th block was refused (`max_blocks_error_shape_with_cap_3`) | `split`: `limit reached: the server already has its maximum of 3 blocks; close one before creating another (status=409 code=conflict)` |

Each message follows the `Error: stream response "control-<n>" failed: ` prefix from §1.4. `0` disables a limit (help text). The session-limit message has no `limit reached:` prefix, unlike the other three. `new` also rejects a label over 128 characters on the client side with exit `2` (§1.5).

---

## 2. Command-by-Command Specification (In Rex Help Order)

Each command inherits the Global Options from §1.1 (not repeated in per-command tables unless a command has special interaction with a global flag).

---

### Group A: Common Commands

> **Exit-code evidence in this group.** Rex help documents `2` for a bad command line (`run`/`split` stop before writing the creation result), `3` when `forward new`'s session does not exist or is destroyed, and the `run --wait`/`split --wait` child-status passthrough. The rex 1.0.1 probe adds the general mapping in §1.5: CLI command-line errors `2`, unresolved or ambiguous targets `3`, no server `4`, other server API errors (`bad_request`, `conflict`) `1`. Per-command codes below cite the probe where it ran that command; elsewhere they apply the §1.5 mapping, and codes for API errors the probe did not trigger stay marked *(unverified: derive from live rex)*.

#### A.1 `rex new`
- **Usage:** `rex new [LABEL] [-- COMMAND...] [flags]`
- **Flags:**
  - `-c, --cwd DIR` (`string`, default: unset): Start the terminal in directory `DIR`. Per `rex-agent-guide.md`, a terminal on another host starts in the home directory, and so does `-c` with a directory that does not exist (no error). The local default directory is unverified.
  - `--keep-open` (`bool`, default `false`): Keep the terminal open after its command exits.
  - `--shell SHELL` (`string`, default: unset = user's login shell): Run `COMMAND` through `SHELL`'s login environment (`none` starts `COMMAND` directly without a shell).
  - `--interactive` (`bool`, default `false`): Also read the shell's interactive startup files (e.g. `~/.zshrc`).
  - `--env NAME` (`string`, repeatable): Set `NAME=VALUE`, or copy `NAME` from caller's shell environment (saved with terminal; not for secrets). Behavior when `NAME` is unset in the caller's environment is unverified.
  - `--window LABEL` (`string`, default: unset): Label the first window `LABEL`.
  - `--json` (`bool`, default `false`): Output the created session as JSON.
  - `-h, --help`: Help for `new`.
- **Positional Args:**
  - `LABEL` (optional): Session label (up to 128 chars; server picks one like `quiet-meadow` if omitted).
  - `-- COMMAND...` (optional): Program and args to run instead of user's shell.
- **Stdin/Stdout/Stderr:** Stdin unused. Default stdout prints the created session's **full** ID on one line, `session:<uuid>` (measured: rex 1.0.1 probe, `a_commands.json:new_human`). With `--json`, prints a JSON object. Errors to stderr.
- **`--json` Output Schema:** The `session.create` result, passed through unchanged and two-space indented (measured: rex 1.0.1 probe, `a_commands.json:new_json`). `session_id` is a string; `initial_windows` is an array with one object per window holding `window_id` (string), `block_ids` (array of strings) and `revision` (integer):
  ```json
  {
    "session_id": "session:<uuid>",
    "initial_windows": [
      {
        "window_id": "window:<uuid>",
        "block_ids": ["block:<uuid>"],
        "revision": 1
      }
    ]
  }
  ```
- **Error Cases & Exit Codes:** Bad command line (unknown flag, bad value) → `2` (verified). A label over 128 characters is rejected by the CLI before any request: `Error: label must be at most 128 characters` plus usage, exit `2` (measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_label_too_long`). Session limit reached → `1`, HTTP 409 `conflict` (measured: rex 1.0.1 probe, `d_limits.json:max_sessions_per_server`; see §1.6). No server with `--autostart=false` → `4` (§1.5).
- **Rex API Method(s):** `session.create` (`research/rex-api/session.create.txt`) with `label`, `initial_windows: [{ window_label, layout: { block: { flavor: "com.superlogical.terminal.shell", options: {...} } } }]` and `idempotency_key`. The names of the terminal `options` keys (`cwd`, `command`, `keep_open`, `shell`, `interactive`, `env`) are not in `session.create.txt` (unverified: derive from `rex api describe block_creator.list` / live traffic).
- **Kore Equivalent:** `kore new`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`commands.rs`: Creates a standalone **block** via `POST /api/v2/blocks` (not a session+window+terminal); uses `-d/--cwd`, `-n/--name`, `--node` (**[Kore-only]**), `--ephemeral` (**[Kore-only]**); accepts trailing `-- COMMAND...` (matches); lacks positional `[LABEL]`, `-c` short flag, `--keep-open`, `--shell`, `--interactive`, `--env`, `--window`; stdout prints one row `id  name  cwd` instead of the full `session:<uuid>` line; `--json` (global in Kore) pretty-prints the raw `POST /api/v2/blocks` response (code reads `entity_id`/`name`/`cwd` or `block.{id,name,cwd}`) instead of the `session.create` result.

---

#### A.2 `rex ls` (alias: `list`)
- **Usage:** `rex ls [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output sessions as JSON.
  - `-q, --quiet` (`bool`, default `false`): Print IDs only, one per line.
  - `--short` (`bool`, default `true`): Show short IDs (`--short=false` shows full IDs).
  - `-h, --help`: Help for `ls`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Stdin unused. Default stdout prints a table of sessions in server order (`session.list` order) with columns `LABEL` and `ID` (short ID); with no sessions it prints the header line `LABEL  ID` alone. `--short=false` puts full IDs in the `ID` column. With `-q`, prints one **full** session ID per line, even with the default `--short=true`. With `--json`, prints JSON (measured: rex 1.0.1 probe, `a_commands.json:ls_human`, `ls_empty_human`, `ls_full_id`, `ls_quiet`):
  ```
  LABEL  ID
  alpha  <short-id>
  beta   <short-id>
  ```
- **`--json` Output Schema:** The `session.list` result, passed through: `sessions` is an array of objects with `session_id` (string, full ID) and `label` (string); with no sessions it is `{"sessions": []}` (measured: rex 1.0.1 probe, `a_commands.json:ls_json`, `ls_empty_json`):
  ```json
  {
    "sessions": [
      { "session_id": "session:<uuid>", "label": "alpha" }
    ]
  }
  ```
- **Error Cases & Exit Codes:** Invalid flags → `2` (measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_unknown_flag`); no server with `--autostart=false` → `4` (measured: rex 1.0.1 probe, `b_exit_codes.json:unreachable_ls`).
- **Rex API Method(s):** `session.list` (`research/rex-api/session.list.txt`).
- **Kore Equivalent:** `kore ls` (alias `list`)
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`commands.rs`: Lists **blocks** (`GET /api/v2/blocks`), not sessions; table columns `ID NAME STATUS SIZE AGENT CWD` (Rex: `LABEL ID`), and prints `(no terminal blocks)` to stdout when empty (Rex: the header line alone); lacks `-q/--quiet` and `--short`; has `--node` (**[Kore-only]**); alias `list` matches; JSON shape is `{ blocks: [...] }` instead of `{ sessions: [...] }`.

---

#### A.3 `rex run`
- **Usage:** `rex run [flags] -- COMMAND...`
- **Flags:**
  - `--split DIRECTION` (`enum`: `right`, `left`, `above`, `below`; default: unset = create new window): Place new block in `DIRECTION` relative to anchor instead of opening a new window.
  - `--ratio PCT` (`int`, default `50`): Give the new block `PCT` percent of the split. The CLI accepts `1..=99`: `split --ratio 0` fails with `Error: ratio must be between 1 and 99` plus usage and exits `2` (measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_ratio_zero`; `run` shares the flag). Whether non-integers are rejected is unverified. Derived mapping to `session.new_split.ratio` (the `before` part's fraction): `PCT/100` for `left`/`above` (`side=before`), `(100-PCT)/100` for `right`/`below` (`side=after`).
  - `-b, --block BLOCK` (`string`, default: focused block): Use `BLOCK` as split anchor.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-c, --cwd DIR` (`string`, default: unset): Start terminal in directory `DIR`.
  - `--keep-open` (`bool`, default `false`): Keep terminal open after command exits.
  - `--shell SHELL` (`string`, default: unset): Run `COMMAND` through `SHELL`'s login environment (`none` starts directly).
  - `--interactive` (`bool`, default `false`): Also read shell's interactive startup files.
  - `--env NAME` (`string`, repeatable): Set `NAME=VALUE` or copy `NAME` from caller shell.
  - `--label TEXT` (`string`, default: unset): Set new block label to `TEXT`.
  - `--focus` (`bool`, default `true`): Focus the new block (`--focus=false` preserves active window/focus).
  - `--json` (`bool`, default `false`): Output the creation result as JSON.
  - `--wait` (`bool`, default `false`): Write creation result first, then wait and return terminal child's exit status.
  - `-h, --help`: Help for `run`.
- **Positional Args:**
  - `-- COMMAND...` (required): Command and arguments to execute.
- **Stdin/Stdout/Stderr:** Stdin unused. Writes the creation result to stdout; with `--wait` it writes it **before** waiting (a bad command line exits `2` before writing anything). The human creation result is the new block's **full** ID on one line, `block:<uuid>`, with or without `--wait` (measured: rex 1.0.1 probe, `a_commands.json:run_human`, `run_wait_human`). Help describes no PTY output streaming, and the probe saw none: the command's own output (`echo ...`) did not appear on stdout (current Kore streams it).
- **`--json` Output Schema:** The API result, passed through (measured: rex 1.0.1 probe, `a_commands.json:run_json`, `run_wait_json`):
  - Without `--split`: the `session.new_window` result: `window_id` (string), `block_ids` (array of strings), `revision` (integer), e.g. `{ "window_id": "window:<uuid>", "block_ids": ["block:<uuid>"], "revision": 19 }`.
  - With `--split`: presumably the `session.new_split` result, as `rex split --json` prints it (§A.4); `run --split --json` was not probed.
  - `--json --wait` writes the same creation object and nothing more to stdout after the child exits. A non-zero child status adds `Error: exit status <n>` on stderr (measured: rex 1.0.1 probe, `a_commands.json:run_wait_exit7_json`).
- **Error Cases & Exit Codes:** Bad command line (missing `COMMAND`, invalid `--split` direction, bad flags) → `2`, before writing stdout (verified). With `--wait`, returns the terminal child's exit status: `exit 7` → `7`, `exit 44` → `44`, with `Error: exit status <n>` on stderr (measured: rex 1.0.1 probe, `a_commands.json:run_wait_exit7_json`, `run_wait_exit300_human`); help says this holds even when the status equals a code Rex uses for its own errors. Reduction modulo 256 and `1` for an indeterminate status are documented for `rex wait` and assumed here (unverified for `run`). Session/window/anchor not found → `3`; limits (`conflict`) → `1`; no server → `4` (§1.5, §1.6).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.new_window` (`session.new_window.txt`) or `session.new_split` (`session.new_split.txt`), plus event wait + `com.superlogical.terminal.process` (`com.superlogical.terminal.process.txt`) for `--wait`.
- **Kore Equivalent:** `kore run`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`commands.rs`: Uses `-d/--cwd`, `-n/--name`, `--keep`, `--ephemeral`, `--node`, `-w/--wait`; lacks `--split`, `--ratio`, `-b/--block`, `-s/--session`, `-w/--window` (note `-w` is currently `--wait` in Kore, conflicting with Rex's `-w/--window`), the `-c` short for `--cwd` (Kore uses `-d`), `--keep-open`, `--shell`, `--interactive`, `--env`, `--label`, `--focus`. Creates a standalone block via `POST /api/v2/blocks`; without `--wait` prints the block name (Rex: the full `block:<uuid>`) or the raw response with `--json` (Rex: the `session.new_window` result). With `--wait`, Kore streams terminal output (unless `--json`; Rex prints none), auto-kills the block unless `--keep`, and prints `{ ok, name, exit_code, removed }` after waiting instead of printing the creation result beforehand and leaving block lifecycle to `--keep-open`. Child exit code passthrough exists; Kore does not print Rex's `Error: exit status <n>` stderr line.

---

#### A.4 `rex split`
- **Usage:** `rex split [flags] [-- COMMAND...]`
- **Flags:** Identical to `rex run` except:
  - `--split DIRECTION` (`enum`: `right`, `left`, `above`, `below`; **default `right`**).
  - All other flags verbatim: `--ratio PCT` (default `50`), `-b, --block BLOCK`, `-s, --session SESSION`, `-w, --window WINDOW`, `-c, --cwd DIR`, `--keep-open`, `--shell SHELL`, `--interactive`, `--env NAME`, `--label TEXT`, `--focus` (default `true`), `--json`, `--wait`, `-h, --help`.
- **Positional Args:** `[-- COMMAND...]` (optional; runs user's shell when omitted).
- **Stdin/Stdout/Stderr:** Same as `rex run` (prints creation result first; with `--wait`, then waits for child exit).
- **Human output:** the new block's full ID on one line, `block:<uuid>` (measured: rex 1.0.1 probe, `a_commands.json:split_human`).
- **`--json` Output Schema:** The `session.new_split` result, passed through: `anchor_id` (string), `block_ids` (array of strings), `split_ids` (array of strings), `revision` (integer) (measured: rex 1.0.1 probe, `a_commands.json:split_json`):
  ```json
  {
    "anchor_id": "block:<uuid>",
    "block_ids": ["block:<uuid>"],
    "split_ids": ["split:<uuid>"],
    "revision": 8
  }
  ```
- **Error Cases & Exit Codes:** Same as `rex run`. `--ratio 0` → `2` (measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_ratio_zero`). A window already holding 64 panes, or a server at its block limit, refuses the split with HTTP 409 `conflict` and exit `1` (measured: rex 1.0.1 probe, `d_limits.json:max_panes_per_window`, `max_blocks_error_shape_with_cap_3`). A session with no windows when no anchor is given makes `session.new_split` fail with `conflict`, which by the same mapping exits `1` (not probed).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.new_split` (`session.new_split.txt`), plus event wait + `com.superlogical.terminal.process` for `--wait`.
- **Kore Equivalent:** `kore split`
- **Kore Status:** `exists-but-differs`
  - Current `layout_cmds.rs`: Uses `--dir` (`right|down|left|up`, NOT `above|below`!), `--ratio` as float `(0.0, 1.0)` default `0.5` (Rex: integer percent, default `50`), `--target` (NOT `-b/--block`), `--new-block` (**[Kore-only]**), `-d/--cwd`, `-n/--name`, `--node`; lacks `--split`, `-b`, `-s`, `-w`, `-c`, `--keep-open`, `--shell`, `--interactive`, `--env`, `--label`, `--focus`, `--wait`, and trailing `-- COMMAND...`; calls `POST /api/v2/layout/split` and prints `split -> <id>` plus the layout tree instead of Rex's one-line `block:<uuid>` (human) or `session.new_split` JSON.

---

#### A.5 `rex do`
- **Usage:** `rex do (ACTION | SCRIPT | -e CODE) [KEY=VALUE...] [flags]`
- **Flags:**
  - `--args JSON` (`string`, default: unset): Pass arguments as a JSON object inline, `@FILE` to read from a file, or `-` for stdin.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-b, --block BLOCK` (`string`, default: focused block): Apply the action to `BLOCK`.
  - `--origin ORIGIN` (`enum`: `key`, `palette`, `api`, `cli`; default `cli`): Report origin as `ORIGIN`.
  - `-e, --eval CODE` (`string`, default: unset): Run `CODE` as a Lua script.
  - `-a, --action NAME` (`string`, default: unset): Run action `NAME` defined by the script (e.g. `rex do ~/.config/rex/init.lua --action dev_layout branch=main`).
  - `--all` (`bool`, default `false`): Listen for events from every session (for scripts using `rex.on`).
  - `--for DURATION` (`duration`, default: unset): Stop listening for events after `DURATION`.
  - `--fail-fast` (`bool`, default `false`): Exit at the first `rex.on` handler that fails.
  - `--json` (`bool`, default `false`): Print the result as JSON.
  - `-h, --help`: Help for `do`.
- **Positional Args:**
  - `ACTION | SCRIPT` (required unless `-e` is passed):
    - No dot (`dev_layout`): custom `rex.action` from `init.lua`.
    - Starts with block creator name (`com.superlogical.terminal.reset`): server block action/method.
    - Contains a dot and targeted at a client (`pane.split`, `session.select`, `client.tab.goto`): client action (uses `-C`/`REX_CLIENT` or sole app client).
    - File path or `-` (stdin): Lua script. Where the script runs (CLI process vs server) is not in help (unverified).
  - `KEY=VALUE...` (optional): Typed against action's JSON Schema for actions; for Lua scripts (no schema), inferred from literal syntax (`n=2` number, `name=x` string) and exposed in `rex.args`.
- **Stdin/Stdout/Stderr:** Stdin is read when `SCRIPT` is `-` or with `--args -` (whether both at once is rejected is unverified). For client actions with no result: prints nothing in text mode, or `null` with `--json` (`rex-agent-guide.md`); other results are printed as JSON. A client's refusal message (e.g. Remote Control off) is shown to the user; the stream (presumably stderr) is unverified.
- **`--json` Output Schema:**
  - For client actions (verified, `rex-agent-guide.md`): "If an action has no result, Rex prints nothing, or `null` with `--json`. Other results are printed as JSON." The value is presumably `client.perform`'s `result` (`research/rex-api/client.perform.txt`: `{ performed_by, result }`).
  - For server/block actions and Lua scripts, Rex prints the result value alone, not the `{ result, client_actions, ordered_after }` reply of `client.action` (measured: rex 1.0.1 probe, `a_commands.json:do_block_action_human`, `do_eval_human`, `do_eval_json`):
    - `rex do -b BLOCK com.superlogical.terminal.clear` prints `{}` (the block method's empty result) and exits `0`.
    - `rex do -e 'return rex.call("session.list")'` prints the script's return value as one-line JSON, `{"sessions":[{"label":"...","session_id":"session:<uuid>"}, ...]}`. Object keys come out in alphabetical order, unlike the server's own `session.list` order (`session_id`, `label`).
    - With `--json` the same value is two-space indented, keys still alphabetical: `rex do -e 'return {ok=true, n=42}' --json` printed `{"n": 42, "ok": true}` over four lines (measured: rex 1.0.1 probe, `e5_open_and_do.json:do_eval_return_json`).
    - Lua `print` writes to the CLI's stdout. A script that returns nothing prints only what it printed in text mode, and adds a final `null` line with `--json`: `rex do -e 'print(1)'` printed `1`, and with `--json` printed `1` then `null` (measured: rex 1.0.1 probe, `e5_open_and_do.json:do_eval_print_human`, `do_eval_print_json`).
    - A block action with a non-empty result, and a script returning a string or number: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Bad command line → `2` (verified). A Lua syntax error and a Lua runtime error (`error("...")`) both exit `1` with nothing on stdout and the Lua message after `Error: `, prefixed by the chunk name and line: `Error: -e:1: syntax error near 'then'`, `Error: -e:1: boom runtime` (measured: rex 1.0.1 probe, `e5_open_and_do.json:do_syntax_error`, `do_runtime_error`). Exit codes for invalid `--args` JSON, schema mismatch, unknown action (`not_found`), `refused`, `not_supported`, `client_unavailable`, and a `--fail-fast` handler failure are not in help (unverified: derive from live rex); see §1.5. The `--origin` values Rex accepts are `key`, `palette`, `api`, `cli`; `client.action` rejects `script` with `bad_request`.
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `client.action` (`client.action.txt`), `client.perform` (`client.perform.txt`), `client.inspect` (`client.inspect.txt`), `client.keymap` (`client.keymap.txt`), `session.attach`/`session.attach_all` (for scripts with `rex.on`).
- **Kore Equivalent:** `kore do`
- **Kore Status:** `missing`

---

#### A.6 `rex send`
- **Usage:** `rex send [TEXT] [flags]`
- **Flags:**
  - `-b, --block BLOCK` (`string`, default: `REX_BLOCK` if live, else focused block of default window): Send to block `BLOCK`.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-h, --help`: Help for `send`.
- **Positional Args:**
  - `TEXT` (optional): Exact text to write; **no newline added**.
- **Stdin/Stdout/Stderr:** If `TEXT` is omitted, reads raw bytes/UTF-8 from stdin and sends them. Stdout and stderr are empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:send_human`). Sending to a `--keep-open` block whose command has exited also succeeds silently with exit `0` (measured: rex 1.0.1 probe, `a_commands.json:q13_send_to_kept_open_exited_block`).
- **`--json` Output Schema:** None (`--json` not supported in Rex help).
- **Error Cases & Exit Codes:** Invalid flags → `2` (verified). Target not found → `3`, no server → `4` (§1.5 mapping; not probed for `send`). Target not a terminal (`conflict`) → `1` by the §1.5 mapping (not probed).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `com.superlogical.terminal.write` (`com.superlogical.terminal.write.txt`, `args: { data }`) via `block.method` (`block.method.txt`). The exact method Rex calls is inferred (unverified).
- **Kore Equivalent:** `kore send`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`commands.rs`: Takes required positional `target` first (`kore send <target> [text]`) instead of `-b/--block` + optional `[TEXT]`; has extra flags `--enter`/`--submit`, `--raw`, `--node`; lacks `-b`, `-s`, `-w` and `KORE_BLOCK` defaulting; calls `POST /api/v2/blocks/input`; accepts the global `--json` and prints the raw response (Rex `send` has no `--json`).

---

#### A.7 `rex send-key`
- **Usage:** `rex send-key KEY... [flags]`
- **Flags:**
  - `-b, --block BLOCK` (`string`, default: `REX_BLOCK` if live, else focused block of default window): Send to block `BLOCK`.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `--action ACTION` (`enum`: `press`, `release`, `repeat`; default: unset = a press followed by a release for each key): Send one `ACTION` for each key.
  - `-h, --help`: Help for `send-key`.
- **Positional Args:**
  - `KEY...` (required, ≥ 1): Rex key binding syntax (`ctrl+c`, `shift+left`, `enter`, `ctrl+[KeyQ]`, `[Slash]`). Modifiers joined with `+`; `client.key.txt` names `shift`, `ctrl`, `alt`, `super` (Command on a Mac). Whether `cmd` is accepted as an alias is unverified. Letter key names are case-insensitive (`G` types lowercase `g`; use `shift+g` for uppercase `G`, per `rex-agent-guide.md`). A bracketed name selects a physical key. Printable keys are interpreted with a US layout.
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:send_key_human`, `b_exit_codes.json:send_key_upper_G`).
- **`--json` Output Schema:** None (`--json` not supported in Rex help).
- **Error Cases & Exit Codes:** Missing `KEY` or invalid `--action` → `2` (bad command line, verified). An unknown key name is a command-line error: `Error: invalid key "NotARealKeyXYZ": unknown key "NotARealKeyXYZ"` plus usage, exit `2` (measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_send_key_unknown`). `G` is accepted with exit `0` (measured: rex 1.0.1 probe, `b_exit_codes.json:send_key_upper_G`; the probe did not capture which character it typed). Target not found → `3`, no server → `4` (§1.5 mapping).
- **Rex API Method(s):** Inferred (unverified): `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `block.event` (`block.event.txt`) with `event: { type: "key", payload: {...} }`, which goes straight to the block and bypasses Lua key bindings. The key payload fields `key`, `mods`, `consumed_mods`, `text`, `unshifted_codepoint`, `composing`, `action` come from `client.key.txt`; that `block.event` key payloads use the same shape is assumed.
- **Kore Equivalent:** `kore send-key`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`commands.rs`: Takes required positional `target` first (`kore send-key <target> <keys...>`); uses tmux-style key names (`C-c`, `BSpace`, `PgUp`, `M-x`) translated client-side to raw VT bytes instead of Rex's `+`-joined syntax (`ctrl+c`, `shift+g`, `[KeyQ]`) and structured `block.event` key events; lacks `-b`, `-s`, `-w`, `--action`; passes any single character through literally, so `G` types uppercase `G` (Rex: lowercase `g`); an unknown key name fails with `unknown key '<key>'`, which `exit.rs` classifies as `1` (Rex: `2`, measured); sends raw bytes via `POST /api/v2/blocks/input`, so there are no press/release events; accepts the global `--json` (Rex `send-key` has no `--json`).

---

#### A.8 `rex capture`
- **Usage:** `rex capture [flags]`
- **Flags:**
  - `-b, --block BLOCK` (`string`, default: `REX_BLOCK` if live, else focused block of default window): Select block `BLOCK`.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `--format FORMAT` (`enum`: `text`, `html`, `vt`; default `text`): Output format (`text` plain text, `html` inline-styled HTML, `vt` terminal escape sequences).
  - `--trim` (`bool`, default `false`): Remove trailing blank lines (help). The API's `trim` argument removes spaces from the end of each line (`com.superlogical.terminal.format.txt`); whether the CLI also strips trailing blank lines client-side is unverified.
  - `--unwrap` (`bool`, default `false`): Join soft-wrapped lines.
  - `-h, --help`: Help for `capture`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Stdin unused. Prints the screen plus scrollback to stdout. A terminal keeps about 64 MiB of scrollback (~100,000 lines of plain text at 80 columns), dropping the oldest lines. Output **always ends with a newline**. Large output is read in pages: `com.superlogical.terminal.format` returns at most `max_bytes` (capped at 960 KiB) and an `id` for the rest, read with `blob_read` (derived from API docs).
- **Measured output:** the default `text` format printed the prompt lines and command output as plain text, hard-wrapped at the terminal width (80 columns), ending with the current prompt line and a final newline (measured: rex 1.0.1 probe, `a_commands.json:capture_human`).
- **`--json` Output Schema:** None (`--json` not supported in Rex help).
- **Error Cases & Exit Codes:** Invalid `--format` → `2` (bad command line, verified, assuming the CLI validates the enum). `--ansi` is not a Rex flag: `Error: unknown flag: --ansi`, exit `2` (measured: rex 1.0.1 probe, `a_commands.json:capture_ansi`). Block not found → `3` with `Error: block target "<query>" not found` (measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_capture`). Block not a terminal: (unverified: derive from live rex). No server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `com.superlogical.terminal.format` (`com.superlogical.terminal.format.txt`) with `max_bytes` pagination + `com.superlogical.terminal.blob_read` (`com.superlogical.terminal.blob_read.txt`) until `eof: true`.
- **Kore Equivalent:** `kore capture`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`commands.rs`: Requires positional `target`; uses `-n/--lines` (default `200`, truncated!), `--ansi`, `--screen`, `--node`; lacks `-b`, `-s`, `-w`, `--format` (`text|html|vt`), `--trim`, `--unwrap`, full scrollback + `blob_read` pagination; calls `GET /api/v2/blocks/capture`; adds a trailing newline only when output is non-empty (Rex: always); accepts the global `--json` (Rex `capture` has no `--json`).

---

#### A.9 `rex kill`
- **Usage:** `rex kill SESSION... [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** `SESSION...` (required, ≥ 1): Session label, full ID, or ID suffix. **Atomic resolution:** resolves *every* session before destroying any, so one mistyped name changes nothing.
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr are empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:kill_human`, `session_kill_human`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `SESSION` → `2` (bad command line, verified). A session that is not found changes nothing (verified) and exits `3` with `Error: session target "<query>" not found` (measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_kill`). An ambiguous session exits `3` and lists the candidates (measured: rex 1.0.1 probe, `b_exit_codes.json:ambiguous_kill`; format in §1.3).
- **Rex API Method(s):** Inferred: `target.resolve` (`target.resolve.txt`, `kinds: ["session"]`, one query per argument), then `session.destroy` (`session.destroy.txt`) for each resolved session. Whether Rex attaches first is unverified.
- **Kore Equivalent:** `kore kill`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`commands.rs`: Kills a **single terminal block** (`kore kill <target>` via `POST /api/v2/blocks/kill`), NOT sessions; does not accept multiple `SESSION...` args or do atomic pre-resolution; has `--node` (**[Kore-only]**); prints `killed <target>` to stdout (Rex prints nothing); accepts the global `--json`.

---

#### A.10 `rex open` (multicall alias: `rex-open`)
- **Usage:** `rex open URL|FILE... [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** `URL|FILE...` (required, ≥ 1): Rex checks every path before opening anything (`rex-agent-guide.md`). An argument that names an existing local file is a file (even if it looks like a URL); a directory is an error; anything else that starts with a scheme (`https:`, `mailto:`, etc.) is a URL. Handling of an argument that is neither is unverified.
- **Behavior:**
  - Opens URLs/files on the computer running the target Rex client app.
  - `localhost` URLs are automatically port-forwarded to the client's machine first.
  - Files are transferred through the terminal/server to the client machine and opened in its default app.
  - Client selection order: `-C` / `REX_CLIENT` → client owning `REX_BLOCK` → client owning focused block of default window → sole connected `app` client. Fails listing clients if multiple apps are connected and none matched.
  - Arguments open in order; first failure stops the rest.
  - Also installed as `rex-open` (`kore-open`), which does the same as `rex open`, for tools that need `$BROWSER` to be one program name (`export BROWSER=rex-open`). A Rex terminal sets `BROWSER=rex-open` for its programs unless `BROWSER` is already set or `REX_BROWSER=off` is in the server's environment.
  - Needs Remote Control in the app; an app that predates `rex open` answers that the action is not supported (`rex-agent-guide.md`).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout on success: (unverified: derive from live rex; no probe had an app client connected). `-v` shows which app was used and why (stream presumably stderr; with no app client, `open -v` printed only the error).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing argument → `2` (bad command line, verified). No app client connected → `3`, for a URL and for an existing local file alike, with nothing on stdout and `Error: client target default not found: no app client is connected` (measured: rex 1.0.1 probe, `e5_open_and_do.json:open_url_no_app_client`, `open_file_no_app_client`). Directory argument, client refusal, `not_supported`, several apps with none selected (fails with a list of clients): exit codes (unverified: derive from live rex); see §1.5.
- **Rex API Method(s):** Inferred (unverified): `target.resolve` (`target.resolve.txt`, client kind), `client.list` (`client.list.txt`), `client.perform` (`client.perform.txt`) with a client open action, plus a forward for `localhost` URLs and a download through the terminal for files. The client action name is unverified.
- **Kore Equivalent:** `kore open` (and `kore-open` multicall symlink)
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`net_cmds.rs`: Accepts only a single `url: String`; calls `POST /api/v2/open-url`, documented as a broadcast to connected browser/workbench clients, and prints `broadcast open-url: <url>`; does not support multiple args, local file download/open, automatic `localhost` forwarding, `-C` client targeting (no `-C` flag exists), client ownership lookup, or `kore-open` multicall mode.

---

#### A.11 `rex cp`
- **Usage:** `rex cp [-r] SOURCE... DEST [flags]`
- **Flags:**
  - `-r, --recursive` (`bool`, default `false`): Copy directories and everything in them.
  - `--progress` (`bool`, default `false`): Show transfer progress on stderr.
  - `-s, --session SESSION` (`string`, default: caller/default session): Keep the temporary `fs` block in session `SESSION`.
  - `-h, --help`: Help for `cp`.
- **Positional Args:**
  - `SOURCE...` (required, ≥ 1) and `DEST` (required): Exactly one side must be remote (`:path` using `-S`/default server, or `HOSTLABEL:path` where `HOSTLABEL` is a known host in `hosts list`; unknown prefixes before `:` are treated as local paths). Remote paths without leading `/` are relative to remote home directory (`~` also means remote home; Windows paths `:/C:/data` and `:\data` supported). Globs `*`, `?`, `[...]` supported on remote sources.
- **Behavior:**
  - Follows `cp` rules: an existing directory destination receives the sources inside it; otherwise there must be one source, which takes the destination's name; a destination ending in `/` must be a directory. A file replaces a file without asking. A directory merges into an existing one and leaves files that were not sent. A file where a directory is, or the reverse, stops the copy before anything changes.
  - Atomic staging: nothing appears at destination until entire copy arrives (unless error explicitly reports partial update).
  - Does not copy between two hosts or between two local paths.
  - Preserves permissions and mtimes, not ownership. Follows symlink sources; preserves symlinks inside directories; skips special files inside directories; errors on special files (device/FIFO/socket) or zero-size pseudo-files (`/proc`) named directly.
  - Creates a temporary `fs` block on the server in `SESSION` and closes it afterward. A server started with `--no-fs` does not offer one; a host with no session cannot be used until one is created (`rex-agent-guide.md`).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr are empty on success: uploading a file, downloading it back (the contents matched), uploading a directory with `-r`, and downloading a remote glob `:dir/*.txt` into a local directory (which received `a.txt` and `b.txt`) all printed nothing and exited `0` (measured: rex 1.0.1 probe, `e4_cp.json:cp_upload_file`, `cp_download_file`, `cp_downloaded_matches`, `cp_upload_dir_r`, `cp_download_glob`, `cp_download_glob_files`). `--progress` and errors go to stderr.
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Bad command line → `2` (verified). Measured (rex 1.0.1 probe, `e4_cp.json`):
  - A directory source without `-r` is a command-line error, exit `2`, with the usage block: `Error: <path>: is a directory; copying one needs recursion` (`cp_upload_dir_without_r`).
  - A missing local source exits `1`: `Error: stat <path>: no such file or directory` (`cp_missing_local_src`).
  - A missing remote source exits `1`, not `3`, although the message says not found: `Error: not found: stat <remote-home>/<name>: no such file or directory`. The remote path is shown resolved against the remote home directory (`cp_missing_remote_src`).
  - A remote glob that matches nothing exits `1`: `Error: not found: <remote-home>/<dir>/*.nomatch matches nothing` (`cp_unmatched_glob`).

  Exit codes for both-sides-local/remote, several sources into a non-directory, file/directory mismatch, special-file source, no session on the host, a `--no-fs` server, and transfer failures are not in help (unverified: derive from live rex); see §1.5.
- **Rex API Method(s):** Inferred (unverified): host label lookup (the local hosts list), `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.new_block` (`session.new_block.txt`) for a `com.superlogical.fs` block (exact flavor string unverified), then `com.superlogical.fs.upload_begin` / `com.superlogical.fs.download_begin`, which move a tar over a `rex.data.bytes.v1` data stream, `data.connect` (`data.connect.txt`), `block.close` (`block.close.txt`).
- **Kore Equivalent:** `kore cp`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`net_cmds.rs`: Accepts only single `src` and `dst` (single files); only supports `:path` (not `HOSTLABEL:path`); lacks `-r/--recursive`, `--progress`, `-s/--session`, multiple sources, globbing, symlinks, permission/mtime preservation, atomic staging, and the `fs` block protocol; has `--node` (**[Kore-only]**); uses `GET /api/v2/fs/readb` and `POST /api/v2/fs/upload` directly; prints `downloaded ...`/`uploaded ... (N bytes)` to stdout (Rex prints nothing, measured), and with `--json` a Kore-only `{ ok, direction, remote, local, bytes }` object (Rex `cp` has no `--json`). A missing local source exits `1`, matching Rex.

---

#### A.12 `rex forward` (alias: `fwd`)
- **Usage:** `rex forward [command] [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** None (command group; prints help without subcommand).
- **Kore Equivalent:** `kore forward` (alias `fwd`)
- **Kore Status:** `exists-but-differs` (alias `fwd` matches; bare `kore forward` runs `list` instead of printing help; subcommands are `list`, `add`, `rm` instead of `new`, `open`, `share`, `ssh-agent`, `ls`, `close`).

##### A.12.1 `rex forward new`
- **Usage:** `rex forward new (-L|-R) ([bind_address:]port|socket):(host:hostport|socket)... [flags]`
- **Flags:**
  - `-L, --local stringArray` (`string[]`, repeatable): Listen locally on `[bind_address:]port` or Unix socket path, connect to `host:hostport` or Unix socket from server. Default bind address `127.0.0.1`; `*` binds all interfaces; port `0` picks free port.
  - `-R, --remote stringArray` (`string[]`, repeatable): Listen on server on `[bind_address:]port` or Unix socket path, connect to `host:hostport` or Unix socket from local machine.
  - `-s, --session SESSION` (`string`, default: caller/default session): Keep the tunnel blocks in session `SESSION`.
  - `-h, --help`: Help for `new`.
- **Positional Args:** None (specs passed via `-L`/`-R`, each repeatable; all forwards share this process's lifetime). A spec part containing `/` is a Unix socket path (a local path may be relative or `~/`; a server path must be absolute or `~/...`; no path may contain `:`; Unix sockets are unsupported on a Windows machine at either end, which can still hold the TCP end).
- **Behavior:** Runs in foreground until interrupted or all its tunnel blocks are closed (`forward close`), then closes its blocks (which signals count as an interrupt is unverified). Reconnects when the server connection drops (same blocks; open TCP connections are reset). Takes over matching blocks left by a killed `forward new` from this machine (`-R` port `0` always gets a new port; a server socket is matched by its path as typed; blocks a client on another machine may come back for are left alone). A listening socket is created owner-only with missing parent directories, removed when the forward closes, and replaces a stale socket nothing listens on; a socket in use or any other file makes the forward fail.
- **Stdin/Stdout/Stderr:** Stdin unused. Prints nothing to stdout. With verbose logging, stderr carries log lines in the form `<date> <time> <LEVEL>  <message> key=value...` (measured: rex 1.0.1 probe, `e3_forward.json:forward_new_process`; the entry does not record the command line or the `-v` count). For one `-L` and one `-R` forward the probe saw, in order: `DEBUG created a tunnel block forward="-L <spec>" block=block:<uuid>` for each spec, `INFO  forwarding listen=<addr> to=<addr> via=<server endpoint>` for `-L` and `INFO  forwarding listen=<addr> on=<server endpoint> to=<addr>` for `-R`, `DEBUG relay opened stream ...` / `DEBUG relay ended ...` per connection, and on `forward close --all` from another process `WARN  the forward's block was closed on the server, so the forward stopped forward="<spec>" block=block:<uuid>` for each spec. A TCP connection through the `-L` forward reached its target (measured: `e3_forward.json:forward_local_http_check`, HTTP `200`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** A session that does not exist → `3`, nothing on stdout, `Error: session target "<query>" not found` (measured: rex 1.0.1 probe, `e3_forward.json:forward_new_bad_session`). A session destroyed while running → `3` (verified, help). Once `forward close` has closed all its tunnel blocks, `forward new` exits `0` (measured: rex 1.0.1 probe, `e3_forward.json:forward_new_process`, after `forward_close_all`). A malformed spec is a command-line error, exit `2`, with the usage block: `Error: forward "not-a-spec": want [bind_address:]port:host:hostport, [bind_address:]port:socket, socket:host:hostport or socket:socket` (measured: rex 1.0.1 probe, `e3_forward.json:forward_new_bad_spec`). Bad command line → `2` (verified); whether a missing `-L`/`-R`, a colon in a socket path, or a Unix socket on Windows count as command-line errors, and the codes for bind failure or a socket in use, are (unverified: derive from live rex); see §1.5.
- **Rex API Method(s):** Inferred (unverified): `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.list_blocks` (`session.list_blocks.txt`), `com.superlogical.tunnel.info` (`com.superlogical.tunnel.info.txt`), `session.new_block` (`session.new_block.txt`) for blocks of the `com.superlogical.tunnel` creator, run as `dial` (`-L`) or `listen` (`-R`) tunnels per `com.superlogical.tunnel.info.txt` (exact flavor strings unverified; derive from `block_creator.list`), `session.own_block` (`session.own_block.txt`), `data.connect` (`data.connect.txt`), `block.close` (`block.close.txt`).
- **Kore Equivalent:** `kore forward new`
- **Kore Status:** `missing` (current Kore has `kore forward add <listen_port> <target_host:port> [--node]`, which creates a daemon-side TCP tunnel via `POST /api/v2/tunnels` and returns immediately; no client-relayed `-L`/`-R`, Unix sockets, `-s`, or foreground lifetime).

##### A.12.2 `rex forward open`
- **Usage:** `rex forward open [flags] (URL | [host:]port | BLOCK)`
- **Flags:**
  - `-b, --bind ADDRESS` (`string`, default `127.0.0.1`): Listen on `ADDRESS` (`*` means every interface).
  - `-p, --port PORT` (port number; help shows no `(default ...)`, but says "by default ... a free port"; `0` picks a free port): Listen on `PORT`.
  - `-s, --session SESSION` (`string`, default: default session): Keep the forward's block in `SESSION`. When the target is a terminal block, the forward is kept in that terminal's session and `--session` says which session to look for the terminal in.
  - `--url-only` (`bool`, default `false`): Print the rewritten URL without opening it in a browser.
  - `-h, --help`: Help for `open`.
- **Positional Args:** `URL | [host:]port | BLOCK` (required): A URL (e.g. `http://localhost:8080/app`, `postgres://db/app`), `host:port`, or a port (the server's localhost). A target without a scheme is http; a URL without a port uses its scheme's usual port. An argument that reads as a URL, `host:port` or port is always taken as one; otherwise it is a terminal block (ID or label as `block ls` shows), forwarded to the port a program still attached to the terminal listens on and opened as http (inferred method: `com.superlogical.terminal.ports`). If the terminal's programs listen on several ports, it lists them and forwards none.
- **Stdin/Stdout/Stderr:** Once listening, prints the target's URL with host and port changed to where the forward listens, then opens it: an http/https URL goes to `$BROWSER` if set (colon-separated commands, `%s` = URL), any other URL or one `$BROWSER` cannot open goes to the system handler. With `--url-only` the URL is only printed. Runs in the foreground until interrupted or closed with `forward close`. Measured: for `http://127.0.0.1:<port>/hello` the printed line was `http://localhost:<new-port>/hello`, so the host becomes `localhost`, not the bind address; the path is kept. Both `--url-only` and the browser-opening form printed that one line, nothing on stderr, were still running when the probe stopped them, and then exited `0` (measured: rex 1.0.1 probe, `e3_forward.json:forward_open_url_only`, `forward_open_browser_echo`; the entries do not record which signal the probe sent or the `$BROWSER` value).
- **`--json` Output Schema:** None. `--json` is not a flag: `forward open --json` fails with `Error: unknown flag: --json` plus usage `rex forward open [flags] (URL | [host:]port | BLOCK)`, exit `2` (measured: rex 1.0.1 probe, `e3_forward.json:forward_open_json`).
- **Error Cases & Exit Codes:** Bad command line → `2` (verified). Exit codes for a target block that is not found, zero or several listening ports, bind errors, and session destruction are unverified (`forward new`'s documented `3` for a destroyed session presumably applies, since `open` "runs in the foreground like rex forward new"); see §1.5.
- **Rex API Method(s):** Inferred (unverified): `target.resolve` (`target.resolve.txt`), `com.superlogical.terminal.ports` (`com.superlogical.terminal.ports.txt`), `session.new_block`, `data.connect`, `block.close`.
- **Kore Equivalent:** `kore forward open`
- **Kore Status:** `missing`

##### A.12.3 `rex forward share`
- **Usage:** `rex forward share [flags] (URL | [host:]port)`
- **Flags:**
  - `-b, --bind ADDRESS` (`string`, default `127.0.0.1`): Listen on the server on `ADDRESS` (`*` means every interface, letting other machines connect).
  - `-p, --port PORT` (port number; help shows no `(default ...)`, but says "by default ... a free port"; `0` picks a free port): Listen on the server on `PORT`.
  - `-s, --session SESSION` (`string`, default: default session): Keep the forward's block in `SESSION`.
  - `-h, --help`: Help for `share`.
- **Positional Args:** `URL | [host:]port` (required): A URL (e.g. `http://localhost:3000`), `host:port`, or a port (this machine's localhost). URLs without a port are read as for `forward open`.
- **Stdin/Stdout/Stderr:** Once listening, prints where: the target's URL with host and port changed if the target is a URL, else `host:port`; with `--bind '*'` the host is the server's, as rex reached it. Runs in the foreground until interrupted or closed with `forward close`. Measured with the default bind: for `http://127.0.0.1:<port>/shared` it printed `http://localhost:<new-port>/shared`, nothing on stderr, ran until the probe stopped it, and exited `0` (measured: rex 1.0.1 probe, `e3_forward.json:forward_share`).
- **`--json` Output Schema:** None. `forward share --json` fails with `Error: unknown flag: --json` plus usage `rex forward share [flags] (URL | [host:]port)`, exit `2` (measured: rex 1.0.1 probe, `e3_forward.json:forward_share_json`).
- **Error Cases & Exit Codes:** Bad command line → `2` (verified). Session destroyed → presumably `3` as for `forward new` (unverified). Bind errors: unverified (see §1.5).
- **Rex API Method(s):** Inferred (unverified): `target.resolve`, `session.attach`, `session.new_block` (a `com.superlogical.tunnel` listen block), `com.superlogical.tunnel.info` (`com.superlogical.tunnel.info.txt`), `data.connect`, `block.close`.
- **Kore Equivalent:** `kore forward share`
- **Kore Status:** `missing`

##### A.12.4 `rex forward ssh-agent`
- **Usage:** `rex forward ssh-agent [flags]`
- **Flags:**
  - `--agent PATH` (`string`, default: unset, meaning the socket `SSH_AUTH_SOCK` names where the command runs): Forward the agent listening on socket `PATH` instead (e.g. gpg-agent's ssh socket).
  - `-s, --session SESSION` (`string`, default: default session): Forward the agent to the terminals in `SESSION`.
  - `-h, --help`: Help for `ssh-agent`.
- **Positional Args:** None.
- **Behavior:** Every Rex terminal has its own `SSH_AUTH_SOCK`; while this runs, that socket leads to the caller's agent in every terminal of the session, including ones already open, with no shell restart. When it stops, terminals go back to the server machine's agent, if any. The forward is a tunnel block in the session (`tunnel.info` reports `ssh_agent: true`), listed by `forward ls` and stopped by `forward close`. A session has one forwarded agent at a time; the newest wins and the older command stops. If killed, the session's programs find an agent that does not answer until it is run again (which takes the forward over) or closed. A shell profile that sets `SSH_AUTH_SOCK` itself bypasses the forward. Neither machine may run Windows.
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout output is not described in help (presumably nothing, like `forward new`; unverified).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Bad command line → `2` (verified). Missing `SSH_AUTH_SOCK` without `--agent`, Windows, replacement by a newer forward, session destroyed: exit codes unverified (see §1.5).
- **Rex API Method(s):** Inferred (unverified): `target.resolve`, `session.attach`, `session.new_block` (a `com.superlogical.tunnel` listen block for the SSH agent; option name unverified), `session.own_block`, `data.connect`, `block.close`.
- **Kore Equivalent:** `kore forward ssh-agent`
- **Kore Status:** `missing`

##### A.12.5 `rex forward ls` (alias: `list`)
- **Usage:** `rex forward ls [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-A, --all` (`bool`, default `false`): List forwards in every session.
  - `--json` (`bool`, default `false`): Output forwards as JSON.
  - `-q, --quiet` (`bool`, default `false`): Print IDs only, one per line.
  - `--short` (`bool`, default `true`): Show short IDs (`--short=false` shows full IDs).
  - `-h, --help`: Help for `ls`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Help names the columns `STATE` (`active` while the carrying client is connected, `away` while it is disconnected but may return, `orphaned` once nothing carries it), `DIRECTION` (`client -> server` for `-L`, `server -> client` for `-R`), `LISTEN` and `CONNECT` (address and port, or a Unix socket path); a field the client did not report shows `-`. The full header, in order, is `STATE  ID  DIRECTION  CLIENT  LISTEN  CONNECT  CONNS`; with no forwards the header line is printed alone (measured: rex 1.0.1 probe, `a_commands.json:forward_ls_human`). A forward's ID is its tunnel block's ID (the short ID is the block ID's last 6 hex digits); `CLIENT` shows the carrying client's label (here the machine's host name); `CONNS` is the open connection count. With one `-L` and one `-R` forward running (measured: rex 1.0.1 probe, `e3_forward.json:forward_ls_human`):
  ```
  STATE   ID          DIRECTION         CLIENT  LISTEN            CONNECT           CONNS
  active  <short-id>  client -> server  <host>  127.0.0.1:<port>  127.0.0.1:<port>  0
  active  <short-id>  server -> client  <host>  127.0.0.1:<port>  127.0.0.1:<port>  0
  ```
  With `-q`, one full `block:<uuid>` per line (measured: rex 1.0.1 probe, `e3_forward.json:forward_ls_quiet`). Rex warns about orphans because an orphaned forward listening on the server keeps its port or socket and ends every connection at once; the warning's stream is (unverified: derive from live rex; presumably stderr).
- **`--json` Output Schema:** `{ "forwards": [...] }`; with no forwards `{"forwards": []}` (measured: rex 1.0.1 probe, `a_commands.json:forward_ls_json`). Each forward has `session_id`, `block_id` (the forward's ID), `state` (`active`, ...), `direction`, `client` (client ID), `client_label`, `listen`, `connect` (strings) and `connections` (integer). In JSON `direction` is `local` for `-L` and `remote` for `-R`, where the human table says `client -> server` and `server -> client` (measured: rex 1.0.1 probe, `e3_forward.json:forward_ls_json`):
  ```json
  {
    "forwards": [
      {
        "session_id": "session:<uuid>",
        "block_id": "block:<uuid>",
        "state": "active",
        "direction": "local",
        "client": "client:<uuid>",
        "client_label": "<host>",
        "listen": "127.0.0.1:<port>",
        "connect": "127.0.0.1:<port>",
        "connections": 0
      }
    ]
  }
  ```
  How a field the client did not report appears in JSON (left out or empty), and how `ssh-agent` and Unix-socket forwards appear: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Invalid flags → `2` (verified). Session not found → `3`, no server → `4` (§1.5 mapping; not probed for `forward ls`).
- **Rex API Method(s):** Inferred (unverified): `session.list` (with `-A`), `target.resolve`, `session.list_blocks` (`session.list_blocks.txt`), `com.superlogical.tunnel.info` (`com.superlogical.tunnel.info.txt`), `client.list` (`client.list.txt`).
- **Kore Equivalent:** `kore forward ls` (alias `list`)
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`net_cmds.rs`: Named `forward list` (no `ls` alias); bare `kore forward` also runs it; lists daemon-side `GET /api/v2/tunnels` (`{ tunnels: [...] }`, Rex: `{ forwards: [...] }`) with columns `ID LISTEN TARGET ACTIVE TX/RX` (Rex: `STATE ID DIRECTION CLIENT LISTEN CONNECT CONNS`), printing `(no active tunnels)` when empty (Rex: the header line alone); has `--node` (**[Kore-only]**); lacks `-s`, `-A/--all`, `-q/--quiet`, `--short`, `STATE`/`DIRECTION`, orphan warnings, and tunnel block backing.

##### A.12.6 `rex forward close`
- **Usage:** `rex forward close [FORWARD...] [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `--orphaned` (`bool`, default `false`): Close every orphaned forward in the session.
  - `--all` (`bool`, default `false`): Close every forward in the session.
  - `-h, --help`: Help for `close`.
- **Positional Args:** `FORWARD...` (optional in the usage line): the forwards' IDs as `rex forward ls` shows them, resolved as block targets. Whether IDs are required without `--orphaned`/`--all`, and whether IDs combined with those flags are rejected, is (unverified: derive from live rex).
- **Stdin/Stdout/Stderr:** Stdin unused. `forward close --all` printed nothing to stdout or stderr and exited `0`; the `forward new` process carrying those forwards then stopped with exit `0` (measured: rex 1.0.1 probe, `e3_forward.json:forward_close_all`, `forward_new_process`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Bad command line → `2` (verified). An unknown forward ID → `3`, nothing on stdout, `Error: block target "<query>" not found` (measured: rex 1.0.1 probe, `e3_forward.json:forward_close_not_found`). Session not found → `3`, no server → `4` (§1.5 mapping).
- **Rex API Method(s):** Inferred (unverified): `target.resolve` (`target.resolve.txt`), `session.list_blocks` + `com.superlogical.tunnel.info` (for `--orphaned`/`--all`), `block.close` (`block.close.txt`).
- **Kore Equivalent:** `kore forward close`
- **Kore Status:** `missing` (current Kore has `kore forward rm <id> [--node]`, removing one daemon tunnel via `POST /api/v2/tunnels`; it takes one ID and has no `-s`, `--orphaned`, or `--all`).

---

### Group B: Layout Commands

> **Exit-code and output convention for Groups B and C.** Rex help for the commands in Groups B and C documents no exit codes of its own. The codes below follow the measured §1.5 mapping: a bad command line, including CLI-side validation such as `--ratio` range, → `2`; a target that is not found or ambiguous → `3`; any server API error other than an unknown method, including `bad_request` and `conflict`, → `1`; no server → `4`. Entries cite the probe where it ran that command. Human layouts are measured where cited; Rex help names no columns, so any uncited column list is a proposal.

#### B.1 `rex focus`
- **Usage:** `rex focus TARGET|DIRECTION [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `--wrap` (`bool`, default `false`): Continue from opposite edge/end for directional or `next`/`prev` movement.
  - `-h, --help`: Help for `focus`.
- **Positional Args:** `TARGET|DIRECTION` (required):
  - Directions: `left`, `right`, `up`, `down` (spatial between blocks in active window); `next`, `prev` (layout order between blocks in active window).
  - Target: block or window ID, label, ID suffix, or positive integer (1-based window position). If a target matches both a block and a window, the help says to use a full ID; the resolver returns `ambiguous`.
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:focus_human`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing target → `2`; target not found → `3` with `Error: block or window target "<query>" not found: no block or window matched` (measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_focus`); ambiguous target → `3` (measured for `wait`, `kill` and `session inspect`, which share the resolver; §1.3); session has no windows (`conflict`) → `1` (§1.5 mapping, not probed for `focus`); no server → `4` (§1.5). `--timeout` expiry: (unverified: derive from live rex).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`, `kinds: ["block", "window"]`; how `-w` narrows the kinds is unverified), `session.focus_direction` (`session.focus_direction.txt`), `session.focus_next_pane` (`session.focus_next_pane.txt`), `session.focus_previous_pane` (`session.focus_previous_pane.txt`), `session.focus_block` (`session.focus_block.txt`), `session.focus_window` (`session.focus_window.txt`).
- **Kore Equivalent:** `kore focus`
- **Kore Status:** `exists-but-differs`
  - Current `layout_cmds.rs` (`FocusArgs { target: String }`): one required positional sent verbatim as `{"target": ...}` to `POST /api/v2/layout/focus`; the CLI does not interpret directions itself (the help text names `left|right|up|down|next|prev`). Lacks `-s`, `-w`, `--wrap`, and window targets (position/label/ID). Prints `focused <id>` (Rex prints nothing) and accepts the global `--json` (Rex `focus` has no `--json`).

---

#### B.2 `rex zoom`
- **Usage:** `rex zoom [BLOCK] [flags]`
- **Flags:**
  - `-b, --block BLOCK` (`string`, default: `REX_BLOCK` if live, else focused block of default window): Select block `BLOCK`.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `--on` (`bool`, default `false`): Enable zoom (`zoom: true`).
  - `--off` (`bool`, default `false`): Disable zoom (`zoom: false`).
  - `-h, --help`: Help for `zoom`.
- **Positional Args:** `BLOCK` (optional; may be passed positionally or via `-b`). If omitted: `REX_BLOCK` when it names a live block, else the focused block in the default window. Without `--on`/`--off`, toggles zoom (`zoom` omitted from the `session.zoom_block` request).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success for both `zoom BLOCK` and `zoom --off BLOCK`, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:zoom_human`, `zoom_off_human`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Unknown flag or extra positional → `2`. Both `--on` and `--off`, or both positional `BLOCK` and `-b`: exit code (unverified: derive from live rex; help does not say these conflict); block/window/session not found → `3`; session has no windows (`conflict`) → `1` (§1.5 mapping, not probed for `zoom`); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.zoom_block` (`session.zoom_block.txt`).
- **Kore Equivalent:** `kore zoom`
- **Kore Status:** `exists-but-differs`
  - Current `layout_cmds.rs` (`ZoomArgs { block: Option<String> }`): optional positional `BLOCK` (server defaults to the focused block); toggle-only. Lacks `-b`, `-s`, `-w`, `--on`, `--off`, and `KORE_BLOCK` defaulting. Prints `zoomed <id>` / `unzoomed` (Rex prints nothing); calls `POST /api/v2/layout/zoom`.

---

#### B.3 `rex move`
- **Usage:** `rex move [BLOCK] DIRECTION ANCHOR [flags]`
- **Flags:**
  - `--ratio PCT` (`int` 1..=99, default `50`): Give the moved block `PCT` percent of the resulting split.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-h, --help`: Help for `move`.
- **Positional Args:**
  - 2 args: `DIRECTION ANCHOR` (`BLOCK` defaults to `REX_BLOCK` if visible, else focused block of default window).
  - 3 args: `BLOCK DIRECTION ANCHOR`.
  - `DIRECTION` must be `right`, `left`, `above`, or `below` (mapped to `session.move_block` `direction: horizontal|vertical` + `side: before|after`). Both blocks must be visible and in the same session (may be in different windows).
  - If a block label is also a direction word, identify the block by its full ID or a hex ID suffix (help text).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:move_human`, for `rex move BLOCK below ANCHOR`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Wrong arg count → `2`. `--ratio` outside `1..=99` (help: "PCT must be between 1 and 99") is a CLI-side check → `2`, as measured for `split --ratio 0` (`b_exit_codes.json:bad_arg_ratio_zero`). Invalid `DIRECTION`: presumably `2` (CLI-side), not probed. `BLOCK == ANCHOR` is an API `bad_request`, which exits `1` by the measured mapping (as `swap A A` does, `b_exit_codes.json:bad_arg_swap_same`); not probed for `move`. Block/anchor/session not found or not visible → `3`; window pane limit exceeded (`conflict`) → `1` (§1.5, §1.6); no server → `4`.
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.move_block` (`session.move_block.txt`).
- **Kore Equivalent:** `kore move`
- **Kore Status:** `exists-but-differs`
  - Current `layout_cmds.rs` (`MoveArgs`): signature is `kore move <BLOCK> <TARGET> [--dir right|down|left|up]` with `--dir` defaulting to `right`. Direction is a flag using `up`/`down` instead of the positional `above`/`below`, and `BLOCK` is required. Lacks `--ratio`, `-s`, `-w`, and `KORE_BLOCK` defaulting. Prints the layout tree (or the response with global `--json`; Rex prints nothing); calls `POST /api/v2/layout/move`.

---

#### B.4 `rex swap`
- **Usage:** `rex swap BLOCK OTHER [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-h, --help`: Help for `swap`.
- **Positional Args:** `BLOCK` (required), `OTHER` (required). Both resolved before changing layout; both must be visible and in the same session (may be in different windows). The surrounding layout is unchanged.
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:swap_human`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing args → `2`. `BLOCK == OTHER` is not caught by the CLI; the server rejects it and Rex exits **`1`**, not `2` (measured: rex 1.0.1 probe, `b_exit_codes.json:bad_arg_swap_same`):
  ```
  Error: stream response "control-3" failed: input: validating: block_id and other_block_id must differ (status=400 code=bad_request)
  ```
  Either block not found or detached → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.swap_blocks` (`session.swap_blocks.txt`).
- **Kore Equivalent:** `kore swap`
- **Kore Status:** `exists-but-differs`
  - Current `layout_cmds.rs` (`SwapArgs { block_a, block_b }`): two required positionals, matching Rex's arity. Lacks `-s` and `-w`; whether the daemon swaps across windows is not visible from the CLI source. Prints the layout tree (Rex prints nothing); calls `POST /api/v2/layout/swap`. A server-side 400 for `swap A A` would exit `2` under `exit.rs` (Rex: `1`).

---

#### B.5 `rex resize`
- **Usage:** `rex resize [BLOCK] [flags]`
- **Flags:** `-h, --help` (currently **unimplemented stub** in Rex per `rex-agent-guide.md`: *"In this version, `rex resize` and `rex block new` aren't implemented. Use the API for these tasks."*).
- **Positional Args:** `[BLOCK]` (optional).
- **Stdin/Stdout/Stderr:** In Rex this version, the command is not implemented (agent guide). Its error text and exit code are not measured (see the error cases below). The probe confirms the command takes no scope flags: `rex resize -s SESSION -w WINDOW` fails with `Error: unknown shorthand flag: 's' in -s` and usage `rex resize [BLOCK] [flags]`, exit `2`, before reaching the not-implemented path (measured: rex 1.0.1 probe, `a_commands.json:resize_human`).
- **`--json` Output Schema:** None.
- **Error Cases & Exit Codes:** Unknown flag → `2` (measured, above). The not-implemented path: presumably `Error: command "rex resize" is not implemented` and exit `1`, as measured for `block new` and `block stream` (`e6_block_window_session.json:block_new_terminal`, `block_stream_2s`); `resize` itself was not run that way (unverified: derive from live rex). Note: `session.resize_pane` (`research/rex-api/session.resize_pane.txt`) exists on the server API and takes `{ session_id, direction: "horizontal"|"vertical", before_block_id, after_block_id, ratio }`.
- **Rex API Method(s):** Server API is `session.resize_pane` (`session.resize_pane.txt`).
- **Kore Equivalent:** `kore resize`
- **Kore Status:** `exists-but-differs` (Kore implements resize; Rex does not, so Kore is a superset)
  - Current `layout_cmds.rs` (`ResizeArgs`): `kore resize [BLOCK] [--dir right|down|left|up] [--delta F] [--ratio F]`, calling `POST /api/v2/layout/resize`. `--delta` defaults to `0.05` only when neither `--delta` nor `--ratio` is given; `--ratio` has no default and must lie in (0.0, 1.0). The `--dir`, `--delta`, and `--ratio` flags are **[Kore-only]** extensions beyond Rex's flagless stub. For exact Rex parity, `kore api call session.resize_pane` must also work.

---

### Group C: Resources (`session`, `window`, `block`, `client`)

#### C.1 `rex session`
- **Usage:** `rex session [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `new`, `ls`/`list`, `inspect`, `rename`, `move`, `kill`.
- **Kore Equivalent:** `kore session`
- **Kore Status:** `missing` (no `session` subcommand in `main.rs`; Kore has no session resource. The top-level `kore ls` lists blocks, not sessions.)

##### C.1.1 `rex session new`
- **Usage:** `rex session new [LABEL] [-- COMMAND...] [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex new` (§A.1). Calls `session.create` (`research/rex-api/session.create.txt`).
- **Kore Equivalent:** `kore session new`
- **Kore Status:** `missing`

##### C.1.2 `rex session ls` (alias: `list`)
- **Usage:** `rex session ls [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex ls` (§A.2). Calls `session.list` (`research/rex-api/session.list.txt`).
- **Kore Equivalent:** `kore session ls` (alias `list`)
- **Kore Status:** `missing`

##### C.1.3 `rex session inspect`
- **Usage:** `rex session inspect [SESSION] [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output session information as JSON.
  - `-h, --help`: Help for `inspect`.
- **Positional Args:** `SESSION` (optional; defaults to session containing `REX_BLOCK` → `REX_SESSION` → sole session).
- **Stdin/Stdout/Stderr:** Help: "Show a session and the clients attached to it." Human layout: `key: value` lines, a `clients:` list with one indented line per client (principal display, age, full client ID), a blank line, then a window table with full IDs (measured: rex 1.0.1 probe, `a_commands.json:session_inspect_human`):
  ```
  session: session:<uuid>
  label: alpha
  active-window: window:<uuid>
  windows: 1
  clients:
    uid 0 over unix  0s ago  client:<uuid>

  WINDOW          LABEL            ACTIVE  FOCUSED BLOCK  BLOCKS
  window:<uuid>   Window 89abcdef  true    block:<uuid>   1
  ```
- **`--json` Output Schema:** The `session.view` result plus a top-level `clients` array (measured: rex 1.0.1 probe, `a_commands.json:session_inspect_json`). Top level: `revision` (integer), `session_id`, `label`, `active_window_id` (strings), `windows` (array), `clients` (array). Each window: `window_id`, `label`, `focused_block_id` (strings), `layers` (array of `{ layer_id, kind: "tiled", bounds: [0,0,1,1], layout: { rect, block_id }, blocks: [{ block_id, label, creator_name, flavor, host_id }] }`); `zoomed_block_id` and `tiled_zoomed_block_id` were absent when nothing was zoomed. Each client: `client_id`, `principal { kind, transport, display, remote_addr, uid, gid, pid }`, `info { kind, platform, name, version }`, `connected_at` (RFC 3339 string), `connection_state`. Trimmed example:
  ```json
  {
    "revision": 1,
    "session_id": "session:<uuid>",
    "label": "alpha",
    "active_window_id": "window:<uuid>",
    "windows": [
      {
        "window_id": "window:<uuid>",
        "label": "Window 89abcdef",
        "focused_block_id": "block:<uuid>",
        "layers": [
          {
            "layer_id": "layer:<uuid>",
            "kind": "tiled",
            "bounds": [0, 0, 1, 1],
            "layout": { "rect": [0, 0, 1, 1], "block_id": "block:<uuid>" },
            "blocks": [{ "block_id": "block:<uuid>", "label": "shell", "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell", "host_id": "<uuid>" }]
          }
        ]
      }
    ],
    "clients": [
      {
        "client_id": "client:<uuid>",
        "principal": { "kind": "peer", "transport": "unix", "display": "uid 0", "remote_addr": "@", "uid": 0, "gid": 0, "pid": 4242 },
        "info": { "kind": "cli", "platform": "linux", "name": "rex", "version": "1.0.1" },
        "connected_at": "<RFC 3339 time>",
        "connection_state": "connected"
      }
    ]
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag / extra positional → `2`; session not found → `3` with `Error: session target "<query>" not found` (measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_session_inspect`); ambiguous session → `3` with the candidate list (measured: rex 1.0.1 probe, `b_exit_codes.json:ambiguous_session_inspect`); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.view` (`session.view.txt`), `session.list_clients` (`session.list_clients.txt`).
- **Kore Equivalent:** `kore session inspect`
- **Kore Status:** `missing`

##### C.1.4 `rex session rename`
- **Usage:** `rex session rename [SESSION] LABEL [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:**
  - 1 arg: `LABEL` (targets default session: `REX_BLOCK` → `REX_SESSION` → sole session).
  - 2 args: `SESSION LABEL`.
  - Empty `LABEL` restores server's auto-generated label (`session.set_label.txt`).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:session_rename_human`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `LABEL` or extra positional → `2`. A label over 128 characters: `new` rejects it on the client side with `2` (measured, `b_exit_codes.json:bad_arg_label_too_long`); whether `session rename` checks on the client side (`2`) or leaves it to the API's `bad_request` (`1` by the §1.5 mapping) is (unverified: derive from live rex). Session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` (`session.attach.txt`), `session.set_label` (`session.set_label.txt`).
- **Kore Equivalent:** `kore session rename`
- **Kore Status:** `missing`

##### C.1.5 `rex session move`
- **Usage:** `rex session move [SESSION] (--before S | --after S | --index N) [flags]`
- **Flags:**
  - `--before S` (`string`): Move immediately before session `S` (label or ID, NOT position).
  - `--after S` (`string`): Move immediately after session `S` (label or ID, NOT position).
  - `--index N` (`int`): Move to one-based position `N` (an index past the end moves to the end).
  - `-h, --help`: Help for `move`.
  - **Constraint:** Exactly one of `--before`, `--after`, `--index` is required.
- **Positional Args:** `SESSION` (optional; defaults to `REX_BLOCK` → `REX_SESSION` → sole session; resolved by label/ID, NOT position).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr are empty on success, exit `0`; repeating `session move SESSION --index 1` when the session is already first also prints nothing and exits `0` (measured: rex 1.0.1 probe, `e6_block_window_session.json:session_move_index1`, `session_move_same_pos`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Zero or more than one of `--before`/`--after`/`--index` (help: "Exactly one ... is required") → `2`. `N < 1`: presumably `2`, as `window move --index 0` is rejected by the CLI (`Error: --index must be a positive integer`, `e6_block_window_session.json:window_move_bad_index`); not probed for `session move`. Moving before/after itself: `2` if the CLI checks it, `1` if it reaches the API as `bad_request` (unverified: derive from live rex). Session not found → `3`, nothing on stdout, `Error: session target "<query>" not found` (measured: rex 1.0.1 probe, `e6_block_window_session.json:session_move_not_found`); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.list` (`session.list.txt`, to translate `--after`/`--index` to `before_session_id`), `session.attach_all` / `session.attach`, `session.move` (`session.move.txt`).
- **Kore Equivalent:** `kore session move`
- **Kore Status:** `missing`

##### C.1.6 `rex session kill`
- **Usage:** `rex session kill SESSION... [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex kill` (§A.9). Calls `target.resolve` + `session.destroy` (`research/rex-api/session.destroy.txt`).
- **Kore Equivalent:** `kore session kill`
- **Kore Status:** `missing`

---

#### C.2 `rex window`
- **Usage:** `rex window [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `new`, `ls`/`list`, `inspect`, `focus`, `move`, `rename`, `close`.
- **Kore Equivalent:** `kore window`
- **Kore Status:** `missing` (no `window` subcommand in `main.rs`; the closest Kore command is the [Kore-only] `kore layout`, which prints one split tree)

##### C.2.1 `rex window new`
- **Usage:** `rex window new [-s SESSION] [LABEL] [-- COMMAND...] [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-c, --cwd DIR` (`string`, default: unset): Start terminal in directory `DIR`.
  - `--keep-open` (`bool`, default `false`): Keep terminal open after command exits.
  - `--shell SHELL` (`string`, default: unset): Run `COMMAND` through `SHELL`'s login environment (`none` starts directly).
  - `--interactive` (`bool`, default `false`): Also read shell's interactive startup files.
  - `--env NAME` (`string`, repeatable): Set `NAME=VALUE` or copy `NAME` from caller shell.
  - `--focus` (`bool`, default `true`): Make the new window active (`--focus=false` leaves the current window active and the focused block unchanged; if the session has no active window, the new window becomes active anyway).
  - `--json` (`bool`, default `false`): Output the created window as JSON.
  - `-h, --help`: Help for `new`.
  - No `--label` flag: the window label is the positional `LABEL` (agent guide: "`window new NAME` names the tab").
- **Positional Args:** `[LABEL]` (optional window label; the 128-character limit comes from `session.set_window_label` and is assumed to apply), `[-- COMMAND...]` (optional).
- **Stdin/Stdout/Stderr:** Human output on success is the new window's **full** ID on one line, `window:<uuid>` (measured: rex 1.0.1 probe, `a_commands.json:window_new_human`).
- **`--json` Output Schema:** The `session.new_window` result, passed through with `revision` (measured: rex 1.0.1 probe, `a_commands.json:window_new_json`). `window_id` (string), `block_ids` (array of strings; `.block_ids[0]` is the new terminal, as the agent guide says), `revision` (integer):
  ```json
  {
    "window_id": "window:<uuid>",
    "block_ids": ["block:<uuid>"],
    "revision": 3
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag → `2`; a bad label rejected by the API (`bad_request`) → `1` by the §1.5 mapping (not probed for `window new`); session not found → `3`; max-windows or max-blocks reached → HTTP 409 `conflict`, exit `1`, `Error: stream response "control-<n>" failed: limit reached: the session already has its maximum of 64 windows; close one before opening another (status=409 code=conflict)` (measured: rex 1.0.1 probe, `d_limits.json:max_windows_per_session`; §1.6); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `session.new_window` (`session.new_window.txt`).
- **Kore Equivalent:** `kore window new`
- **Kore Status:** `missing`

##### C.2.2 `rex window ls` (alias: `list`)
- **Usage:** `rex window ls [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-A, --all` (`bool`, default `false`): List windows in every session.
  - `--json` (`bool`, default `false`): Output windows as JSON.
  - `-q, --quiet` (`bool`, default `false`): Print IDs only, one per line.
  - `--short` (`bool`, default `true`): Show short IDs (`--short=false` shows full IDs).
  - `-h, --help`: Help for `ls`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Human table of windows in window order (`window move` help: "the same order shown by window ls"). Columns `#` (one-based position), `LABEL`, `ID` (short ID), `BLOCKS` (count), `ACTIVE` (`*` on the active window, blank otherwise) (measured: rex 1.0.1 probe, `a_commands.json:window_ls_human`):
  ```
  #  LABEL            ID          BLOCKS  ACTIVE
  1  Window 89abcdef  <short-id>  1
  2  win-two-renamed  <short-id>  1
  3  win-three        <short-id>  1       *
  ```
  With `-q`, prints window IDs one per line (format not probed).
- **`--json` Output Schema:** For one session, the whole `session.view` result, not a bare window list: `revision`, `session_id`, `label`, `active_window_id`, `windows` (same shape as `session inspect --json` in §C.1.3, without `clients`) (measured: rex 1.0.1 probe, `a_commands.json:window_ls_json`). The shape with `-A`: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag / any positional → `2`; `-s` together with `-A`: exit code (unverified: derive from live rex; help does not say they conflict); session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (or `session.list` for `-A`), `session.view` (`session.view.txt`).
- **Kore Equivalent:** `kore window ls` (alias `list`)
- **Kore Status:** `missing`

##### C.2.3 `rex window inspect`
- **Usage:** `rex window inspect [WINDOW] [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `--json` (`bool`, default `false`): Output window information as JSON.
  - `-h, --help`: Help for `inspect`.
- **Positional Args:** `WINDOW` (optional; defaults to window holding `REX_BLOCK` → active window of default session).
- **Stdin/Stdout/Stderr:** Help: "Show the details of a window." Human layout: `key: value` lines, a blank line, then a block table with full IDs (measured: rex 1.0.1 probe, `a_commands.json:window_inspect_human`):
  ```
  window: window:<uuid>
  session: session:<uuid>
  label: Window 89abcdef
  active: false
  focused-block: block:<uuid>
  zoomed-block: -
  blocks: 1

  BLOCK         LABEL  FLAVOR                           FOCUSED
  block:<uuid>  shell  com.superlogical.terminal.shell  true
  ```
- **`--json` Output Schema:** The `session.view` window object with `session_id` added at the top: `session_id`, `window_id`, `label`, `focused_block_id` (strings), `layers` (array, same shape as in §C.1.3). No wrapper key; `zoomed_block_id` and `tiled_zoomed_block_id` were absent when nothing was zoomed (measured: rex 1.0.1 probe, `a_commands.json:window_inspect_json`).
- **Error Cases & Exit Codes:** Unknown flag / extra positional → `2`; window/session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.view` (`session.view.txt`).
- **Kore Equivalent:** `kore window inspect`
- **Kore Status:** `missing`

##### C.2.4 `rex window focus`
- **Usage:** `rex window focus [WINDOW|next|prev] [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `--wrap` (`bool`, default `false`): Wrap `next` and `prev` at the ends.
  - `-h, --help`: Help for `focus`.
- **Positional Args:** `[WINDOW|next|prev]` (optional; defaults to window containing `REX_BLOCK` → active window in default session; `WINDOW` accepts ID, label, 1-based position, or ID suffix; `next`/`prev` move through window order).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout on success: (unverified: derive from live rex; help documents none).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Unknown flag / extra positional → `2`; window/session not found → `3`; session has no windows (`conflict`) → `1` (§1.5 mapping); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach`, `session.focus_window` (`session.focus_window.txt`), `session.focus_next_window` (`session.focus_next_window.txt`), `session.focus_previous_window` (`session.focus_previous_window.txt`).
- **Kore Equivalent:** `kore window focus`
- **Kore Status:** `missing`

##### C.2.5 `rex window move`
- **Usage:** `rex window move [WINDOW] (--before W | --after W | --index N | --to SESSION) [-s SESSION] [flags]`
- **Flags:**
  - `--before W` (`string`): Move immediately before window `W` (within same session, or within `--to` session).
  - `--after W` (`string`): Move immediately after window `W`.
  - `--index N` (`int`): Move to one-based position `N` (an index past the end moves to the end).
  - `--to SESSION` (`string`): Move the window to `SESSION`, keeping its blocks running (placed at the end unless `--before`/`--after`/`--index` also given).
  - `--focus` (`bool`, default `false`): With `--to`, make the window active in its new session.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use source session `SESSION`.
  - `-h, --help`: Help for `move`.
- **Positional Args:** `WINDOW` (optional; defaults to window holding `REX_BLOCK` → active window of default session).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr are empty on success, exit `0`, both for `--index 1` within the session and for `--to SESSION` (measured: rex 1.0.1 probe, `e6_block_window_session.json:window_move_index1`, `window_move_to_s2`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Without `--to`, zero or more than one of `--before`/`--after`/`--index` (help: "exactly one ... is required") → `2`. `--index 0` is rejected by the CLI, exit `2`: `Error: --index must be a positive integer` plus the usage block (measured: rex 1.0.1 probe, `e6_block_window_session.json:window_move_bad_index`). Window not found → `3`, nothing on stdout, `Error: window target "<query>" not found` (measured: rex 1.0.1 probe, `e6_block_window_session.json:window_move_not_found`). With `--to`, more than one placement flag, `--to` equal to the source session (API `bad_request`), or `--focus` without `--to`: exit code (unverified: derive from live rex; help does not document these as errors); source/dest session or window not found → `3`; dest max-windows or block still starting (`conflict`) → `1` (§1.5 mapping; the window limit is measured in §1.6); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.view` (to map `--after`/`--index` to `before_window_id`), `session.move_window` (`session.move_window.txt`) or `session.transfer_window` (`session.transfer_window.txt`).
- **Kore Equivalent:** `kore window move`
- **Kore Status:** `missing`

##### C.2.6 `rex window rename`
- **Usage:** `rex window rename [WINDOW] LABEL [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-h, --help`: Help for `rename`.
- **Positional Args:** 1 arg: `LABEL` (default window: window containing `REX_BLOCK`, else the active window in the default session); 2 args: `WINDOW LABEL`. Empty `LABEL` restores a default made from the window's ID, such as `Window 89abcdef` (`session.set_window_label.txt`).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:window_rename_human`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `LABEL` or extra positional → `2`; label >128 chars or control chars: `2` if the CLI checks it (as `new` does for length), `1` if the API returns `bad_request` (§1.5); which applies is (unverified: derive from live rex); window/session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `session.set_window_label` (`session.set_window_label.txt`).
- **Kore Equivalent:** `kore window rename`
- **Kore Status:** `missing`

##### C.2.7 `rex window close`
- **Usage:** `rex window close WINDOW... [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-h, --help`: Help for `close`.
- **Positional Args:** `WINDOW...` (required, ≥ 1): Windows to close. Whether all are resolved before any closes (as `kill` documents) is (unverified: derive from live rex; `rex_window_close.txt` says only "Close windows").
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr empty on success, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:window_close_human`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `WINDOW` → `2`; any window/session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `session.close_window` (`session.close_window.txt`).
- **Kore Equivalent:** `kore window close`
- **Kore Status:** `missing`

---

#### C.3 `rex block`
- **Usage:** `rex block [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `new`, `ls`/`list`, `inspect`, `focus`, `types`, `send`, `send-key`, `capture`, `zoom`, `move`, `swap`, `stream`, `call`, `rename`, `close`.
- **Kore Equivalent:** `kore block`
- **Kore Status:** `missing` (no `block` subcommand in `main.rs`. Kore's top-level `send`, `send-key`, `capture`, `zoom`, `move`, `swap` exist but take a required positional `TARGET` or differ as described in §A and §B.)

##### C.3.1 `rex block new`
- **Usage:** `rex block new FLAVOR [flags]`
- **Flags:** `-h, --help` only. The agent guide says `rex block new` is not implemented in this version.
- **Positional Args:** `FLAVOR` (required).
- **Stdin/Stdout/Stderr:** Not implemented in rex 1.0.1. `rex block new com.superlogical.terminal.shell` fails with nothing on stdout, `Error: command "rex block new" is not implemented` on stderr, no usage block, exit **`1`** (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_new_terminal`). The exit is `1` because the command line is valid; the stub fails like any other runtime error, which §1.5 maps to `1`, and `2` is kept for command lines the CLI rejects. Underlying server API is `session.new_block` (`research/rex-api/session.new_block.txt`), which creates a detached block and returns `{ block_id, revision }`.
- **`--json` Output Schema:** None in Rex help (if implemented later, match `session.new_block.txt`).
- **Error Cases & Exit Codes:** Missing `FLAVOR` → `2`. Any valid command line → `1` with the not-implemented error (measured, above). Kore parity: a Kore that does implement `block new` is a superset; a Kore stub must print the same error and exit `1`.
- **Rex API Method(s):** Server API: `session.new_block` (`session.new_block.txt`).
- **Kore Equivalent:** `kore block new`
- **Kore Status:** `missing`

##### C.3.2 `rex block ls` (alias: `list`)
- **Usage:** `rex block ls [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: unset): Use window `WINDOW`. Help says only "use window WINDOW"; that `-w` excludes detached blocks comes from `target.resolve.txt` and is assumed to apply to the listing.
  - `-A, --all` (`bool`, default `false`): List blocks in every session.
  - `--json` (`bool`, default `false`): Output blocks as JSON.
  - `-q, --quiet` (`bool`, default `false`): Print IDs only, one per line.
  - `--short` (`bool`, default `true`): Show short IDs (`--short=false` shows full IDs).
  - `-h, --help`: Help for `ls`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Human table of blocks in `session.list_blocks` order (creation order, not grouped by window). Columns `WINDOW` (the window's one-based position), `ID` (short ID), `FLAVOR`, `LABEL`, `PLACEMENT`, `OWNER` (`-` when unowned) (measured: rex 1.0.1 probe, `a_commands.json:block_ls_human`):
  ```
  WINDOW  ID          FLAVOR                           LABEL  PLACEMENT  OWNER
  1       <short-id>  com.superlogical.terminal.shell  shell  placed     -
  2       <short-id>  com.superlogical.terminal.shell  shell  placed     -
  1       <short-id>  com.superlogical.terminal.shell  shell  placed     -
  ```
  With `-q`, one block ID per line (format not probed).
- **`--json` Output Schema:** The `session.list_blocks` result, passed through: `{ "blocks": [...] }`, each block with `block_id`, `label`, `creator_name`, `flavor`, `host_id`, `placement` (`placed`/`detached`), `window_id` (left out when detached), and `owner` (left out when unowned; absent in every probed block) (measured: rex 1.0.1 probe, `a_commands.json:block_ls_json`):
  ```json
  {
    "blocks": [
      { "block_id": "block:<uuid>", "label": "shell", "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell", "host_id": "<uuid>", "placement": "placed", "window_id": "window:<uuid>" }
    ]
  }
  ```
  How `-A` marks each block's session: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag / any positional → `2`; `-A` together with `-s`/`-w`: exit code (unverified: derive from live rex; help does not say they conflict); session/window not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (or `session.list` for `-A`), `session.list_blocks` (`session.list_blocks.txt`).
- **Kore Equivalent:** `kore block ls` (alias `list`)
- **Kore Status:** `missing` (current Kore lists blocks with top-level `kore ls [--node IP]`, alias `list`; that command has no `-s`, `-w`, `-A`, `-q`, or `--short`).

##### C.3.3 `rex block inspect`
- **Usage:** `rex block inspect [BLOCK] [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `--json` (`bool`, default `false`): Output block information as JSON.
  - `-h, --help`: Help for `inspect`.
- **Positional Args:** `BLOCK` (optional; defaults to `REX_BLOCK` if live, else focused block of default window).
- **Stdin/Stdout/Stderr:** Help: "Show the details of a block, including the methods it has." Human layout (measured: rex 1.0.1 probe, `a_commands.json:block_inspect_human`): `key: value` lines (`block`, `session`, `label`, `creator`, `flavor`, `host`, `placement`, `owner` (`-` when unowned), `window`, `methods: <count>`, `events: <count>`), a blank line, a `METHOD  DESCRIPTION` table in which a method's client actions follow as indented `  action <name>  <title>` rows, a blank line, then an `EVENT` column listing event names. A terminal block showed 20 methods and 15 events:
  ```
  block: block:<uuid>
  session: session:<uuid>
  label: shell
  creator: com.superlogical.terminal
  flavor: com.superlogical.terminal.shell
  host: <uuid>
  placement: placed
  owner: -
  window: window:<uuid>
  methods: 20
  events: 15

  METHOD                  DESCRIPTION
  blob_read               Read a result that was too large for one reply or event, ...
  clear                   Clear the screen and scrollback, ...
    action clear          Clear Terminal
  ...

  EVENT
  bell
  child_exited
  ...
  ```
- **`--json` Output Schema:** The `session.describe_block` result with `session_id` added at the top: `session_id` (string), `block` (object), `api` (object with `methods` and `events`, each keyed by short name) (measured: rex 1.0.1 probe, `a_commands.json:block_inspect_json`). Each `api.methods` entry has `description`, `input_schema`, `output_schema`, and `actions` when the method backs client actions (for `clear`: `[{ name, title, description, category, keywords }]`). Each `api.events` entry is a JSON Schema for the event payload (`type`, `description`, `properties`, `required`, `additionalProperties`). The 20 terminal methods are `blob_read`, `clear`, `clipboard_read`, `download_begin`, `format`, `input_mode`, `list_dir`, `modes`, `ports`, `process`, `program_resume_records`, `program_status`, `pwd`, `reset`, `resize`, `set_theme`, `size`, `title`, `upload_begin`, `write`; the 15 events are `bell`, `child_exited`, `clipboard_written`, `desktop_notification`, `ports_changed`, `process_changed`, `program_resume_changed`, `program_status_changed`, `program_status_removed`, `progress_report`, `pwd_changed`, `selection_copied`, `size_changed`, `title_changed`, `url_clicked`. A `--keep-open` block whose command has exited reports the same shape and `placement: "placed"` (measured: rex 1.0.1 probe, `a_commands.json:q13_block_inspect_kept_open`).
  ```json
  {
    "session_id": "session:<uuid>",
    "block": {
      "block_id": "block:<uuid>",
      "label": "shell",
      "creator_name": "com.superlogical.terminal",
      "flavor": "com.superlogical.terminal.shell",
      "host_id": "<uuid>",
      "placement": "placed | detached",
      "window_id": "window:<uuid>",
      "owner": "client:<uuid>"
    },
    "api": {
      "methods": { "<name>": { "description": "...", "input_schema": {}, "output_schema": {}, "actions": [] } },
      "events": { "<name>": { "type": "object", "description": "...", "properties": {}, "additionalProperties": false } }
    }
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag / extra positional → `2`; block/window/session not found → `3` with `Error: block target "<query>" not found` (measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_block_inspect`); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.describe_block` (`session.describe_block.txt`).
- **Kore Equivalent:** `kore block inspect`
- **Kore Status:** `missing`

##### C.3.4 `rex block focus`
- **Usage:** `rex block focus [BLOCK] [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-h, --help`: Help for `focus`.
- **Positional Args:** `BLOCK` (optional; defaults to `REX_BLOCK` when available, else the current block in the default window; resolved by ID, label, or ID suffix).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout on success: (unverified: derive from live rex; help documents none).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Unknown flag / extra positional → `2`; block/window/session not found → `3`; detached block (`session.focus_block` returns `not_found`) → presumably `3` (a method-level `not_found` was not probed; §1.5); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `session.focus_block` (`session.focus_block.txt`).
- **Kore Equivalent:** `kore block focus`
- **Kore Status:** `missing`

##### C.3.5 `rex block types`
- **Usage:** `rex block types [flags]`
- **Flags** (help lists them in this order):
  - `-h, --help`: Help for `types`.
  - `--json` (`bool`, default `false`): Output block types as JSON.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Human list of block types; layout (unverified: derive from live rex output).
- **`--json` Output Schema:** The agent guide's example `rex block types --json | jq '[.creators[] | {name, flavors: [.flavors[] | {flavor, title}]}]'` confirms `.creators[].name`, `.creators[].flavors[].flavor`, and `.creators[].flavors[].title`. The rest follows `block_creator.list` (`research/rex-api/block_creator.list.txt`); the inner fields of `features` and `api` are abbreviated here:
  ```json
  {
    "creators": [
      {
        "name": "com.superlogical.terminal",
        "title": "Terminal",
        "description": "...",
        "host_id": "<uuid>",
        "features": [],
        "flavors": [
          { "name": "shell", "flavor": "com.superlogical.terminal.shell", "title": "Shell", "description": "...", "options_schema": {} }
        ],
        "api": { "methods": {}, "events": {} }
      }
    ]
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag / extra positional → `2`; no server → `4` (§1.5).
- **Rex API Method(s):** `block_creator.list` (`block_creator.list.txt`).
- **Kore Equivalent:** `kore block types`
- **Kore Status:** `missing`

##### C.3.6 `rex block send`
- **Usage:** `rex block send [TEXT] [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex send` (§A.6). Calls `com.superlogical.terminal.write` (`com.superlogical.terminal.write.txt`).
- **Kore Equivalent:** `kore block send`
- **Kore Status:** `missing`

##### C.3.7 `rex block send-key`
- **Usage:** `rex block send-key KEY... [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex send-key` (§A.7). Calls `block.event` (`block.event.txt`).
- **Kore Equivalent:** `kore block send-key`
- **Kore Status:** `missing`

##### C.3.8 `rex block capture`
- **Usage:** `rex block capture [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex capture` (§A.8). Calls `com.superlogical.terminal.format` + `blob_read`.
- **Kore Equivalent:** `kore block capture`
- **Kore Status:** `missing`

##### C.3.9 `rex block zoom`
- **Usage:** `rex block zoom [BLOCK] [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex zoom` (§B.2). Calls `session.zoom_block` (`session.zoom_block.txt`).
- **Kore Equivalent:** `kore block zoom`
- **Kore Status:** `missing`

##### C.3.10 `rex block move`
- **Usage:** `rex block move [BLOCK] DIRECTION ANCHOR [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex move` (§B.3). Calls `session.move_block` (`session.move_block.txt`).
- **Kore Equivalent:** `kore block move`
- **Kore Status:** `missing`

##### C.3.11 `rex block swap`
- **Usage:** `rex block swap BLOCK OTHER [flags]`
- **Flags / Args / I/O / JSON / Errors / API:** Identical to `rex swap` (§B.4). Calls `session.swap_blocks` (`session.swap_blocks.txt`).
- **Kore Equivalent:** `kore block swap`
- **Kore Status:** `missing`

##### C.3.12 `rex block stream`
- **Usage:** `rex block stream BLOCK [DATA_REF] [flags]`
- **Flags:** `-h, --help` (no extra flags in `rex_block_stream.txt`).
- **Positional Args:** `BLOCK` (required), `[DATA_REF]` (optional, e.g. `terminal`).
- **Stdin/Stdout/Stderr:** Not implemented in rex 1.0.1, although the agent guide names only `resize` and `block new` as unimplemented. The probe ran `block stream` for 2 s: it wrote 0 bytes to stdout, printed `Error: command "rex block stream" is not implemented`, and exited **`1`** (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_stream_2s`; the entry does not record the arguments). Proposal for Kore, if it implements the command: obtain a ticket with `data.connect` (`research/rex-api/data.connect.txt`), open the WebSocket `/api/data`, and relay the stream bytes to stdout.
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `BLOCK` or extra positional → `2` (presumably; help usage). A valid command line → `1` with the not-implemented error (measured, above). Whether the stub resolves `BLOCK` first, so that an unknown block would still exit `3`, is (unverified: derive from live rex).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `data.connect` (`data.connect.txt`) + WebSocket `/api/data`.
- **Kore Equivalent:** `kore block stream`
- **Kore Status:** `missing`

##### C.3.13 `rex block call`
- **Usage:** `rex block call METHOD [ARGS] [flags]`
- **Flags:**
  - `-b, --block BLOCK` (`string`, default: `REX_BLOCK` if live, else focused block of default window): Select block `BLOCK`.
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-h, --help`: Help for `call`.
- **Positional Args:**
  - `METHOD` (required): Block method short name (e.g. `process`, `modes`, `write`, `format`, `title`, `ports`, `size`, `resize`, `reset`, `blob_read`).
  - `ARGS` (optional): JSON object inline, `@path` from file, or `-` from stdin. When omitted, the request sends no arguments (help wording; whether that is an absent field or `{}` on the wire is unverified).
- **Stdin/Stdout/Stderr:** Reads stdin if `ARGS` is `-`. Always outputs JSON result to stdout: **2-space indented when stdout is a TTY, compact single-line when redirected**. With stdout captured the probe got one line (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_call_process`, `block_call_format`):
  - `rex block call -s S -b B process` (no `ARGS`) printed `{"last_exit":null,"child":{"pid":<pid>,"user_id":0,"user":"root","name":"bash","path":"/usr/bin/bash","invoked_path":"/bin/bash","argv0":"-bash","cwd":"<home>"},"foreground":{...same fields...},"home":"<home>"}`.
  - `rex block call -s S -b B format '{"format":"text","trim":true}'` printed `{"content":"<prompt line>"}`.
- **`--json` Output Schema:** There is no `--json` flag; the output is always JSON, matching the invoked block method's `output_schema` (`research/rex-api/block.method.txt` and `com.superlogical.terminal.*.txt`, `com.superlogical.tunnel.info.txt`).
- **Error Cases & Exit Codes:** Missing `METHOD` or extra positional → `2`; block not found → `3`. Measured (rex 1.0.1 probe, `e6_block_window_session.json`):
  - Invalid JSON `ARGS` is a command-line error, exit `2`: `Error: invalid JSON in argument` plus the usage block `rex block call METHOD [ARGS] [flags]` (`block_call_bad_json`).
  - A method the block does not have exits **`1`**, not `3` as `api call` does for an unknown method. The CLI lists the block's methods: `Error: block <short-id> has no method "no_such_method"; methods: blob_read, clear, clipboard_read, download_begin, format, input_mode, list_dir, modes, ports, process, program_resume_records, program_status, pwd, reset, resize, set_theme, size, title, upload_begin, write` (`block_call_unknown_method`).

  A missing required field (`bad_request` from the server) → `1` and creator mismatch (`conflict`) → `1` (§1.5 mapping, not probed for `block call`); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `block.method` (`block.method.txt`).
- **Kore Equivalent:** `kore block call`
- **Kore Status:** `missing`

##### C.3.14 `rex block rename`
- **Usage:** `rex block rename [BLOCK] LABEL [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-h, --help`: Help for `rename`.
- **Positional Args:** 1 arg: `LABEL` (default block: `REX_BLOCK` if live, else focused block of default window); 2 args: `BLOCK LABEL`. Empty `LABEL` restores a default made from the block's ID, such as `Block 89abcdef` (`session.set_block_label.txt`).
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr are empty on success, exit `0` (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_rename`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `LABEL` or extra positional → `2`; label >128 chars or control chars: `2` if the CLI checks it (as `new` does for length), `1` if the API returns `bad_request` (§1.5); which applies is (unverified: derive from live rex); block not found → `3`, nothing on stdout, `Error: block target "<query>" not found` (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_rename_not_found`); window/session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `session.set_block_label` (`session.set_block_label.txt`).
- **Kore Equivalent:** `kore block rename`
- **Kore Status:** `missing`

##### C.3.15 `rex block close`
- **Usage:** `rex block close BLOCK... [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `-h, --help`: Help for `close`.
- **Positional Args:** `BLOCK...` (required, ≥ 1): Blocks to close. Whether all are resolved before any closes is (unverified: derive from live rex; `rex_block_close.txt` says only "Close blocks").
- **Stdin/Stdout/Stderr:** Stdin unused. Stdout and stderr are empty on success, exit `0` (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_close_ok`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `BLOCK` → `2`; a block that is not found → `3`, nothing on stdout, `Error: block target "<query>" not found` (measured: rex 1.0.1 probe, `e6_block_window_session.json:block_close_not_found`); window/session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve`, `session.attach`, `block.close` (`block.close.txt`).
- **Kore Equivalent:** `kore block close`
- **Kore Status:** `missing` (current Kore closes one block via top-level `kore kill <TARGET> [--node IP]`; Rex `kill` ends sessions, not blocks).

---

#### C.4 `rex client`
- **Usage:** `rex client [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `ls`/`list`, `inspect`.
- **Kore Equivalent:** `kore client`
- **Kore Status:** `missing` (no `client` subcommand and no global `-C, --client` in `main.rs`)

##### C.4.1 `rex client ls` (alias: `list`)
- **Usage:** `rex client ls [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: unset = **every session**, does NOT default to caller session): Filter to clients attached to `SESSION` (`-s "$REX_BLOCK"` works).
  - `--all` (`bool`, default `false`): Include CLI clients (`kind: "cli"`) in human/quiet output.
  - `--json` (`bool`, default `false`): Output the server's **full reply** as JSON (always includes CLI clients per `rex_client_ls.txt`).
  - `-q, --quiet` (`bool`, default `false`): Print IDs only, one per line.
  - `--short` (`bool`, default `true`): Show short IDs (`--short=false` shows full IDs).
  - `-h, --help`: Help for `ls`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Human table of connected clients; hides command line clients unless `--all`. Header `LABEL  CLIENT  KIND  PRINCIPAL  AGE  ID`; with only CLI clients connected, the header line is printed alone (measured: rex 1.0.1 probe, `a_commands.json:client_ls_human`). Row format with an app client: (unverified: derive from live rex output).
- **`--json` Output Schema:** Help: "With --json, the output is the server's full reply", so it is the `client.list` result (`research/rex-api/client.list.txt`). The probe confirms it includes CLI clients that the human table hides, each with `client_id`, `info { kind: "cli", platform, name: "rex", version }`, `principal { kind, transport, display, remote_addr, uid, gid, pid }`, `connected_at`, `connection_state`; `session_ids` was absent for clients attached to no session (measured: rex 1.0.1 probe, `a_commands.json:client_ls_json`). `connection_lost_at` is set only while `connection_state` is `lost`; `principal` also has `login_name`, `node`, `path`, `sid`, `tags`, `user_id` when known. Reference shape from the API doc:
  ```json
  {
    "clients": [
      {
        "client_id": "client:<uuid>",
        "connected_at": "2026-09-27T09:30:00Z",
        "connection_state": "connected | lost",
        "connection_lost_at": null,
        "info": { "kind": "app", "platform": "macos", "name": "Rex.app", "version": "1.6.0", "label": "studio" },
        "principal": { "kind": "peer", "transport": "unix", "display": "uid 501", "uid": 501, "gid": 20, "pid": 4242 },
        "session_ids": ["session:<uuid>"]
      }
    ]
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag / any positional → `2`; `-s` session not found → `3`; no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (if `-s`), `client.list` (`client.list.txt`).
- **Kore Equivalent:** `kore client ls` (alias `list`)
- **Kore Status:** `missing`

##### C.4.2 `rex client inspect`
- **Usage:** `rex client inspect [CLIENT] [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output the client and its actions as JSON.
  - `-h, --help`: Help for `inspect`.
- **Positional Args:** `CLIENT` (optional; falls back to `-C` / `REX_CLIENT` → sole connected `app` client).
- **Stdin/Stdout/Stderr:** Help: "Show one client and the actions it offers." Human layout for a CLI client: aligned `key:` / value lines (measured: rex 1.0.1 probe, `a_commands.json:client_inspect_human`):
  ```
  label:      -
  client:     rex 1.0.1
  kind:       cli
  platform:   linux
  principal:  uid 0 over unix
  connected:  6s ago
  state:      connected
  sessions:   -
  id:         client:<uuid>
  ```
  How an app client's actions are listed: (unverified: derive from live rex output).
- **`--json` Output Schema:** The `client.inspect` result. For a CLI client that offers no actions it is `{ "client": { client_id, info, principal, connected_at, connection_state } }` with **no** `actions` key (measured: rex 1.0.1 probe, `a_commands.json:client_inspect_json`). For a client with actions the API doc gives the shape below; each action also has `source` (`file:line`, left out for client-declared actions); `kind` is `client`, `lua`, or `block`:
  ```json
  {
    "client": { /* client object as in client.list */ },
    "actions": [
      { "name": "pane.split", "kind": "client", "title": "Split Pane", "category": "...", "description": "...", "keywords": "...", "repeats": false, "args": { /* JSON Schema */ } }
    ]
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag / extra positional → `2`; client not found → `3`; several app clients and no `-C`/`CLIENT` (`target.resolve` returns `ambiguous`) → presumably `3`, as for ambiguous session and block targets (§1.3; not probed for clients); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`, `kinds: ["client"]`), `client.inspect` (`client.inspect.txt`).
- **Kore Equivalent:** `kore client inspect`
- **Kore Status:** `missing`

---

### Group D: Automation (`events`, `wait`, `api`, `actions`)

> **Exit-code provenance for Groups D and E.** Rex help states only these codes for this group: `wait` (child status, `1` for a terminal that closes without a child exit or whose status is unknown, `3` for a target already closed), `server stop` (`1` when `--if-idle` is refused, `4` when the server is too old for `--if-idle`), `config check` / `config reload` / `keymap` (`1` when a diagnostic is an error), and `hosts check` (always succeeds). The rex 1.0.1 probe measured the general mapping in §1.5: an unknown flag → `2`; not-found and ambiguous targets → `3`; `api call` of an unknown method (`method_not_found`) → `3`; other API errors (`bad_request`, `conflict`, an in-band HTTP 403) → `1`; no server, a connect-phase `--timeout` expiry, HTTP 401/403 when connecting, and a server lost mid-stream → `4`; `wait --for` expiry → `1`; an interrupted `events` → `130`. Codes for `--timeout` expiry after connecting and for the API codes no probe triggered (`not_supported`, `too_large`, a server-reported `timeout`, `client_unavailable`) remain (unverified: derive from live rex exit codes).

#### D.1 `rex events`
- **Usage:** `rex events [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: unset, which follows the whole server; per `session.attach_all.txt`, scope `session` sends every session's events except `block_event`, plus `session_created`, `session_destroyed`, `session_moved`, `tailscale_status_changed`): Follow one session, including custom events emitted by its blocks (does NOT default to caller's session; pass `-s "$REX_BLOCK"`).
  - `--all` (`bool`, default `false`): Follow every server event (`event_scope: "all"`), including `block_event` and client events (`client_joined`, `client_left`, `client_changed`, `client_performed`, `client_script_events_dropped`).
  - `--json` (`bool`, default `false`): Output events as compact newline-delimited JSON (NDJSON).
  - `-h, --help`: Help for `events`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Streams until interrupted or the server disconnects. Flushes stdout after every event. `--timeout` limits connecting and starting event delivery, NOT streaming duration. The default human format is one line per event: local time `HH:MM:SS`, the event name padded to a column (for a session event, the inner name such as `block_created`, not `session_event`), the subject as `…<short-id>` (block, window or session), then details as `key value` pairs with IDs shortened (measured: rex 1.0.1 probe, `a_commands.json:events_3s_human`):
  ```
  12:00:00  client_connected              …<short-id>   uid 0 client …<short-id>
  12:00:00  block_created                 …<short-id>   session …<short-id>
  12:00:00  block_owner_changed           …<short-id>   owner …<short-id> previous none reason create
  12:00:00  window_created                …<short-id>   label ev-temp session …<short-id>
  12:00:00  active_window_changed         …<short-id>   window …<short-id>
  12:00:00  session_view_changed          …<short-id>   revision 37
  12:00:00  client_disconnected           …<short-id>   uid 0 client …<short-id>
  ```
- **`--json` Output Schema:** Each line is the same event JSON object the server sends, compacted onto one line, with two fields: `type` (string) and `payload` (object) (measured: rex 1.0.1 probe, `a_commands.json:events_3s_json`; `c_events.json:samples_by_type`). **No `seq` field** appeared in any of the 538 captured frames or in the `events --json` output, although `session.attach_all.txt` mentions `seq`. Server-level events are top-level types (`session_created`, `session_destroyed`, `client_joined`, `client_left`), so the help example `jq -c 'select(.type == "session_created")'` works. Events inside a session are wrapped once: `{"type":"session_event","payload":{"session_id":"session:<uuid>","event":{"type":"<name>","payload":{...}}}}`. Block events are wrapped twice, with `event.type == "block_event"` and `event.payload = { block_id, creator_name, name, payload }`. Measured payloads (`c_events.json`):

  | Event (`type` or `event.type`) | Payload fields |
  | --- | --- |
  | `client_joined` | `client { client_id, info { kind, platform, name, version }, principal, connected_at, connection_state }` (`info` seen in `e2_disconnect_and_auth.json:events_midstream_server_kill`) |
  | `client_left` | `client_id` |
  | `session_created` | `session { session_id, label }` |
  | `session_destroyed` | `session_id` |
  | `session_event` / `client_connected` | `client_id`, `principal`, `connected_at` |
  | `session_event` / `client_disconnected` | `client_id`, `principal` |
  | `session_event` / `session_label_changed` | `label` |
  | `session_event` / `session_view_changed` | `revision` (integer) |
  | `session_event` / `window_created` | `window_id`, `label` |
  | `session_event` / `window_label_changed` | `window_id`, `label` |
  | `session_event` / `window_closed` | `window_id` |
  | `session_event` / `active_window_changed` | `window_id` |
  | `session_event` / `block_created` | `block_id` |
  | `session_event` / `block_closed` | `block_id` |
  | `session_event` / `block_owner_changed` | `block_id`, `reason` (`create`, `disconnect`), `owner` (new owner client ID, left out when none), `previous` (left out when none) |
  | `session_event` / `block_event` | `block_id`, `creator_name`, `name`, `payload` (below) |

  Measured `block_event` names and inner payloads for `com.superlogical.terminal` (`c_events.json:block_event_samples`): `process_changed` `{ generation, foreground { pid, user_id, user, name, path, invoked_path, argv0, cwd } }`; `title_changed` `{ title, owner { pid, name } }`; `bell` `{}`; `progress_report` `{ state: "set", progress: 55 }`; `program_status_changed` `{ id, record { id, state, progress, app, effective_app, title, updated_at, owner }, reason: "report" }`; `program_status_removed` `{ ids: [..], reason: "prompt" }`; `pwd_changed` `{ pwd: "file://<host>/tmp", owner }`; `child_exited` `{ exit_code }`. Which scope (`-s`, default, `--all`) the probe used for `c_events.json` is not recorded; `--all` is the documented way to receive `block_event` and client events.
- **Error Cases & Exit Codes:** Combining `-s` and `--all`: unspecified in help (unverified). `-s` session not found → `3` (§1.5 mapping). An interrupt ends the stream with `Error: interrupted` on stderr and exit **`130`**, in both human and `--json` mode (measured: rex 1.0.1 probe, `a_commands.json:events_3s_human`, `events_3s_json`). When the server dies mid-stream, the events already printed stay on stdout (4 lines in the probe, the first a `client_joined`), stderr gets `Error: server went away: reading API control: reading control message: failed to get reader: failed to read frame header: EOF`, and the exit is **`4`** (measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:events_midstream_server_kill`; the entry does not record whether `--json` was given, but its stdout lines are JSON).
- **Rex API Method(s):** `target.resolve` (if `-s`), `session.attach` (`session.attach.txt`, when `-s`) or `session.attach_all` (`session.attach_all.txt`, `event_scope: "session"` or `"all"`).
- **Kore Equivalent:** `kore events`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`ws.rs` (`stream_events`): `Command::Events` has per-command `--json` (still lacks `-s/--session` and `--all`). Exits `130` with `Error: interrupted` on Ctrl+C and exits `4` when the server socket closes mid-stream (both matching Rex). Still streams v2.0 WS frames until the v2.1 `{ type, payload }` event envelope lands.

---

#### D.2 `rex wait`
- **Usage:** `rex wait TARGET [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: caller/default session): Use session `SESSION`.
  - `-w, --window WINDOW` (`string`, default: caller/active window): Use window `WINDOW`.
  - `--for DURATION` (`duration`, default: unlimited): Give up after `DURATION` (Go duration syntax, e.g. `30s`, `10m`, `300ms`), exiting `1` (measured, below). Global `--timeout` still limits connect/API requests, NOT wait duration.
  - `--json` (`bool`, default `false`): Output the terminating event payload as one line of JSON.
  - `-h, --help`: Help for `wait`.
- **Positional Args:** `TARGET` (required): ID, label, ID suffix, or 1-based window position (resolves across block/window/session).
- **Behavior:**
  - For a **terminal block**: waits for child process exit (works even with `--keep-open`) and returns `exit_code % 256` (even if `1`/`2`/`3`/`4`). If terminal closes before reporting child exit, or closes just as `wait` starts, or exit code is unknown (`-1`/missing), returns **`1`**.
  - For any other block, a window, or a session: succeeds (`0`) when that resource closes/is destroyed.
- **Stdin/Stdout/Stderr:** Stdin unused. Default stdout empty: a wait on a terminal block whose child exited `0` printed nothing and exited `0` (measured: rex 1.0.1 probe, `a_commands.json:wait_human`). `--json` prints one single-line JSON payload of the terminating event (writes **nothing** to stdout on exit `2` bad CLI). A non-zero child status also prints `Error: exit status <n>` to stderr.
- **`--json` Output Schema:** One compact line holding "the payload that ended the wait" (`rex_wait.txt`). For a terminal block whose child exited `5`, it was `{"exit_code":5,"error":"exit status 5"}`, with exit `5` (measured: rex 1.0.1 probe, `a_commands.json:wait_json`): `exit_code` (integer) and `error` (string). The payload for a child that exits `0`, and for a window, session or non-terminal block: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes (from `rex_wait.txt` unless marked):** Bad command line (missing `TARGET`, invalid `--for`) → `2`, nothing written to stdout; target already closed when `wait` starts → `3` ("reported as not found"; the probe saw `Error: block or window target "block:<uuid>" not found`, `b_exit_codes.json:timeout_wait_for_200ms`); terminal closed before reporting a child exit, block closing just as `wait` starts, or undeterminable child status → `1`; terminal child exited → `status % 256` even when it collides with `1`–`4` (measured for status `5`, `a_commands.json:wait_json`); non-terminal block/window/session closes → `0`. Target not found → `3` (measured: rex 1.0.1 probe, `b_exit_codes.json:not_found_wait`). Ambiguous target → `3` with the candidate list on stderr (measured: rex 1.0.1 probe, `b_exit_codes.json:ambiguous_wait`). The global `--timeout` does not bound the wait: `--timeout 1s` waited about 5 s and exited `0` (measured: rex 1.0.1 probe, `b_exit_codes.json:timeout_global_1s_on_wait`). `--for` expiry exits **`1`**, with and without `--json`: nothing on stdout, `Error: wait timed out after 300ms: context deadline exceeded` on stderr, after about 370 ms, and the target block stays open (measured: rex 1.0.1 probe, `e1_timeouts.json:wait_for_300ms_human`, `wait_for_300ms_json`, `wait_block_still_alive`). The first batch's `--for 200ms` cases hit an already-closed target and measured not-found (`3`), not expiry (§1.5). The code on server disconnect during a wait: presumably `4`, as for `events` (`e2_disconnect_and_auth.json:events_midstream_server_kill`); not probed for `wait` (unverified: derive from live rex).
- **Rex API Method(s):** `target.resolve` (`target.resolve.txt`), `session.attach` / `session.attach_all`, `session.describe_block` (`session.describe_block.txt`), `com.superlogical.terminal.process` (`com.superlogical.terminal.process.txt`).
- **Kore Equivalent:** `kore wait`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`ws.rs` (`wait_block`): Uses `--for DURATION` (Go duration syntax; expiry exits `1`, matching Rex), per-command `--json` emitting `{"exit_code":N,"error":"exit status N"}`, modulo-256 child status normalization (negative/unknown → `1`), and exit `3` for missing/ambiguous targets (`block, window, or session target ... not found: no block, window, or session matched`). Still resolves blocks only until the v2.1 session/window model lands (`-s`, `-w` pending). Has **[Kore-only]** `--node`.

---

#### D.3 `rex api`
- **Usage:** `rex api [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `call`, `list`/`ls`, `describe`.
- **Kore Equivalent:** `kore api`
- **Kore Status:** `exists-but-differs` (current `main.rs` defines `kore api <METHOD> <PATH> [-d, --data JSON]`, a raw HTTP REST client that always pretty-prints the response, rather than `call`/`list`/`ls`/`describe` subcommands over the control API; `kore api list` would be parsed as HTTP method `list` and fail for the missing `PATH`).

##### D.3.1 `rex api call`
- **Usage:** `rex api call METHOD [ARGS] [flags]`
- **Flags:**
  - `-s, --session SESSION` (`string`, default: **none** — does NOT default to caller's session!): Resolve `SESSION` (accepts `$REX_BLOCK`), attach to it before the request, and inject `session_id` into `ARGS` if missing (if `ARGS` already contains `session_id`, it must match `-s`). Without `-s`, a top-level `session_id` in `ARGS` triggers attachment automatically.
  - `-h, --help`: Help for `call`.
- **Positional Args:**
  - `METHOD` (required): Control API method name (e.g. `server.status`, `session.view`, `com.superlogical.terminal.format`).
  - `ARGS` (optional): JSON object inline, `@path` from file, or `-` from stdin. Omitted sends no args.
- **Stdin/Stdout/Stderr:** Reads stdin when `ARGS` is `-`. Always prints JSON result to stdout: **2-space indented when stdout is a TTY, compact single-line when redirected**.
- **`--json` Output Schema:** `api call` has no `--json` flag; its output is always the method result JSON, matching the called method's `Output schema` in `research/rex-api/<METHOD>.txt`.
- **Error Cases & Exit Codes:** Missing `METHOD` or a bad command line → `2`. Measured (rex 1.0.1 probe):
  - Unknown method → `3`: `Error: stream response "control-1" failed: netapi: no handler for method "does.not.exist" (status=404 code=method_not_found)` (`b_exit_codes.json:bad_arg_api_bad_method`).
  - Server-side input validation (`bad_request`, HTTP 400) → `1`, e.g. `session.new_window` without `layout`: `input: validating: layout is required (status=400 code=bad_request)`; `session.new_split` without `layout`: `validating input: validating root: required: missing properties: ["layout"] (status=400 code=bad_request)` (`d_limits.json:max_windows_per_session.api_error`, `max_panes_per_window.api_error`).
  - `conflict` (HTTP 409) → `1`: `session.create` past the session limit (`d_limits.json:max_sessions_per_server.api_error`).
  - No server → `4` (§1.5).
  - An in-band HTTP 403 for a local-only method called over a TCP listener exits `1`, as measured for `config reload` (`e2_disconnect_and_auth.json:http_anon_config_reload`); `api call` of such a method was not probed.
  - HTTP 401/403 while connecting → `4` (§1.5).

  Still proposals (unverified: derive from live rex): invalid JSON `ARGS` (presumably `2`, as `block call` rejects it on the client side, `e6_block_window_session.json:block_call_bad_json`) or a `session_id` mismatch with `-s` (CLI-side `2` or server-side `1`); method-level `not_found` / `session_not_found`; `not_supported` / `too_large` / `client_unavailable`.
- **Rex API Method(s):** `target.resolve` (if `-s`), `session.attach` (if `-s` or `ARGS.session_id`), and arbitrary `<METHOD>` (`research/rex-api/*.txt`).
- **Kore Equivalent:** `kore api call`
- **Kore Status:** `missing` (current Kore `kore api <HTTP_METHOD> <PATH>` is a raw REST client, not Rex control RPC `api call`).

##### D.3.2 `rex api list` (alias: `ls`)
- **Usage:** `rex api list [flags]`
- **Flags:**
  - `-q, --quiet` (`bool`, default `false`): Print method names only, one per line.
  - `--json` (`bool`, default `false`): Output the complete `help.all` JSON document returned by the server.
  - `-h, --help`: Help for `list`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Default prints two separate tables: a `METHOD  DESCRIPTION` table of the server methods (82 in rex 1.0.1), then a blank line, the line `Block methods:`, and a `CREATOR  METHOD  DESCRIPTION` table (measured: rex 1.0.1 probe, `a_commands.json:api_list_human`). With `-q`, method names one per line. With `--json`, full `help.all` JSON.
- **`--json` Output Schema:** The complete `help.all` document (measured: rex 1.0.1 probe, `a_commands.json:api_list_json`), with three top-level keys:
  - `http`: `{ help_path: "/api/help", control_path: "/api/control", data_path: "/api/data", llms_txt_path: "/llms.txt", llms_html_path: "/llms.html" }`.
  - `methods`: array of `{ name, description, invoke: { method }, input_schema, output_schema, request_example, response_example, validation_notes }`; the examples are JSON text in strings, `validation_notes` is an array of strings. 82 entries in rex 1.0.1.
  - `block_types`: array of `{ creator, flavors, methods }`, where each method is `{ name, description, invoke, args_schema, output_schema, validation_notes }`. Rex 1.0.1 lists four creators: `com.superlogical.fs`, `com.superlogical.onboarding`, `com.superlogical.terminal`, `com.superlogical.tunnel`.
- **Error Cases & Exit Codes:** Invalid flags → `2`; no server → `4` (§1.5).
- **Rex API Method(s):** `help.all` (`help.all.txt`).
- **Kore Equivalent:** `kore api list` (alias `ls`)
- **Kore Status:** `missing`

##### D.3.3 `rex api describe`
- **Usage:** `rex api describe METHOD [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output the method's entry from `help.all` as JSON.
  - `-h, --help`: Help for `describe`.
- **Positional Args:** `METHOD` (required): Server API method or block creator method name.
- **Stdin/Stdout/Stderr:** Default prints description, input/output schemas, request/response examples, and validation notes (the exact format of `research/rex-api/*.txt`). With `--json`, prints that method's JSON object from `help.all`.
- **`--json` Output Schema:** The method's entry from the server's `help.all` document, unwrapped: `name`, `description`, `invoke { method }`, `input_schema`, `output_schema`, `request_example` (string), `response_example` (string), `validation_notes` (array of strings) (measured: rex 1.0.1 probe, `a_commands.json:api_describe_session_view_json`). The text format starts with the description, a blank line, then `Method: <name>`, `Input schema:`, `Output schema:`, and the examples and notes (measured: `a_commands.json:api_describe_session_view`; the same format as `research/rex-api/*.txt`). The JSON key for the text format's optional `Local: true`: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Missing `METHOD` → `2`; unknown `METHOD` → presumably `3`, as `api call` of an unknown method is (§1.5; not probed for `describe`); no server → `4` (§1.5).
- **Rex API Method(s):** `help.all` (`help.all.txt`).
- **Kore Equivalent:** `kore api describe`
- **Kore Status:** `missing`

---

#### D.4 `rex actions`
- **Usage:** `rex actions [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output actions as JSON.
  - `-h, --help`: Help for `actions`.
- **Positional Args:** None.
- **Behavior:** With `-C` or `REX_CLIENT`, lists the actions that client offers, as it most recently reported them to the server. Otherwise lists the actions the server offers: those `init.lua` defines with `rex.action`, followed by those of every block type. Human table includes an `ARGS` column where optional argument names end with `?`. Per the agent guide, `rex -C CLIENT actions --json` describes each action's arguments in `.args` as JSON Schema.
- **Stdin/Stdout/Stderr:** Table or JSON to stdout.
- **Measured server listing:** With no `-C` and an `init.lua` that defines no actions, `rex actions` listed 25 block actions, sorted by name, from `com.superlogical.fs.download_begin` to `com.superlogical.tunnel.info`. The human table has columns `NAME`, `TITLE` (blank for methods without a client action title; `Clear Terminal`, `Reset Terminal`) and `ARGS` (argument names, `?` for optional, or `object` when the method takes a free-form object) (measured: rex 1.0.1 probe, `a_commands.json:actions_human`).
- **`--json` Output Schema:** The wrapper is an object, `{ "actions": [...] }` (measured: rex 1.0.1 probe, `a_commands.json:actions_json`). Each action object follows the action schema shared by `client.inspect.txt` and `client.keymap.txt` (`name`, `kind` = `client | lua | block`, `title?`, `category?`, `description?`, `keywords?`, `repeats?`, `source?`, `args?` JSON Schema). The probed block actions carried `name`, `kind: "block"`, `description`, `args`, and, where set, `title`, `category`, `keywords`.
- **Error Cases & Exit Codes:** Invalid flags → `2`; `-C` client not found → `3` (§1.5 mapping); no server → `4` (§1.5).
- **Rex API Method(s):** `target.resolve` + `client.inspect` (`client.inspect.txt`, `.actions`) when `-C`/`REX_CLIENT` is set. For server actions the method is (unverified); `client.keymap` with non-empty `actions` lists "the configuration file's actions ... then each creator's methods and block actions", which matches the help.
- **Kore Equivalent:** `kore actions`
- **Kore Status:** `missing`

---

### Group E: Server Commands (`server`, `config`, `keymap`, `login-server`, `hosts`, `whoami`)

#### E.1 `rex server`
- **Usage:** `rex server [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `run`, `start`, `status`, `logs`, `tailscale`, `stop`, `install`, `uninstall`.
- **Kore Equivalent:** `kore server`
- **Kore Status:** `missing` (current Kore has top-level `kore daemon` and `kore relay` **[Kore-only]** instead of `kore server ...`).

##### E.1.1 `rex server run`
- **Usage:** `rex server run [flags]`
- **Flags (all 28 verbatim from `rex_server_run.txt`):**
  - `--listen ENDPOINT` (`string`, default: local Rex Unix socket, or named pipe on Windows): Primary listen endpoint.
  - `--extra-listen ENDPOINT` (`string`, repeatable): Additional `unix`, `http`, `tailnet`, `tailnet-serve`, or `login-server` listener (no `tailnet-serve`/`login-server` on Windows).
  - `--socket-mode MODE` (`octal`, default `0600`, unavailable on Windows): Unix socket permissions, owner and group bits only.
  - `--allow-anonymous` (`bool`, default `false`): Admit anonymous callers on plain TCP listeners (full access).
  - `--tailnet-allow-identified` (`bool`, default `false`): Admit every identified caller through host's `tailscaled` (default: node owner only).
  - `--tailscaled-socket PATH` (`string`, default: platform socket): Path to `tailscaled` LocalAPI socket.
  - `--tailscale-allow-tailnet-members` (`bool`, default `false`): Allow any tailnet member permitted by ACLs.
  - `--exit-empty` (`bool`, default `false`): Stop when no sessions or control connections remain.
  - `--websocket-origin-pattern PATTERN` (`string`, repeatable): Allow browser WebSockets from cross-origin `PATTERN`.
  - `--block-dir DIR` (`string`, repeatable): Discover executable block plugins in `DIR`.
  - `--block-plugin-reload` (`bool`, default `false`): Reload block plugins after source changes.
  - `--state-dir DIR` (`string`, default: platform state dir): Store persistent server state below `DIR`.
  - `--restore` (`bool`, default `true`): Restore saved sessions (`--restore=false` starts empty and saves nothing).
  - `--no-fs` (`bool`, default `false`): Disable the `fs` block (`cp` refused).
  - `--config PATH` (`string`, default: `REX_CONFIG`, else `rex/init.lua` in config dir): Path to Lua config file.
  - `--max-sessions N` (`int`, default `64`, `0` = unlimited): Max concurrent sessions.
  - `--max-blocks N` (`int`, default `1024`, `0` = unlimited): Max blocks across all sessions.
  - `--max-windows N` (`int`, default `64`, `0` = unlimited): Max windows per session.
  - `--max-panes N` (`int`, default `64`, `0` = unlimited): Max panes per window.
  - `--tailscale` (`bool`, default `false`): Serve API over tailnet as embedded `tsnet` node.
  - `--tailscale-hostname NAME` (`string`, default `rex`): Tailnet device name (`kore` in Kore, or configurable).
  - `--tailscale-control-url URL` (`string`, default: unset): Custom control server URL (e.g. Headscale).
  - `--tailscale-auth-key-file FILE` (`string`, default: unset): One-time auth key file (`-` for stdin).
  - `--tailscale-advertise-tag TAG` (`string`, repeatable): Advertise ACL tag (`tag:name`) on enrollment.
  - `--log-format FORMAT` (`enum`: `text`, `json`; default `text`): Server log format.
  - `--log-level LEVEL` (`enum`: `debug`, `info`, `warn`, `error`; default `info`, or `debug` if `-v` given without `--log-level`): Log verbosity.
  - `--log-max-size SIZE` (`byte-size`, no default shown in help; `0` disables): Empty the log file on stderr before it grows past `SIZE` (e.g. `50MiB`).
  - `-h, --help`: Help for `run`.
  - **[Kore-only] optional flags:** `--bind`, `--host-id`, `--label`, `--runtime-dir`, `--relay`, `--relay-token`, `--peer`, `--join` (all exist today on `kore daemon`); `--mosh-port-range` is a proposal and exists nowhere in kore-cli.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Reads stdin only if `--tailscale-auth-key-file -`. Logs to stderr. Handles SIGINT/SIGTERM (save & stop), SIGHUP (terminal: save & stop; daemon/systemd: log & continue; nohup: ignore; detached via `server start`: reopen log file), SIGPIPE ignored (server keeps running if log reader dies).
- **`--json` Output Schema:** None (logs use `--log-format=json`).
- **Error Cases & Exit Codes:** Unknown flag → `2`. An `http://` `--extra-listen` endpoint without `--allow-anonymous` is a command-line error, exit `2` within about 50 ms, with the usage block after this message (measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:server_run_tcp_without_allow_anonymous`):
  ```
  Error: invalid --extra-listen "http://127.0.0.1:<port>": rex server run: --extra-listen http://127.0.0.1:<port> is a TCP endpoint whose callers Rex cannot identify. Every connection would be admitted anonymously with full access. To serve it anyway: rex server run --extra-listen http://127.0.0.1:<port> --allow-anonymous. For identified remote access: --extra-listen tailnet://:PORT (host tailscaled) or --tailscale (embedded node)
  ```
  With `--allow-anonymous`, such a listener serves ordinary commands (`-S http://127.0.0.1:<port> ls` exited `0`) but refuses local-only methods with an in-band HTTP 403 (§E.2.2) (measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:http_anon_ls`, `http_anon_config_reload`). Other invalid endpoints, an invalid socket mode, bind failure, other startup errors, and the code on signal shutdown: (unverified: derive from live rex).
- **Rex API Method(s):** None (runs the server itself).
- **Kore Equivalent:** `kore server run` (with `kore daemon` kept as **[Kore-only]** alias/entrypoint)
- **Kore Status:** `missing` (current `kore daemon` in `main.rs` has completely different flags: `--bind`, `--host-id`, `--label`, `--runtime-dir`, `--relay`, `--relay-token`, `--peer`, `--join`).

##### E.1.2 `rex server start`
- **Usage:** `rex server start [flags]`
- **Flags:** Same server flags as `server run` **except** omits `--listen`, `--exit-empty`, `--no-fs`, and adds:
  - `--log-max-size SIZE` (default **`50MiB`**, `0` disables).
  - `--env NAME` (`string`, repeatable): Pass `NAME` or `NAME=VALUE` to a newly started server (warns on stderr if server was already running).
  - `--elevated` (`bool`, default `false`, Windows only): Keep administrator rights and admit only elevated programs.
  - `--json` (`bool`, default `false`): Output server information as JSON.
  - `--tailscale-auth-key-file FILE` (help omits the `'-' for stdin` form that `server run` documents).
  - Flag order differs from `server run`: `--tailscale-allow-tailnet-members` is listed after `--max-panes`.
- **Positional Args:** None.
- **Behavior:** Starts persistent detached server; succeeds (`0`) and leaves server untouched if already running.
- **Stdin/Stdout/Stderr:** Prints human status (or JSON with `--json`) to stdout; `--env` unapplied warnings to stderr.
- **`--json` Output Schema:** The `server status --json` document (§E.1.3) with one added key, `started` (bool, `true` when this command started the server), placed after `log_path`. For a detached server `log_path` is the log file `<state-dir>/servers/<64-hex>.log` and `started_at` is an RFC 3339 UTC time; `listeners` also listed the detached server's `login-server://<runtime-dir>/login-server.sock` listener (`transport: "unix"`, `admission: "login_server"`, no `primary` key) (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:server_start_detached_json`). Measured top-level keys, in order: `endpoint`, `pid`, `instance_id`, `host_id`, `started_at`, `rex_version`, `api_revision`, `exit_empty`, `session_count`, `log_path`, `started`, `tailscale`, `listeners`, `you`:
  ```json
  {
    "endpoint": "unix://<runtime-dir>/server.sock",
    "pid": 4242,
    "instance_id": "<uuid>",
    "host_id": "<uuid>",
    "started_at": "<RFC 3339 UTC time>",
    "rex_version": "1.0.1",
    "api_revision": 31,
    "exit_empty": false,
    "session_count": 0,
    "log_path": "<state-dir>/servers/<64-hex>.log",
    "started": true,
    "tailscale": { "state": "disabled", "allow_tailnet_members": false },
    "listeners": [
      { "endpoint": "unix://<runtime-dir>/server.sock", "addresses": ["<runtime-dir>/server.sock"], "transport": "unix", "admission": "peer_credentials", "primary": true },
      { "endpoint": "login-server://<runtime-dir>/login-server.sock", "addresses": ["<runtime-dir>/login-server.sock"], "transport": "unix", "admission": "login_server" }
    ],
    "you": { "kind": "peer", "transport": "unix", "display": "uid 0", "remote_addr": "@", "uid": 0, "gid": 0, "pid": 4243 }
  }
  ```
  The value of `started` when a server was already running, and the human output: (unverified: derive from live rex).
- **Error Cases & Exit Codes:** Unknown flag → `2`; a fresh start → `0` (measured, above); already running → `0` (help); launch/readiness failures: (unverified: derive from live rex).
- **Rex API Method(s):** Spawns a detached server; the readiness probe method is (unverified), `server.status` (`server.status.txt`) is the likely source of the reported information.
- **Kore Equivalent:** `kore server start`
- **Kore Status:** `missing`

##### E.1.3 `rex server status`
- **Usage:** `rex server status [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output server information as JSON.
  - `-h, --help`: Help for `status`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Human summary of the server's status as `key: value` lines (measured: rex 1.0.1 probe, `a_commands.json:server_status_human`); `rex server tailscale on --help` says the Tailscale sign-in URL also appears here:
  ```
  you: uid 0 over unix
  endpoint: unix://<state-dir>/server.sock
  listener: unix://<state-dir>/server.sock (unix, peer_credentials, primary)
  pid: <pid>
  instance: <uuid>
  host: <uuid>
  started: <RFC 3339 UTC time, seconds>
  version: 1.0.1
  api: revision 31 (supports 0 to 31)
  exit-empty: false
  sessions: 0
  tailscale: disabled
  ```
  With `--json`, "server information as JSON".
- **`--json` Output Schema:** **Not** the bare `server.status` result. The CLI adds `endpoint` (the address it connected to), `rex_version`, `log_path` (empty string for a foreground server) and `you` (the caller's principal), and the probe's output had no `config` and no `api_min_revision` (measured: rex 1.0.1 probe, `a_commands.json:server_status_json`). Measured top-level keys, in order: `endpoint`, `pid`, `instance_id`, `host_id`, `started_at`, `rex_version`, `api_revision`, `exit_empty`, `session_count`, `log_path`, `tailscale { state, allow_tailnet_members }`, `listeners [{ endpoint, addresses, transport, admission, primary }]`, `you { kind, transport, display, remote_addr, uid, gid, pid }`. Trimmed example:
  ```json
  {
    "endpoint": "unix://<state-dir>/server.sock",
    "pid": 4242,
    "instance_id": "<uuid>",
    "host_id": "<uuid>",
    "started_at": "<RFC 3339 time>",
    "rex_version": "1.0.1",
    "api_revision": 31,
    "exit_empty": false,
    "session_count": 0,
    "log_path": "",
    "tailscale": { "state": "disabled", "allow_tailnet_members": false },
    "listeners": [{ "endpoint": "unix://<state-dir>/server.sock", "addresses": ["<state-dir>/server.sock"], "transport": "unix", "admission": "peer_credentials", "primary": true }],
    "you": { "kind": "peer", "transport": "unix", "display": "uid 0", "remote_addr": "@", "uid": 0, "gid": 0, "pid": 4243 }
  }
  ```
  Whether `config` and `pairing` appear when the server has them: (unverified: derive from live rex --json output). The `server.status` API reference follows. Enums from the API doc: `tailscale.state` = `disabled | starting | needs_login | needs_machine_approval | running`; `tailscale.https.state` = `pending | available`; `pairing.state` = `off | starting | on`. `pairing` appears only for callers on the local socket/pipe; `api_revision`, `api_min_revision`, `host_id`, `listeners`, `tailscale`, `pairing` are optional.
  ```json
  {
    "pid": 1234,
    "instance_id": "<uuid>",
    "host_id": "<uuid>",
    "started_at": "2026-08-13T12:00:00Z",
    "exit_empty": false,
    "session_count": 2,
    "api_revision": 12,
    "api_min_revision": 1,
    "listeners": [{ "endpoint": "...", "transport": "unix", "admission": "peer_credentials", "addresses": ["..."], "primary": true }],
    "config": { "generation": 3, "hash": "<sha256>" },
    "tailscale": { "state": "running", "allow_tailnet_members": false, "dns_name": "...", "account": { "login_name": "..." }, "tailnet_name": "...", "https": { "state": "available", "url": "..." }, "auth_url": "...", "control_url": "...", "tags": [], "error": "..." },
    "pairing": { "state": "off | starting | on", "open_until": "...", "request": { "code": "...", "device_id": "...", "name": "...", "requested_at": "..." }, "devices": [{ "id": "...", "name": "...", "paired_at": "...", "connected": true }], "error": "..." }
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag → `2`; behavior when no server is running (autostart vs report stopped) and its exit code: (unverified: derive from live rex).
- **Rex API Method(s):** `server.status` (`server.status.txt`).
- **Kore Equivalent:** `kore server status`
- **Kore Status:** `missing`

##### E.1.4 `rex server logs`
- **Usage:** `rex server logs [flags]`
- **Flags:**
  - `--follow` (`bool`, default `false`): Follow appended log output until server stops (continues across SIGHUP log rotation).
  - `--state-dir DIR` (`string`, default: server state dir): Read server logs below `DIR`.
  - `-n, --lines N` (`int`, default `200`): Show newest `N` log lines.
  - `--all` (`bool`, default `false`): Show entire available detached log.
  - `-h, --help`: Help for `logs`.
- **Positional Args:** None.
- **Behavior:** Local server only (uses `REX_SERVER` or own local server; refuses remote servers). Reads detached server log file created by `server start` (or Windows Service).
- **Stdin/Stdout/Stderr:** Prints log lines to stdout. `server logs --state-dir DIR -n 20` for a detached server printed its text-format log lines, `<date> <time> INFO  <message> command="rex server run" key=value...`, for example `INFO  Rex server ready command="rex server run" endpoint=unix://<runtime-dir>/server.sock instance_id=<uuid> exit_empty=false` and one `control request complete ... netapi_method=server.status rpc_status=200 duration=<d>` line per request (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:server_logs_detached`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Unknown flag → `2`. No detached log file → `1`, nothing on stdout (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:server_logs_no_detached_log`):
  ```
  Error: opening detached server log "<state-dir>/servers/<64-hex>.log" created by rex server start (servers started by a service manager use that manager's logs): open <state-dir>/servers/<64-hex>.log: no such file or directory
  ```
  Negative `-n` and a remote server named by `--server`/`REX_SERVER`: (unverified: derive from live rex).
- **Rex API Method(s):** Local file read (optionally `server.status` to locate local server PID/state).
- **Kore Equivalent:** `kore server logs`
- **Kore Status:** `missing`

##### E.1.5 `rex server tailscale`
- **Usage:** `rex server tailscale [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `on`, `off`, `logout`, `login`, `rename`, `pair`.
- **Kore Equivalent:** `kore server tailscale`
- **Kore Status:** `missing`

##### E.1.5.1 `rex server tailscale on`
- **Usage:** `rex server tailscale on [flags]`
- **Flags:**
  - `--hostname NAME` (`string`, default: server's configured name): Tailnet device name when starting node.
  - `--allow-tailnet-members` (`bool`, default `false`): Allow any caller admitted by tailnet ACLs instead of only node owner.
  - `--auth-key-file FILE` (`string`, default: unset): One-time auth key file (`-` for stdin); used only on first enrollment, ignored while the node is on. The key itself cannot be passed on the command line.
  - `--advertise-tag TAG` (`string`, repeatable): Advertise ACL tag (`tag:name`) on first enrollment.
  - `--control-url URL` (`string`, default: server's `--tailscale-control-url`): Control server URL (e.g. Headscale). To move a node that is already on, turn it off first.
  - `--json` (`bool`, default `false`): Output resulting state as JSON.
  - `-h, --help`: Help for `on`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Reads stdin if `--auth-key-file -`. Running `on` more than once succeeds; while already on, the API applies only `allow_tailnet_members` and ignores hostname, key and tags. The setting lasts until the server stops. On first enrollment the sign-in URL appears in the server log and in `rex server status`.
- **`--json` Output Schema:** `server.tailscale.enable` returns `{ "tailscale": { state, allow_tailnet_members, dns_name?, account?, tailnet_name?, https?, auth_url?, control_url?, tags?, error? } }` (same object as `server.status` `.tailscale`). Whether the CLI prints this wrapper or the inner object: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`. API failures (from `rex api describe server.tailscale.enable`): invalid tag, or tags without `--allow-tailnet-members` → `bad_request`; server shutting down → `conflict`; server cannot run built-in Tailscale → `not_supported`; non-local connection → HTTP 403. Their CLI exit codes: (unverified: derive from live rex).
- **Rex API Method(s):** `server.tailscale.enable` (input `hostname?`, `allow_tailnet_members`, `auth_key?`, `advertise_tags?`, `control_url?`; local socket/pipe only). Listed in `research/rex-api/api-list.txt`; describe output obtained with read-only `rex api describe`.
- **Kore Equivalent:** `kore server tailscale on`
- **Kore Status:** `missing`

##### E.1.5.2 `rex server tailscale off`
- **Usage:** `rex server tailscale off [flags]`
- **Flags:** `--json` (`bool`, default `false`), `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Idempotent. Closes tailnet connections, keeps sessions running and login saved.
- **`--json` Output Schema:** API returns `{ "tailscale": {...} }` (same inner object as `server.status` `.tailscale`); CLI wrapper: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`; API `not_supported` or HTTP 403 (non-local): CLI exit code (unverified).
- **Rex API Method(s):** `server.tailscale.disable` (local only).
- **Kore Equivalent:** `kore server tailscale off`
- **Kore Status:** `missing`

##### E.1.5.3 `rex server tailscale logout`
- **Usage:** `rex server tailscale logout [flags]`
- **Flags:** `--json` (`bool`, default `false`), `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Signs out of enabled Tailscale node and stops tailnet serving; no-op on saved login if already off. The API fails if sign-out fails or Tailscale does not answer within 10 seconds, and leaves Tailscale on.
- **`--json` Output Schema:** API returns `{ "tailscale": {...} }`; CLI wrapper: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`; API `not_supported`, HTTP 403, or the 10 s failure: CLI exit code (unverified).
- **Rex API Method(s):** `server.tailscale.logout` (local only).
- **Kore Equivalent:** `kore server tailscale logout`
- **Kore Status:** `missing`

##### E.1.5.4 `rex server tailscale login`
- **Usage:** `rex server tailscale login [flags]`
- **Flags:** `--json` (`bool`, default `false`), `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Requests a Tailscale sign-in link for the enabled node. The link can take a few seconds; if none is shown, run again or check `rex server status`.
- **`--json` Output Schema:** API returns `{ "tailscale": {...} }` (`auth_url` may still be empty); CLI wrapper: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`; API `conflict` (Tailscale off), `not_supported`, HTTP 403: CLI exit codes (unverified).
- **Rex API Method(s):** `server.tailscale.login` (local only).
- **Kore Equivalent:** `kore server tailscale login`
- **Kore Status:** `missing`

##### E.1.5.5 `rex server tailscale rename`
- **Usage:** `rex server tailscale rename NAME [flags]`
- **Flags:** `--json` (`bool`, default `false`), `-h, --help`.
- **Positional Args:** `NAME` (required): Single DNS label (1–63 ASCII letters, digits, or hyphens; no leading/trailing hyphen).
- **`--json` Output Schema:** API returns `{ "tailscale": {...} }` (`dns_name` may still show the old name); CLI wrapper: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Missing `NAME` → `2`; invalid name → API `bad_request`; Tailscale off → API `conflict`; `not_supported`; HTTP 403. CLI exit codes for the API errors: (unverified).
- **Rex API Method(s):** `server.tailscale.rename` (input `hostname`; local only).
- **Kore Equivalent:** `kore server tailscale rename`
- **Kore Status:** `missing`

##### E.1.5.6 `rex server tailscale pair`
- **Usage:** `rex server tailscale pair [flags]`
- **Flags:** `--json` (`bool`, default `false`), `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Renders the server's tailnet HTTPS URL as a terminal QR code (no credentials). Requires Tailscale on and `https.state == "available"`.
- **`--json` Output Schema:** "the address as JSON" per help; field names: (unverified: derive from live rex --json output). The address presumably comes from `server.status` `tailscale.https.url`.
- **Error Cases & Exit Codes:** Unknown flag → `2`; Tailscale off or HTTPS not ready: exit code (unverified).
- **Rex API Method(s):** Probably `server.status` (`server.status.txt`) (unverified). The help says the code holds only the address, not a credential, so it is not the `server.pairing.*` device-pairing flow.
- **Kore Equivalent:** `kore server tailscale pair`
- **Kore Status:** `missing`

##### E.1.6 `rex server stop`
- **Usage:** `rex server stop [flags]`
- **Flags:**
  - `--discard` (`bool`, default `false`): Delete saved sessions once server has stopped (or immediately if no server is running; never deleted if stop is refused).
  - `--if-idle` (`bool`, default `false`): Stop only if server has 0 sessions and no other connected clients (atomically refuses incoming connections during check).
  - `--state-dir DIR` (`string`, default: server state dir): Locate saved sessions for `--discard` below `DIR`.
  - `-h, --help`: Help for `stop`.
- **Positional Args:** None.
- **Behavior:** Local server only (refuses remote `--server` or remote `REX_SERVER`). Ends all sessions/programs after saving (unless `--discard`).
- **Stdin/Stdout/Stderr:** Stdin unused. On success it prints `Rex server stopped.` to stdout and exits `0` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:server_stop_detached`). When `--if-idle` refuses, "the command says what is using it" (stream unverified; the API `conflict` message names what is using the server).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Unknown flag → `2`; `--if-idle` refused because sessions/clients exist → **`1`** (help); `--if-idle` on an older server → **`4`**, server left running (help). A remote server named by `--server`/`REX_SERVER` "reports an error" (exit code unverified). API `not_supported` (server embedded in another program) and HTTP 403 (non-local): exit codes unverified.
- **Rex API Method(s):** `server.stop` (input `if_idle?: bool`; local socket/pipe only; replies before shutting down; `if_idle` refusal fails with `conflict`). Listed in `research/rex-api/api-list.txt`; schema from read-only `rex api describe server.stop`. Fallback used for servers of any version without `--if-idle`: (unverified).
- **Kore Equivalent:** `kore server stop`
- **Kore Status:** `missing`

##### E.1.7 `rex server install`
- **Usage:** `rex server install [flags] [ssh://[USER@]HOST[:PORT]] [-- SERVER-FLAG...]`
- **Flags:**
  - `--user` (`bool`, default `false`): Start on sign-in and stop on sign-out instead of at boot (no lingering on Linux; HKCU Run key without admin on Windows).
  - `--json` (`bool`, default `false`): Output actions taken as JSON.
  - `--package` (`bool`, default `false`): Over `ssh://`, install system package via `sudo`.
  - `--label LABEL` (`string`, default: remote hostname): Over `ssh://`, add host to host list as `LABEL`.
  - `--channel NAME` (`enum`: `stable`, `preview`, `snapshot`; no default shown in help): Over `ssh://`, release channel to install.
  - `--yes` (`bool`, default `false`): Over `ssh://`, answer yes to every confirmation prompt (required non-interactively).
  - `-h, --help`: Help for `install`.
- **Positional Args:** Optional `ssh://[USER@]HOST[:PORT]`, optional `-- SERVER-FLAG...` forwarded to installed service unit.
- **Behavior:** Local: Linux systemd (`rex.socket` + lingering unless `--user`) or Windows Service (or HKCU Run with `--user`). Remote (`ssh://`): Linux systemd only; prints each command and asks confirmation unless `--yes`; adds the machine to your hosts as `--label` (default its host name). Safe to run repeatedly.
- **Stdin/Stdout/Stderr:** Interactive prompts on stdin/stderr (unless `--yes`); summary or JSON on stdout.
- **`--json` Output Schema:** "what the command did" per help; (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`; invalid channel/endpoint, unsupported OS, non-TTY without `--yes`, declined prompt, service-manager or SSH failure: (unverified: derive from live rex). The agent guide notes ssh cannot prompt, so password/passphrase/host-key prompts fail instead.
- **Rex API Method(s):** Local systemd/Windows management + SSH subprocess; host added with `--label` presumably via the same path as `rex hosts add` (`hosts.put`, unverified).
- **Kore Equivalent:** `kore server install`
- **Kore Status:** `missing`

##### E.1.8 `rex server uninstall`
- **Usage:** `rex server uninstall [ssh://[USER@]HOST[:PORT]] [flags]`
- **Flags:**
  - `--user` (`bool`, default `false`): Accepted for parity with `install` (uninstall does the same with or without it).
  - `--json` (`bool`, default `false`): Output actions taken as JSON.
  - `--yes` (`bool`, default `false`): Over `ssh://`, answer yes to every question.
  - `-h, --help`: Help for `uninstall`.
- **Positional Args:** Optional `ssh://[USER@]HOST[:PORT]`.
- **Behavior:** Undoes `server install` (disables/stops `rex.socket`/`rex.service` and deletes only units written by `server install`, leaving package/home-manager units and lingering intact; on Windows removes Windows Service, Event Log source, and HKCU Run entry). Over `ssh://`, runs `server uninstall` remotely without uninstalling binary or removing host entry.
- **`--json` Output Schema:** "what the command did" per help; (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`; other failures (unverified: derive from live rex).
- **Rex API Method(s):** Local systemd/Windows management + SSH subprocess.
- **Kore Equivalent:** `kore server uninstall`
- **Kore Status:** `missing`

---

#### E.2 `rex config`
- **Usage:** `rex config [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands:** `check`, `reload`.
- **Kore Equivalent:** `kore config`
- **Kore Status:** `missing`

##### E.2.1 `rex config check`
- **Usage:** `rex config check [PATH] [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output the result as JSON.
  - `-h, --help`: Help for `check`.
- **Positional Args:** `PATH` (optional; defaults to `REX_CONFIG` / `$XDG_CONFIG_HOME/rex/init.lua`).
- **Behavior:** Evaluates `init.lua` locally inside the CLI binary (no server connection required). Reports file path/existence, binding/unbinding counts, modes, actions, effective settings + sources, Program Resume trust rules, and diagnostics.
- **Human output:** `key: value` lines `path`, `exists` (`yes`/`no`), `bindings`, `removals`, `modes`, `actions`, `settings` (counts), then `resume rules: <n>` followed by one indented block per rule: `<name> (built in)`, then `command: ...`, and where present `except: ...`, `flags: <n> kept, <n> dropped`, `env: keeps <VAR>`. Rex 1.0.1 ships 8 built-in resume rules: `claude`, `codex`, `copilot`, `crush`, `gemini`, `opencode`, `pi`, `vibe` (measured: rex 1.0.1 probe, `a_commands.json:config_check_human`):
  ```
  path: <config-dir>/init.lua
  exists: yes
  bindings: 0
  removals: 0
  modes: 0
  actions: 0
  settings: 0
  resume rules: 8
    claude (built in)
      command: claude --resume <uuid>
      except: mcp, ultrareview, attach, agents
      flags: 44 kept, 12 dropped
      env: keeps CLAUDE_CONFIG_DIR
    codex (built in)
      command: codex resume <uuid>
      env: keeps CODEX_HOME
    ...
  ```
- **`--json` Output Schema:** No API method backs this command; the measured top-level keys are `path` (string), `exists` (bool), `bindings`, `removals`, `modes` (integers), `actions`, `settings`, `removed_settings` (arrays), `settings_incomplete` (bool), `resume_rules` (array), `resume_rules_omitted` (array), `diagnostics` (array) (measured: rex 1.0.1 probe, `a_commands.json:config_check_json`). Each resume rule is `{ name, built_in, source: "default", rule: { command, env?, except?, flags? }, kept_env? }`; `rule.command` mixes strings and placeholder objects, e.g. `["codex", "resume", {"match": "uuid"}]`, and `rule.env` maps a variable to `"keep"`. A non-empty `diagnostics` entry is `{ "severity": "error", "source": "init.lua:1", "message": "parse error near 'is'" }`, and a file that fails part-way sets `settings_incomplete: true` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:config_check_bad_json`). Whether `action`, `key` and `mode` appear on other diagnostics, as in `server.config_reload` and `client.keymap`: (unverified: derive from live rex --json output).
- **Human output with an error:** The report still goes to stdout. After `settings: <n>` it adds the indented line `The file failed before it finished, so only the settings it made before that are shown.`, after `resume rules: <n>` the indented line `The file stopped with an error before its end, so none of these rules trusts anything until it runs to the end.`, and it ends with one line per diagnostic, `<severity> <source>: <message>` (`error init.lua:1: parse error near 'is'`). Stderr gets `Error: the configuration has errors` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:config_check_bad_human`).
- **Error Cases & Exit Codes:** Unknown flag → `2`; **exit `1` if the report includes an error** (explicit in `rex_config_check.txt`; measured for a Lua parse error in human and `--json` mode, with the full report on stdout and `Error: the configuration has errors` on stderr, `e7_server_config_hosts_tools.json:config_check_bad_human`, `config_check_bad_json`), else `0`. The help notes it cannot detect client-dependent mistakes (unknown actions, unbinding nothing); `rex keymap` reports those.
- **Rex API Method(s):** None (local Lua evaluation).
- **Kore Equivalent:** `kore config check`
- **Kore Status:** `missing`

##### E.2.2 `rex config reload`
- **Usage:** `rex config reload [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output the result as JSON.
  - `-h, --help`: Help for `reload`.
- **Positional Args:** None.
- **Behavior:** Tells local server to reload `init.lua` and broadcast `keymap_changed` (and `hosts_changed` if hosts changed). A failed read keeps the last working keys and is reported in `diagnostics`, not as a call failure. Local socket/named pipe only; remote callers refused with HTTP 403.
- **Human output:** `generation: <n>` on success; with an error-level problem, `generation: <n>` followed by one line per diagnostic, `error init.lua:1: parse error near 'is'`, on stdout, and `Error: the configuration has errors` on stderr. The generation increases on every reload, including failed ones (2, 3, 4, 5 across the probe's four reloads) (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:config_reload_ok_human`, `config_reload_ok_json`, `config_reload_bad_human`, `config_reload_bad_json`).
- **`--json` Output Schema:** The `server.config_reload` result (`research/rex-api/server.config_reload.txt`), both fields always present: `{"generation": 3, "diagnostics": []}` on success, and with a parse error (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:config_reload_ok_json`, `config_reload_bad_json`):
  ```json
  {
    "generation": 5,
    "diagnostics": [
      { "severity": "error", "source": "init.lua:1", "message": "parse error near 'is'" }
    ]
  }
  ```
  The API doc also allows `action`, `key` and `mode` on a diagnostic and `warning` as a severity; neither was observed.
- **Error Cases & Exit Codes:** Unknown flag → `2`; **exit `1` if any problem is an error** (explicit in `rex_config_reload.txt`; measured in human and `--json` mode, `e7_server_config_hosts_tools.json:config_reload_bad_human`, `config_reload_bad_json`); no server → `4` (§1.5). A caller on a TCP listener is refused with an in-band HTTP 403 and exits `1`: `Error: stream response "control-1" failed: method "server.config_reload" requires the local Unix socket (status=403 code=internal)` (measured: rex 1.0.1 probe, `e2_disconnect_and_auth.json:http_anon_config_reload`). `--timeout` expiry while connecting → `4` (§1.1); after connecting: (unverified: derive from live rex).
- **Rex API Method(s):** `server.config_reload` (`server.config_reload.txt`).
- **Kore Equivalent:** `kore config reload`
- **Kore Status:** `missing`

---

#### E.3 `rex keymap`
- **Usage:** `rex keymap [flags]`
- **Flags:**
  - `--request FILE` (`string`, default: empty request `{}`): Send `client.keymap` request JSON from `FILE` (`-` reads stdin).
  - `--json` (`bool`, default `false`): Output the response as JSON.
  - `-h, --help`: Help for `keymap`.
- **Positional Args:** None.
- **Behavior:** Queries the server's resolved keymap. Help describes three layers from the top: the client's own recorded shortcuts, then the config file's bindings, then the bindings the client ships with (API terms, bottom to top: `defaults` → config file → `client.set_script` scripts → `overrides`). Without `--request`, the output is the config file's bindings alone and action names are not checked. If the request sets `server_actions`, the output lists the same actions the client receives. Lists bindings top-of-stack first (`mode/key`, e.g. `resize/left`, for mode bindings), followed by a modes table if any.
- **Stdin/Stdout/Stderr:** Reads stdin if `--request -`. Prints table or JSON to stdout.
- **`--json` Output Schema:** Matches `client.keymap` (`research/rex-api/client.keymap.txt`):
  ```json
  {
    "bindings": [{ "keys": ["cmd+d"], "action": "pane.split", "args": {}, "mode": "...", "source": "init.lua:14" }],
    "diagnostics": [{ "severity": "warning | error", "source": "...", "message": "...", "action": "...", "key": "...", "mode": "..." }],
    "actions": [{ "name": "...", "kind": "client | lua | block", "title": "...", "category": "...", "description": "...", "keywords": "...", "repeats": false, "source": "...", "args": {} }],
    "modes": [{ "name": "resize", "exclusive": false, "blocked": [["esc"]] }],
    "config": { "path": "...", "exists": true, "generation": 1, "instance_id": "<uuid>", "hash": "<sha256>" }
  }
  ```
- **Error Cases & Exit Codes:** **exit `1` if any problem is an error** (explicit in `rex_keymap.txt`); unknown flag → `2`; invalid `--request` JSON caught by the CLI → presumably `2`; an API `bad_request` → `1` (§1.5 mapping); no server → `4` (§1.5).
- **Note:** `actions`, `modes` are optional in the `client.keymap` output schema; `bindings`, `diagnostics`, `config` are required.
- **Rex API Method(s):** `client.keymap` (`client.keymap.txt`).
- **Kore Equivalent:** `kore keymap`
- **Kore Status:** `missing`

---

#### E.4 `rex login-server`
- **Usage:** `rex login-server [flags]`
- **Flags (all 10 verbatim from `rex_login-server.txt`):**
  - `--listen ENDPOINT` (`string`, default `unix://RUNTIME-ROOT/login-server.sock`): Root-only Unix listener.
  - `--extra-listen ENDPOINT` (`string`, repeatable): Additional `unix`, `http`, `tailnet`, or `tailnet-serve` listener.
  - `--allow-anonymous` (`bool`, default `false`): Admit anonymous callers on plain TCP listeners.
  - `--tailscaled-socket PATH` (`string`, default: platform socket): Path to `tailscaled` LocalAPI socket.
  - `--accounts FILE` (`string`, default `/etc/rex/accounts.jsonc`, or `/usr/local/etc/rex/accounts.jsonc` on FreeBSD): HuJSON caller-to-OS-account mapping file.
  - `--runtime-root DIR` (`string`, default `$REX_RUNTIME_DIR`, else `/run/rex`, or `/var/run/rex` on FreeBSD): Directory for socket and `accounts/`.
  - `--pam` (`bool`, default `true`): Open PAM sessions and run PAM account checks (`--pam=false` uses shadow-based checks and no login session).
  - `--pam-service NAME` (`string`, default `rex-login-server`): PAM service policy name.
  - `--log-format FORMAT` (`enum`: `text`, `json`; default `text`): Server log format.
  - `-h, --help`: Help for `login-server`.
- **Positional Args:** None.
- **Behavior:** Runs as root; proxies `https://ACCOUNT@host:port` (and local `sudo`) to per-account Rex servers; reloads `--accounts` on `SIGHUP` (closing revoked connections without stopping account servers).
- **Stdin/Stdout/Stderr:** Logs to stderr.
- **`--json` Output Schema:** None.
- **Error Cases & Exit Codes:** Unknown flag → `2`; invalid accounts file, non-root, bind or PAM errors: (unverified: derive from live rex).
- **Rex API Method(s):** None (multi-account server proxy daemon).
- **Kore Equivalent:** `kore login-server`
- **Kore Status:** `missing`

---

#### E.5 `rex hosts`
- **Usage:** `rex hosts [command] [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output the hosts as JSON (when invoked without a subcommand, behaves as `rex hosts list`).
  - `-h, --help`: Help for `hosts`.
- **Note:** `--server` (`-S`) and `REX_SERVER` do **not** change which servers `hosts` talks to (always talks to your home server + local machine's server, with local overriding home on label collision, and offline changes held locally until home is reachable).
- **Subcommands:** `list`, `add`, `edit`, `remove`, `check`.
- **Kore Equivalent:** `kore hosts`
- **Kore Status:** `exists-but-differs` (current Kore has `list`, `add`, `rm`, `default` (**[Kore-only]**) backed by local `~/.config/kore/hosts.json` + cluster/relay queries; bare `kore hosts` runs `list`, matching Rex; `--json` is Kore's global flag; lacks `edit`, the `remove` spelling, `check`, home-server sync, and the offline held queue; `-S` is honored for the roster query, whereas Rex `hosts` ignores `-S`/`REX_SERVER`).

##### E.5.1 `rex hosts list`
- **Usage:** `rex hosts list [flags]`
- **Flags:** `--json` (`bool`, default `false`), `-h, --help`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Table with `FROM` (which server a host came from; omitted when your home is this machine) and `SOURCE` (`init.lua:<line>`, `stored`, or `held`) columns; other columns (unverified: derive from live rex output). With no hosts it prints `No hosts. Add one with: rex hosts add LABEL ENDPOINT` and exits `0` (measured: rex 1.0.1 probe, `a_commands.json:hosts_list_human`). When home is away, the list shows the cached hosts and says how long ago home was reached. Warnings go to stderr.
- **`--json` Output Schema:** **Not** the `hosts.list` result. The CLI's merged document has top-level `home`, `hosts` and `warnings` (measured: rex 1.0.1 probe, `a_commands.json:hosts_list_json`). `home` is `{ label (string, empty when unset), endpoint (string), this_machine (bool), reached (bool) }`; `hosts` and `warnings` are arrays (empty in the probe):
  ```json
  {
    "home": { "label": "", "endpoint": "unix://<runtime-dir>/rex/server.sock", "this_machine": true, "reached": true },
    "hosts": [],
    "warnings": []
  }
  ```
  Each entry of `hosts` wraps the stored host: `{ "host": { id, label, endpoints, added_from, updated_at }, "from": "home", "held": false }`. After `hosts add devbox <endpoint>` the list held (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_list_after_add_json`):
  ```json
  {
    "home": { "label": "", "endpoint": "unix://<runtime-dir>/server.sock", "this_machine": true, "reached": true },
    "hosts": [
      {
        "host": {
          "id": "host:<uuid>",
          "label": "devbox",
          "endpoints": ["http://<address>:<port>"],
          "added_from": "<host>",
          "updated_at": "<RFC 3339 UTC time>"
        },
        "from": "home",
        "held": false
      }
    ],
    "warnings": []
  }
  ```
  `added_from` was the adding machine's host name; `host_id`, `icon` and `source` were absent for a host added without them. The `from` value for a host from this machine's server and an entry with `held: true`: (unverified: derive from live rex --json output). The per-server `hosts.list` reference (`research/rex-api/hosts.list.txt`):
  ```json
  {
    "hosts": [
      {
        "id": "host:<uuid>",
        "label": "studio",
        "endpoints": ["<tailnet-hostname>", "<address>:<port>"],
        "host_id": "<uuid>",
        "icon": "...",
        "added_from": "laptop",
        "source": "init.lua:4",
        "updated_at": "2026-10-03T12:00:00Z"
      }
    ],
    "hash": "<sha256>",
    "diagnostics": []
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag → `2`; broken hosts file (API `conflict`) and an unreachable local server: exit codes (unverified). Offline home falls back to the cached list with a stderr warning (exit code presumably `0`, unverified).
- **Rex API Method(s):** `hosts.list` (`hosts.list.txt`).
- **Kore Equivalent:** `kore hosts list`
- **Kore Status:** `exists-but-differs` (current Kore outputs `{ configured, roster, join, relay }` from `~/.config/kore/hosts.json` + `/api/v2/roster` + `/api/v2/join` + `/api/hosts`; cluster/relay fields should be kept as **[Kore-only]** extensions alongside the Rex `hosts` schema).

##### E.5.2 `rex hosts add`
- **Usage:** `rex hosts add LABEL ENDPOINT... [flags]`
- **Flags:**
  - `--icon NAME` (`string`, default: unset): Show icon `NAME` next to host.
  - `-h, --help`: Help for `add`.
- **Positional Args:** `LABEL` (required, unique ignoring case, ≤ 64 chars), `ENDPOINT...` (required, ≥ 1; tried in order; Unix sockets allowed locally per help text though `hosts.put.txt` notes home server may restrict unix/named_pipe).
- **Behavior:** Adds to home server (or holds locally if home is away).
- **Stdin/Stdout/Stderr:** Stdin unused. On success it prints `Added <label>.` to stdout and exits `0` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_add_ok`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing args → `2`. A label that already exists → `1`, nothing on stdout, and a two-line message that suggests `hosts edit` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_add_dup`):
  ```
  Error: a host named "devbox" already exists (http://<address>:<port>).
  Rename it, or use: rex hosts edit devbox --endpoint http://<address>:<port>
  ```
  The probe repeated the same label in the same case, so case-insensitive matching (from `hosts.put.txt`) is not measured. Other API failures from `hosts.put.txt`: invalid label/endpoint → `bad_request`; no state directory → `not_supported`; hosts file over 1 MiB → `too_large`. Their CLI exit codes, and the code for an unreachable local server: (unverified: derive from live rex).
- **Rex API Method(s):** `hosts.put` (`hosts.put.txt`). Whether the CLI probes `server.status` to fill `host_id`: (unverified).
- **Kore Equivalent:** `kore hosts add`
- **Kore Status:** `exists-but-differs` (current Kore is `kore hosts add ALIAS URL` with **[Kore-only]** `--token`, `--node-ip`, `--default`; takes exactly one URL, lacks `--icon`; an existing alias (case-sensitive match) is silently replaced instead of failing with exit `1` as a duplicate (Rex, measured); writes `~/.config/kore/hosts.json` instead of calling `hosts.put`; prints `saved host '<alias>'` (Rex: `Added <label>.`), or the entry as JSON under the global `--json`, which Rex `hosts add` does not accept).

##### E.5.3 `rex hosts edit`
- **Usage:** `rex hosts edit LABEL [flags]`
- **Flags:**
  - `--label NEW` (`string`): Rename host to `NEW`.
  - `--endpoint ENDPOINT` (`string`, repeatable): Replace all of the host's endpoints.
  - `--icon NAME` (`string`): Set icon `NAME` (empty string `""` removes it).
  - `-h, --help`: Help for `edit`.
- **Positional Args:** `LABEL` (required, matched ignoring case). At least one edit flag required.
- **Behavior:** Edits host on the server it came from (home or local; editing an `init.lua` host stores a shadow override). Held offline if home is away.
- **Stdin/Stdout/Stderr:** On success it prints `Changed <new label>.` to stdout and exits `0`; `hosts edit devbox --label devbox2 --endpoint <endpoint>` printed `Changed devbox2.` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_edit_ok`).
- **`--json` Output Schema:** None (`--json` not supported).
- **Error Cases & Exit Codes:** Missing `LABEL` → `2`. No edit flag → `2`, a command-line error with the usage block: `Error: give --label, --endpoint or --icon to say what to change` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_edit_missing_flags`). A label no host has → `1`, not `3`: `Error: no host has that label: "<label>"` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_edit_not_found`). Invalid new label/endpoint, label collision, unreachable: exit codes (unverified: derive from live rex).
- **Rex API Method(s):** `hosts.list` (`hosts.list.txt`), `hosts.put` (`hosts.put.txt`).
- **Kore Equivalent:** `kore hosts edit`
- **Kore Status:** `missing`

##### E.5.4 `rex hosts remove`
- **Usage:** `rex hosts remove LABEL [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** `LABEL` (required, matched ignoring case).
- **Behavior:** Removes host from originating server (hides `init.lua`-declared hosts without modifying `init.lua`). Held offline if home is away.
- **`--json` Output Schema:** None (`--json` not supported).
- **Stdin/Stdout/Stderr:** On success it prints `Removed <label>.` to stdout and exits `0` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_remove_ok`).
- **Error Cases & Exit Codes:** Missing `LABEL` → `2`. The `hosts.remove` API takes an `id` and returns `{ hash, removed }`. A label no host has → `1`, not `3`, nothing on stdout, `Error: no host has that label: "<label>"` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:hosts_remove_not_found`). Broken hosts file / unsupported / unreachable: (unverified).
- **Rex API Method(s):** `hosts.list` (`hosts.list.txt`), `hosts.remove` (`hosts.remove.txt`).
- **Kore Equivalent:** `kore hosts remove` (keep `rm` as **[Kore-only]** alias)
- **Kore Status:** `exists-but-differs` (`kore hosts remove LABEL` with `[Kore-only]` alias `rm` matches labels case-insensitively, prints `Removed <label>.`, and exits `1` with `Error: no host has that label: "<label>"` when absent, matching Rex; backed by local `~/.config/kore/hosts.json` pending home-server `hosts.remove` sync).

##### E.5.5 `rex hosts check`
- **Usage:** `rex hosts check [LABEL...] [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output the results as JSON.
  - `-h, --help`: Help for `check`.
- **Positional Args:** `LABEL...` (optional; checks all hosts in parallel if omitted, else only named labels ignoring case). Each host has up to global `--timeout` to answer.
- **Behavior:** Reports `STATUS` per host as one of:
  - `reachable` — a Rex server answered at `ENDPOINT`
  - `not reachable from here` — nothing answered (may work on another network)
  - `down` — a machine answered, but not a Rex server
  Includes `DETAIL`: why a host could not be reached, or, for a reachable host, that the address now leads to a different machine than the one you added. Per the agent guide, a detail starting with `ssh:` is ssh's own error, and a `down` host whose detail says "no Rex server" or "rex not found on the host" means ssh logged in but Rex isn't set up. **The check succeeds whatever it finds** (exit `0`). Commands that connect to a host later try the address that answered first.
- **Human output with no hosts:** `No hosts. Add one with: rex hosts add LABEL ENDPOINT`, exit `0` (measured: rex 1.0.1 probe, `a_commands.json:hosts_check_human`).
- **`--json` Output Schema:** The wrapper is `{ "hosts": [...] }`; with no hosts, `{"hosts": []}` (measured: rex 1.0.1 probe, `a_commands.json:hosts_check_json`). The per-host result object was not observed (unverified: derive from live rex --json output). The agent guide uses `rex hosts check --json` to list known hosts and whether each answers.
- **Error Cases & Exit Codes:** Unknown flag → `2`; a named `LABEL` that is not a host: exit code (unverified); otherwise **`0`** regardless of host status.
- **Rex API Method(s):** `hosts.list` (`hosts.list.txt`) for the list; the per-endpoint probe method is (unverified), `server.status` is likely given the identity check against `host_id`.
- **Kore Equivalent:** `kore hosts check`
- **Kore Status:** `missing`

---

#### E.6 `rex whoami`
- **Usage:** `rex whoami [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output identity, server, and location as JSON.
  - `-h, --help`: Help for `whoami`.
- **Positional Args:** None.
- **Behavior:** Per help: your identity as seen by the server, the server you're connected to and via what mechanism, the server's identifiers, and your Rex location (session, window, block). Per `rex-agent-guide.md`, it "reports only IDs that exist on the connected server", and it may describe another pane when Rex can't tell which pane you're in.
- **Human output:** The `server status` lines (§E.1.3) with `you:` extended by the account (`you: uid 0 over unix, acting as root`), followed by `session:`, `window:` and `block:` lines. Outside a Rex terminal those three are `-`; inside one they hold full IDs (measured: rex 1.0.1 probe, `a_commands.json:whoami_human`, `whoami_in_block_human`):
  ```
  you: uid 0 over unix, acting as root
  endpoint: unix://<state-dir>/server.sock
  listener: unix://<state-dir>/server.sock (unix, peer_credentials, primary)
  pid: <pid>
  instance: <uuid>
  host: <uuid>
  started: <RFC 3339 UTC time, seconds>
  version: 1.0.1
  api: revision 31 (supports 0 to 31)
  exit-empty: false
  sessions: 4
  tailscale: disabled
  session: session:<uuid>
  window: window:<uuid>
  block: block:<uuid>
  ```
- **`--json` Output Schema:** Flat object (measured: rex 1.0.1 probe, `a_commands.json:whoami_json`, `whoami_in_block_json`): `principal` (the `server.whoami` principal: `kind`, `transport`, `display`, `remote_addr`, `uid`, `gid`, `pid`), `account` (string), then the server fields `endpoint`, `pid`, `instance_id`, `host_id`, `started_at`, `rex_version`, `api_revision`, `exit_empty`, `session_count`, `tailscale { state, allow_tailnet_members }`, and, only inside a Rex terminal, top-level `session_id`, `window_id`, `block_id` (left out entirely outside one, not `null`). Unlike `server status --json` it has no `listeners`, `log_path` or `you`. Trimmed example from inside a terminal:
  ```json
  {
    "principal": { "kind": "peer", "transport": "unix", "display": "uid 0", "remote_addr": "@", "uid": 0, "gid": 0, "pid": 4243 },
    "account": "root",
    "endpoint": "unix://<state-dir>/server.sock",
    "pid": 4242,
    "instance_id": "<uuid>",
    "host_id": "<uuid>",
    "started_at": "<RFC 3339 time>",
    "rex_version": "1.0.1",
    "api_revision": 31,
    "exit_empty": false,
    "session_count": 4,
    "tailscale": { "state": "disabled", "allow_tailnet_members": false },
    "session_id": "session:<uuid>",
    "window_id": "window:<uuid>",
    "block_id": "block:<uuid>"
  }
  ```
- **Error Cases & Exit Codes:** Unknown flag → `2`; no server → `4`, with nothing on stdout even with `--json` (measured: rex 1.0.1 probe, `b_exit_codes.json:unreachable_whoami`, `unreachable_whoami_json`).
- **Rex API Method(s):** Presumably `server.whoami` (`server.whoami.txt`), `server.status` (`server.status.txt`), and `target.resolve` (`target.resolve.txt`) to verify inherited `REX_BLOCK`/`REX_SESSION` (unverified which calls the CLI makes).
- **Kore Equivalent:** `kore whoami`
- **Kore Status:** `exists-but-differs`
  - Current `main.rs`/`net_cmds.rs` (`cmd_whoami`): JSON is `{ server, source, node_ip, kore_block, kore_host, host }` (pretty-printed); does NOT verify `KORE_BLOCK` against the server; lacks `principal`, `account`, `session_id`/`window_id`/`block_id` and the server identity fields (`instance_id`, `host_id`, `started_at`, `api_revision`, ...); has no human `key: value` format; swallows `host_info` errors (`.ok()`), so it exits `0` even when the server is unreachable (Rex: `4`, measured).

---

### Group F: Other Commands (`completion`, `terminfo`, `skill`, `help`, `version`)

All help pages in this group list the standard global options block (§1.1). A bare group command (`rex completion`, `rex terminfo`, `rex terminfo host`, `rex skill`) prints its own help to stdout; verified live for `rex skill`, which exits `0`.

#### F.1 `rex completion`
- **Usage:** `rex completion [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands (help order):** `bash`, `zsh`, `fish`, `powershell`, `nu`.
- **Kore Equivalent:** `kore completion`
- **Kore Status:** `missing` (no `completion` subcommand in `main.rs`).

##### F.1.1–F.1.5 `rex completion {bash, zsh, fish, powershell, nu}`
- **Usage:**
  - `rex completion bash [flags]`
  - `rex completion zsh [flags]`
  - `rex completion fish [flags]`
  - `rex completion powershell [flags]`
  - `rex completion nu [flags]`
- **Flags:** `-h, --help` only.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Prints the shell completion script to stdout. Install hints from help:
  - bash: `source <(rex completion bash)`, or save it in a bash-completion directory.
  - zsh: `rex completion zsh > "${fpath[1]}/_rex"`.
  - fish: `rex completion fish > ~/.config/fish/completions/rex.fish`.
  - powershell: add it to your PowerShell profile.
  - nu: add it to your `config.nu`.
- **`--json` Output Schema:** None (no `--json` flag).
- **Error Cases & Exit Codes:** Unknown flag → `2` (Rex's general bad-command-line status); success → `0`.
- **Rex API Method(s):** None (local).
- **Kore implementation note:** `clap_complete` (plus `clap_complete_nushell` for `nu`) can generate these; this is an implementation choice, not part of Rex.
- **Kore Equivalent:** `kore completion {bash, zsh, fish, powershell, nu}`
- **Kore Status:** `missing`

---

#### F.2 `rex terminfo`
- **Usage:** `rex terminfo [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands (help order):** `status`, `setup`, `remove`, `show`, `host`.
- **Behavior (from help):** Rex carries its own terminfo entry, `xterm-rex`. A terminal claims it wherever the account is set up for it, unless `REX_TERM` names another entry. Run `setup` once per account and `status` to see what the machine would decide.
- **Kore naming note:** The Kore entry name (`xterm-kore`, possibly alongside an `xterm-rex` compatibility entry) and the `/etc/ssh/ssh_config.d/50-kore.conf` guard path are Kore design decisions, not derived from Rex. Rex paths below are quoted verbatim.
- **Kore Equivalent:** `kore terminfo`
- **Kore Status:** `missing`

##### F.2.1 `rex terminfo status`
- **Usage:** `rex terminfo status [flags]`
- **Flags:** `--json` (`bool`, default `false`, "output the report as JSON"), `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Reports the `TERM` a new terminal would be given, what was examined to decide it, and, when the account is not set up, which command fixes it. A server claims `xterm-rex` where safe and keeps `xterm-256color` elsewhere. Naming an entry in `REX_TERM` gives every terminal that name (`REX_TERM=xterm-256color` is the off switch; `auto` asks for the server's default rule). The report covers the terminfo entry, the ssh client, both guard files, the recorded hosts, and which configuration is responsible for what ssh would actually send. Nothing is changed and no host is contacted; the only file written is a throwaway copy of the guard used to query ssh.
- **Human output:** `key: value` lines `term` (with the reason in parentheses), `entry`, `ssh` (path and version), `guard`, `include`, `system guard`, `hosts`, `downgrade`, then a blank line, a conclusion sentence such as `Ready: a terminal started here is given TERM=xterm-rex.`, and a closing note that a running server decides from its own environment (measured: rex 1.0.1 probe, `a_commands.json:terminfo_status_human`):
  ```
  term: xterm-rex (the entry is installed and the ssh guard is active)
  entry: /usr/share/terminfo/x/xterm-rex
  ssh: /usr/bin/ssh (<ssh version string>)
  guard: <config-dir>/rex/ssh_config is missing
  include: missing from <home>/.ssh/config
  system guard: /etc/ssh/ssh_config.d/50-rex.conf is current
  hosts: none recorded in <config-dir>/rex/terminfo-hosts
  downgrade: in effect, from Rex's guard

  Ready: a terminal started here is given TERM=xterm-rex.

  This is what a server started with this environment would decide. A running server
  decides from its own environment, which can differ.
  ```
- **`--json` Output Schema:** One flat object (measured: rex 1.0.1 probe, `a_commands.json:terminfo_status_json`): `term`, `reason`, `entry` (strings), `searched` (array of terminfo directories), `guard` (e.g. `"active"`), `ssh_client`, `ssh_version` (strings), `ssh_supports_setenv` (bool), `guard_file`, `guard_file_state` (e.g. `"missing"`), `include_line` (e.g. `"added"`), `system_guard_file`, `system_guard_state` (e.g. `"current"`), `hosts_file`, `hosts` (array or `null`), `system_guard_defers_to` (path), `downgrade_in_effect`, `downgrade_unconditional`, `guard_works_alone`, `external_guard_in_effect`, `entry_home_only` (bools), `auto_term`, `auto_reason`, `mode` (empty string when `REX_TERM` is unset), `conclusion` (the human conclusion sentence). In the probe the human `include:` line said `missing` while `include_line` was `"added"`; the two fields do not use the same vocabulary.
- **Error Cases & Exit Codes:** Unknown flag → `2`. Other failure statuses (unverified: derive from live rex).
- **Rex API Method(s):** None (local system/ssh inspection).
- **Kore Equivalent:** `kore terminfo status`
- **Kore Status:** `missing`

##### F.2.2 `rex terminfo setup`
- **Usage:** `rex terminfo setup [flags]`
- **Flags (help order):**
  - `--entry-only` (`bool`, default `false`): Install the entry alone, for a program that adds the guard later (the name is claimed only once the guard is in place too).
  - `--dry-run` (`bool`, default `false`): Report what would change without writing anything.
  - `--system` (`bool`, default `false`): Install the entry and the guard for every account on this machine: entry into `/usr/share/terminfo`, guard into `/etc/ssh/ssh_config.d/50-rex.conf`; on FreeBSD also adds an `Include` line for the guard's directory to the top of `/etc/ssh/ssh_config`. Needs root.
  - `--json` (`bool`, default `false`): Report what the run did as one JSON object.
  - `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Installs the entry in `~/.terminfo`, writes a guard to Rex's configuration directory, and adds one `Include` line at the top of `~/.ssh/config`; then asks ssh what it would send to a host without the entry and reports the answer. If the ssh configuration already includes a guard (e.g. home-manager with Rex's module), the guard and `Include` line are skipped. The guard needs OpenSSH 7.8 or later; with an older ssh only the entry is installed and the command fails with a message saying why. Safe to run again.
- **`--json` Output Schema:** (unverified: derive from live rex --json output)
- **Error Cases & Exit Codes:** Unknown flag → `2`. The OpenSSH < 7.8 case "fails"; its exact status, and the status for missing root with `--system`, are (unverified: derive from live rex).
- **Rex API Method(s):** None (local `tic` + ssh config).
- **Kore Equivalent:** `kore terminfo setup`
- **Kore Status:** `missing`

##### F.2.3 `rex terminfo remove`
- **Usage:** `rex terminfo remove [flags]`
- **Flags (help order):**
  - `--dry-run` (`bool`, default `false`): Report what would change without writing anything.
  - `--system` (`bool`, default `false`): Remove the machine-wide guard `/etc/ssh/ssh_config.d/50-rex.conf` instead; on FreeBSD also removes the `Include` line that setup added to `/etc/ssh/ssh_config`. Needs root.
  - `--json` (`bool`, default `false`): Output what the run did as JSON.
  - `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Removes Rex's ssh guard and the `Include` line that puts it into effect. The terminfo entry stays installed in both modes, because shells already running with `TERM=xterm-rex` need it; no command deletes it.
- **`--json` Output Schema:** Help states it uses "the shape the setup uses". The shape itself is (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`. Other failure statuses (unverified: derive from live rex).
- **Rex API Method(s):** None (local).
- **Kore Equivalent:** `kore terminfo remove`
- **Kore Status:** `missing`

##### F.2.4 `rex terminfo show`
- **Usage:** `rex terminfo show [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Prints the terminfo source to stdout. Help example: `rex terminfo show | tic -x -`.
- **`--json` Output Schema:** None (no `--json` flag).
- **Error Cases & Exit Codes:** Unknown flag → `2`; success → `0`.
- **Rex API Method(s):** None (embedded terminfo source).
- **Kore Equivalent:** `kore terminfo show`
- **Kore Status:** `missing`

##### F.2.5 `rex terminfo host`
- **Usage:** `rex terminfo host [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands (help order):** `install`, `forget`, `ls` (alias `list`).
- **Behavior:** Installs `xterm-rex` on remote hosts and records them so ssh stops announcing `xterm-256color` to them. A record is compared, as a whole and ignoring case, against the destination as ssh resolves it. Only this account's own guard (written by `terminfo setup`) lets recorded hosts through.
- **Kore Equivalent:** `kore terminfo host`
- **Kore Status:** `missing`

##### F.2.5.1 `rex terminfo host install`
- **Usage:** `rex terminfo host install DESTINATION [-- SSH_OPTIONS...] [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** `DESTINATION` (required). Options after `--` are passed to `ssh` (e.g. `-- -p 2222`, `-- -J jump.example.com`).
- **Behavior:** Pipes the entry's source over ssh to the remote `tic`, which compiles it into `~/.terminfo` of the account connected as. Nothing else on the remote host is touched and no interactive session is started. Records the spelling typed; when ssh config rewrites it with `HostName`, records that name too.
- **`--json` Output Schema:** None (no `--json` flag).
- **Error Cases & Exit Codes:** Missing `DESTINATION` → `2`. Exit statuses for ssh or remote `tic` failure are (unverified: derive from live rex).
- **Rex API Method(s):** None (local `ssh` + hosts file).
- **Kore Equivalent:** `kore terminfo host install`
- **Kore Status:** `missing`

##### F.2.5.2 `rex terminfo host forget`
- **Usage:** `rex terminfo host forget HOST [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** `HOST` (required): the spelling that was recorded, in any case (see `terminfo host ls`).
- **Behavior:** Removes `HOST` from the hosts file so ssh goes back to announcing `xterm-256color` to it.
- **`--json` Output Schema:** None (no `--json` flag).
- **Error Cases & Exit Codes:** Missing `HOST` → `2`. A `HOST` that is not recorded is not an error: it prints `<host> was not recorded in <config-dir>/rex/terminfo-hosts` to stdout and exits `0` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:terminfo_host_forget_unknown`). The output for a recorded host: (unverified: derive from live rex output).
- **Rex API Method(s):** None (local).
- **Kore Equivalent:** `kore terminfo host forget`
- **Kore Status:** `missing`

##### F.2.5.3 `rex terminfo host ls` (alias: `list`)
- **Usage:** `rex terminfo host ls [flags]`
- **Flags:** `--json` (`bool`, default `false`, "output the list as JSON"), `-h, --help`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Prints recorded host spellings, one per line, in the order they were added.
  With no hosts recorded it prints `no hosts are recorded in <config-dir>/rex/terminfo-hosts` and exits `0` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:terminfo_host_ls_human`).
- **`--json` Output Schema:** `{ "file": "<config-dir>/rex/terminfo-hosts", "hosts": null }` with no hosts recorded: `file` is the hosts file path and `hosts` is `null`, not `[]` (measured: rex 1.0.1 probe, `e7_server_config_hosts_tools.json:terminfo_host_ls_json`; `terminfo status --json` also reports `"hosts": null`). The element type of a non-empty `hosts`: (unverified: derive from live rex --json output).
- **Error Cases & Exit Codes:** Unknown flag → `2`.
- **Rex API Method(s):** None (local).
- **Kore Equivalent:** `kore terminfo host ls` (alias `list`)
- **Kore Status:** `missing`

---

#### F.3 `rex skill`
- **Usage:** `rex skill [command] [flags]`
- **Flags:** `-h, --help`.
- **Subcommands (help order):** `status`, `setup`, `remove`, `show`.
- **Behavior:** Installs into each agent a skill that teaches it to use Rex and, if the agent supports it, a hook that tells the agent its Rex context at session start. All subcommands are idempotent. Bare `rex skill` prints the group help and exits `0` (verified live).
- **Kore Equivalent:** `kore skill`
- **Kore Status:** `exists-but-differs`. In `main.rs`, bare `kore skill` runs `show` instead of printing help; subcommand order is `show, status, setup, remove`; `setup` has a Kore alias `install` and a hidden legacy `hook-env` subcommand exists; `setup`/`remove` lack `--agent`, `--project`, `--dry-run`, `--json` (Kore's global `--json` is ignored by them), and `setup` lacks `--session-naming`.

##### F.3.1 `rex skill status`
- **Usage:** `rex skill status [flags]`
- **Flags:**
  - `--project` (`bool`, default `false`): Report on the current repository instead of your account.
  - `--json` (`bool`, default `false`): Print the report as JSON.
  - `-h, --help`.
- **Positional Args:** None. (`_index.txt` entries such as `skill status current outdated` are crawler artifacts, not subcommands.)
- **Behavior:** Reports, for each agent Rex knows, whether the agent was found on this machine and whether Rex's skill and hooks are installed in it. Nothing is changed. Each item is one of `current`, `outdated`, `missing`, `foreign`, `unreadable`, `unsupported`.
- **Human output:** One block per agent, a heading with the agent's display name and `(not found)` when it is not detected, then one indented row per item: kind, state, and the path with the home directory shown as `~` (no path for `unsupported`). Rex 1.0.1 reports four agents in this order: Claude Code, Codex, OpenCode, Pi (measured: rex 1.0.1 probe, `a_commands.json:skill_status_human`):
  ```
  Claude Code (not found)
    skill  missing      ~/.claude/skills/rex
    hook   missing      ~/.claude/settings.json

  Codex (not found)
    skill  missing      ~/.agents/skills/rex
    hook   missing      ~/.codex/hooks.json

  OpenCode (not found)
    skill  missing      ~/.agents/skills/rex
    hook   unsupported

  Pi (not found)
    skill  missing      ~/.agents/skills/rex
    hook   unsupported
  ```
- **`--json` Output Schema:** `{ "scope": "user", "harnesses": [ { "id", "detected", "items": [ { "kind", "path"?, "state" } ] } ] }`, where `id` is `claude`, `codex`, `opencode` or `pi`, `detected` is a bool, `kind` is `skill` or `hook`, `path` is absolute (left out for an `unsupported` hook), and `state` is one of the six item states (measured: rex 1.0.1 probe, `a_commands.json:skill_status_json`). The `scope` value with `--project` was not probed (presumably `"project"`).
- **Error Cases & Exit Codes:** Unknown flag → `2`. Other statuses (unverified: derive from live rex).
- **Rex API Method(s):** None (local filesystem inspection).
- **Kore Equivalent:** `kore skill status`
- **Kore Status:** `exists-but-differs`
  - `skill.rs`/`hooks.rs`: no `--project`; no per-agent `detected` report or per-agent grouping (Rex groups items under each of `claude`, `codex`, `opencode`, `pi`); no `unsupported` state, and adds a non-Rex `dangling` state (skill and hook) beside `unreadable`; ignores `CLAUDE_CONFIG_DIR`/`CODEX_HOME` (paths are hard-coded under `$HOME`); skill rows cover `claude`, `agents` (shared `~/.agents/skills`), `gemini`, `opencode`, `pi`, hook rows cover only `claude`, `codex`, `gemini`. Human output is a `KIND AGENT STATUS PATH` table; `--json` (global) prints pretty `{ "ok": true, "skills": [{agent,status,path}], "hooks": [{agent,status,path}] }` (Rex: `{ scope, harnesses: [{ id, detected, items: [{ kind, path?, state }] }] }`, measured).

##### F.3.2 `rex skill setup`
- **Usage:** `rex skill setup [flags]`
- **Flags (help order):**
  - `--agent AGENT` (`string`, repeatable): Use only `AGENT`, one of `claude`, `codex`, `opencode`, `pi`. (**[Kore-only]** additions such as `gemini` must be marked as such.)
  - `--project` (`bool`, default `false`): Set up the current repository instead of your account.
  - `--dry-run` (`bool`, default `false`): Report what would change without changing anything.
  - `--force` (`bool`, default `false`): Replace a skill named `rex` that Rex did not install.
  - `--session-naming` (`bool`): Tell agents to name the session after their task. Omitting it keeps each agent's installed choice (a first setup leaves it off; a newly added agent follows the already-set-up agents if they agree). `--session-naming` or `--session-naming=false` sets the choice for every agent.
  - `--json` (`bool`, default `false`): Print the result as JSON.
  - `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Installs the skill and hooks into the agents found on this machine, or into those named with `--agent`. If no agent is found, the skill alone goes into the shared `~/.agents/skills` directory. Agents sharing a skill directory get it written once. Hooks are added to each agent's settings file, leaving the rest unchanged; the output says how to approve a hook for agents that require approval. Config directories follow the agent's env var (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, ...) or its default. Running again updates anything an older Rex installed. A pre-existing skill named `rex` that Rex did not install is left alone and reported as a conflict unless `--force`.
- **`--json` Output Schema:** (unverified: derive from live rex --json output)
- **Error Cases & Exit Codes:** Unknown flag → `2`. Status for an invalid `--agent` value and whether a reported conflict is non-zero are (unverified: derive from live rex).
- **Rex API Method(s):** None (local filesystem).
- **Kore Equivalent:** `kore skill setup` (Kore keeps alias `install`)
- **Kore Status:** `exists-but-differs`
  - `main.rs`/`skill.rs`: only `--force`; lacks `--agent`, `--project`, `--dry-run`, `--session-naming`, `--json`; no env-var config dirs. Instead of the `~/.agents/skills` fallback, Kore always writes the Claude skill and hook (creating `~/.claude`), writes `~/.agents/skills/kore` only when `~/.codex` or `~/.agents` exists, and installs hooks only for `claude`, `codex`, `gemini`. A foreign file is skipped and the command still exits `0`.

##### F.3.3 `rex skill remove`
- **Usage:** `rex skill remove [flags]`
- **Flags (help order):**
  - `--agent AGENT` (`string`, repeatable): Use only `AGENT`, one of `claude`, `codex`, `opencode`, `pi`.
  - `--project` (`bool`, default `false`): Remove from the current repository instead of your account.
  - `--dry-run` (`bool`, default `false`): Report what would change without changing anything.
  - `--json` (`bool`, default `false`): Print the result as JSON.
  - `-h, --help`.
- **Positional Args:** None.
- **Behavior:** Removes Rex's skill and hooks from every agent Rex knows (including agents no longer installed), or from those named with `--agent`. Only files and hooks Rex installed are removed, including older copies of the skill in other directories the agent reads. Rex `skill remove` has no `--force`.
- **`--json` Output Schema:** (unverified: derive from live rex --json output)
- **Error Cases & Exit Codes:** Unknown flag → `2`. Other statuses (unverified: derive from live rex).
- **Rex API Method(s):** None (local filesystem).
- **Kore Equivalent:** `kore skill remove`
- **Kore Status:** `exists-but-differs`
  - `main.rs`/`skill.rs`: has `--force` (not in Rex; also deletes foreign files); lacks `--agent`, `--project`, `--dry-run`, `--json`; does not look for older skill copies in other directories.

##### F.3.4 `rex skill show`
- **Usage:** `rex skill show [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Prints the guide that Rex's skill gives agents to stdout (the same guide an installed skill reads).
- **`--json` Output Schema:** None (no `--json` flag).
- **Error Cases & Exit Codes:** Unknown flag → `2`; success → `0`.
- **Rex API Method(s):** None (embedded guide).
- **Kore Equivalent:** `kore skill show`
- **Kore Status:** `exists-but-differs` (prints `KORE_SKILL_GUIDE` from `skill.rs`, which documents the old block-only Kore CLI, `-T`, `--node`, `attach`, `wake`, `layout`, rather than the Rex-parity session/window/block CLI).

---

#### F.4 `rex help`
- **Usage:** `rex help [command] [flags]`
- **Flags:** `-h, --help`.
- **Positional Args:** `[command]` (optional command path, e.g. `rex help block send`).
- **Stdin/Stdout/Stderr:** Prints help for the root or the named command path to stdout.
- **`--json` Output Schema:** None.
- **Error Cases & Exit Codes:** Success → `0`. An unknown topic also exits `0`: verified live, `rex help <nonexistent>` prints the root help to stdout, writes nothing to stderr, and exits `0` (measured: rex 1.0.1 probe, `b_exit_codes.json:help_unknown`).
- **Rex API Method(s):** None.
- **Kore Equivalent:** `kore help`
- **Kore Status:** `exists-but-differs` (0.8.5: `kore help` prints grouped help and `kore help --json` emits the grouped command index; an unknown topic is a usage error and exits `2`, whereas Rex prints root help and exits `0`; see §0.1).

---

#### F.5 `rex version`
- **Usage:** `rex version [flags]`
- **Flags:**
  - `--json` (`bool`, default `false`): Output version information as JSON, broken into machine-friendly subfields.
  - `-h, --help`.
- **Note:** Rex has no `--version` / `-V` root flag; verified live, `rex --version` fails with `Error: unknown flag: --version` and exit `2`.
- **Positional Args:** None.
- **Stdin/Stdout/Stderr:** Prints the CLI version and the API revisions this client can speak (no server needed; `rex whoami` reports what the server speaks). Verified live human output (Rex 1.0.1):
  ```
  rex 1.0.1
  commit: <40-hex sha>
  built: <RFC 3339 UTC time>
  api: revision 31 (supports 0 to 31)
  ```
- **`--json` Output Schema:** Verified live (Rex 1.0.1). Output was two-space indented even with stdout piped:
  ```json
  {
    "rex_version": "1.0.1",
    "platform": "darwin_arm64",
    "commit": "<40-hex sha>",
    "built_at": "<RFC 3339 UTC time>",
    "dirty": false,
    "api_revision": 31
  }
  ```
  No minimum-revision field appears in the JSON even though the human output shows `supports 0 to 31`. The probe's Linux build gave the same keys and values with `"platform": "linux_amd64"`, so `platform` is `<os>_<arch>` (measured: rex 1.0.1 probe, `a_commands.json:version_human`, `version_json`). Kore should decide whether to keep the key name `rex_version` for parity or use `kore_version` (**[Kore-only]** rename, if chosen).
- **Error Cases & Exit Codes:** Unknown flag → `2`; success → `0`.
- **Rex API Method(s):** None (local CLI metadata).
- **Kore Equivalent:** `kore version`
- **Kore Status:** `exists-but-differs` (0.8.5: `-V/--version` root flag stays disabled and exits `2` with `Error: unknown flag: --version`; `kore version` prints the 4 legacy lines; `kore version --json` adds `kore_version`, `contract_version`, `contract_schema_version`, `rex_api_revision` (31), `control_api_revision` (1), `min_control_api_revision` (1), `protocol` and `vt_engine` alongside the legacy `api_revision: 31` alias; see §0.3).

---

### Group G: Kore-Only Extensions (**[Kore-only]**)

Commands and capabilities with **no Rex counterpart**. They must be marked **[Kore-only]** in `--help` and `skill show`. The "Exists in kore-cli" column was checked against `v2/crates/kore-cli/src/main.rs`.

| Command | Usage | Exists in kore-cli | Purpose & Notes |
| --- | --- | --- | --- |
| `kore daemon` **[Kore-only]** | `kore [-T TOKEN] daemon [--bind ADDR] [--host-id ID] [--label L] [--runtime-dir DIR] [--relay URL] [--relay-token T] [--peer URL]... [--join URL]` | yes | Foreground daemon with multi-node peer federation and relay. `--bind` defaults to `0.0.0.0:8198`; `--host-id`, `--label`, `--runtime-dir`, `--relay`, `--relay-token`, `--join` also read `KORE_HOST_ID`, `KORE_LABEL`, `KORE_RUNTIME_DIR`, `KORE_RELAY_URL`, `KORE_RELAY_TOKEN`, `KORE_JOIN_URL`. Should converge with `kore server run` while keeping federation flags. |
| `kore relay` **[Kore-only]** | `kore relay [--bind ADDR]` | yes | Stateless edge relay for NAT-traversed multi-host connections. `--bind` defaults to `0.0.0.0:8199`. `-T` is global; without it a token is generated and printed. |
| `kore attach` **[Kore-only]** | `kore attach TARGET [--relay-host HOST_ID] [--node IP]` | yes | Interactive raw-TTY attach over WS (`Ctrl-]` detaches) with viewport-first render (`ws.rs`). A `--transport auto\|ws\|mosh` flag is **proposed only**; it does not exist. |
| `kore wake` **[Kore-only]** | `kore wake TARGET [--node IP]` | yes | Wake a dormant block restored from a VtStore checkpoint. |
| `kore layout` **[Kore-only]** | `kore layout [--json]` | yes | Print the authoritative split layout tree (`--json` is per-command). |
| `kore hosts default` **[Kore-only]** | `kore hosts default ALIAS` | yes | Mark a host alias as the default in `~/.config/kore/hosts.json`. |
| `kore __internal` **[Kore-only]** (hidden) | `kore __internal skill` / `kore __internal session-start [--agent NAME]` | yes | Entry points for installed skill stubs and `SessionStart` hooks. |
| `kore skill hook-env` **[Kore-only]** (hidden) | `kore skill hook-env` | yes | Legacy alias for `kore __internal session-start`. |
| `--node IP` **[Kore-only]** | Per-subcommand flag on `new`, `ls`, `run`, `attach`, `send`, `send-key`, `capture`, `wake`, `kill`, `split`, `cp`, `forward list/add/rm`, `wait` | yes (per-subcommand, not global) | Target a federated peer node. Promoting it to a global flag is a proposal. |
| `kore cluster` **[Kore-only]** | `kore cluster roster\|join` | no (proposed) | Federation management across peer hosts. Not implemented. |
| Mosh transport **[Kore-only]** | `--transport mosh` / `--mosh-port START:END` | no (proposed) | UDP roaming transport for interactive attach and federated links. Nothing mosh-related exists in kore-cli source. |

---

## 3. Master Parity & Ownership Matrix

**Ownership key:**
- **`server/CLI`** — Linux agent owns both CLI implementation and local/daemon logic (no cross-client protocol contract blocker, or purely local/CLI).
- **`shared`** — Needs shared wire/protocol contract first (JSON-RPC/WS control API, unified `session`/`window`/`layer`/`block`/`client` model, `target.resolve`, block creators, client actions/keymap, data-ticket streams) so macOS/web clients and Linux daemon/CLI stay in lockstep.

| # | Rex Command | Kore Equivalent | Kore Status | Owner | Notes / Primary Gap |
| --- | --- | --- | --- | --- | --- |
| 1 | `rex new` | `kore new` | `exists-but-differs` | `shared` | Needs `session.create` model + flags (`-c`, `--keep-open`, `--shell`, `--interactive`, `--env`, `--window`) |
| 2 | `rex ls` (`list`) | `kore ls` (`list`) | `exists-but-differs` | `shared` | Lists blocks today; must list sessions via `session.list` + `-q`, `--short` |
| 3 | `rex run` | `kore run` | `exists-but-differs` | `shared` | Needs `session.new_window`/`new_split`, `--split`, `--ratio`, `-b/-s/-w/-c`, `--keep-open`, `--shell`, `--interactive`, `--env`, `--label`, `--focus`, `--wait` exit contract |
| 4 | `rex split` | `kore split` | `exists-but-differs` | `shared` | Needs `session.new_split`, `--split` (`above`/`below`), `--ratio PCT` (default 50), `-b/-s/-w/-c`, `-- COMMAND...`, `--wait` |
| 5 | `rex do` | `kore do` | `missing` | `shared` | Needs Lua runtime, `client.action`, `client.perform`, `rex.on`, `--args`, `-e`, `-a` |
| 6 | `rex send` | `kore send` | `exists-but-differs` | `shared` | Needs `-b/-s/-w`, `KORE_BLOCK` default, optional positional `TEXT`, `com.superlogical.terminal.write` |
| 7 | `rex send-key` | `kore send-key` | `exists-but-differs` | `shared` | Needs Rex key syntax (`ctrl+c`, `[KeyQ]`), `--action`, `-b/-s/-w`, `block.event` key payload |
| 8 | `rex capture` | `kore capture` | `exists-but-differs` | `shared` | Needs `-b/-s/-w`, `--format text\|html\|vt`, `--trim`, `--unwrap`, full scrollback + `blob_read` pagination |
| 9 | `rex kill` | `kore kill` | `exists-but-differs` | `shared` | Kills single block today; must atomically resolve and `session.destroy` multiple `SESSION...`, print nothing on success, exit `3` for not-found or ambiguous sessions |
| 10 | `rex open` | `kore open URL` | `exists-but-differs` | `shared` | Kore takes one URL and broadcasts an open-url event. Needs client selection (`-C`/`REX_CLIENT` order from `rex_open.txt`), files, multiple `URL\|FILE...`. Rex is also installed as `rex-open` and sets `BROWSER=rex-open` in its terminals (`rex_open.txt`, see §A.10); Kore has no `kore-open` multicall name yet |
| 11 | `rex cp` | `kore cp` | `exists-but-differs` | `shared` | Needs `fs` block creator, `HOSTLABEL:path`, `-r`, `--progress`, `-s`, multi-source, globs, atomic staging |
| 12 | `rex forward` (`fwd`) | `kore forward` (`fwd`) | `exists-but-differs` | `shared` | Subcommand set differs (Kore `list/add/rm` vs Rex `new/open/share/ssh-agent/ls/close`). Bare `kore forward` runs `list` |
| 13 | `rex forward new` | — (`kore forward add` is unrelated) | `missing` | `shared` | Needs the `com.superlogical.tunnel` block creator, `-L`/`-R`, Unix sockets; exit `3` when its session is missing or destroyed |
| 14 | `rex forward open` | — | `missing` | `shared` | Needs `com.superlogical.terminal.ports` + `com.superlogical.tunnel` + `$BROWSER` launch |
| 15 | `rex forward share` | — | `missing` | `shared` | Needs `com.superlogical.tunnel` (flavor names: unverified) |
| 16 | `rex forward ssh-agent` | — | `missing` | `shared` | Needs a per-terminal `SSH_AUTH_SOCK` that leads to the forwarded agent (`rex_forward_ssh-agent.txt`) |
| 17 | `rex forward ls` (`list`) | `kore forward list` (no `ls` alias) | `exists-but-differs` | `shared` | Needs `ls` name, `-s`, `-A`, `-q`, `--short`, `STATE`/`DIRECTION`, orphan warning, tunnel blocks |
| 18 | `rex forward close` | — (`kore forward rm` is unrelated) | `missing` | `shared` | Needs multi-ID close, `-s`, `--orphaned`, `--all` over `block.close` |
| 19 | `rex focus` | `kore focus` | `exists-but-differs` | `shared` | Needs `-s`, `-w`, `--wrap`, window targets (1-based index/label/ID), `session.focus_*` |
| 20 | `rex zoom` | `kore zoom` | `exists-but-differs` | `shared` | Needs `-b/-s/-w`, `--on`, `--off`, `KORE_BLOCK` default, `session.zoom_block` |
| 21 | `rex move` | `kore move` | `exists-but-differs` | `shared` | Needs the Rex usage and flags from `rex_move.txt`, `above`/`below`, `--ratio PCT`, `-s/-w`, cross-window `session.move_block` |
| 22 | `rex swap` | `kore swap` | `exists-but-differs` | `shared` | Needs `-s/-w`, cross-window `session.swap_blocks` |
| 23 | `rex resize` | `kore resize` | `exists-but-differs` | `shared` | Rex help: `rex resize [BLOCK]` with no options beyond `-h`. Kore's `--dir`/`--delta`/`--ratio` are **[Kore-only]** |
| 24 | `rex session` | `kore session` | `missing` | `shared` | Command group for session lifecycle |
| 25 | `rex session new` | `kore session new` | `missing` | `shared` | Alias of `new` (`session.create`) |
| 26 | `rex session ls` (`list`) | `kore session ls` (`list`) | `missing` | `shared` | Alias of `ls` (`session.list`) |
| 27 | `rex session inspect` | `kore session inspect` | `missing` | `shared` | Needs `session.view` + `session.list_clients` |
| 28 | `rex session rename` | `kore session rename` | `missing` | `shared` | Needs `session.set_label` |
| 29 | `rex session move` | `kore session move` | `missing` | `shared` | Needs `session.move` + `--before`/`--after`/`--index` |
| 30 | `rex session kill` | `kore session kill` | `missing` | `shared` | Alias of `kill` (`session.destroy`) |
| 31 | `rex window` | `kore window` | `missing` | `shared` | Command group for window/tab lifecycle |
| 32 | `rex window new` | `kore window new` | `missing` | `shared` | Needs `session.new_window` |
| 33 | `rex window ls` (`list`) | `kore window ls` (`list`) | `missing` | `shared` | Needs `session.view` + `-s`, `-A`, `-q`, `--short`, `--json` |
| 34 | `rex window inspect` | `kore window inspect` | `missing` | `shared` | Needs `session.view` window inspection |
| 35 | `rex window focus` | `kore window focus` | `missing` | `shared` | Needs `session.focus_window` / `focus_next_window` / `focus_previous_window` |
| 36 | `rex window move` | `kore window move` | `missing` | `shared` | Needs `session.move_window` + `session.transfer_window` (`--to`, `--focus`) |
| 37 | `rex window rename` | `kore window rename` | `missing` | `shared` | Needs `session.set_window_label` |
| 38 | `rex window close` | `kore window close` | `missing` | `shared` | Needs `session.close_window` |
| 39 | `rex block` | `kore block` | `missing` | `shared` | Command group for block operations |
| 40 | `rex block new` | `kore block new` | `missing` | `shared` | Not implemented in rex 1.0.1: exits `1` with `Error: command "rex block new" is not implemented` (measured, §C.3.1); `session.new_block` is the related API method |
| 41 | `rex block ls` (`list`) | `kore block ls` (`list`) | `missing` | `shared` | Needs `session.list_blocks` + `-s`, `-w`, `-A`, `-q`, `--short`, `--json` |
| 42 | `rex block inspect` | `kore block inspect` | `missing` | `shared` | Needs `session.describe_block` |
| 43 | `rex block focus` | `kore block focus` | `missing` | `shared` | Needs `session.focus_block` |
| 44 | `rex block types` | `kore block types` | `missing` | `shared` | Needs `block_creator.list` |
| 45 | `rex block send` | `kore block send` | `missing` | `shared` | Alias of `send` |
| 46 | `rex block send-key` | `kore block send-key` | `missing` | `shared` | Alias of `send-key` |
| 47 | `rex block capture` | `kore block capture` | `missing` | `shared` | Alias of `capture` |
| 48 | `rex block zoom` | `kore block zoom` | `missing` | `shared` | Alias of `zoom` |
| 49 | `rex block move` | `kore block move` | `missing` | `shared` | Alias of `move` |
| 50 | `rex block swap` | `kore block swap` | `missing` | `shared` | Alias of `swap` |
| 51 | `rex block stream` | `kore block stream` | `missing` | `shared` | Not implemented in rex 1.0.1: exits `1` with `Error: command "rex block stream" is not implemented` (measured, §C.3.12). An implementation would need `data.connect` + `/api/data` |
| 52 | `rex block call` | `kore block call` | `missing` | `shared` | Needs `block.method` + `@file`/`-` args + TTY/pipe JSON formatting |
| 53 | `rex block rename` | `kore block rename` | `missing` | `shared` | Needs `session.set_block_label` |
| 54 | `rex block close` | `kore block close` | `missing` | `shared` | Needs `block.close` (multi-block) |
| 55 | `rex client` | `kore client` | `missing` | `shared` | Command group for connected client registry |
| 56 | `rex client ls` (`list`) | `kore client ls` (`list`) | `missing` | `shared` | Needs `client.list` + `-s`, `--all`, `-q`, `--short`, `--json` |
| 57 | `rex client inspect` | `kore client inspect` | `missing` | `shared` | Needs `client.inspect` |
| 58 | `rex events` | `kore events` | `exists-but-differs` | `shared` | Needs `-s`, `--all`, `--json` (human default), the `{ type, payload }` / `session_event` envelope (§D.1, measured), exit `130` with `Error: interrupted` on interrupt and `4` when the server goes away (both measured) |
| 59 | `rex wait` | `kore wait` | `exists-but-differs` | `shared` | Needs block/window/session targets, `-s`, `-w`, `--for`, `--json`, documented exit codes (`1`/`3`/child status, modulo 256; `3` for not-found and ambiguous targets and `1` for `--for` expiry are measured); `--json` payload `{"exit_code":N,"error":"exit status N"}`; Kore matches only exact id/name and has no `% 256` |
| 60 | `rex api` | `kore api METHOD PATH [-d DATA]` | `exists-but-differs` | `shared` | Kore is a raw REST passthrough; convert to `call`/`list`/`describe` subcommands |
| 61 | `rex api call` | `kore api call` | `missing` | `shared` | Needs control API dispatch, `-s` attach+inject, `@file`/`-`, TTY/pipe JSON |
| 62 | `rex api list` (`ls`) | `kore api list` (`ls`) | `missing` | `shared` | Needs `help.all` |
| 63 | `rex api describe` | `kore api describe` | `missing` | `shared` | Needs `help.all` method lookup + formatter |
| 64 | `rex actions` | `kore actions` | `missing` | `shared` | Needs `client.inspect` (with `-C`) and `client.keymap` (server actions) |
| 65 | `rex server` | `kore server` | `missing` | `server/CLI` | Command group for server management |
| 66 | `rex server run` | `kore server run` | `missing` | `server/CLI` | Unify with `kore daemon`; implement the 28 options in `rex_server_run.txt` |
| 67 | `rex server start` | `kore server start` | `missing` | `server/CLI` | Detached spawn + `--env`, `--log-max-size 50MiB`, `--json` |
| 68 | `rex server status` | `kore server status` | `missing` | `shared` | Needs `server.status` schema (listeners, config, tailscale, pairing, revisions) |
| 69 | `rex server logs` | `kore server logs` | `missing` | `server/CLI` | Local detached log reader + `--follow` across rotation, `-n`, `--all`, `--state-dir` |
| 70 | `rex server tailscale` | `kore server tailscale` | `missing` | `shared` | Tailscale node command group |
| 71 | `rex server tailscale on` | `kore server tailscale on` | `missing` | `shared` | Embedded tsnet control RPC + auth-key-file/tags/control-url |
| 72 | `rex server tailscale off` | `kore server tailscale off` | `missing` | `shared` | Embedded tsnet disable RPC |
| 73 | `rex server tailscale logout` | `kore server tailscale logout` | `missing` | `shared` | Embedded tsnet logout RPC |
| 74 | `rex server tailscale login` | `kore server tailscale login` | `missing` | `shared` | Embedded tsnet login URL RPC |
| 75 | `rex server tailscale rename` | `kore server tailscale rename` | `missing` | `shared` | Embedded tsnet rename RPC + DNS label validation |
| 76 | `rex server tailscale pair` | `kore server tailscale pair` | `missing` | `shared` | QR rendering of `server.status.tailscale.https.url` |
| 77 | `rex server stop` | `kore server stop` | `missing` | `shared` | Local-only stop + `--if-idle` atomic refusal RPC + `--discard` + exit `4` on old server |
| 78 | `rex server install` | `kore server install` | `missing` | `server/CLI` | Local systemd/Windows + remote `ssh://` installer (`--user`, `--package`, `--label`, `--channel`, `--yes`, `--json`) |
| 79 | `rex server uninstall` | `kore server uninstall` | `missing` | `server/CLI` | Undo `server install` locally or over `ssh://` |
| 80 | `rex config` | `kore config` | `missing` | `shared` | Config command group (`init.lua` contract) |
| 81 | `rex config check` | `kore config check` | `missing` | `shared` | Local `init.lua` validator + trust rules + diagnostics schema |
| 82 | `rex config reload` | `kore config reload` | `missing` | `shared` | Needs `server.config_reload` (local-only) + `keymap_changed`/`hosts_changed` events |
| 83 | `rex keymap` | `kore keymap` | `missing` | `shared` | Needs `client.keymap` resolution engine + `--request` + `--json` |
| 84 | `rex login-server` | `kore login-server` | `missing` | `server/CLI` | Root multi-account PAM/HuJSON proxy daemon |
| 85 | `rex hosts` | `kore hosts` | `exists-but-differs` | `shared` | Needs `hosts.list`/`put`/`remove` server-synced model + offline held queue |
| 86 | `rex hosts list` | `kore hosts list` | `exists-but-differs` | `shared` | Needs `hosts.list` schema + `FROM`/`SOURCE` + offline cache warnings |
| 87 | `rex hosts add` | `kore hosts add` | `exists-but-differs` | `shared` | Needs multi-endpoint + `--icon` + `hosts.put` |
| 88 | `rex hosts edit` | `kore hosts edit` | `missing` | `shared` | Needs `--label`, `--endpoint`, `--icon` + `hosts.put` |
| 89 | `rex hosts remove` | `kore hosts remove` | `missing` | `shared` | Kore has only `hosts rm ALIAS` (local `hosts.json`, case-sensitive); Rex removes by LABEL ignoring case via `hosts.remove`, prints `Removed <label>.`, and exits `1` (Kore: `3`) for an unknown label (measured) |
| 90 | `rex hosts check` | `kore hosts check` | `missing` | `shared` | Parallel `server.status` reachability probe + `reachable`/`not reachable from here`/`down` + `host_id` check |
| 91 | `rex whoami` | `kore whoami` | `exists-but-differs` | `shared` | Needs `server.whoami` + `server.status`; `--json` is a flat object with `principal`, `account`, server identity fields and, inside a terminal, `session_id`/`window_id`/`block_id` (measured, §E.6); exit `4` with no server |
| 92 | `rex completion` | `kore completion` | `missing` | `server/CLI` | Shell completion group |
| 93 | `rex completion bash` | `kore completion bash` | `missing` | `server/CLI` | `clap_complete` Bash |
| 94 | `rex completion zsh` | `kore completion zsh` | `missing` | `server/CLI` | `clap_complete` Zsh |
| 95 | `rex completion fish` | `kore completion fish` | `missing` | `server/CLI` | `clap_complete` Fish |
| 96 | `rex completion powershell` | `kore completion powershell` | `missing` | `server/CLI` | `clap_complete` PowerShell |
| 97 | `rex completion nu` | `kore completion nu` | `missing` | `server/CLI` | `clap_complete_nushell` Nushell |
| 98 | `rex terminfo` | `kore terminfo` | `missing` | `server/CLI` | Terminfo management group |
| 99 | `rex terminfo status` | `kore terminfo status` | `missing` | `server/CLI` | Local terminfo + ssh guard inspector (`--json`) |
| 100 | `rex terminfo setup` | `kore terminfo setup` | `missing` | `server/CLI` | `tic` install + OpenSSH ≥ 7.8 guard (`--entry-only`, `--dry-run`, `--system`, `--json`) |
| 101 | `rex terminfo remove` | `kore terminfo remove` | `missing` | `server/CLI` | Remove ssh guard (`--dry-run`, `--system`, `--json`) |
| 102 | `rex terminfo show` | `kore terminfo show` | `missing` | `server/CLI` | Print embedded terminfo source |
| 103 | `rex terminfo host` | `kore terminfo host` | `missing` | `server/CLI` | Remote terminfo host group |
| 104 | `rex terminfo host install` | `kore terminfo host install` | `missing` | `server/CLI` | Pipe source to remote `tic` over `ssh` + record spelling & `HostName` |
| 105 | `rex terminfo host forget` | `kore terminfo host forget` | `missing` | `server/CLI` | Remove spelling from local ssh guard hosts file |
| 106 | `rex terminfo host ls` (`list`) | `kore terminfo host ls` (`list`) | `missing` | `server/CLI` | List recorded terminfo hosts (`--json`) |
| 107 | `rex skill` | `kore skill` | `exists-but-differs` | `server/CLI` | Bare `kore skill` should print help rather than `show` |
| 108 | `rex skill status` | `kore skill status` | `exists-but-differs` | `server/CLI` | Add `--project`, the `unsupported` state, a per-agent `detected` report with Rex's `{ scope, harnesses }` JSON, env config dirs (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`); drop the Kore-only `dangling` state |
| 109 | `rex skill setup` | `kore skill setup` | `exists-but-differs` | `server/CLI` | Add `--agent`, `--project`, `--dry-run`, `--session-naming`, `--json`, shared `~/.agents/skills` fallback |
| 110 | `rex skill remove` | `kore skill remove` | `exists-but-differs` | `server/CLI` | Match the flags in `rex_skill_remove.txt`. Kore's `--force` also deletes foreign files |
| 111 | `rex skill show` | `kore skill show` | `exists-but-differs` | `server/CLI` | Update embedded guide to full Rex-parity session/window/block CLI |
| 112 | `rex help` | `kore help` | `exists-but-differs` | `server/CLI` | 0.8.5: grouped help from the registry; `kore help --json [COMMAND]` adds a machine-readable index. Remaining difference: an unknown topic exits `2` (usage error), while Rex prints root help and exits `0` (§0.1) |
| 113 | `rex version` | `kore version` | `exists-but-differs` | `shared` | 0.8.5: `version` subcommand + `--json` exist, with `kore_version`, `rex_api_revision` 31, `control_api_revision` 1, and a legacy `api_revision` alias for one release (§0.3). Key names differ from Rex's `rex_version`; `-V/--version` remains rejected like Rex |
| — | *(Kore-only)* | `kore daemon` | `kore-only` | `server/CLI` | Multi-node federation + relay daemon flags (align with `server run`) |
| — | *(Kore-only)* | `kore relay` | `kore-only` | `shared` | Stateless zero-knowledge edge relay |
| — | *(Kore-only)* | `kore attach` | `kore-only` | `shared` | Raw TTY attach over WS v2 (`--relay-host`, `--node`). Mosh / `--transport` is a proposal and does not exist |
| — | *(Kore-only)* | `kore wake` | `kore-only` | `shared` | Wake dormant checkpointed block |
| — | *(Kore-only)* | `kore layout` | `kore-only` | `server/CLI` | ASCII split-tree viewer |
| — | *(Kore-only)* | `kore hosts default` | `kore-only` | `server/CLI` | Local default host alias in `hosts.json` |
| — | *(Kore-only)* | `kore __internal` | `kore-only` | `server/CLI` | Hidden skill/SessionStart hook entrypoints |
| — | *(Kore-only)* | `kore skill hook-env` | `kore-only` | `server/CLI` | Hidden legacy alias for `__internal session-start` |

### Summary Counts (113 Rex Commands/Subcommands)
- **`exists-and-matches`:** `0`
- **`exists-but-differs`:** `31` (`new`, `ls`, `run`, `split`, `send`, `send-key`, `capture`, `kill`, `open`, `cp`, `forward`, `forward ls`, `focus`, `zoom`, `move`, `swap`, `resize`, `events`, `wait`, `api`, `hosts`, `hosts list`, `hosts add`, `whoami`, `skill`, `skill status`, `skill setup`, `skill remove`, `skill show`, `help`, `version`)
- **`missing`:** `82` (primarily `session *`, `window *`, `block *`, `client *`, `do`, `actions`, `api call/list/describe`, `forward new/open/share/ssh-agent/close`, `server *`, `config *`, `keymap`, `login-server`, `hosts edit/remove/check`, `completion *`, `terminfo *`)
- **`kore-only` extensions:** `8` existing commands (`daemon`, `relay`, `attach`, `wake`, `layout`, `hosts default`, `__internal`, hidden `skill hook-env`) plus root-level `-T/--token` and per-subcommand `--node`. `cluster`, `--transport` and `--mosh-port` are proposals only.
