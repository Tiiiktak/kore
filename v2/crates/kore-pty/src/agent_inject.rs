//! Unified Agent Auto-Injection Driver Registry (`claude` / `codex` / `agy` / `generic`).
//!
//! Converges all agent integration concerns into one declarative `AgentProfile` registry:
//! 1. **PTY Environment Injection** (`build_injected_env`): Rex-aligned `KORE_SERVER`,
//!    `KORE_HOST`, `KORE_SESSION`, `KORE_WINDOW`, `KORE_BLOCK`, `KORE_OSC7577_TOKEN`
//!    (+ Rex-compatible `OSC7577_TOKEN`), `TERM_PROGRAM=kore`, `TERM_PROGRAM_VERSION`,
//!    and optional non-secret `KORE_AGENT` — never injecting daemon auth tokens.
//! 2. **OSC 7501 Activity + OSC 7577 Signed Resume + OSC 777 Notification Emitters**:
//!    pure wire-format encoders shared by agent lifecycle hooks and tests.
//! 3. **Idempotent Marker-Based Skill & Hook Installer** (`install_agent_integrations`,
//!    `inspect_agent_integrations`, `uninstall_agent_integrations`): manages `SKILL.md`
//!    stubs and lifecycle hooks (`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`,
//!    `Notification`) without clobbering user hooks or foreign files.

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
pub const V2_SESSION_START_MARKER: &str = "kore __internal session-start";
pub const V2_HOOK_EVENT_MARKER: &str = "kore __internal hook-event";

pub const KORE_SKILL_STUB_V2: &str = r#"---
name: kore
description: Use the kore CLI to manage multi-host sessions, windows, blocks, split panes, commands, terminal output, file transfer, and port forwards.
metadata:
  kore-stub: "2"
---
<!-- Installed by "kore skill setup". Remove it with "kore skill remove". -->

Run `kore __internal skill` and follow the guide it prints. The guide comes from
the installed Kore CLI, so it describes the commands available in that version.

If the command fails, start with `kore whoami --json`, then use `kore --help`
and `kore COMMAND --help`.
"#;

pub const KORE_SKILL_GUIDE: &str = r#"# Kore v2.1 CLI Guide

When running inside a Kore terminal, `KORE_SERVER`, `KORE_HOST`, `KORE_SESSION`, `KORE_WINDOW`, and `KORE_BLOCK` identify your daemon, node, session, window, and active pane.
Without `-S/--server`, `kore` auto-discovers: `KORE_SERVER` -> local `<runtime_dir>/daemon.sock` (zero-token UDS) -> default host in `~/.config/kore/hosts.json` -> `http://127.0.0.1:8198`.
Passing `-S HOST` clears inherited local `KORE_BLOCK` so remote commands never target a local pane by mistake.

## Global Flags & 5-Level Exit Codes
- `-S, --server <alias|url>` — host alias from `hosts.json`, `http(s)://...`, or `unix:///path/to/daemon.sock`
- `-T, --token <TOKEN>` — Bearer auth token (optional over local `0600` UDS; env `KORE_TOKEN`)
- `--json` — machine-readable JSON output
- Exit codes: `0` ok | `1` runtime/server error | `2` usage/bad args | `3` target not found | `4` unreachable/auth/timeout (`run --wait` and `wait` pass through the child exit code)

