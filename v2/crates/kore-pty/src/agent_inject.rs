//! Universal 3-Layer Agent Auto-Injection Driver Registry
//! (`claude`, `codex`, `opencode`, `pi`, `agy`, `gemini`, `shared`/`generic`).
//!
//! Converges all agent integration concerns into one data-driven `AgentProfile` registry:
//! 1. **Universal PTY Environment Injection** (`build_injected_env`): Rex-aligned
//!    `KORE_SERVER`, `KORE_HOST`, `KORE_SESSION`, `KORE_WINDOW`, `KORE_BLOCK`,
//!    `KORE_OSC7577_TOKEN` (+ `OSC7577_TOKEN`), `TERM_PROGRAM=kore`,
//!    `TERM_PROGRAM_VERSION`, plus `KORE_AGENT` and concise `KORE_AGENT_PROMPT`
//!    for coding agents — NEVER injecting daemon auth tokens (`KORE_TOKEN`).
//! 2. **OSC 7501 Activity + OSC 9;4 Progress + OSC 7577 Signed Resume + OSC 777 Notifications**:
//!    pure wire-format encoders shared by agent lifecycle hooks, ACP bridge, and tests.
//! 3. **Universal & Native Skill + Hook Installer** (`install_agent_integrations_opts`,
//!    `inspect_agent_integrations_opts`, `uninstall_agent_integrations_opts`):
//!    - Respects native agent config env vars (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
//!      `OPENCODE_CONFIG_DIR`, `PI_CODING_AGENT_DIR`, `GEMINI_CONFIG_DIR`) in user mode,
//!      and strictly scopes paths under `./` in `--project` mode.
//!    - Shares `~/.agents/skills/kore/SKILL.md` once across agents that read it
//!      (`codex`, `opencode`, `pi`, `agy`, `shared` / Cursor / Windsurf / Goose / Amp / Aider).
//!    - Falls back to installing `~/.agents/skills/kore/SKILL.md` even when no known
//!      agent directory is detected, so ANY future agent discovers Kore automatically.
//!    - Claude Code: includes `"matcher": ""` on `PreToolUse`, `PostToolUse`, `Notification`.
//!    - Codex: installs ONLY Codex-supported hook events in `hooks.json` (no unsupported
//!      Claude `statusMessage` fields) AND safely enables `features.codex_hooks = true`
//!      in `config.toml` while preserving all existing user TOML settings.
//!    - Gemini CLI: kept cleanly separate from `agy`, using Gemini-native hook events
//!      (`BeforeTool`, `AfterTool`, `AfterAgent`) in `~/.gemini/settings.json`.
//!    - Antigravity (`agy`): uses `~/.agents/skills/kore/SKILL.md` cleanly.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use kore_proto::APP_VERSION;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::osc7577::hmac_sha256_hex;
use crate::types::unix_now;

pub const SKILL_OWNERSHIP_MARKER: &str =
    r#"<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->"#;
pub const LEGACY_HOOK_MARKER: &str = "kore skill hook-env";
pub const LEGACY_HOOK_AGENT_PY_MARKER: &str = "kore-agent.py";
pub const LEGACY_HOOK_V20_MARKER: &str = "kore __internal hook ";
pub const V2_SESSION_START_MARKER: &str = "kore __internal session-start";
pub const V2_HOOK_EVENT_MARKER: &str = "kore __internal hook-event";

/// Default dynamic `SKILL.md` stub (session-naming disabled by default, matching Rex).
pub const KORE_SKILL_STUB_V2: &str = r#"---
name: kore
description: Use the kore CLI to manage multi-host sessions, windows, blocks, split panes, embedded browser/file panels, commands, terminal output, file transfer, port forwards, and ACP agents.
metadata:
  kore-stub: "3"
---
<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->

Run `kore __internal skill --feature-session-naming=false` and follow the guide it prints.
The guide comes from the installed Kore CLI, so it always reflects the exact commands
available in this version.

If the command fails, start with `kore whoami --json`, then use `kore --help` and
`kore COMMAND --help`.

Quick fallback reference:
- `kore ls` / `kore view` / `kore hosts list` / `kore new [LABEL] [-- CMD...]`
- Cross-node (zero-token Hub proxy): `kore -N <NODE_LABEL|IP> <CMD...>`
- Windows & panels (non-focus-stealing in Agent panes):
  - `kore split --direction right|left|up|down [--flavor terminal|browser|file] [--url URL] [--path DIR]`
  - `kore open <URL|DIR|FILE>` or `kore open --flavor browser --url <URL> [--floating]`
  - `kore block set-config <BLOCK> --url <URL> | --path <DIR>`
- Commands & I/O:
  - `kore run [--split right|below] [--wait] [--output] [--for 60s] -- CMD...`
  - `kore send -b <BLOCK> --enter 'text'` / `kore send-key -b <BLOCK> ctrl+c`
  - `kore capture -b <BLOCK> [--lines 200] [--screen] --trim` / `kore wait <TARGET>`
- Safe cleanup (explicit IDs only; `kill` kills ONE block, `session kill` requires 2FA):
  - `kore kill <BLOCK>` / `kore window close <WINDOW>` / `kore session kill <SESSION>`
- Files & forwards: `kore cp [-r] SOURCE... DEST` / `kore forward new -L 8080:127.0.0.1:3000`
"#;

/// Render the `SKILL.md` stub with explicit `--feature-session-naming` toggle.
pub fn render_skill_stub(session_naming: bool) -> String {
    if !session_naming {
        return KORE_SKILL_STUB_V2.to_string();
    }
    KORE_SKILL_STUB_V2.replace(
        "kore __internal skill --feature-session-naming=false",
        "kore __internal skill --feature-session-naming=true",
    )
}

/// Complete, 100% v0.8.2 / v2.1 Kore CLI guide emitted by `kore skill show` and
/// `kore __internal skill`.
pub const KORE_SKILL_GUIDE: &str = r#"# Kore CLI Guide (v0.8.2 / v2.1)

When running inside a Kore terminal, `KORE_SERVER`, `KORE_HOST`, `KORE_SESSION`, `KORE_WINDOW`, and `KORE_BLOCK` identify your daemon, node, session, window, and active pane (zero bearer tokens are ever injected into child shells).
Without `-S/--server`, `kore` auto-discovers: `KORE_SERVER` -> local `<runtime_dir>/daemon.sock` (zero-token UDS) -> default host in `~/.config/kore/hosts.json`.
Use `-N/--node <LABEL|IP>` to run any command on a cluster peer transparently through the local Hub (zero token needed). Passing `-S HOST` clears inherited local `KORE_BLOCK` so remote commands never target a local pane by mistake.

## Global Flags & 5-Level Exit Codes
- `-N, --node <LABEL|IP>` — transparently proxy any RPC/command to a cluster peer through the local Hub (zero-token; list online peers with `kore hosts list`)
- `-S, --server <LABEL|ADDRESS>` — host label from `kore hosts`, cluster peer label, `unix://...`, `https://...`, `ssh://...`, `mosh://...`, or `relay+tls://...`
- `-C, --client <LABEL|ID>` — target a connected client app (`KORE_CLIENT`)
- `--confirm <TOKEN>` — supply a single-use daemon confirmation token for high-blast-radius destructive actions
- `--fp <sha256:...|spki-sha256:...>` — expected TLS certificate or SPKI fingerprint pin (`KORE_TLS_FP`)
- `--autostart[=true|false]` — automatically start a missing local server (default `true`)
- `--timeout <DURATION>` — request/connect timeout (default `10s`)
- `--color <auto|always|never>` — colorize diagnostics
- Exit codes: `0` ok | `1` runtime/server error | `2` usage/bad args/aborted confirmation | `3` target not found/ambiguous | `4` unreachable/auth/timeout (`run --wait`, `split --wait`, and `wait` pass through the child exit code)

## Safety & 2FA Confirmation Rules
- **Explicit targets only**: destructive commands (`kill`, `block close`, `window close`, `session kill`) NEVER fall back to an implicit default target when given an empty/blank string (always exit 2).
- **`kore kill <BLOCK>...` kills ONLY individual blocks** (never whole sessions).
- **`kore session kill <SESSION>...` destroys a session** and triggers daemon-enforced 2FA confirmation whenever the target is `default` with live blocks, has `>1` live blocks, or contains active coding agents (`agy`/`claude`/`codex`/`gemini`). Inside an Agent pane, confirmation is routed to the user's connected Web Workbench (`ui.prompt`) or refused cleanly with exit 2.
- **Non-focus-stealing default**: inside an Agent pane (`$KORE_BLOCK`), `kore run`, `kore split`, `kore open`, and `kore window new` default to `--focus=false` so they never steal the user's active terminal focus unless `--focus=true` is passed explicitly.

## Unified 4-Level Workspace Hierarchy & Polymorphic Panels
Kore organizes workspaces as:
`Host Node (daemon) -> Session (project) -> Tab (window) -> Panel (block: terminal | file | browser | custom)`

Every Tab (Window) holds a 4-way tiled split tree plus optional floating layers. Any Panel inside a Tab can be:
- `terminal` (`kore.terminal.shell`) — PTY-backed interactive shell or coding agent
- `file` (`kore.file`) — live remote file browser/editor panel (`panel_config: {"path": "/dir"}`)
- `browser` (`kore.browser`) — live embedded browser/preview panel (`panel_config: {"url": "http://host:port/..."}`)
- `kore.panel.<name>` / `custom:<name>` — extensible custom virtual panels

Opening & updating panels in the user's Workbench:
- `kore open <URL>` — open a live embedded Browser panel beside the current pane (e.g. a web app or report you built)
- `kore open <DIR|FILE>` — open a live File Explorer panel rooted at `<DIR>` (or previewing `<FILE>`)
- `kore open --flavor browser --url <URL> [--floating] [--focus=true|false]` / `kore open --flavor file --path <DIR> [--floating]`
- `kore split --direction right|left|up|down [--ratio PCT] --flavor browser --url <URL>`
- `kore split --direction right|left|up|down [--ratio PCT] --flavor file --path <DIR>`
- `kore block set-config <BLOCK> --url <URL>` / `--path <DIR>` / `--config '{...}' --merge` — navigate an existing Browser or File panel in-place with zero remount
- `kore view [SESSION] [--all] [--json]` — inspect the full `Host Node -> Session -> Tab -> Panel` hierarchy including detached blocks, flavors, and `panel_config`

## Common Commands (Sessions, Panes & Terminal I/O)
- `kore ls [--json] [-q]` (alias `list`) — list sessions on the server
- `kore view [SESSION] [--all] [--json]` — view Host Node -> Session -> Tab -> Panel tree
- `kore new [LABEL] [-c DIR] [--window LABEL] [--flavor terminal|file|browser] [--path DIR] [--url URL] [--keep-open] [--shell SHELL|none] [--interactive] [--env NAME[=VAL]] [--json] [-- CMD...]` — create a new session
- `kore run [--split right|left|above|below] [--ratio PCT] [-b BLOCK] [-s SESSION] [-w WINDOW] [-c DIR] [--keep-open] [--shell SHELL|none] [--interactive] [--label TEXT] [--focus=false] [--wait] [--output|-o] [--for DURATION] [--json] -- CMD...` — run a command in a new window or split (`--wait` cleans up ephemeral pane and exits with child status; `--output` prints captured output)
- `kore split [--direction|--split right|left|up|down|above|below] [--flavor terminal|file|browser] [--path DIR] [--url URL] [--ratio PCT] [-b BLOCK] [-s SESSION] [-w WINDOW] [-c DIR] [--keep-open] [--label TEXT] [--focus=false] [--wait] [--json] [-- CMD...]` — split a pane with any panel flavor
- `kore send [-b BLOCK] [-s SESSION] [-w WINDOW] [--enter] [TEXT]` — paste exact literal text (reads piped stdin if omitted; `--enter` sends a separate Enter key event after paste so bracketed-paste apps submit cleanly)
- `kore send-key [-b BLOCK] [-s SESSION] [-w WINDOW] [--action press|release|repeat] KEY...` — send Rex keys (`enter`, `tab`, `escape`, `backspace`, `ctrl+c`, `shift+left`, `ctrl+[KeyQ]`)
- `kore capture [-b BLOCK] [-s SESSION] [-w WINDOW] [--lines N] [--screen] [--format text|html|vt] [--trim] [--unwrap]` — capture screen and/or full scrollback (always ends with newline)
- `kore kill <BLOCK>...` — safely close one or more individual blocks (NEVER destroys a session)
- `kore session kill <SESSION>...` — destroy a session (protected by 2FA confirmation for active/multi-block/default sessions)
- `kore wait [-s SESSION] [-w WINDOW] [--for DURATION] [--json] TARGET` — wait for a block, window, or session to end and return child exit status
- `kore cp [-r] [--progress] [-s SESSION] SOURCE... DEST` — copy files/directories (`:path` or `HOSTLABEL:path`, traversal-safe)
- `kore forward new -L [bind:]port:host:port -R [bind:]port:host:port [-s SESSION]` (alias `fwd`) — TCP & Unix socket forwarding over `/ws/data`
- `kore forward ls [--all] [--json] [-q]` / `kore forward close [ID...|--orphaned|--all]` / `kore forward open TARGET` / `kore forward share TARGET`
- `kore do (ACTION | SCRIPT | -e CODE) [KEY=VALUE...] [--args JSON] [-s SESSION] [-b BLOCK] [--for DURATION] [--json]` — dispatch actions or scripts over WS v2.1

## Layout & Resource Management
- `kore focus [-s SESSION] [-w WINDOW] [--wrap] TARGET|left|right|up|down|next|prev`
- `kore zoom [-b BLOCK] [-s SESSION] [-w WINDOW] [--on|--off] [BLOCK]`
- `kore move [-s SESSION] [-w WINDOW] [--ratio PCT] [BLOCK] DIRECTION ANCHOR`
- `kore swap [-s SESSION] [-w WINDOW] BLOCK OTHER`
- `kore resize [-b BLOCK] [-s SESSION] [-w WINDOW] [--dir DIR] [--delta F] [--ratio PCT] [BLOCK]`
- `kore session new|ls|inspect|rename|move|focus|kill`
- `kore window|tab new|ls|inspect|focus|move|rename|close`
- `kore block|panel new|ls|inspect|set-config|focus|types|rename|close|float|unfloat|detach|attach|call|stream|send|send-key|capture|zoom|move|swap`
- `kore client ls|inspect|actions`

## Automation, Server, Config, Agents & Diagnostics
- `kore events [-s SESSION] [--all] [--json]` — stream live v2.1 control events
- `kore api list [-s SESSION] [-q] [--json]` / `kore api describe METHOD` / `kore api call [-s SESSION] METHOD [JSON|@FILE|-]`
- `kore actions [--json]` — list server/block actions (or client actions with `-C`)
- `kore server run|start|stop [--if-idle] [--discard]|status|reload|logs|pairing|tailscale|apple`
- `kore config path|show|check|reload|get|set`
- `kore keymap [--request FILE] [--local] [--json]` (`list|show|check|export`)
- `kore hosts [list|add|edit|remove|check|default]` / `kore pair [--name NAME] [--ttl 5m]`
- `kore whoami [--json]` — show caller identity, server status, and live terminal location
- `kore terminfo status|setup|remove|show|host` — install `xterm-kore` / `xterm-ghostty` terminfo (with OSC 7501 `Pst`)
- `kore completion bash|zsh|fish|powershell|nu` — generate shell completion scripts
- `kore skill status|setup|remove|show [--agent AGENT] [--project] [--dry-run] [--force] [--session-naming] [--json]`
- `kore hooks status|install|uninstall|run [--agent AGENT] [--json]`
- `kore acp [--inject-context] [--osc-bridge] -- <AGENT_CMD...>` — universal ACP JSON-RPC bridge with OSC 7501/9;4/7577 and Kore-backed `terminal/*`
"#;

const SESSION_NAMING_GUIDANCE: &str = r#"
## Session Naming
When you start working on a clear user task inside a Kore session with a generic default label (such as `default` or `session`), rename the session concisely after the task once:
```sh
kore session rename "fix-auth-race"
```
Keep the name short, lowercase, and descriptive (2-4 words). Do not rename a session that the user already named explicitly.
"#;

pub fn render_skill_guide(session_naming: bool) -> String {
    if session_naming {
        format!("{KORE_SKILL_GUIDE}{SESSION_NAMING_GUIDANCE}")
    } else {
        KORE_SKILL_GUIDE.to_string()
    }
}

/// Canonical coding-agent driver identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
    Codex,
    OpenCode,
    Pi,
    Agy,
    Gemini,
    Shared,
    Generic,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Agy => "agy",
            Self::Gemini => "gemini",
            Self::Shared => "shared",
            Self::Generic => "generic",
        }
    }
}

/// Declarative hook event binding installed into an agent's JSON config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookEventSpec {
    /// JSON key under `hooks` (e.g., `"SessionStart"`, `"PreToolUse"`, `"BeforeTool"`).
    pub config_key: &'static str,
    /// Subcommand kind passed to `kore __internal`: `"session-start"` or `"hook-event"`.
    pub internal_subcmd: &'static str,
    /// Optional `--event <slug>` argument for `kore __internal hook-event`.
    pub event_slug: Option<&'static str>,
    /// Optional `"matcher"` field required by Claude Code / Codex / Gemini tool hooks.
    pub matcher: Option<&'static str>,
    /// Optional status message (ONLY set for agents that support it; NEVER on Codex).
    pub status_message: Option<&'static str>,
    /// Timeout in seconds.
    pub timeout_secs: u32,
}

impl HookEventSpec {
    pub fn command_for(&self, agent_id: &str) -> String {
        match self.event_slug {
            Some(slug) => format!(
                "/bin/sh -c 'kore __internal {} --agent {agent_id} --event {slug} 2>/dev/null || true'",
                self.internal_subcmd
            ),
            None => format!(
                "/bin/sh -c 'kore __internal {} --agent {agent_id} 2>/dev/null || true'",
                self.internal_subcmd
            ),
        }
    }
}

const CLAUDE_LIFECYCLE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec {
        config_key: "SessionStart",
        internal_subcmd: "session-start",
        event_slug: None,
        matcher: None,
        status_message: None,
        timeout_secs: 5,
    },
    HookEventSpec {
        config_key: "PreToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("pre-tool-use"),
        matcher: Some(""),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "PostToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("post-tool-use"),
        matcher: Some(""),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Stop",
        internal_subcmd: "hook-event",
        event_slug: Some("stop"),
        matcher: None,
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Notification",
        internal_subcmd: "hook-event",
        event_slug: Some("notification"),
        matcher: Some(""),
        status_message: None,
        timeout_secs: 3,
    },
];

/// Codex supports `SessionStart`, `PreToolUse`, `PostToolUse`, `Stop` in `hooks.json`
/// (NO unsupported Claude `statusMessage` field or unsupported `Notification` event).
const CODEX_LIFECYCLE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec {
        config_key: "SessionStart",
        internal_subcmd: "session-start",
        event_slug: None,
        matcher: None,
        status_message: None,
        timeout_secs: 5,
    },
    HookEventSpec {
        config_key: "PreToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("pre-tool-use"),
        matcher: Some(""),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "PostToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("post-tool-use"),
        matcher: Some(""),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Stop",
        internal_subcmd: "hook-event",
        event_slug: Some("stop"),
        matcher: None,
        status_message: None,
        timeout_secs: 3,
    },
];

/// Antigravity (`agy`) native lifecycle hooks in `~/.gemini/config/hooks.json`
/// (and `.agents/hooks.json` in `--project` scope):
/// - Top-level named hook key `"kore"` (preserves `"dshok-mem"` and other user hooks);
/// - Flat handler arrays for `SessionStart` and `Stop`;
/// - Grouped matcher arrays (`"matcher": "*"`) for `PreToolUse` and `PostToolUse`;
/// - Commands emit strict protojson on stdout (handled by `kore __internal`).
const AGY_LIFECYCLE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec {
        config_key: "SessionStart",
        internal_subcmd: "session-start",
        event_slug: None,
        matcher: None,
        status_message: None,
        timeout_secs: 5,
    },
    HookEventSpec {
        config_key: "PreToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("pre-tool-use"),
        matcher: Some("*"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "PostToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("post-tool-use"),
        matcher: Some("*"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Stop",
        internal_subcmd: "hook-event",
        event_slug: Some("stop"),
        matcher: None,
        status_message: None,
        timeout_secs: 3,
    },
];

/// Gemini CLI uses Gemini-native hook event names (`BeforeTool`, `AfterTool`, `AfterAgent`).
const GEMINI_LIFECYCLE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec {
        config_key: "SessionStart",
        internal_subcmd: "session-start",
        event_slug: None,
        matcher: None,
        status_message: None,
        timeout_secs: 5,
    },
    HookEventSpec {
        config_key: "BeforeTool",
        internal_subcmd: "hook-event",
        event_slug: Some("pre-tool-use"),
        matcher: Some(""),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "AfterTool",
        internal_subcmd: "hook-event",
        event_slug: Some("post-tool-use"),
        matcher: Some(""),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "AfterAgent",
        internal_subcmd: "hook-event",
        event_slug: Some("stop"),
        matcher: None,
        status_message: None,
        timeout_secs: 3,
    },
];

/// Declarative driver specification for one coding agent or shell environment.
#[derive(Debug, Clone, Copy)]
pub struct AgentProfile {
    pub kind: AgentKind,
    pub id: &'static str,
    pub display_name: &'static str,
    pub aliases: &'static [&'static str],
    pub binary_names: &'static [&'static str],
    /// Optional environment variable naming the agent's user-scope config dir
    /// (e.g. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `OPENCODE_CONFIG_DIR`, `PI_CODING_AGENT_DIR`, `GEMINI_CONFIG_DIR`).
    pub config_dir_env: Option<&'static str>,
    /// Default config directory relative to `$HOME` in user scope.
    pub detect_rel_dir: Option<&'static str>,
    /// Config directory relative to repository root in `--project` scope.
    pub project_rel_dir: Option<&'static str>,
    /// Alternate directory under `$HOME` whose existence also signals detection.
    pub alt_detect_rel_dir: Option<&'static str>,
    /// If true, this agent reads the universal shared skill at `<base>/.agents/skills/kore/SKILL.md`.
    pub uses_shared_skill_dir: bool,
    /// Relative path under the resolved config dir (or `$HOME` if shared) for `SKILL.md`.
    pub skill_rel_path: Option<&'static str>,
    /// Relative filename under the resolved config dir for JSON hooks (`settings.json` / `hooks.json`).
    pub hook_filename: Option<&'static str>,
    /// Legacy full relative path under `$HOME` (kept for backward compatibility in helpers).
    pub hook_rel_path: Option<&'static str>,
    /// Whether auto-discovery creates the parent dir even when not yet present.
    pub always_create: bool,
    /// Whether the JSON hooks file should be written with `0600` permissions.
    pub hook_mode_0600: bool,
    /// Whether Codex `config.toml` `features.codex_hooks = true` should be ensured.
    pub enables_codex_config_toml: bool,
    /// Whether this agent uses Antigravity's named top-level `hooks.json` schema
    /// (`{ "kore": { "SessionStart": [handler], "PreToolUse": [{matcher, hooks}], ... } }`).
    pub uses_agy_named_hooks: bool,
    /// Lifecycle hooks to merge into the agent's JSON settings/hooks file.
    pub hooks: &'static [HookEventSpec],
    /// Command template prefix for OSC 7577 resume records.
    pub resume_cmd_prefix: &'static [&'static str],
    /// Optional non-secret agent-specific environment pairs injected into PTYs.
    pub extra_env: &'static [(&'static str, &'static str)],
}

impl AgentProfile {
    /// Resolve this agent's config root directory for user scope (honoring `config_dir_env`
    /// only when `use_env_override` is true) or `--project` scope (always relative to `base`).
    pub fn config_dir(&self, base: &Path, project: bool, use_env_override: bool) -> Option<PathBuf> {
        if project {
            return self.project_rel_dir.map(|rel| base.join(rel));
        }
        if use_env_override {
            if let Some(env_var) = self.config_dir_env {
                if let Ok(val) = std::env::var(env_var) {
                    let t = val.trim();
                    if !t.is_empty() {
                        return Some(PathBuf::from(t));
                    }
                }
            }
        }
        self.detect_rel_dir.map(|rel| base.join(rel))
    }

    pub fn skill_path_with_opts(
        &self,
        base: &Path,
        project: bool,
        use_env_override: bool,
    ) -> Option<PathBuf> {
        if self.uses_shared_skill_dir {
            return Some(base.join(".agents").join("skills").join("kore").join("SKILL.md"));
        }
        if let Some(cfg_dir) = self.config_dir(base, project, use_env_override) {
            if self.skill_rel_path.is_some() {
                return Some(cfg_dir.join("skills").join("kore").join("SKILL.md"));
            }
        }
        self.skill_rel_path.map(|rel| base.join(rel))
    }