## Sessions, Windows & Blocks (v2.1 Object Model)
- `kore session list|create|rename|destroy` — manage persistent multi-window sessions
- `kore window list|new|focus|rename|close` — manage tabs/windows inside a session
- `kore block list|new|inspect|close` — manage placed and detached terminal blocks
- `kore ls [--node IP] [--json]` — list terminal blocks (`list` alias)
- `kore new [--name NAME] [--cwd DIR] [--node IP] [--ephemeral] [-- CMD...]` — create a new terminal block
- `kore run [--name NAME] [--cwd DIR] [--node IP] [--wait] [--keep] [--ephemeral] -- CMD...` — run a command (`--wait` streams output, auto-removes temporary block on exit unless `--keep` is passed, and returns child exit code)
- `kore attach <target> [--node IP]` — raw TTY attach over unified WS v2.1 (`Ctrl-]` to detach)
- `kore send <target> [text] [--enter|--submit] [--raw] [--node IP]` — send literal text (reads stdin if omitted)
- `kore send-key <target> <keys...> [--node IP]` — send named keys (`Enter`, `Tab`, `Esc`, `BSpace`, `Space`, `Up/Down/Left/Right`, `Home/End`, `PgUp/PgDn`, `C-a`..`C-z`, `M-x`)
- `kore capture <target> [--lines 200] [--ansi] [--screen] [--node IP]` — capture viewport or scrollback
- `kore wake <target> [--node IP]` — wake a dormant block restored from checkpoint
- `kore kill <target> [--node IP]` — terminate a terminal block
- `kore wait <target> [--timeout SECS] [--node IP]` — wait until block exits and return its exit code

## Layout & Split-Tree Commands
- `kore layout [--json]` — print the authoritative split layout tree
- `kore split [--dir right|down|left|up] [--ratio 0.5] [--target <block>] [--new-block <block>] [--cwd DIR] [--name NAME] [--node IP]`
- `kore focus <target>` — focus a `block_id` or direction (`left|right|up|down|next|prev`)
- `kore zoom [block]` — toggle zoom on a block (defaults to focused block)
- `kore move <block> <target> [--dir right|down|left|up]` — move a block relative to another
- `kore swap <block_a> <block_b>` — swap two blocks in-place
- `kore resize [block] [--dir right|down|left|up] [--delta 0.05] [--ratio 0.5]` — adjust split ratio

## Agent Skills, Hooks, Files, Tunnels & Raw API
- `kore skill [show | status | install|setup [--agent claude|codex|agy|all] [--home DIR] [--force] [--json] | uninstall|remove [--agent ...] [--home DIR] [--force]]`
- `kore hooks [status | install [--agent claude|codex|agy|all] [--home DIR] | uninstall [--agent ...] [--home DIR] | run <event> --agent <agent>]`
- `kore cp :remote/path local/path [--node IP]` / `kore cp local/path :remote/path [--node IP]`
- `kore forward [list | add <listen_port> <target_host:port> | rm <id>] [--node IP]` (`fwd` alias)
- `kore open <url>` — broadcast `open_url` to connected browser/workbench clients
- `kore events` — stream live v2.1 control events as NDJSON until Ctrl-C
- `kore hosts [list | add <alias> <url> [--token T] [--node-ip IP] [--default] | rm <alias> | default <alias>]`
- `kore api call <METHOD> [JSON]` / `kore api list` / `kore api describe <METHOD>`
- `kore whoami [--json]` — show resolved server, transport source, `KORE_BLOCK`, `KORE_SESSION`, `KORE_WINDOW`, and host info
"#;

/// Canonical coding-agent driver identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
    Codex,
    Agy,
    Generic,
    OpenCode,
    Pi,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Generic => "generic",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
        }
    }
}

/// Declarative hook event binding installed into an agent's JSON config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookEventSpec {
    /// JSON key under `hooks` (e.g., `"SessionStart"`, `"PreToolUse"`, `"PostToolUse"`, `"Stop"`, `"Notification"`).
    pub config_key: &'static str,
    /// Subcommand kind passed to `kore __internal`: `"session-start"` or `"hook-event"`.
    pub internal_subcmd: &'static str,
    /// Optional `--event <slug>` argument for `kore __internal hook-event`.
    pub event_slug: Option<&'static str>,
    /// Optional status message shown by Codex/Claude during hook execution.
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

    pub fn marker_for(&self) -> String {
        match self.event_slug {
            Some(slug) => format!("kore __internal {} --agent", self.internal_subcmd) + &format!(" ") + slug,
            None => format!("kore __internal {}", self.internal_subcmd),
        }
    }
}