    pub fn hook_path_with_opts(
        &self,
        base: &Path,
        project: bool,
        use_env_override: bool,
    ) -> Option<PathBuf> {
        let fname = self.hook_filename?;
        if self.uses_agy_named_hooks {
            if project {
                return Some(base.join(".agents").join(fname));
            }
            if use_env_override {
                if let Some(env_var) = self.config_dir_env {
                    if let Ok(val) = std::env::var(env_var) {
                        let t = val.trim();
                        if !t.is_empty() {
                            return Some(PathBuf::from(t).join(fname));
                        }
                    }
                }
            }
            // AGY global config root is `~/.gemini/config/hooks.json` (kept strictly
            // separate from Gemini CLI's `~/.gemini/settings.json` and `~/.gemini/skills/`).
            return Some(base.join(".gemini").join("config").join(fname));
        }
        let cfg_dir = self.config_dir(base, project, use_env_override)?;
        Some(cfg_dir.join(fname))
    }

    pub fn codex_config_toml_path(
        &self,
        base: &Path,
        project: bool,
        use_env_override: bool,
    ) -> Option<PathBuf> {
        if !self.enables_codex_config_toml {
            return None;
        }
        self.config_dir(base, project, use_env_override)
            .map(|d| d.join("config.toml"))
    }

    pub fn skill_path(&self, home: &Path) -> Option<PathBuf> {
        self.skill_path_with_opts(home, false, false)
    }

    pub fn hook_path(&self, home: &Path) -> Option<PathBuf> {
        self.hook_path_with_opts(home, false, false)
    }

    pub fn is_detected_with_opts(&self, base: &Path, project: bool, use_env_override: bool) -> bool {
        if self.always_create {
            return true;
        }
        // Gemini CLI shares `~/.gemini` with Antigravity (`~/.gemini/config` & `~/.gemini/antigravity-cli`).
        // Do NOT falsely detect Gemini CLI on AGY-only hosts merely because `~/.gemini/` exists;
        // require Gemini CLI's own `settings.json`, `oauth_creds.json`, or existing skill file.
        if self.kind == AgentKind::Gemini && !project {
            if let Some(cfg_dir) = self.config_dir(base, false, use_env_override) {
                return cfg_dir.join("settings.json").exists()
                    || cfg_dir.join("oauth_creds.json").exists()
                    || cfg_dir.join("skills").join("kore").join("SKILL.md").exists();
            }
            return false;
        }
        if let Some(cfg_dir) = self.config_dir(base, project, use_env_override) {
            if cfg_dir.exists() {
                return true;
            }
        }
        if !project {
            if let Some(d) = self.alt_detect_rel_dir {
                if base.join(d).exists() {
                    return true;
                }
            }
        }
        if let Some(p) = self.skill_path_with_opts(base, project, use_env_override) {
            if !self.uses_shared_skill_dir && p.exists() {
                return true;
            }
        }
        if let Some(p) = self.hook_path_with_opts(base, project, use_env_override) {
            if p.exists() {
                return true;
            }
        }
        false
    }

    pub fn is_detected_in(&self, home: &Path) -> bool {
        self.is_detected_with_opts(home, false, false)
    }

    pub fn matches_query(&self, raw: &str) -> bool {
        let q = raw.trim().to_ascii_lowercase();
        self.id == q || self.aliases.iter().any(|a| *a == q)
    }

    pub fn matches_command(&self, command: &[String]) -> bool {
        let Some(first) = command.first() else {
            return false;
        };
        let base = Path::new(first)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(first)
            .to_ascii_lowercase();
        self.binary_names.iter().any(|b| *b == base)
    }
}

/// Authoritative data-driven registry of all supported `AgentProfile` drivers.
pub const AGENT_PROFILES: &[AgentProfile] = &[
    AgentProfile {
        kind: AgentKind::Claude,
        id: "claude",
        display_name: "Claude Code",
        aliases: &["claude-code", "cc"],
        binary_names: &["claude", "claude-code-acp"],
        config_dir_env: Some("CLAUDE_CONFIG_DIR"),
        detect_rel_dir: Some(".claude"),
        project_rel_dir: Some(".claude"),
        alt_detect_rel_dir: None,
        uses_shared_skill_dir: false,
        skill_rel_path: Some(".claude/skills/kore/SKILL.md"),
        hook_filename: Some("settings.json"),
        hook_rel_path: Some(".claude/settings.json"),
        always_create: false,
        hook_mode_0600: false,
        enables_codex_config_toml: false,
        uses_agy_named_hooks: false,
        hooks: CLAUDE_LIFECYCLE_HOOKS,
        resume_cmd_prefix: &["claude", "--resume"],
        extra_env: &[("KORE_AGENT", "claude")],
    },
    AgentProfile {
        kind: AgentKind::Codex,
        id: "codex",
        display_name: "OpenAI Codex CLI",
        aliases: &["openai-codex"],
        binary_names: &["codex", "codex-acp"],
        config_dir_env: Some("CODEX_HOME"),
        detect_rel_dir: Some(".codex"),
        project_rel_dir: Some(".codex"),
        alt_detect_rel_dir: None,
        uses_shared_skill_dir: true,
        skill_rel_path: Some(".agents/skills/kore/SKILL.md"),
        hook_filename: Some("hooks.json"),
        hook_rel_path: Some(".codex/hooks.json"),
        always_create: false,
        hook_mode_0600: true,
        enables_codex_config_toml: true,
        uses_agy_named_hooks: false,
        hooks: CODEX_LIFECYCLE_HOOKS,
        resume_cmd_prefix: &["codex", "resume"],
        extra_env: &[("KORE_AGENT", "codex")],
    },
    AgentProfile {
        kind: AgentKind::OpenCode,
        id: "opencode",
        display_name: "OpenCode",
        aliases: &[],
        binary_names: &["opencode"],
        config_dir_env: Some("OPENCODE_CONFIG_DIR"),
        detect_rel_dir: Some(".config/opencode"),
        project_rel_dir: Some(".opencode"),
        alt_detect_rel_dir: None,
        uses_shared_skill_dir: true,
        skill_rel_path: Some(".agents/skills/kore/SKILL.md"),
        hook_filename: None,
        hook_rel_path: None,
        always_create: false,
        hook_mode_0600: false,
        enables_codex_config_toml: false,
        uses_agy_named_hooks: false,
        hooks: &[],
        resume_cmd_prefix: &["opencode", "--session"],
        extra_env: &[("KORE_AGENT", "opencode")],
    },
    AgentProfile {
        kind: AgentKind::Pi,
        id: "pi",
        display_name: "Pi Coding Agent",
        aliases: &[],
        binary_names: &["pi"],
        config_dir_env: Some("PI_CODING_AGENT_DIR"),
        detect_rel_dir: Some(".pi/agent"),
        project_rel_dir: Some(".pi"),
        alt_detect_rel_dir: Some(".pi"),
        uses_shared_skill_dir: true,
        skill_rel_path: Some(".agents/skills/kore/SKILL.md"),
        hook_filename: None,
        hook_rel_path: None,
        always_create: false,
        hook_mode_0600: false,
        enables_codex_config_toml: false,
        uses_agy_named_hooks: false,
        hooks: &[],
        resume_cmd_prefix: &["pi", "--session"],
        extra_env: &[("KORE_AGENT", "pi")],
    },
    AgentProfile {
        kind: AgentKind::Agy,
        id: "agy",
        display_name: "Antigravity",
        aliases: &["antigravity"],
        binary_names: &["agy", "antigravity"],
        config_dir_env: Some("AGY_CONFIG_DIR"),
        detect_rel_dir: Some(".gemini/config"),
        project_rel_dir: Some(".agents"),
        alt_detect_rel_dir: Some(".agents"),
        uses_shared_skill_dir: false,
        skill_rel_path: Some(".gemini/config/skills/kore/SKILL.md"),
        hook_filename: Some("hooks.json"),
        hook_rel_path: Some(".gemini/config/hooks.json"),
        always_create: false,
        hook_mode_0600: false,
        enables_codex_config_toml: false,
        uses_agy_named_hooks: true,
        hooks: AGY_LIFECYCLE_HOOKS,
        resume_cmd_prefix: &["agy", "--resume"],
        extra_env: &[("KORE_AGENT", "agy")],
    },
    AgentProfile {
        kind: AgentKind::Gemini,
        id: "gemini",
        display_name: "Gemini CLI",
        aliases: &["gemini-cli"],
        binary_names: &["gemini"],
        config_dir_env: Some("GEMINI_CONFIG_DIR"),
        detect_rel_dir: Some(".gemini"),
        project_rel_dir: Some(".gemini"),
        alt_detect_rel_dir: None,
        uses_shared_skill_dir: false,
        skill_rel_path: Some(".gemini/skills/kore/SKILL.md"),
        hook_filename: Some("settings.json"),
        hook_rel_path: Some(".gemini/settings.json"),
        always_create: false,
        hook_mode_0600: false,
        enables_codex_config_toml: false,
        uses_agy_named_hooks: false,
        hooks: GEMINI_LIFECYCLE_HOOKS,
        resume_cmd_prefix: &["gemini", "--resume"],
        extra_env: &[("KORE_AGENT", "gemini")],
    },
    AgentProfile {
        kind: AgentKind::Shared,
        id: "shared",
        display_name: "Universal Agents (~/.agents)",
        aliases: &["agents", "cursor", "windsurf", "goose", "amp", "aider", "universal"],
        binary_names: &["goose", "amp", "aider", "cursor", "windsurf", "copilot", "crush", "vibe"],
        config_dir_env: None,
        detect_rel_dir: Some(".agents"),
        project_rel_dir: Some(".agents"),
        alt_detect_rel_dir: None,
        uses_shared_skill_dir: true,
        skill_rel_path: Some(".agents/skills/kore/SKILL.md"),
        hook_filename: None,
        hook_rel_path: None,
        always_create: false,
        hook_mode_0600: false,
        enables_codex_config_toml: false,
        uses_agy_named_hooks: false,
        hooks: &[],
        resume_cmd_prefix: &[],
        extra_env: &[("KORE_AGENT", "shared")],
    },
    AgentProfile {
        kind: AgentKind::Generic,
        id: "generic",
        display_name: "Generic Shell",
        aliases: &["shell", "default"],
        binary_names: &["bash", "zsh", "sh", "fish", "dash"],
        config_dir_env: None,
        detect_rel_dir: None,
        project_rel_dir: None,
        alt_detect_rel_dir: None,
        uses_shared_skill_dir: false,
        skill_rel_path: None,
        hook_filename: None,
        hook_rel_path: None,
        always_create: false,
        hook_mode_0600: false,
        enables_codex_config_toml: false,
        uses_agy_named_hooks: false,
        hooks: &[],
        resume_cmd_prefix: &[],
        extra_env: &[],
    },
];

/// Core agents selected when a user explicitly passes `--agent all`.
pub const CORE_AGENTS: &[AgentKind] = &[
    AgentKind::Claude,
    AgentKind::Codex,
    AgentKind::OpenCode,
    AgentKind::Pi,
    AgentKind::Agy,
    AgentKind::Gemini,
];

pub fn profile_by_kind(kind: AgentKind) -> &'static AgentProfile {
    AGENT_PROFILES
        .iter()
        .find(|p| p.kind == kind)
        .expect("every AgentKind is registered in AGENT_PROFILES")
}

pub fn resolve_agent_profile(name: &str) -> Option<&'static AgentProfile> {
    AGENT_PROFILES.iter().find(|p| p.matches_query(name))
}

pub fn detect_profile_from_command(command: &[String]) -> &'static AgentProfile {
    AGENT_PROFILES
        .iter()
        .find(|p| p.kind != AgentKind::Generic && p.matches_command(command))
        .unwrap_or_else(|| profile_by_kind(AgentKind::Generic))
}

/// Resolve an optional `--agent <claude|codex|opencode|pi|agy|gemini|shared|generic|all>` selector.
/// Returns `(profiles, explicit_selection)`.
pub fn select_agent_profiles(selector: Option<&str>) -> Result<(Vec<&'static AgentProfile>, bool)> {
    match selector.map(str::trim).filter(|s| !s.is_empty()) {
        None => {
            let list: Vec<&'static AgentProfile> = CORE_AGENTS
                .iter()
                .map(|&k| profile_by_kind(k))
                .collect();
            Ok((list, false))
        }
        Some(raw) if raw.eq_ignore_ascii_case("all") => {
            let list: Vec<&'static AgentProfile> = CORE_AGENTS
                .iter()
                .map(|&k| profile_by_kind(k))
                .collect();
            Ok((list, true))
        }
        Some(raw) => {
            let mut out = Vec::new();
            for part in raw.split(',') {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                let prof = resolve_agent_profile(p).ok_or_else(|| {
                    anyhow!(
                        "unknown agent {p:?}; expected one of claude, codex, opencode, pi, agy, gemini, shared, generic, all"
                    )
                })?;
                if !out.iter().any(|existing: &&AgentProfile| existing.kind == prof.kind) {
                    out.push(prof);
                }
            }
            if out.is_empty() {
                return Err(anyhow!("empty --agent selector"));
            }
            Ok((out, true))
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Unified PTY Environment & Pane-Launch Auto-Injection
// ---------------------------------------------------------------------------

/// Validate a user-supplied environment variable key/value pair before passing
/// it to a PTY child. Enforces POSIX identifier syntax `[A-Za-z_][A-Za-z0-9_]*`,
/// rejects `=` and NUL bytes, and blocks Kore-managed reserved or secret variables.
pub fn validate_user_env_pair(key: &str, value: &str) -> Result<(), String> {
    if key.is_empty() || key.contains('=') || key.contains('\0') {
        return Err(format!(
            "invalid env key {key:?}: must match [A-Za-z_][A-Za-z0-9_]*"
        ));
    }
    let mut chars = key.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first_ok || !rest_ok {
        return Err(format!(
            "invalid env key {key:?}: must match [A-Za-z_][A-Za-z0-9_]*"
        ));
    }
    if value.contains('\0') {
        return Err(format!(
            "invalid env value for {key:?}: NUL byte not allowed"
        ));
    }
    let upper = key.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "KORE_BLOCK"
            | "KORE_SESSION"
            | "KORE_WINDOW"
            | "KORE_SERVER"
            | "KORE_HOST"
            | "KORE_NODE_LABEL"
            | "KORE_NODE_IP"
            | "KORE_TOKEN"
            | "KORE_AUTH_TOKEN"
            | "KORE_WB_TOKEN"
            | "KORE_RELAY_TOKEN"
            | "KORE_OSC7577_TOKEN"
            | "KORE_AGENT"
            | "KORE_AGENT_PROMPT"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
    ) || upper.starts_with("OSC7577_")
        || upper.starts_with("TERM_PROGRAM")
    {
        return Err(format!("env key {key:?} is reserved by Kore"));
    }
    Ok(())
}

pub fn validate_user_env_pairs(pairs: &[(String, String)]) -> Result<(), String> {
    for (k, v) in pairs {
        validate_user_env_pair(k, v)?;
    }
    Ok(())
}

/// Inputs for building a spawned or woken PTY block's full child environment.
pub struct EnvInjectionContext<'a> {
    pub runtime_dir: &'a Path,
    pub server_url: &'a str,
    pub host_id: &'a str,
    pub node_label: Option<&'a str>,
    pub node_ip: Option<&'a str>,
    pub home_node_id: Option<&'a str>,
    pub session_id: &'a str,
    pub window_id: Option<&'a str>,
    pub block_id: &'a str,
    pub resume_token: &'a str,
    pub command: &'a [String],
    pub explicit_agent: Option<&'a str>,
    pub extra: Vec<(String, String)>,
}

/// Sanitize untrusted metadata inserted into `<kore_runtime_metadata>` so no
/// control characters, newlines, or XML delimiters can break prompt framing.
pub fn sanitize_runtime_meta(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && c != '<' && c != '>' && c != '\n' && c != '\r')
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Ultra-concise (~70-token) Kore runtime context prompt with explicit untrusted
/// metadata delimiters and ZERO CLI command examples (Universal Invariant I5).
/// Full CLI capabilities live in the `kore` skill (`SKILL.md` / `kore --help`).
pub fn build_kore_context_prompt(
    server_url: &str,
    host_id: &str,
    session_id: &str,
    window_id: Option<&str>,
    block_id: &str,
) -> String {
    build_kore_context_prompt_enriched(
        server_url,
        host_id,
        None,
        None,
        &[],
        session_id,
        window_id,
        block_id,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_kore_context_prompt_enriched(
    server_url: &str,
    host_id: &str,
    node_label: Option<&str>,
    node_ip: Option<&str>,
    online_peers: &[String],
    session_id: &str,
    window_id: Option<&str>,
    block_id: &str,
    pane_known: bool,
) -> String {
    let mut meta_lines = Vec::with_capacity(6);
    if !server_url.trim().is_empty() {
        meta_lines.push(format!("server={}", sanitize_runtime_meta(server_url, 128)));
    }
    let node_str = match (
        node_label.map(|s| sanitize_runtime_meta(s, 64)).filter(|s| !s.is_empty()),
        node_ip.map(|s| sanitize_runtime_meta(s, 64)).filter(|s| !s.is_empty()),
    ) {
        (Some(lbl), Some(ip)) if lbl != ip => format!("{lbl}({ip})"),
        (Some(lbl), _) => lbl,
        (None, Some(ip)) => ip,
        (None, None) => sanitize_runtime_meta(host_id, 64),
    };
    if !node_str.is_empty() {
        meta_lines.push(format!("node={node_str}"));
    }
    if !online_peers.is_empty() {
        let clean_peers: Vec<String> = online_peers
            .iter()
            .map(|p| sanitize_runtime_meta(p, 64))
            .filter(|p| !p.is_empty())
            .take(16)
            .collect();
        if !clean_peers.is_empty() {
            meta_lines.push(format!("peers={}", clean_peers.join(",")));
        }
    }
    if !session_id.trim().is_empty() {
        meta_lines.push(format!("session={}", sanitize_runtime_meta(session_id, 64)));
    }
    if let Some(wid) = window_id.map(|w| sanitize_runtime_meta(w, 64)).filter(|s| !s.is_empty()) {
        meta_lines.push(format!("window={wid}"));
    }
    if pane_known && !block_id.trim().is_empty() {
        meta_lines.push(format!("KORE_BLOCK={}", sanitize_runtime_meta(block_id, 64)));
    }

    let mut out = String::from("[Kore Runtime]\nYou are running inside a Kore multi-host workbench.\n");
    if !meta_lines.is_empty() {
        out.push_str("<kore_runtime_metadata untrusted=\"true\">\n");
        for l in &meta_lines {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str("</kore_runtime_metadata>\n");
    }
    if !pane_known {
        out.push_str("Note: running in a shared background host; pass explicit IDs instead of relying on $KORE_BLOCK.\n");
    }
    out.push_str("Use the `kore` CLI proficiently to manage panes, splits, embedded browser/file panels, cross-node tasks, files, and forwards. Consult the `kore` skill or `kore --help` for capabilities.");
    out
}

/// Build the complete Rex-aligned environment for a spawned or woken PTY child.
///
/// Guarantees:
/// - Injects `TERM`, `COLORTERM`, `TERM_PROGRAM=kore`, `TERM_PROGRAM_VERSION`,
///   `KORE_HOST`, `KORE_SERVER`, `KORE_SESSION`, `KORE_WINDOW` (when placed),
///   `KORE_BLOCK`, `KORE_OSC7577_TOKEN`, and `OSC7577_TOKEN`.
/// - Injects non-secret agent profile env (`KORE_AGENT`, `KORE_AGENT_PROMPT`) when
///   an explicit or detected coding agent profile matches.
/// - NEVER injects daemon auth tokens (`KORE_TOKEN` / bearer secrets), and strips
///   any user-supplied attempt to spoof reserved `KORE_*` / `OSC7577_*` keys.
pub fn build_injected_env(ctx: EnvInjectionContext<'_>) -> Vec<(String, String)> {
    let effective_server_url = match ctx.home_node_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(home) if !ctx.host_id.is_empty() && home != ctx.host_id => {
            format!("unix://{}/relay/{home}.sock", ctx.runtime_dir.display())
        }
        _ => ctx.server_url.to_string(),
    };

    let profile = ctx
        .explicit_agent
        .and_then(resolve_agent_profile)
        .unwrap_or_else(|| detect_profile_from_command(ctx.command));

    let mut out = Vec::with_capacity(ctx.extra.len() + 16);
    out.push(("TERM".into(), "xterm-256color".into()));
    out.push(("COLORTERM".into(), "truecolor".into()));
    out.push(("TERM_PROGRAM".into(), "kore".into()));
    out.push(("TERM_PROGRAM_VERSION".into(), APP_VERSION.into()));
    if !ctx.host_id.is_empty() {
        out.push(("KORE_HOST".into(), ctx.host_id.to_string()));
    }
    if let Some(lbl) = ctx.node_label.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(("KORE_NODE_LABEL".into(), lbl.to_string()));
    }
    if let Some(ip) = ctx.node_ip.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(("KORE_NODE_IP".into(), ip.to_string()));
    }
    if !effective_server_url.is_empty() {
        out.push(("KORE_SERVER".into(), effective_server_url.clone()));
    }

    // Filtered user-supplied extra env (cannot spoof Kore identity or inject secrets).
    for (k, v) in ctx.extra {
        if validate_user_env_pair(&k, &v).is_ok() {
            out.push((k, v));
        }
    }

    // Non-secret agent profile env (e.g. KORE_AGENT=claude|codex|agy|gemini|opencode|pi|shared)
    // plus concise KORE_AGENT_PROMPT context.
    if profile.kind != AgentKind::Generic {
        for &(k, v) in profile.extra_env {
            out.push((k.to_string(), v.to_string()));
        }
        let prompt = build_kore_context_prompt_enriched(
            &effective_server_url,
            ctx.host_id,
            ctx.node_label,
            ctx.node_ip,
            &[],
            ctx.session_id,
            ctx.window_id,
            ctx.block_id,
            true,
        );
        out.push(("KORE_AGENT_PROMPT".into(), prompt));
    }

    // Kore-managed terminal identity and per-terminal OSC 7577 HMAC token placed last
    // so user `--env` pairs can never override them.
    out.push(("KORE_BLOCK".into(), ctx.block_id.to_string()));
    out.push(("KORE_SESSION".into(), ctx.session_id.to_string()));
    if let Some(wid) = ctx.window_id.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(("KORE_WINDOW".into(), wid.to_string()));
    }
    if !ctx.resume_token.is_empty() {
        out.push(("KORE_OSC7577_TOKEN".into(), ctx.resume_token.to_string()));
        out.push(("OSC7577_TOKEN".into(), ctx.resume_token.to_string()));
    }
    out
}

/// Optional launch-command augmentation when spawning a coding agent directly in a Kore pane.
///
/// For `claude` invoked directly (not via non-interactive subcommands like `mcp`/`config`/`doctor`/`update`
/// and not already passing `--append-system-prompt`), appends `--append-system-prompt <context>` so
/// Claude immediately knows its Kore pane/session even if hooks were not yet approved.
pub fn augment_agent_launch_command(
    command: &[String],
    explicit_agent: Option<&str>,
    context_prompt: &str,
) -> Vec<String> {
    let profile = explicit_agent
        .and_then(resolve_agent_profile)
        .unwrap_or_else(|| detect_profile_from_command(command));
    if profile.kind != AgentKind::Claude || command.is_empty() || context_prompt.trim().is_empty() {
        return command.to_vec();
    }
    let first_base = Path::new(&command[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&command[0]);
    if first_base != "claude" {
        return command.to_vec();
    }
    let skip_subcmd = command.get(1).is_some_and(|a| {
        matches!(
            a.as_str(),
            "mcp" | "config" | "doctor" | "update" | "setup-token" | "install" | "--version" | "-v" | "--help" | "-h"
        )
    });
    let non_interactive_or_sep = command
        .iter()
        .skip(1)
        .any(|a| a == "-p" || a == "--print" || a == "--");
    let already_has_prompt = command
        .iter()
        .any(|a| a == "--append-system-prompt" || a.starts_with("--append-system-prompt="));
    if skip_subcmd || non_interactive_or_sep || already_has_prompt {
        return command.to_vec();
    }
    let mut out = command.to_vec();
    out.push("--append-system-prompt".to_string());
    out.push(context_prompt.to_string());
    out
}

/// Idempotent, non-destructive skill & hook readiness bootstrap invoked automatically
/// when spawning a coding agent in a Kore pane (enabled by default in production;
/// skipped if `KORE_AUTO_INJECT=0`). Never clobbers user hooks, foreign skills, or
/// existing TOML settings.
pub fn auto_prepare_agent_on_launch(
    command: &[String],
    explicit_agent: Option<&str>,
    home: &Path,
) {
    if !auto_inject_enabled() {
        return;
    }
    let profile = explicit_agent
        .and_then(resolve_agent_profile)
        .unwrap_or_else(|| detect_profile_from_command(command));
    if profile.kind == AgentKind::Generic {
        return;
    }
    let _ = install_agent_integrations_opts(
        home,
        Some(profile.id),
        InstallOpts {
            project: false,
            force: false,
            include_skills: true,
            include_hooks: true,
            session_naming: false,
            use_env_override: true,
        },
    );
}

/// Whether automatic pane-launch agent injection (`KORE_AUTO_INJECT`) is enabled.
/// Defaults to `true` in normal runtime, `false` when explicitly disabled (`0`/`false`/`no`/`off`),
/// and `false` under `cargo test` unless `KORE_AUTO_INJECT` is explicitly set so tests
/// never mutate the developer's real `$HOME`.
pub fn auto_inject_enabled() -> bool {
    if let Ok(v) = std::env::var("KORE_AUTO_INJECT") {
        let lower = v.trim().to_ascii_lowercase();
        return !matches!(lower.as_str(), "0" | "false" | "no" | "off");
    }
    std::env::var_os("CARGO_MANIFEST_DIR").is_none()
}

// ---------------------------------------------------------------------------
// 2. OSC 7501 Activity, OSC 9;4 Progress, OSC 7577 Signed Resume, & OSC 777 Notifications
// ---------------------------------------------------------------------------

/// Format an OSC 7501 program-status escape sequence understood by `libghostty-vt`.
pub fn format_osc7501(
    id: &str,
    state: &str,
    kind: Option<&str>,
    progress: Option<u8>,
    app: Option<&str>,
    title: Option<&str>,
    msg: Option<&str>,
) -> String {
    let mut parts = Vec::with_capacity(7);
    if !id.is_empty() {
        parts.push(format!("id={id}"));
    }
    parts.push(format!("state={state}"));
    if let Some(k) = kind.filter(|s| !s.is_empty() && *s != "none") {
        parts.push(format!("kind={k}"));
    }
    if let Some(p) = progress {
        parts.push(format!("progress={}", p.min(100)));
    }
    if let Some(a) = app.filter(|s| !s.is_empty()) {
        parts.push(format!("app={a}"));
    }
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        parts.push(format!("title={}", B64.encode(t.as_bytes())));
    }
    if let Some(m) = msg.filter(|s| !s.is_empty()) {
        parts.push(format!("msg={}", B64.encode(m.as_bytes())));
    }
    format!("\x1b]7501;{}\x1b\\", parts.join(":"))
}