const FULL_LIFECYCLE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec {
        config_key: "SessionStart",
        internal_subcmd: "session-start",
        event_slug: None,
        status_message: None,
        timeout_secs: 5,
    },
    HookEventSpec {
        config_key: "PreToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("pre-tool-use"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "PostToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("post-tool-use"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Stop",
        internal_subcmd: "hook-event",
        event_slug: Some("stop"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Notification",
        internal_subcmd: "hook-event",
        event_slug: Some("notification"),
        status_message: None,
        timeout_secs: 3,
    },
];

const CODEX_LIFECYCLE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec {
        config_key: "SessionStart",
        internal_subcmd: "session-start",
        event_slug: None,
        status_message: Some("Loading Kore terminal context"),
        timeout_secs: 5,
    },
    HookEventSpec {
        config_key: "PreToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("pre-tool-use"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "PostToolUse",
        internal_subcmd: "hook-event",
        event_slug: Some("post-tool-use"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Stop",
        internal_subcmd: "hook-event",
        event_slug: Some("stop"),
        status_message: None,
        timeout_secs: 3,
    },
    HookEventSpec {
        config_key: "Notification",
        internal_subcmd: "hook-event",
        event_slug: Some("notification"),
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
    /// Relative path under `$HOME` for `SKILL.md` stub (None for generic shell).
    pub skill_rel_path: Option<&'static str>,
    /// Relative path under `$HOME` for JSON hooks file (None if hooks unsupported).
    pub hook_rel_path: Option<&'static str>,
    /// Directory under `$HOME` whose existence signals auto-discovery when `--agent` is omitted.
    pub detect_rel_dir: Option<&'static str>,
    /// Alternate directory under `$HOME` whose existence also triggers skill auto-discovery.
    pub alt_detect_rel_dir: Option<&'static str>,
    /// Whether auto-discovery creates the parent dir even when not yet present.
    pub always_create: bool,
    /// Whether the JSON hooks file should be written with `0600` permissions.
    pub hook_mode_0600: bool,
    /// Lifecycle hooks to merge into the agent's JSON settings/hooks file.
    pub hooks: &'static [HookEventSpec],
    /// Command template prefix for OSC 7577 resume records (`["claude", "--resume"]`, etc.).
    pub resume_cmd_prefix: &'static [&'static str],
    /// Optional non-secret agent-specific environment pairs injected into PTYs running this profile.
    pub extra_env: &'static [(&'static str, &'static str)],
}

impl AgentProfile {
    pub fn skill_path(&self, home: &Path) -> Option<PathBuf> {
        self.skill_rel_path.map(|rel| home.join(rel))
    }

    pub fn hook_path(&self, home: &Path) -> Option<PathBuf> {
        self.hook_rel_path.map(|rel| home.join(rel))
    }

    pub fn is_detected_in(&self, home: &Path) -> bool {
        if self.always_create {
            return true;
        }
        if let Some(d) = self.detect_rel_dir {
            if home.join(d).exists() {
                return true;
            }
        }
        if let Some(d) = self.alt_detect_rel_dir {
            if home.join(d).exists() {
                return true;
            }
        }
        if let Some(p) = self.skill_path(home) {
            if p.exists() {
                return true;
            }
        }
        if let Some(p) = self.hook_path(home) {
            if p.exists() {
                return true;
            }
        }
        false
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

/// Authoritative registry of all supported `AgentProfile` drivers.
pub const AGENT_PROFILES: &[AgentProfile] = &[
    AgentProfile {
        kind: AgentKind::Claude,
        id: "claude",
        display_name: "Claude Code",
        aliases: &["claude-code", "cc"],
        binary_names: &["claude"],
        skill_rel_path: Some(".claude/skills/kore/SKILL.md"),
        hook_rel_path: Some(".claude/settings.json"),
        detect_rel_dir: Some(".claude"),
        alt_detect_rel_dir: None,
        always_create: true,
        hook_mode_0600: false,
        hooks: FULL_LIFECYCLE_HOOKS,
        resume_cmd_prefix: &["claude", "--resume"],
        extra_env: &[("KORE_AGENT", "claude")],
    },
    AgentProfile {
        kind: AgentKind::Codex,
        id: "codex",
        display_name: "OpenAI Codex CLI",
        aliases: &["agents", "openai-codex"],
        binary_names: &["codex"],
        skill_rel_path: Some(".agents/skills/kore/SKILL.md"),
        hook_rel_path: Some(".codex/hooks.json"),
        detect_rel_dir: Some(".codex"),
        alt_detect_rel_dir: Some(".agents"),
        always_create: false,
        hook_mode_0600: true,
        hooks: CODEX_LIFECYCLE_HOOKS,
        resume_cmd_prefix: &["codex", "resume"],
        extra_env: &[("KORE_AGENT", "codex")],
    },
    AgentProfile {
        kind: AgentKind::Agy,
        id: "agy",
        display_name: "Antigravity / Gemini CLI",
        aliases: &["antigravity", "gemini"],
        binary_names: &["agy", "antigravity", "gemini"],
        skill_rel_path: Some(".gemini/skills/kore/SKILL.md"),
        hook_rel_path: Some(".gemini/settings.json"),
        detect_rel_dir: Some(".gemini"),
        alt_detect_rel_dir: None,
        always_create: false,
        hook_mode_0600: false,
        hooks: FULL_LIFECYCLE_HOOKS,
        resume_cmd_prefix: &["agy", "--resume"],
        extra_env: &[("KORE_AGENT", "agy")],
    },
    AgentProfile {
        kind: AgentKind::OpenCode,
        id: "opencode",
        display_name: "OpenCode",
        aliases: &[],
        binary_names: &["opencode"],
        skill_rel_path: Some(".config/opencode/skills/kore/SKILL.md"),
        hook_rel_path: None,
        detect_rel_dir: Some(".config/opencode"),
        alt_detect_rel_dir: None,
        always_create: false,
        hook_mode_0600: false,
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
        skill_rel_path: Some(".pi/agent/skills/kore/SKILL.md"),
        hook_rel_path: None,
        detect_rel_dir: Some(".pi"),
        alt_detect_rel_dir: None,
        always_create: false,
        hook_mode_0600: false,
        hooks: &[],
        resume_cmd_prefix: &["pi", "--session"],
        extra_env: &[("KORE_AGENT", "pi")],
    },
    AgentProfile {
        kind: AgentKind::Generic,
        id: "generic",
        display_name: "Generic Shell",
        aliases: &["shell", "default"],
        binary_names: &["bash", "zsh", "sh", "fish", "dash"],
        skill_rel_path: None,
        hook_rel_path: None,
        detect_rel_dir: None,
        alt_detect_rel_dir: None,
        always_create: false,
        hook_mode_0600: false,
        hooks: &[],
        resume_cmd_prefix: &[],
        extra_env: &[],
    },
];

/// Core agents selected when a user explicitly passes `--agent all`.
pub const CORE_AGENTS: &[AgentKind] = &[AgentKind::Claude, AgentKind::Codex, AgentKind::Agy];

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

/// Resolve an optional `--agent <claude|codex|agy|generic|all>` selector into target profiles.
/// Returns `(profiles, explicit_selection)`.
pub fn select_agent_profiles(selector: Option<&str>) -> Result<(Vec<&'static AgentProfile>, bool)> {
    match selector.map(str::trim).filter(|s| !s.is_empty()) {
        None => {
            let list: Vec<&'static AgentProfile> = AGENT_PROFILES
                .iter()
                .filter(|p| p.skill_rel_path.is_some() || p.hook_rel_path.is_some())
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
                        "unknown agent {p:?}; expected one of claude, codex, agy, generic, all"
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
// 1. Unified PTY Environment Injection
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
            | "KORE_TOKEN"
            | "KORE_AUTH_TOKEN"
            | "KORE_OSC7577_TOKEN"
            | "KORE_AGENT"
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
    pub home_node_id: Option<&'a str>,
    pub session_id: &'a str,
    pub window_id: Option<&'a str>,
    pub block_id: &'a str,
    pub resume_token: &'a str,
    pub command: &'a [String],
    pub explicit_agent: Option<&'a str>,
    pub extra: Vec<(String, String)>,
}

/// Build the complete Rex-aligned environment for a spawned or woken PTY child.
///
/// Guarantees:
/// - Injects `TERM`, `COLORTERM`, `TERM_PROGRAM=kore`, `TERM_PROGRAM_VERSION`,
///   `KORE_HOST`, `KORE_SERVER`, `KORE_SESSION`, `KORE_WINDOW` (when placed),
///   `KORE_BLOCK`, `KORE_OSC7577_TOKEN`, and `OSC7577_TOKEN`.
/// - Injects non-secret agent profile env (`KORE_AGENT`) when an explicit or
///   detected agent profile matches.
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

    let mut out = Vec::with_capacity(ctx.extra.len() + 14);
    out.push(("TERM".into(), "xterm-256color".into()));
    out.push(("COLORTERM".into(), "truecolor".into()));
    out.push(("TERM_PROGRAM".into(), "kore".into()));
    out.push(("TERM_PROGRAM_VERSION".into(), APP_VERSION.into()));
    if !ctx.host_id.is_empty() {
        out.push(("KORE_HOST".into(), ctx.host_id.to_string()));
    }
    if !effective_server_url.is_empty() {
        out.push(("KORE_SERVER".into(), effective_server_url));
    }

    // Filtered user-supplied extra env (cannot spoof Kore identity or inject secrets).
    for (k, v) in ctx.extra {
        if validate_user_env_pair(&k, &v).is_ok() {
            out.push((k, v));
        }
    }

    // Non-secret agent profile env (e.g. KORE_AGENT=claude|codex|agy).
    for &(k, v) in profile.extra_env {
        out.push((k.to_string(), v.to_string()));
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

// ---------------------------------------------------------------------------
// 2. OSC 7501 Activity, OSC 7577 Signed Resume, & OSC 777 Notification Emitters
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
///
/// Pure function taking the agent ID, event slug, optional JSON hook payload from
/// stdin, optional per-terminal OSC 7577 token, reporting PID, and cwd.
pub fn build_hook_event_osc(
    agent_id: &str,
    event_slug: &str,
    payload: Option<&Value>,
    osc7577_token: Option<&str>,
    pid: u32,
    cwd: Option<&str>,
) -> String {
    let profile = resolve_agent_profile(agent_id).unwrap_or_else(|| profile_by_kind(AgentKind::Generic));
    let app = profile.id;
    let tool_name = payload
        .and_then(|v| v.get("tool_name").or_else(|| v.get("tool")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let message = payload
        .and_then(|v| v.get("message").or_else(|| v.get("msg")).or_else(|| v.get("title")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let session_id = payload
        .and_then(|v| v.get("session_id").or_else(|| v.get("conversation_id")))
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
        "pre-tool-use" | "pre_tool_use" => {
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
        "post-tool-use" | "post_tool_use" => {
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
        "stop" | "turn-complete" | "done" => {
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
// 3. Idempotent Marker-Based Skill & Hook Management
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
    if raw == KORE_SKILL_STUB_V2 {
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

pub fn install_skill_file(path: &Path, force: bool) -> Result<&'static str> {
    match inspect_skill_file(path) {
        FileInstallState::Dangling => return Ok("skipped (dangling symlink)"),
        FileInstallState::Current => return Ok("current"),
        FileInstallState::Foreign if !force => return Ok("skipped (foreign file; use --force)"),
        FileInstallState::Unreadable if !force => return Ok("skipped (unreadable; use --force)"),
        _ => {}
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create skill dir {}", parent.display()))?;
    }
    let tmp = path.with_extension("md.kore.tmp");
    fs::write(&tmp, KORE_SKILL_STUB_V2)
        .with_context(|| format!("write temp skill {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok("installed")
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

fn entry_command_matches_kore(cmd: &str) -> Option<FileInstallState> {
    if cmd.contains(V2_SESSION_START_MARKER) || cmd.contains(V2_HOOK_EVENT_MARKER) {
        Some(FileInstallState::Current)
    } else if cmd.contains(LEGACY_HOOK_MARKER) {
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

fn entry_matches_exact_command(entry: &Value, expected_cmd: &str) -> bool {
    if entry.get("command").and_then(Value::as_str) == Some(expected_cmd) {
        return true;
    }
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|h| h.get("command").and_then(Value::as_str) == Some(expected_cmd))
        })
}

/// Classify whether a JSON settings/hooks document has all Kore lifecycle hooks
/// for `profile` installed at the current version.
pub fn classify_profile_hooks(doc: &Value, profile: &AgentProfile) -> FileInstallState {
    if profile.hooks.is_empty() {
        return FileInstallState::Missing;
    }
    let Some(hooks_obj) = doc.get("hooks").and_then(Value::as_object) else {
        return FileInstallState::Missing;
    };
    let mut present_current = 0usize;
    let mut found_any_kore = false;
    let mut found_outdated = false;
    for spec in profile.hooks {
        let expected_cmd = spec.command_for(profile.id);
        let Some(arr) = hooks_obj.get(spec.config_key).and_then(Value::as_array) else {
            continue;
        };
        if arr.iter().any(|e| entry_matches_exact_command(e, &expected_cmd)) {
            present_current += 1;
            found_any_kore = true;
        } else if arr.iter().any(|e| entry_kore_hook_kind(e).is_some()) {
            found_outdated = true;
            found_any_kore = true;
        }
    }
    if present_current == profile.hooks.len() {
        FileInstallState::Current
    } else if found_outdated || found_any_kore {
        FileInstallState::Outdated
    } else {
        FileInstallState::Missing
    }
}

/// Pure, idempotent JSON merger for all lifecycle hooks of `profile`.
/// Preserves every user-defined hook entry and upgrades legacy/outdated Kore hooks in-place.
pub fn merge_profile_hooks(doc: &mut Value, profile: &AgentProfile) -> Result<bool> {
    if profile.hooks.is_empty() {
        return Ok(false);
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
        if list.iter().any(|e| entry_matches_exact_command(e, &expected_cmd)) {
            // Also strip any stale legacy duplicates in the same event array.
            let before = list.len();
            list.retain(|e| {
                entry_matches_exact_command(e, &expected_cmd)
                    || entry_kore_hook_kind(e).is_none()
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
        list.push(json!({ "hooks": [Value::Object(inner)] }));
        changed = true;
    }
    Ok(changed)
}

/// Remove only Kore-owned entries across all hook arrays in `doc`, preserving user entries.
pub fn remove_profile_hooks(doc: &mut Value) -> Result<bool> {
    let Some(hooks_obj) = doc.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    let mut changed = false;
    for (_key, val) in hooks_obj.iter_mut() {
        if let Some(list) = val.as_array_mut() {
            let before = list.len();
            list.retain(|e| entry_kore_hook_kind(e).is_none());
            if list.len() < before {
                changed = true;
            }
        }
    }
    Ok(changed)
}

pub fn inspect_hook_file(path: &Path, profile: &AgentProfile) -> FileInstallState {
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
    let tmp = path.with_extension("json.kore.tmp");
    let content = serde_json::to_string_pretty(doc)? + "\n";
    fs::write(&tmp, content).with_context(|| format!("write temp hook {}", tmp.display()))?;
    #[cfg(unix)]
    if mode_0600 {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

pub fn install_hook_file(
    path: &Path,
    profile: &AgentProfile,
    create_parent: bool,
) -> Result<&'static str> {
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

/// Inspect skill and hook installation status under `home` for the selected agents.
pub fn inspect_agent_integrations(
    home: &Path,
    agent_selector: Option<&str>,
    include_skills: bool,
    include_hooks: bool,
) -> Result<IntegrationReport> {
    let (profiles, _) = select_agent_profiles(agent_selector)?;
    let mut report = IntegrationReport::default();
    for prof in profiles {
        if include_skills {
            if let Some(p) = prof.skill_path(home) {
                report.skills.push(IntegrationItemStatus {
                    kind: "skill".into(),
                    agent: prof.id.into(),
                    status: inspect_skill_file(&p).as_str().into(),
                    path: p.display().to_string(),
                });
            }
        }
        if include_hooks {
            if let Some(p) = prof.hook_path(home) {
                report.hooks.push(IntegrationItemStatus {
                    kind: "hook".into(),
                    agent: prof.id.into(),
                    status: inspect_hook_file(&p, prof).as_str().into(),
                    path: p.display().to_string(),
                });
            }
        }
    }
    Ok(report)
}

/// Install/upgrade skill stubs and/or lifecycle hooks under `home` for the selected agents.
/// When `agent_selector` is explicit (`--agent claude|codex|agy|all`), creates missing
/// agent parent directories automatically; when omitted, only writes detected agents + `claude`.
pub fn install_agent_integrations(
    home: &Path,
    agent_selector: Option<&str>,
    force: bool,
    include_skills: bool,
    include_hooks: bool,
) -> Result<IntegrationReport> {
    let (profiles, explicit) = select_agent_profiles(agent_selector)?;
    let mut report = IntegrationReport::default();
    for prof in profiles {
        let should_create = explicit || prof.always_create;
        if include_hooks {
            if let Some(p) = prof.hook_path(home) {
                let status = match install_hook_file(&p, prof, should_create) {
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
        if include_skills {
            if let Some(p) = prof.skill_path(home) {
                let should_write = should_create || prof.is_detected_in(home);
                if !should_write {
                    continue;
                }
                let status = match install_skill_file(&p, force) {
                    Ok(s) => s.to_string(),
                    Err(e) => format!("skipped ({e})"),
                };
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

/// Uninstall Kore-owned skill stubs and/or lifecycle hooks under `home`, preserving
/// all user-written hooks and foreign skill files (unless `force` is true).
pub fn uninstall_agent_integrations(
    home: &Path,
    agent_selector: Option<&str>,
    force: bool,
    include_skills: bool,
    include_hooks: bool,
) -> Result<IntegrationReport> {
    let (profiles, _) = select_agent_profiles(agent_selector)?;
    let mut report = IntegrationReport::default();
    for prof in profiles {
        if include_hooks {
            if let Some(p) = prof.hook_path(home) {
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
        if include_skills {
            if let Some(p) = prof.skill_path(home) {
                if !p.exists() && !has_dangling_symlink(&p) {
                    continue;
                }
                let status = match remove_skill_file(&p, force) {
                    Ok(s) => s.to_string(),
                    Err(e) => format!("skipped ({e})"),
                };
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn env_injection_sets_full_kore_vars_and_never_leaks_secrets() {
        let env = build_injected_env(EnvInjectionContext {
            runtime_dir: Path::new("/tmp/kore-rt"),
            server_url: "unix:///tmp/kore-rt/daemon.sock",
            host_id: "node-uuid-1",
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
                ("KORE_BLOCK".into(), "spoofed".into()),
                ("KORE_WINDOW".into(), "spoofed-win".into()),
                ("KORE_OSC7577_TOKEN".into(), "spoofed-tok".into()),
            ],
        });
        let map: HashMap<String, String> = env.into_iter().collect();
        assert_eq!(map.get("TERM_PROGRAM").map(String::as_str), Some("kore"));
        assert_eq!(
            map.get("TERM_PROGRAM_VERSION").map(String::as_str),
            Some(APP_VERSION)
        );
        assert_eq!(
            map.get("KORE_SERVER").map(String::as_str),
            Some("unix:///tmp/kore-rt/daemon.sock")
        );
        assert_eq!(map.get("KORE_HOST").map(String::as_str), Some("node-uuid-1"));
        assert_eq!(
            map.get("KORE_SESSION").map(String::as_str),
            Some("session:01900000-0000-7000-8000-000000000001")
        );
        assert_eq!(
            map.get("KORE_WINDOW").map(String::as_str),
            Some("window:01900000-0000-7000-8000-000000000002")
        );
        assert_eq!(
            map.get("KORE_BLOCK").map(String::as_str),
            Some("block:01900000-0000-7000-8000-000000000003")
        );
        assert_eq!(
            map.get("KORE_OSC7577_TOKEN").map(String::as_str),
            Some("deadbeef12345678")
        );
        assert_eq!(
            map.get("OSC7577_TOKEN").map(String::as_str),
            Some("deadbeef12345678")
        );
        assert_eq!(map.get("KORE_AGENT").map(String::as_str), Some("claude"));
        assert_eq!(map.get("FOO").map(String::as_str), Some("bar"));
        assert!(!map.contains_key("KORE_TOKEN"));
    }

    #[test]
    fn install_status_uninstall_idempotent_across_claude_codex_agy() {
        let dir = std::env::temp_dir().join(format!(
            "kore-agent-inject-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(dir.join(".claude")).unwrap();
        // Seed a user hook in claude settings.json to verify zero clobbering.
        fs::write(
            dir.join(".claude/settings.json"),
            serde_json::to_string_pretty(&json!({
                "theme": "dark",
                "hooks": {
                    "PreToolUse": [{"hooks": [{"type": "command", "command": "echo user-pre"}]}],
                    "SessionStart": [
                        {"hooks": [{"type": "command", "command": "echo user-start"}]},
                        {"hooks": [{"type": "command", "command": "kore skill hook-env"}]}
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let r1 = install_agent_integrations(&dir, Some("all"), false, true, true).unwrap();
        assert_eq!(r1.skills.len(), 3);
        assert_eq!(r1.hooks.len(), 3);
        assert!(r1.skills.iter().all(|s| s.status == "installed"));
        assert!(r1.hooks.iter().all(|h| h.status == "installed"));

        let st = inspect_agent_integrations(&dir, Some("all"), true, true).unwrap();
        assert!(st.skills.iter().all(|s| s.status == "current"));
        assert!(st.hooks.iter().all(|h| h.status == "current"));

        // Second install is idempotent no-op.
        let r2 = install_agent_integrations(&dir, Some("all"), false, true, true).unwrap();
        assert!(r2.skills.iter().all(|s| s.status == "current"));
        assert!(r2.hooks.iter().all(|h| h.status == "current"));

        // Verify user hooks in claude settings.json were preserved alongside all 5 Kore lifecycle hooks.
        let claude_doc: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(claude_doc["theme"], "dark");
        let pre = claude_doc["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["hooks"][0]["command"], "echo user-pre");
        assert!(claude_doc["hooks"]["Stop"].as_array().unwrap().len() == 1);
        assert!(claude_doc["hooks"]["Notification"].as_array().unwrap().len() == 1);

        // Uninstall removes Kore hooks & skills cleanly while preserving user hooks!
        let u1 = uninstall_agent_integrations(&dir, Some("all"), false, true, true).unwrap();
        assert!(u1.skills.iter().all(|s| s.status == "removed"));
        assert!(u1.hooks.iter().all(|h| h.status == "removed"));

        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(claude_after["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(claude_after["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
        assert_eq!(
            claude_after["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "echo user-start"
        );

        let st_after = inspect_agent_integrations(&dir, Some("all"), true, true).unwrap();
        assert!(st_after.skills.iter().all(|s| s.status == "missing"));
        assert!(st_after.hooks.iter().all(|h| h.status == "missing"));

        let _ = fs::remove_dir_all(&dir);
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