/// Format a ConEmu/Ghostty OSC 9;4 progress bar escape sequence (`0`=remove, `1`=normal,
/// `2`=error, `3`=indeterminate, `4`=paused).
pub fn format_osc9_4(state: u8, pct: Option<u8>) -> String {
    match pct {
        Some(p) => format!("\x1b]9;4;{state};{}\x1b\\", p.min(100)),
        None => format!("\x1b]9;4;{state}\x1b\\"),
    }
}

/// Format an HMAC-SHA256 signed OSC 7577 program-resume escape sequence verified
/// by `Osc7577Scanner`.
#[allow(clippy::too_many_arguments)]
pub fn format_osc7577_signed(
    token: &str,
    id: &str,
    app: &str,
    title: Option<&str>,
    command: &[String],
    cwd: Option<&str>,
    pid: u32,
    timestamp_secs: u64,
) -> String {
    let mut parts = Vec::with_capacity(8);
    if !id.is_empty() {
        parts.push(format!("id={id}"));
    }
    if !app.is_empty() {
        parts.push(format!("app={app}"));
    }
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        parts.push(format!("title={}", B64.encode(t.as_bytes())));
    }
    parts.push(format!("time={timestamp_secs}"));
    parts.push(format!("pid={pid}"));
    let cmd_json = serde_json::to_string(command).unwrap_or_else(|_| "[]".into());
    parts.push(format!("cmd={}", B64.encode(cmd_json.as_bytes())));
    if let Some(c) = cwd.filter(|s| !s.is_empty()) {
        parts.push(format!("cwd={}", B64.encode(c.as_bytes())));
    }
    let body = parts.join(":");
    let mac = hmac_sha256_hex(token.as_bytes(), body.as_bytes());
    format!("\x1b]7577;{body}:mac={mac}\x1b\\")
}

/// Format an OSC 777 desktop notification escape sequence (sanitizing `;` and control chars).
pub fn format_osc777(title: &str, body: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control() && *c != ';')
            .take(512)
            .collect()
    };
    format!("\x1b]777;notify;{};{}\x1b\\", clean(title), clean(body))
}

/// Build the combined OSC escape sequence payload for an agent hook event
/// (`pre-tool-use`, `post-tool-use`, `stop`, `notification`, `session-start`).
pub fn build_hook_event_osc(
    agent_id: &str,
    event_slug: &str,
    payload: Option<&Value>,
    osc7577_token: Option<&str>,
    pid: u32,
    cwd: Option<&str>,
) -> String {
    let profile =
        resolve_agent_profile(agent_id).unwrap_or_else(|| profile_by_kind(AgentKind::Generic));
    let app = profile.id;
    let tool_name = payload
        .and_then(|v| {
            v.get("tool_name")
                .or_else(|| v.get("tool"))
                .or_else(|| v.get("toolCall").and_then(|tc| tc.get("name")))
        })
        .and_then(Value::as_str)
        .unwrap_or("");
    let message = payload
        .and_then(|v| {
            v.get("message")
                .or_else(|| v.get("msg"))
                .or_else(|| v.get("title"))
        })
        .and_then(Value::as_str)
        .unwrap_or("");
    let session_id = payload
        .and_then(|v| {
            v.get("session_id")
                .or_else(|| v.get("conversation_id"))
                .or_else(|| v.get("conversationId"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let effective_cwd = payload
        .and_then(|v| v.get("cwd"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(cwd);

    let mut out = String::new();
    match event_slug.trim().to_ascii_lowercase().as_str() {
        "pre-tool-use" | "pre_tool_use" | "before-tool" | "before_tool" => {
            let msg = if tool_name.is_empty() {
                "Running tool".to_string()
            } else {
                format!("Running {tool_name}")
            };
            out.push_str(&format_osc7501(
                "",
                "working",
                None,
                None,
                Some(app),
                (!tool_name.is_empty()).then_some(tool_name),
                Some(&msg),
            ));
        }
        "post-tool-use" | "post_tool_use" | "after-tool" | "after_tool" => {
            let msg = if tool_name.is_empty() {
                "Thinking".to_string()
            } else {
                format!("Finished {tool_name}")
            };
            out.push_str(&format_osc7501(
                "",
                "working",
                None,
                None,
                Some(app),
                (!tool_name.is_empty()).then_some(tool_name),
                Some(&msg),
            ));
        }
        "stop" | "turn-complete" | "done" | "after-agent" | "after_agent" => {
            // AGY `Stop` sends `fullyIdle: false` while background tasks/subagents are still running.
            let still_busy = payload
                .and_then(|v| v.get("fullyIdle"))
                .and_then(Value::as_bool)
                == Some(false);
            if still_busy {
                out.push_str(&format_osc7501(
                    "",
                    "working",
                    None,
                    None,
                    Some(app),
                    Some(profile.display_name),
                    Some("Background tasks running"),
                ));
            } else {
                out.push_str(&format_osc7501(
                    "",
                    "done",
                    None,
                    None,
                    Some(app),
                    Some(profile.display_name),
                    Some(if message.is_empty() { "Ready" } else { message }),
                ));
            }
        }
        "notification" | "blocked" => {
            let notif_type = payload
                .and_then(|v| v.get("notification_type").or_else(|| v.get("kind")))
                .and_then(Value::as_str)
                .unwrap_or("question");
            let kind = match notif_type {
                "permission_prompt" | "permission" => "permission",
                "auth" | "auth_required" => "auth",
                _ => "question",
            };
            let body = if message.is_empty() {
                "Needs your attention"
            } else {
                message
            };
            out.push_str(&format_osc7501(
                "",
                "blocked",
                Some(kind),
                None,
                Some(app),
                Some(profile.display_name),
                Some(body),
            ));
            out.push_str(&format_osc777(profile.display_name, body));
        }
        "session-start" | "session_start" => {
            out.push_str(&format_osc7501(
                "",
                "idle",
                None,
                None,
                Some(app),
                Some(profile.display_name),
                None,
            ));
        }
        "clear" => {
            out.push_str(&format_osc7501("", "clear", None, None, None, None, None));
        }
        _ => {}
    }

    // Emit signed OSC 7577 resume record whenever we have both a session_id and the
    // per-terminal HMAC token (so daemon restart / dormant wake can resume the agent).
    if let (Some(sid), Some(tok)) = (session_id, osc7577_token.filter(|t| !t.is_empty())) {
        if !profile.resume_cmd_prefix.is_empty() {
            let mut cmd: Vec<String> = profile
                .resume_cmd_prefix
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            cmd.push(sid.to_string());
            out.push_str(&format_osc7577_signed(
                tok,
                app,
                app,
                Some(profile.display_name),
                &cmd,
                effective_cwd,
                pid,
                unix_now(),
            ));
        }
    }

    out
}

// ---------------------------------------------------------------------------
// 3. Idempotent Marker-Based Skill, Hook, & Codex config.toml Management
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileInstallState {
    Current,
    Outdated,
    Missing,
    Foreign,
    Unreadable,
    Dangling,
    Unsupported,
}

impl FileInstallState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Missing => "missing",
            Self::Foreign => "foreign",
            Self::Unreadable => "unreadable",
            Self::Dangling => "dangling",
            Self::Unsupported => "unsupported",
        }
    }
}

pub fn is_dangling_symlink(path: &Path) -> bool {
    path.symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
        && !path.exists()
}

pub fn has_dangling_symlink(path: &Path) -> bool {
    path.ancestors().take(4).any(is_dangling_symlink)
}

pub fn inspect_skill_file(path: &Path) -> FileInstallState {
    if has_dangling_symlink(path) {
        return FileInstallState::Dangling;
    }
    if !path.exists() {
        return FileInstallState::Missing;
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return FileInstallState::Unreadable;
    };
    if raw == KORE_SKILL_STUB_V2 || raw == render_skill_stub(true) {
        FileInstallState::Current
    } else if raw.contains(SKILL_OWNERSHIP_MARKER)
        || raw.contains("kore-stub:")
        || raw.contains("# Kore v2 CLI Guide")
        || raw.contains("# Kore v2.1 CLI Guide")
    {
        FileInstallState::Outdated
    } else {
        FileInstallState::Foreign
    }
}

pub fn install_skill_file_with_opts(
    path: &Path,
    force: bool,
    session_naming: bool,
) -> Result<&'static str> {
    let desired = render_skill_stub(session_naming);
    match inspect_skill_file(path) {
        FileInstallState::Dangling => return Ok("skipped (dangling symlink)"),
        FileInstallState::Current => {
            if fs::read_to_string(path).ok().as_deref() == Some(desired.as_str()) {
                return Ok("current");
            }
        }
        FileInstallState::Foreign if !force => return Ok("conflict (foreign file; use --force)"),
        FileInstallState::Unreadable if !force => return Ok("skipped (unreadable; use --force)"),
        _ => {}
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create skill dir {}", parent.display()))?;
    }
    kore_proto::fs_sec::atomic_write_private(path, desired.as_bytes(), 0o644)
        .with_context(|| format!("atomic write skill {}", path.display()))?;
    Ok("installed")
}

pub fn install_skill_file(path: &Path, force: bool) -> Result<&'static str> {
    install_skill_file_with_opts(path, force, false)
}

pub fn remove_skill_file(path: &Path, force: bool) -> Result<&'static str> {
    match inspect_skill_file(path) {
        FileInstallState::Missing | FileInstallState::Dangling => return Ok("absent"),
        FileInstallState::Foreign if !force => return Ok("skipped (foreign file; use --force)"),
        FileInstallState::Unreadable if !force => return Ok("skipped (unreadable; use --force)"),
        _ => {}
    }
    fs::remove_file(path).with_context(|| format!("remove skill {}", path.display()))?;
    Ok("removed")
}

/// Safely enable `features.codex_hooks = true` in Codex `config.toml` while preserving
/// every existing user section, comment, and setting.
pub fn ensure_codex_hooks_enabled_in_toml(existing: &str) -> (String, bool) {
    let mut lines: Vec<String> = if existing.is_empty() {
        Vec::new()
    } else {
        existing.lines().map(ToString::to_string).collect()
    };
    let mut cur_section = String::new();
    let mut features_start: Option<usize> = None;
    let mut features_end: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        let stripped = line.split('#').next().unwrap_or("").trim();
        if stripped.starts_with('[') && stripped.ends_with(']') {
            if cur_section == "features" && features_start.is_some() && features_end.is_none() {
                features_end = Some(idx);
            }
            cur_section = stripped[1..stripped.len() - 1].trim().to_string();
            if cur_section == "features" {
                features_start = Some(idx);
            }
            continue;
        }
        if cur_section == "features" {
            if let Some((lhs, rhs)) = stripped.split_once('=') {
                if lhs.trim() == "codex_hooks" {
                    if rhs.trim() == "true" {
                        return (existing.to_string(), false);
                    }
                    lines[idx] = "codex_hooks = true".to_string();
                    let mut out = lines.join("\n");
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    return (out, true);
                }
            }
        }
    }

    if features_start.is_some() {
        let insert_at = features_end.unwrap_or(lines.len());
        lines.insert(insert_at, "codex_hooks = true".to_string());
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("[features]".to_string());
        lines.push("codex_hooks = true".to_string());
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    (out, true)
}

pub fn ensure_codex_config_toml_file(path: &Path) -> Result<bool> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create codex config dir {}", parent.display()))?;
    }
    let _lock = acquire_config_lock(path)?;
    let existing = if path.exists() {
        fs::read_to_string(path)
            .with_context(|| format!("read codex config {}", path.display()))?
    } else {
        String::new()
    };
    let (updated, changed) = ensure_codex_hooks_enabled_in_toml(&existing);
    if !changed && path.exists() {
        return Ok(false);
    }
    kore_proto::fs_sec::atomic_write_private(path, updated.as_bytes(), 0o600)
        .with_context(|| format!("atomic write codex config {}", path.display()))?;
    Ok(true)
}

/// Advisory per-file POSIX lock guard stored in local `/tmp/kore-locks-<euid>/`
/// (NEVER leaves `.kore.lock` clutter inside GPFS `~/.gemini/config/` or `~/.claude/`),
/// Process- and thread-safe exclusive file lock for agent config updates.
/// Uses per-open-file-description `flock(LOCK_EX | LOCK_NB)` on a local `/tmp` lock
/// file (avoiding GPFS lock clutter AND avoiding POSIX `fcntl(F_SETLK)` per-process
/// lock release hazards across concurrent `spawn_blocking` tasks in `kore-daemon`).
struct ConfigFileLock {
    #[cfg(unix)]
    _file: fs::File,
}

fn fnv1a_64_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn acquire_config_lock(target: &Path) -> Result<ConfigFileLock> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let resolved = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        let uid = unsafe { libc::geteuid() };
        let lock_dir = std::env::temp_dir().join(format!("kore-locks-{uid}"));
        kore_proto::fs_sec::ensure_private_dir(&lock_dir)
            .with_context(|| format!("create lock dir {}", lock_dir.display()))?;
        let lock_path = lock_dir.join(format!("{}.lock", fnv1a_64_hex(&resolved.to_string_lossy())));
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
            .with_context(|| format!("open config lock {}", lock_path.display()))?;
        for _ in 0..50 {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(ConfigFileLock { _file: file });
            }
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(0);
            if raw == libc::EWOULDBLOCK || raw == libc::EAGAIN || raw == libc::EINTR {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            return Err(anyhow!("acquire lock {}: {err}", lock_path.display()));
        }
        Err(anyhow!(
            "timed out acquiring config lock for {}",
            resolved.display()
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = target;
        Ok(ConfigFileLock {})
    }
}

fn entry_command_matches_kore(cmd: &str) -> Option<FileInstallState> {
    if cmd.contains(V2_SESSION_START_MARKER) || cmd.contains(V2_HOOK_EVENT_MARKER) {
        Some(FileInstallState::Current)
    } else if cmd.contains(LEGACY_HOOK_MARKER)
        || cmd.contains(LEGACY_HOOK_AGENT_PY_MARKER)
        || cmd.contains(LEGACY_HOOK_V20_MARKER)
    {
        Some(FileInstallState::Outdated)
    } else {
        None
    }
}

fn entry_kore_hook_kind(entry: &Value) -> Option<FileInstallState> {
    if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
        if let Some(st) = entry_command_matches_kore(cmd) {
            return Some(st);
        }
    }
    if let Some(arr) = entry.get("hooks").and_then(Value::as_array) {
        for h in arr {
            if let Some(cmd) = h.get("command").and_then(Value::as_str) {
                if let Some(st) = entry_command_matches_kore(cmd) {
                    return Some(st);
                }
            }
        }
    }
    None
}

fn entry_matches_spec(entry: &Value, expected_cmd: &str, spec: &HookEventSpec) -> bool {
    if let Some(want_matcher) = spec.matcher {
        if entry.get("matcher").and_then(Value::as_str) != Some(want_matcher) {
            return false;
        }
    }
    if entry.get("command").and_then(Value::as_str) == Some(expected_cmd) {
        return true;
    }
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|h| {
                h.get("command").and_then(Value::as_str) == Some(expected_cmd)
                    && (spec.status_message.is_some() || h.get("statusMessage").is_none())
            })
        })
}

/// Classify whether a JSON settings/hooks document has all Kore lifecycle hooks
/// for `profile` installed at the current version.
pub fn classify_profile_hooks(doc: &Value, profile: &AgentProfile) -> FileInstallState {
    if profile.hooks.is_empty() {
        return FileInstallState::Unsupported;
    }
    if profile.uses_agy_named_hooks {
        return classify_agy_named_hooks(doc, profile);
    }
    let Some(hooks_obj) = doc.get("hooks").and_then(Value::as_object) else {
        return FileInstallState::Missing;
    };
    let mut present_current = 0usize;
    let mut found_any_kore = false;
    let mut found_outdated = false;
    let valid_keys: BTreeSet<&str> = profile.hooks.iter().map(|s| s.config_key).collect();
    // Detect leftover legacy zombie hooks under ANY key (including deprecated keys
    // outside `profile.hooks`, e.g. Codex `Notification` or `UserPromptSubmit`).
    for (k, val) in hooks_obj {
        if let Some(arr) = val.as_array() {
            for e in arr {
                match entry_kore_hook_kind(e) {
                    Some(FileInstallState::Outdated) => {
                        found_outdated = true;
                        found_any_kore = true;
                    }
                    Some(FileInstallState::Current) if !valid_keys.contains(k.as_str()) => {
                        found_outdated = true;
                        found_any_kore = true;
                    }
                    _ => {}
                }
            }
        }
    }
    for spec in profile.hooks {
        let expected_cmd = spec.command_for(profile.id);
        let Some(arr) = hooks_obj.get(spec.config_key).and_then(Value::as_array) else {
            continue;
        };
        if arr.iter().any(|e| entry_matches_spec(e, &expected_cmd, spec)) {
            present_current += 1;
            found_any_kore = true;
        } else if arr.iter().any(|e| entry_kore_hook_kind(e).is_some()) {
            found_outdated = true;
            found_any_kore = true;
        }
    }
    if present_current == profile.hooks.len() && !found_outdated {
        FileInstallState::Current
    } else if found_outdated || found_any_kore {
        FileInstallState::Outdated
    } else {
        FileInstallState::Missing
    }
}

fn agy_hook_command_for(spec: &HookEventSpec) -> String {
    // AGY executes `command` directly via `sh -c` (see agy-customizations/docs/hooks.md).
    // Never nest single-quoted JSON inside an outer `/bin/sh -c '...'` (which strips quotes
    // and produces invalid `{decision:allow}`!).
    let fallback = match spec.event_slug {
        Some("pre-tool-use") | Some("stop") => r#"printf '{"decision":"allow"}'"#,
        _ => r#"printf '{}'"#,
    };
    match spec.event_slug {
        Some(slug) => format!(
            "kore __internal {} --agent agy --event {slug} 2>/dev/null || {fallback}",
            spec.internal_subcmd
        ),
        None => format!(
            "kore __internal {} --agent agy 2>/dev/null || {fallback}",
            spec.internal_subcmd
        ),
    }
}

fn agy_spec_matches_event_arr(arr: &[Value], spec: &HookEventSpec) -> bool {
    let expected_cmd = agy_hook_command_for(spec);
    if let Some(want_matcher) = spec.matcher {
        arr.iter().any(|e| {
            e.get("matcher").and_then(Value::as_str) == Some(want_matcher)
                && e.get("hooks").and_then(Value::as_array).is_some_and(|hs| {
                    hs.iter()
                        .any(|h| h.get("command").and_then(Value::as_str) == Some(expected_cmd.as_str()))
                })
        })
    } else {
        // Flat event (`SessionStart`, `Stop`): handler object directly in array.
        arr.iter()
            .any(|e| e.get("command").and_then(Value::as_str) == Some(expected_cmd.as_str()))
    }
}

fn classify_agy_named_hooks(doc: &Value, profile: &AgentProfile) -> FileInstallState {
    let Some(root) = doc.as_object() else {
        return FileInstallState::Missing;
    };
    let has_legacy_zombie = root.contains_key("kore-status");
    let Some(kore_obj) = root.get("kore").and_then(Value::as_object) else {
        return if has_legacy_zombie {
            FileInstallState::Outdated
        } else {
            FileInstallState::Missing
        };
    };
    let mut present_current = 0usize;
    for spec in profile.hooks {
        if let Some(arr) = kore_obj.get(spec.config_key).and_then(Value::as_array) {
            if agy_spec_matches_event_arr(arr, spec) {
                present_current += 1;
            }
        }
    }
    if present_current == profile.hooks.len() && !has_legacy_zombie {
        FileInstallState::Current
    } else {
        FileInstallState::Outdated
    }
}

fn merge_agy_named_hooks(doc: &mut Value, profile: &AgentProfile) -> Result<bool> {
    let root = doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("AGY hooks.json root must be a JSON object"))?;

    let mut desired_kore = serde_json::Map::new();
    for spec in profile.hooks {
        let cmd = agy_hook_command_for(spec);
        let handler = json!({
            "type": "command",
            "command": cmd,
            "timeout": spec.timeout_secs,
        });
        if let Some(matcher) = spec.matcher {
            desired_kore.insert(
                spec.config_key.to_string(),
                json!([{ "matcher": matcher, "hooks": [handler] }]),
            );
        } else {
            desired_kore.insert(spec.config_key.to_string(), json!([handler]));
        }
    }
    let desired_val = Value::Object(desired_kore);
    let mut changed = false;

    // Clean up legacy v0.8.1 zombie `"kore-status"` entry while preserving `"dshok-mem"` etc.
    if root.remove("kore-status").is_some() {
        changed = true;
    }
    if root.get("kore") != Some(&desired_val) {
        root.insert("kore".to_string(), desired_val);
        changed = true;
    }
    Ok(changed)
}

/// Pure, idempotent JSON merger for all lifecycle hooks of `profile`.
/// Preserves every user-defined hook entry and upgrades legacy/outdated Kore hooks in-place.
pub fn merge_profile_hooks(doc: &mut Value, profile: &AgentProfile) -> Result<bool> {
    if profile.hooks.is_empty() {
        return Ok(false);
    }
    if profile.uses_agy_named_hooks {
        return merge_agy_named_hooks(doc, profile);
    }
    let root = doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("settings JSON root must be an object"))?;
    if !root.contains_key("hooks") {
        root.insert("hooks".into(), json!({}));
    }
    let hooks_obj = root
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("existing 'hooks' field is not a JSON object"))?;

    let mut changed = false;

    // Strip any Kore entries left under deprecated event keys not in this profile's hooks
    // (e.g. removing legacy Notification from Codex hooks.json without touching user hooks).
    let valid_keys: BTreeSet<&str> = profile.hooks.iter().map(|s| s.config_key).collect();
    for (k, val) in hooks_obj.iter_mut() {
        if !valid_keys.contains(k.as_str()) {
            if let Some(list) = val.as_array_mut() {
                let before = list.len();
                list.retain(|e| entry_kore_hook_kind(e).is_none());
                if list.len() != before {
                    changed = true;
                }
            }
        }
    }

    for spec in profile.hooks {
        if !hooks_obj.contains_key(spec.config_key) {
            hooks_obj.insert(spec.config_key.into(), json!([]));
        }
        let list = hooks_obj
            .get_mut(spec.config_key)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| {
                anyhow!(
                    "existing 'hooks.{}' field is not a JSON array",
                    spec.config_key
                )
            })?;
        let expected_cmd = spec.command_for(profile.id);
        if list.iter().any(|e| entry_matches_spec(e, &expected_cmd, spec)) {
            let before = list.len();
            list.retain(|e| {
                entry_matches_spec(e, &expected_cmd, spec) || entry_kore_hook_kind(e).is_none()
            });
            if list.len() != before {
                changed = true;
            }
            continue;
        }
        // Remove older Kore entries in this hook array while keeping all user hooks intact.
        list.retain(|e| entry_kore_hook_kind(e).is_none());
        let mut inner = serde_json::Map::new();
        inner.insert("type".into(), json!("command"));
        inner.insert("command".into(), json!(expected_cmd));
        inner.insert("timeout".into(), json!(spec.timeout_secs));
        if let Some(msg) = spec.status_message {
            inner.insert("statusMessage".into(), json!(msg));
        }
        let mut wrapper = serde_json::Map::new();
        if let Some(m) = spec.matcher {
            wrapper.insert("matcher".into(), json!(m));
        }
        wrapper.insert("hooks".into(), json!([Value::Object(inner)]));
        list.push(Value::Object(wrapper));
        changed = true;
    }
    Ok(changed)
}

/// Remove only Kore-owned entries across all hook arrays in `doc` (both standard
/// `"hooks"` format and AGY top-level `"kore"` / `"kore-status"` keys), preserving user entries.
pub fn remove_profile_hooks(doc: &mut Value) -> Result<bool> {
    let mut changed = false;
    if let Some(root) = doc.as_object_mut() {
        if root.remove("kore").is_some() {
            changed = true;
        }
        if root.remove("kore-status").is_some() {
            changed = true;
        }
    }
    if let Some(hooks_obj) = doc.get_mut("hooks").and_then(Value::as_object_mut) {
        for (_key, val) in hooks_obj.iter_mut() {
            if let Some(list) = val.as_array_mut() {
                let before = list.len();
                list.retain(|e| entry_kore_hook_kind(e).is_none());
                if list.len() < before {
                    changed = true;
                }
            }
        }
    }
    Ok(changed)
}

pub fn inspect_hook_file(path: &Path, profile: &AgentProfile) -> FileInstallState {
    if profile.hooks.is_empty() {
        return FileInstallState::Unsupported;
    }
    if has_dangling_symlink(path) {
        return FileInstallState::Dangling;
    }
    if !path.exists() {
        return FileInstallState::Missing;
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return FileInstallState::Unreadable;
    };
    if raw.trim().is_empty() {
        return FileInstallState::Missing;
    }
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return FileInstallState::Unreadable;
    };
    classify_profile_hooks(&doc, profile)
}

fn write_json_atomic(path: &Path, doc: &Value, mode_0600: bool) -> Result<()> {
    let content = serde_json::to_string_pretty(doc)? + "\n";
    let mode = if mode_0600 { 0o600 } else { 0o644 };
    kore_proto::fs_sec::atomic_write_private(path, content.as_bytes(), mode)
        .with_context(|| format!("atomic write hook {}", path.display()))?;
    Ok(())
}

pub fn install_hook_file(
    path: &Path,
    profile: &AgentProfile,
    create_parent: bool,
) -> Result<&'static str> {
    if profile.hooks.is_empty() {
        return Ok("unsupported");
    }
    if has_dangling_symlink(path) {
        return Ok("skipped (dangling symlink)");
    }
    let Some(parent) = path.parent() else {
        return Err(anyhow!("invalid hook path {}", path.display()));
    };
    if !parent.exists() {
        if create_parent {
            fs::create_dir_all(parent)
                .with_context(|| format!("create hook dir {}", parent.display()))?;
        } else {
            return Ok("skipped (agent dir not present)");
        }
    }

    let _lock = acquire_config_lock(path)?;
    let mut doc: Value = if path.exists() {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("read hook file {}", path.display()))?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw).with_context(|| {
                format!("refusing to overwrite invalid JSON in {}", path.display())
            })?
        }
    } else {
        json!({})
    };

    let changed = merge_profile_hooks(&mut doc, profile)?;
    if !changed && path.exists() {
        return Ok("current");
    }
    write_json_atomic(path, &doc, profile.hook_mode_0600)?;
    Ok("installed")
}

pub fn remove_hook_file(path: &Path, mode_0600: bool) -> Result<&'static str> {
    if has_dangling_symlink(path) || !path.exists() {
        return Ok("absent");
    }
    let _lock = acquire_config_lock(path)?;
    let raw = fs::read_to_string(path)
        .with_context(|| format!("read hook file {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok("absent");
    }
    let mut doc: Value = serde_json::from_str(&raw)
        .with_context(|| format!("refusing to modify invalid JSON in {}", path.display()))?;
    if !remove_profile_hooks(&mut doc)? {
        return Ok("absent");
    }
    write_json_atomic(path, &doc, mode_0600)?;
    Ok("removed")
}

/// Structured status/action row returned by batch install/inspect/uninstall helpers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrationItemStatus {
    pub kind: String,
    pub agent: String,
    pub status: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IntegrationReport {
    pub skills: Vec<IntegrationItemStatus>,
    pub hooks: Vec<IntegrationItemStatus>,
}

/// Options for batch inspect/install/uninstall operations.
#[derive(Debug, Clone, Copy)]
pub struct InstallOpts {
    pub project: bool,
    pub force: bool,
    pub include_skills: bool,
    pub include_hooks: bool,
    pub session_naming: bool,
    pub use_env_override: bool,
}

impl Default for InstallOpts {
    fn default() -> Self {
        Self {
            project: false,
            force: false,
            include_skills: true,
            include_hooks: true,
            session_naming: false,
            use_env_override: false,
        }
    }
}

/// Inspect skill and hook installation status under `base` (user `$HOME` or project root).
pub fn inspect_agent_integrations_opts(
    base: &Path,
    agent_selector: Option<&str>,
    opts: InstallOpts,
) -> Result<IntegrationReport> {
    let (profiles, _) = select_agent_profiles(agent_selector)?;
    let mut report = IntegrationReport::default();
    for prof in profiles {
        if opts.include_skills {
            if let Some(p) = prof.skill_path_with_opts(base, opts.project, opts.use_env_override) {
                report.skills.push(IntegrationItemStatus {
                    kind: "skill".into(),
                    agent: prof.id.into(),
                    status: inspect_skill_file(&p).as_str().into(),
                    path: p.display().to_string(),
                });
            }
        }
        if opts.include_hooks {
            if let Some(p) = prof.hook_path_with_opts(base, opts.project, opts.use_env_override) {
                report.hooks.push(IntegrationItemStatus {
                    kind: "hook".into(),
                    agent: prof.id.into(),
                    status: inspect_hook_file(&p, prof).as_str().into(),
                    path: p.display().to_string(),
                });
            } else {
                report.hooks.push(IntegrationItemStatus {
                    kind: "hook".into(),
                    agent: prof.id.into(),
                    status: FileInstallState::Unsupported.as_str().into(),
                    path: "-".into(),
                });
            }
        }
    }
    Ok(report)
}

/// Install/upgrade skill stubs and/or lifecycle hooks under `base`.
/// - Deduplicates writes to shared `~/.agents/skills/kore/SKILL.md`.
/// - If `agent_selector` is `None` and NO known agent is detected, STILL installs the
///   universal shared skill `<base>/.agents/skills/kore/SKILL.md` so any agent discovers Kore!
/// - For Codex, also enables `features.codex_hooks = true` in `config.toml` safely.
pub fn install_agent_integrations_opts(
    base: &Path,
    agent_selector: Option<&str>,
    opts: InstallOpts,
) -> Result<IntegrationReport> {
    let (profiles, explicit) = select_agent_profiles(agent_selector)?;
    let mut report = IntegrationReport::default();
    let mut written_skill_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut installed_any_skill = false;

    for prof in &profiles {
        let detected = prof.is_detected_with_opts(base, opts.project, opts.use_env_override);
        let should_create = explicit || prof.always_create;
        if opts.include_hooks {
            if let Some(p) = prof.hook_path_with_opts(base, opts.project, opts.use_env_override) {
                if should_create || detected {
                    let status = match install_hook_file(&p, prof, should_create) {
                        Ok(s) => s.to_string(),
                        Err(e) => format!("skipped ({e})"),
                    };
                    if status == "installed" || status == "current" {
                        if let Some(toml_path) = prof.codex_config_toml_path(
                            base,
                            opts.project,
                            opts.use_env_override,
                        ) {
                            let _ = ensure_codex_config_toml_file(&toml_path);
                        }
                    }
                    report.hooks.push(IntegrationItemStatus {
                        kind: "hook".into(),
                        agent: prof.id.into(),
                        status,
                        path: p.display().to_string(),
                    });
                }
            }
        }
        if opts.include_skills {
            if let Some(p) = prof.skill_path_with_opts(base, opts.project, opts.use_env_override) {
                if !(should_create || detected) {
                    continue;
                }
                if written_skill_paths.contains(&p) {
                    continue;
                }
                let status =
                    match install_skill_file_with_opts(&p, opts.force, opts.session_naming) {
                        Ok(s) => s.to_string(),
                        Err(e) => format!("skipped ({e})"),
                    };
                written_skill_paths.insert(p.clone());
                installed_any_skill = true;
                report.skills.push(IntegrationItemStatus {
                    kind: "skill".into(),
                    agent: prof.id.into(),
                    status,
                    path: p.display().to_string(),
                });
            }
        }
    }

    // Layer 1 Universal Fallback: if `--agent` was omitted and NO known agent was detected,
    // install into the shared `~/.agents/skills/kore/SKILL.md` so any universal/future agent finds it!
    if opts.include_skills && !explicit && !installed_any_skill {
        let shared_prof = profile_by_kind(AgentKind::Shared);
        if let Some(p) =
            shared_prof.skill_path_with_opts(base, opts.project, opts.use_env_override)
        {
            let status = match install_skill_file_with_opts(&p, opts.force, opts.session_naming) {
                Ok(s) => s.to_string(),
                Err(e) => format!("skipped ({e})"),
            };
            report.skills.push(IntegrationItemStatus {
                kind: "skill".into(),
                agent: shared_prof.id.into(),
                status,
                path: p.display().to_string(),
            });
        }
    }

    Ok(report)
}

/// Uninstall Kore-owned skill stubs and/or lifecycle hooks under `base`, preserving
/// all user-written hooks and foreign skill files (unless `force` is true).
pub fn uninstall_agent_integrations_opts(
    base: &Path,
    agent_selector: Option<&str>,
    opts: InstallOpts,
) -> Result<IntegrationReport> {
    let (profiles, _) = select_agent_profiles(agent_selector)?;
    let mut report = IntegrationReport::default();
    let mut removed_skill_paths: BTreeSet<PathBuf> = BTreeSet::new();
    for prof in profiles {
        if opts.include_hooks {
            if let Some(p) = prof.hook_path_with_opts(base, opts.project, opts.use_env_override) {
                let status = match remove_hook_file(&p, prof.hook_mode_0600) {
                    Ok(s) => s.to_string(),
                    Err(e) => format!("skipped ({e})"),
                };
                report.hooks.push(IntegrationItemStatus {
                    kind: "hook".into(),
                    agent: prof.id.into(),
                    status,
                    path: p.display().to_string(),
                });
            }
        }
        if opts.include_skills {
            if let Some(p) = prof.skill_path_with_opts(base, opts.project, opts.use_env_override) {
                if removed_skill_paths.contains(&p) {
                    continue;
                }
                if !p.exists() && !has_dangling_symlink(&p) {
                    continue;
                }
                let status = match remove_skill_file(&p, opts.force) {
                    Ok(s) => s.to_string(),
                    Err(e) => format!("skipped ({e})"),
                };
                removed_skill_paths.insert(p.clone());
                report.skills.push(IntegrationItemStatus {
                    kind: "skill".into(),
                    agent: prof.id.into(),
                    status,
                    path: p.display().to_string(),
                });
            }
        }
    }
    Ok(report)
}

// Backward-compatible wrappers (user scope, explicit home override, no env override).
pub fn inspect_agent_integrations(
    home: &Path,
    agent_selector: Option<&str>,
    include_skills: bool,
    include_hooks: bool,
) -> Result<IntegrationReport> {
    inspect_agent_integrations_opts(
        home,
        agent_selector,
        InstallOpts {
            project: false,
            force: false,
            include_skills,
            include_hooks,
            session_naming: false,
            use_env_override: false,
        },
    )
}

pub fn install_agent_integrations(
    home: &Path,
    agent_selector: Option<&str>,
    force: bool,
    include_skills: bool,
    include_hooks: bool,
) -> Result<IntegrationReport> {
    install_agent_integrations_opts(
        home,
        agent_selector,
        InstallOpts {
            project: false,
            force,
            include_skills,
            include_hooks,
            session_naming: false,
            use_env_override: false,
        },
    )
}

pub fn uninstall_agent_integrations(
    home: &Path,
    agent_selector: Option<&str>,
    force: bool,
    include_skills: bool,
    include_hooks: bool,
) -> Result<IntegrationReport> {
    uninstall_agent_integrations_opts(
        home,
        agent_selector,
        InstallOpts {
            project: false,
            force,
            include_skills,
            include_hooks,
            session_naming: false,
            use_env_override: false,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn skill_guide_has_zero_stale_v20_commands_and_supports_session_naming() {
        assert!(!KORE_SKILL_GUIDE.contains("session list|create"));
        assert!(!KORE_SKILL_GUIDE.contains("forward add|rm"));
        assert!(!KORE_SKILL_GUIDE.contains("C-a"));
        assert!(!KORE_SKILL_GUIDE.contains("--ansi"));
        assert!(KORE_SKILL_GUIDE.contains("kore ls"));
        assert!(KORE_SKILL_GUIDE.contains("kore split"));
        assert!(KORE_SKILL_GUIDE.contains("kore send-key"));
        assert!(KORE_SKILL_GUIDE.contains("kore forward new"));
        assert!(KORE_SKILL_GUIDE.contains("kore acp"));
        assert!(KORE_SKILL_GUIDE.contains("kore terminfo"));

        let g_off = render_skill_guide(false);
        let g_on = render_skill_guide(true);
        assert!(!g_off.contains("kore session rename"));
        assert!(g_on.contains("kore session rename"));
    }

    #[test]
    fn env_injection_sets_full_kore_vars_agent_prompt_and_never_leaks_secrets() {
        let env = build_injected_env(EnvInjectionContext {
            runtime_dir: Path::new("/tmp/kore-rt"),
            server_url: "unix:///tmp/kore-rt/daemon.sock",
            host_id: "node-uuid-1",
            node_label: Some("hub-node"),
            node_ip: Some("198.51.100.10"),
            home_node_id: Some("node-uuid-1"),
            session_id: "session:01900000-0000-7000-8000-000000000001",
            window_id: Some("window:01900000-0000-7000-8000-000000000002"),
            block_id: "block:01900000-0000-7000-8000-000000000003",
            resume_token: "deadbeef12345678",
            command: &["claude".into(), "--model".into(), "sonnet".into()],
            explicit_agent: None,
            extra: vec![
                ("FOO".into(), "bar".into()),
                ("KORE_TOKEN".into(), "secret-daemon-token".into()),
                ("KORE_NODE_LABEL".into(), "spoofed-node".into()),
                ("KORE_BLOCK".into(), "spoofed".into()),
                ("KORE_WINDOW".into(), "spoofed-win".into()),
                ("KORE_OSC7577_TOKEN".into(), "spoofed-tok".into()),
                ("KORE_AGENT_PROMPT".into(), "spoofed-prompt".into()),
            ],
        });
        let map: HashMap<String, String> = env.into_iter().collect();
        assert_eq!(map.get("TERM_PROGRAM").map(String::as_str), Some("kore"));
        assert_eq!(map.get("TERM_PROGRAM_VERSION").map(String::as_str), Some(APP_VERSION));
        assert_eq!(map.get("KORE_SERVER").map(String::as_str), Some("unix:///tmp/kore-rt/daemon.sock"));
        assert_eq!(map.get("KORE_HOST").map(String::as_str), Some("node-uuid-1"));
        assert_eq!(map.get("KORE_NODE_LABEL").map(String::as_str), Some("hub-node"));
        assert_eq!(map.get("KORE_NODE_IP").map(String::as_str), Some("198.51.100.10"));
        assert_eq!(map.get("KORE_SESSION").map(String::as_str), Some("session:01900000-0000-7000-8000-000000000001"));
        assert_eq!(map.get("KORE_WINDOW").map(String::as_str), Some("window:01900000-0000-7000-8000-000000000002"));
        assert_eq!(map.get("KORE_BLOCK").map(String::as_str), Some("block:01900000-0000-7000-8000-000000000003"));
        assert_eq!(map.get("KORE_OSC7577_TOKEN").map(String::as_str), Some("deadbeef12345678"));
        assert_eq!(map.get("OSC7577_TOKEN").map(String::as_str), Some("deadbeef12345678"));
        assert_eq!(map.get("KORE_AGENT").map(String::as_str), Some("claude"));
        let prompt = map.get("KORE_AGENT_PROMPT").expect("KORE_AGENT_PROMPT set");
        assert!(prompt.contains("KORE_BLOCK=block:01900000-0000-7000-8000-000000000003"));
        assert!(prompt.contains("node=hub-node(198.51.100.10)"));
        assert!(!prompt.contains("secret-daemon-token"));
        assert_eq!(map.get("FOO").map(String::as_str), Some("bar"));
        assert!(!map.contains_key("KORE_TOKEN"));
    }

    #[test]
    fn agy_hook_fallback_commands_emit_strict_valid_protojson_under_sh_c() {
        for spec in AGY_LIFECYCLE_HOOKS {
            let cmd = agy_hook_command_for(spec);
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&cmd)
                .env("PATH", "/nonexistent-kore-test-path")
                .output()
                .expect("execute fallback hook under /bin/sh -c");
            assert!(out.status.success(), "cmd={cmd} status={:?}", out.status);
            let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
            let parsed: Value = serde_json::from_str(&stdout)
                .unwrap_or_else(|e| panic!("invalid JSON from fallback {cmd:?}: {stdout:?} ({e})"));
            match spec.event_slug {
                Some("pre-tool-use") | Some("stop") => {
                    assert_eq!(parsed["decision"], "allow", "cmd={cmd} stdout={stdout}");
                }
                _ => {
                    assert_eq!(parsed, json!({}), "cmd={cmd} stdout={stdout}");
                }
            }
        }
    }

    #[test]
    fn claude_codex_agy_gemini_and_universal_fallback_install_correctly() {
        let dir = std::env::temp_dir().join(format!(
            "kore-agent-inject-v3-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();

        // 1. Universal fallback: with NO agent dirs present and selector=None,
        //    installs shared ~/.agents/skills/kore/SKILL.md so any agent discovers Kore!
        let r_empty = install_agent_integrations(&dir, None, false, true, true).unwrap();
        assert_eq!(r_empty.skills.len(), 1);
        assert_eq!(r_empty.skills[0].agent, "shared");
        assert!(dir.join(".agents/skills/kore/SKILL.md").exists());

        // 2. Seed existing Claude settings & Codex config.toml to verify zero clobbering.
        fs::create_dir_all(dir.join(".claude")).unwrap();
        fs::write(
            dir.join(".claude/settings.json"),
            serde_json::to_string_pretty(&json!({
                "theme": "dark",
                "hooks": {
                    "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo user-pre"}]}],
                    "SessionStart": [
                        {"hooks": [{"type": "command", "command": "echo user-start"}]},
                        {"hooks": [{"type": "command", "command": "kore skill hook-env"}]}
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::create_dir_all(dir.join(".codex")).unwrap();
        fs::write(
            dir.join(".codex/config.toml"),
            "# User codex config\nmodel = \"o3\"\n\n[features]\nexperimental = true\n",
        )
        .unwrap();

        let r1 = install_agent_integrations(&dir, Some("all"), false, true, true).unwrap();
        // Shared skill dir is written ONCE (deduplicated across codex/opencode/pi), plus claude, agy, & gemini!
        assert_eq!(r1.skills.len(), 4, "skills={:?}", r1.skills);
        assert_eq!(r1.hooks.len(), 4, "hooks={:?}", r1.hooks); // claude, codex, agy, gemini

        // Claude hooks MUST have `"matcher": ""` on PreToolUse, PostToolUse, Notification!
        let claude_doc: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(claude_doc["theme"], "dark");
        let pre = claude_doc["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["hooks"][0]["command"], "echo user-pre");
        assert_eq!(pre[1]["matcher"], "");
        assert_eq!(claude_doc["hooks"]["PostToolUse"][0]["matcher"], "");
        assert_eq!(claude_doc["hooks"]["Notification"][0]["matcher"], "");

        // Codex hooks.json MUST have ONLY Codex-supported events and NO `statusMessage`!
        let codex_doc: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".codex/hooks.json")).unwrap())
                .unwrap();
        assert!(codex_doc["hooks"]["SessionStart"].is_array());
        assert!(codex_doc["hooks"]["PreToolUse"].is_array());
        assert!(codex_doc["hooks"]["PostToolUse"].is_array());
        assert!(codex_doc["hooks"]["Stop"].is_array());
        assert!(codex_doc["hooks"].get("Notification").is_none());
        let codex_raw = fs::read_to_string(dir.join(".codex/hooks.json")).unwrap();
        assert!(!codex_raw.contains("statusMessage"), "Codex hooks must not contain statusMessage");

        // Codex config.toml MUST enable `codex_hooks = true` under `[features]` while preserving user keys!
        let codex_toml = fs::read_to_string(dir.join(".codex/config.toml")).unwrap();
        assert!(codex_toml.contains("# User codex config"));
        assert!(codex_toml.contains("model = \"o3\""));
        assert!(codex_toml.contains("experimental = true"));
        assert!(codex_toml.contains("codex_hooks = true"));

        // `agy` user skill MUST be in `~/.gemini/config/skills/kore/SKILL.md` (NOT `~/.gemini/skills/kore/SKILL.md`)
        // and `agy` hooks live in `~/.gemini/config/hooks.json` under top-level `"kore"`.
        assert_eq!(
            profile_by_kind(AgentKind::Agy).skill_path(&dir).unwrap(),
            dir.join(".gemini/config/skills/kore/SKILL.md")
        );
        // Gemini CLI must NOT auto-detect on an AGY-only host (where only `~/.gemini/config` exists).
        let agy_only_dir = dir.join("agy-only-home");
        fs::create_dir_all(agy_only_dir.join(".gemini/config")).unwrap();
        assert!(profile_by_kind(AgentKind::Agy).is_detected_in(&agy_only_dir));
        assert!(!profile_by_kind(AgentKind::Gemini).is_detected_in(&agy_only_dir));
        let agy_doc: Value = serde_json::from_str(
            &fs::read_to_string(dir.join(".gemini/config/hooks.json")).unwrap(),
        )
        .unwrap();
        assert!(agy_doc["kore"]["SessionStart"].is_array());
        assert!(agy_doc["kore"]["SessionStart"][0]["command"].is_string());
        assert_eq!(agy_doc["kore"]["PreToolUse"][0]["matcher"], "*");
        assert_eq!(agy_doc["kore"]["PostToolUse"][0]["matcher"], "*");
        assert!(agy_doc["kore"]["Stop"][0]["command"].is_string());
        // `gemini` is separate with Gemini-native `BeforeTool`/`AfterTool`/`AfterAgent` hooks!
        let gemini_doc: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".gemini/settings.json")).unwrap())
                .unwrap();
        assert!(gemini_doc["hooks"]["BeforeTool"].is_array());
        assert!(gemini_doc["hooks"]["AfterTool"].is_array());
        assert!(gemini_doc["hooks"]["AfterAgent"].is_array());
        assert!(dir.join(".gemini/skills/kore/SKILL.md").exists());

        // Uninstall preserves user hooks!
        let _ = uninstall_agent_integrations(&dir, Some("all"), false, true, true).unwrap();
        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(claude_after["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(claude_after["hooks"]["SessionStart"].as_array().unwrap().len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_scope_writes_relative_to_repo_and_ignores_home() {
        let proj = std::env::temp_dir().join(format!(
            "kore-proj-scope-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&proj).unwrap();

        let rep = install_agent_integrations_opts(
            &proj,
            Some("claude,codex,agy"),
            InstallOpts {
                project: true,
                force: false,
                include_skills: true,
                include_hooks: true,
                session_naming: true,
                use_env_override: true,
            },
        )
        .unwrap();
        assert!(proj.join(".claude/skills/kore/SKILL.md").exists());
        assert!(proj.join(".claude/settings.json").exists());
        assert!(proj.join(".codex/hooks.json").exists());
        assert!(proj.join(".codex/config.toml").exists());
        assert!(proj.join(".agents/skills/kore/SKILL.md").exists());
        assert!(rep.skills.iter().all(|s| s.path.starts_with(&proj.display().to_string())));

        let stub = fs::read_to_string(proj.join(".agents/skills/kore/SKILL.md")).unwrap();
        assert!(stub.contains("--feature-session-naming=true"));
        let _ = fs::remove_dir_all(&proj);
    }

    #[test]
    fn hook_event_osc_emits_7501_and_signed_7577_and_777() {
        let payload = json!({
            "tool_name": "Bash",
            "session_id": "sess-99",
            "cwd": "/tmp"
        });
        let osc = build_hook_event_osc(
            "claude",
            "pre-tool-use",
            Some(&payload),
            Some("tok-secret-123"),
            std::process::id(),
            Some("/tmp"),
        );
        assert!(osc.contains("\x1b]7501;"));
        assert!(osc.contains("state=working"));
        assert!(osc.contains("app=claude"));
        assert!(osc.contains("\x1b]7577;"));
        assert!(osc.contains(":mac="));

        let notif = build_hook_event_osc(
            "claude",
            "notification",
            Some(&json!({"notification_type": "permission_prompt", "message": "Allow rm?"})),
            None,
            std::process::id(),
            None,
        );
        assert!(notif.contains("state=blocked:kind=permission"));
        assert!(notif.contains("\x1b]777;notify;Claude Code;Allow rm?\x1b\\"));
    }
}
