//! `kore` v2 — Single static Rust binary (Daemon + Relay + Full REX-Parity Multiplexer CLI).

mod acp_cmd;
mod client;
mod cobra_err;
mod commands;
mod config_cmds;
mod cp_cmd;
mod exit;
mod forward_cmds;
mod forward_v21;
mod guide;
mod hooks;
mod hosts;
mod hosts_cmds;
mod layout_cmds;
mod mcp_cmd;
mod mosh;
mod net_cmds;
mod policy;
mod schema_cmd;
mod send_key;
mod server_cmds;
mod shell_init;
mod skill;
mod ssh_tunnel;
mod tls_client;
mod v21_cmds;
mod v21_rpc;
mod workspace_cmd;
mod ws;

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, CommandFactory, Parser, Subcommand, ValueEnum};
use kore_daemon::{serve_with_lock as serve_daemon_with_lock, DaemonConfig};
use kore_proto::auth::generate_token;
use kore_proto::registry::{
    cli_commands, group_label, group_order, CONTRACT_SCHEMA_VERSION,
};
use kore_proto::{
    platform_string, API_REVISION, APP_VERSION, BUILD_COMMIT, BUILD_DIRTY, BUILD_TIME,
    PROTOCOL_VERSION,
};
use kore_relay::serve as serve_relay;

static STDERR_COLOR: AtomicBool = AtomicBool::new(false);

use crate::client::KoreClient;
use crate::exit::CliExitError;
use crate::hosts::{default_runtime_dir, resolve_target, HostsConfig, ResolvedTarget};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ColorWhen {
    Auto,
    Always,
    Never,
}

#[derive(Parser)]
#[command(
    name = "kore",
    disable_version_flag = true,
    disable_help_subcommand = true,
    about = "Kore v2 — Native Rust multi-host terminal multiplexer"
)]
struct Cli {
    /// Connect to SERVER, a host label or server address
    #[arg(short = 'S', long = "server", global = true, help_heading = "Global options")]
    server: Option<String>,

    /// Target cluster node (label, IP, hostname, host_id, or node_id) routed via local Hub
    #[arg(short = 'N', long = "node", alias = "host", global = true, help_heading = "Global options")]
    node: Option<String>,

    /// Single-use 2FA confirmation token for high-blast-radius destructive commands
    #[arg(long = "confirm", global = true, help_heading = "Global options")]
    confirm: Option<String>,

    /// Act on client CLIENT, given as a label or ID
    #[arg(
        short = 'C',
        long = "client",
        env = "KORE_CLIENT",
        global = true,
        help_heading = "Global options"
    )]
    client: Option<String>,

    /// [Kore-only] Bearer authentication token (optional over local 0600 UDS; falls back to KORE_TOKEN env)
    #[arg(
        short = 'T',
        long = "token",
        hide_env_values = true,
        global = true,
        help_heading = "Global options"
    )]
    token: Option<String>,

    /// Expected SHA-256 TLS certificate or SPKI fingerprint pin (sha256:... or spki-sha256:...)
    #[arg(
        long = "fp",
        alias = "tls-fingerprint",
        env = "KORE_TLS_FP",
        global = true,
        help_heading = "Global options"
    )]
    tls_fp: Option<String>,

    /// Start a missing local server automatically when connecting locally (default true)
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set,
        global = true,
        help_heading = "Global options"
    )]
    autostart: bool,

    /// Limit each connection and non-streaming request (e.g. 10s, 500ms, 1m)
    #[arg(
        long = "timeout",
        default_value = "10s",
        global = true,
        help_heading = "Global options"
    )]
    timeout: String,

    /// Set color WHEN to auto, always, or never
    #[arg(
        long = "color",
        value_enum,
        default_value_t = ColorWhen::Auto,
        global = true,
        help_heading = "Global options"
    )]
    color: ColorWhen,

    /// Increase diagnostic verbosity (repeatable)
    #[arg(
        short = 'v',
        long = "verbose",
        action = ArgAction::Count,
        global = true,
        help_heading = "Global options"
    )]
    verbose: u8,

    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum DaemonSubcommand {
    /// Reap foreign PTYs and VT checkpoints homed on a retired daemon
    Reap {
        /// Home daemon `node_id` whose orphaned PTYs and checkpoints should be reaped
        #[arg(long)]
        home: String,
        #[arg(long, env = "KORE_RUNTIME_DIR")]
        runtime_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Command {
    /// [Kore-only] Run the native Rust kore-daemon (default: local 0600 UDS only; pass --bind for TCP)
    Daemon {
        #[command(subcommand)]
        sub: Option<DaemonSubcommand>,
        /// Optional TCP bind address (omitted = local UDS only; non-loopback requires --tls or --allow-plaintext)
        #[arg(long)]
        bind: Option<SocketAddr>,
        /// Enable HTTPS + WSS on --bind (auto-generates self-signed ECDSA P-256 cert if --tls-cert/--tls-key omitted)
        #[arg(long, env = "KORE_TLS", value_parser = clap::builder::BoolishValueParser::new())]
        tls: bool,
        /// Path to PEM TLS certificate chain (requires --tls-key; implies --tls)
        #[arg(long = "tls-cert", env = "KORE_TLS_CERT")]
        tls_cert: Option<PathBuf>,
        /// Path to PEM TLS private key (requires --tls-cert; implies --tls)
        #[arg(long = "tls-key", env = "KORE_TLS_KEY")]
        tls_key: Option<PathBuf>,
        /// Extra Subject Alternative Name (DNS or IP) for auto-generated TLS cert (repeatable)
        #[arg(long = "tls-san")]
        tls_sans: Vec<String>,
        /// Allow plaintext HTTP/WS on a non-loopback --bind address
        #[arg(long, env = "KORE_ALLOW_PLAINTEXT", value_parser = clap::builder::BoolishValueParser::new())]
        allow_plaintext: bool,
        /// Allow running PTY shells as root (uid 0)
        #[arg(long, env = "KORE_ALLOW_ROOT", value_parser = clap::builder::BoolishValueParser::new())]
        allow_root: bool,
        /// Override daemon host ID
        #[arg(long, env = "KORE_HOST_ID")]
        host_id: Option<String>,
        /// Override daemon display label
        #[arg(long, env = "KORE_LABEL")]
        label: Option<String>,
        /// Override private runtime directory for sockets and state
        #[arg(long, env = "KORE_RUNTIME_DIR")]
        runtime_dir: Option<PathBuf>,
        /// Outbound relay server URL
        #[arg(long, env = "KORE_RELAY_URL", hide_env_values = true)]
        relay: Option<String>,
        /// Outbound relay authentication token
        #[arg(long, env = "KORE_RELAY_TOKEN", hide_env_values = true)]
        relay_token: Option<String>,
        /// Optional SHA-256 certificate or SPKI fingerprint pin for `wss://` / `relay+tls://` relay
        #[arg(long = "relay-fp", env = "KORE_RELAY_FP")]
        relay_fp: Option<String>,
        /// Static federation peer URL (repeatable)
        #[arg(long = "peer")]
        peers: Vec<String>,
        /// Federation cluster join URL
        #[arg(long = "join", env = "KORE_JOIN_URL", hide_env_values = true)]
        join: Option<String>,
    },
    /// [Kore-only] Run the stateless zero-knowledge kore-relay edge server
    Relay {
        /// TCP address to listen on
        #[arg(long, default_value = "0.0.0.0:8199")]
        bind: SocketAddr,
        /// Enable HTTPS + WSS TLS using an auto-generated ECDSA P-256 cert (or --tls-cert/--tls-key)
        #[arg(long, env = "KORE_RELAY_TLS", value_parser = clap::builder::BoolishValueParser::new())]
        tls: bool,
        /// Explicit PEM certificate path for TLS
        #[arg(long, env = "KORE_RELAY_TLS_CERT")]
        tls_cert: Option<PathBuf>,
        /// Explicit PEM private key path for TLS
        #[arg(long, env = "KORE_RELAY_TLS_KEY")]
        tls_key: Option<PathBuf>,
        /// Extra SAN hostnames/IPs for auto-generated TLS cert (repeatable)
        #[arg(long = "tls-san")]
        tls_sans: Vec<String>,
        /// Override private runtime directory for relay token and TLS certs
        #[arg(long, env = "KORE_RUNTIME_DIR")]
        runtime_dir: Option<PathBuf>,
    },
    /// Manage sessions (`new`, `ls`, `inspect`, `rename`, `move`, `focus`, `kill`)
    Session {
        #[command(subcommand)]
        action: Option<v21_cmds::SessionAction>,
    },
    /// Manage windows/tabs (`new`, `ls`, `inspect`, `focus`, `move`, `rename`, `close`)
    #[command(visible_alias = "tab")]
    Window {
        #[command(subcommand)]
        action: Option<v21_cmds::WindowAction>,
    },
    /// Manage polymorphic panels/blocks (`new`, `ls`, `inspect`, `set-config`, `rename`, `close`, `float`, `unfloat`, ...)
    #[command(visible_alias = "panel", visible_alias = "pane")]
    Block {
        #[command(subcommand)]
        action: Option<v21_cmds::BlockAction>,
    },
    /// Manage connected clients (`ls`, `inspect`, `actions`)
    Client {
        #[command(subcommand)]
        action: Option<v21_cmds::ClientAction>,
    },
    /// List available server/block actions (or client actions with -C/--client)
    Actions {
        /// Output actions as JSON
        #[arg(long)]
        json: bool,
    },
    /// Dispatch a block/client/server action or script (`ACTION | SCRIPT | -e CODE`)
    Do(v21_cmds::DoArgs),
    /// Create a new session with an initial terminal window (alias of `session new`)
    New(v21_cmds::SessionNewArgs),
    /// List sessions on the server (alias of `session ls`)
    #[command(visible_alias = "list")]
    Ls(v21_cmds::SessionLsArgs),
    /// [Kore-only] Show the Host Node -> Session -> Tab -> Panel hierarchy with flavors & panel_config
    View(v21_cmds::ViewArgs),
    /// Run a command in a new window or split (`--wait` exits with child status)
    Run(v21_cmds::RunArgs),
    /// [Kore-only] Attach interactively to a terminal block over unified WS v2 or mosh (Ctrl-] to detach)
    Attach {
        /// Target block ID or label
        target: String,
        /// [Kore-only] Relay host ID to attach through
        #[arg(long)]
        relay_host: Option<String>,
        /// [Kore-only] Transport override (auto, https, http, ssh, mosh, unix)
        #[arg(long)]
        transport: Option<String>,
    },
    /// Send text input to a terminal block (exact text, reads stdin if omitted)
    Send(v21_cmds::SendArgs),
    /// Send named Rex keys (e.g. `ctrl+c`, `shift+left`, `enter`, `ctrl+[KeyQ]`)
    #[command(name = "send-key")]
    SendKey(v21_cmds::SendKeyArgs),
    /// Capture screen and scrollback output from a terminal block
    Capture(v21_cmds::CaptureArgs),
    /// [Kore-only] Wake a dormant block restored from VtStore checkpoint
    Wake {
        /// Target block ID or label
        target: String,
    },
    /// Close one or more terminal/panel blocks (use `kore session kill` to destroy an entire session)
    Kill {
        /// Target block IDs or labels
        #[arg(required = true, value_name = "BLOCK")]
        blocks: Vec<String>,
        /// Print the resolved targets and risk level without closing anything
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Split a pane in the layout tree
    Split(v21_cmds::V21SplitArgs),
    /// Focus a block, window, or direction (`left|right|up|down|next|prev`)
    Focus(v21_cmds::V21FocusArgs),
    /// Toggle or set zoom on a block (`--on` / `--off`)
    Zoom(v21_cmds::V21ZoomArgs),
    /// Move a block beside an anchor block (`[BLOCK] DIRECTION ANCHOR`)
    Move(v21_cmds::V21MoveArgs),
    /// Swap two blocks in place
    Swap(v21_cmds::V21SwapArgs),
    /// Resize a split border containing a block
    Resize(v21_cmds::V21ResizeArgs),
    /// [Kore-only] Print the authoritative split layout tree (--json for raw JSON)
    Layout {
        /// Output layout tree as JSON
        #[arg(long)]
        json: bool,
    },
    /// Copy files or directories between local and remote (`[-r] SOURCE... DEST`)
    Cp(cp_cmd::CpArgs),
    /// Forward ports and sockets between this machine and the server (`new -L/-R`, `ls`, `close`, `open`, `share`)
    #[command(visible_alias = "fwd")]
    Forward {
        #[command(subcommand)]
        action: Option<forward_v21::ForwardAction>,
    },
    /// Open URLs/files on the connected app, OR open a polymorphic panel tab/layer (`--flavor terminal|file|browser`)
    Open(v21_cmds::OpenPanelArgs),
    /// Stream live v2.1 control events (`-s`, `--all`, `--json`) until Ctrl-C
    Events(v21_cmds::EventsArgs),
    /// Wait for a terminal block, window, or session to exit/close
    Wait(v21_cmds::WaitArgs),
    /// Print shell integration snippets that emit OSC 133 semantic marks
    Shell {
        #[command(subcommand)]
        action: shell_init::ShellAction,
    },
    /// Declarative workspace orchestration (`apply`, `snapshot`, `diff`, `undo`)
    Workspace {
        #[command(subcommand)]
        action: workspace_cmd::WorkspaceAction,
    },
    /// Run a Model Context Protocol (MCP) server over stdio exposing Kore tools
    Mcp,
    /// Inspect and call the Kore server API (`api call`, `api list`, `api describe`, or `api raw`)
    Api {
        #[command(subcommand)]
        action: ApiAction,
    },
    /// [Kore-only] Generate a short-lived single-use kore://pair pairing code, URI, and terminal QR code
    Pair {
        /// Display name embedded in the pairing URI (defaults to daemon label)
        #[arg(long)]
        name: Option<String>,
        /// Pairing session lifetime (e.g. 5m, 300s; clamped 60s..30m)
        #[arg(long)]
        ttl: Option<String>,
        /// Override advertised endpoint address(es) (repeatable)
        #[arg(long = "addr")]
        addrs: Vec<String>,
        /// Preferred transport hint (https, http, ssh, mosh)
        #[arg(long)]
        transport: Option<String>,
        /// Output the pairing session as JSON
        #[arg(long)]
        json: bool,
    },
    /// Manage the Kore server (`run`, `start`, `stop`, `status`, `reload`, `logs`, `pairing`, `tailscale`, `apple`)
    Server {
        #[command(subcommand)]
        action: Option<server_cmds::ServerAction>,
    },
    /// Work with Kore's config file (`path`, `show`, `check`, `reload`, `get`, `set`)
    Config {
        #[command(subcommand)]
        action: Option<config_cmds::ConfigAction>,
    },
    /// Show, check, or export what each key does (`client.keymap` / `kore.toml`)
    Keymap(config_cmds::KeymapArgs),
    /// Run the multi-account login server or SSH remote server bootstrap helper
    #[command(name = "login-server")]
    LoginServer(server_cmds::LoginServerArgs),
    /// Generate shell completion scripts (`bash`, `zsh`, `fish`, `powershell`, `nu`)
    Completion {
        #[command(subcommand)]
        action: Option<config_cmds::CompletionAction>,
    },
    /// Set up and report Kore's terminal type (`xterm-kore` / `xterm-ghostty`)
    Terminfo {
        #[command(subcommand)]
        action: Option<config_cmds::TerminfoAction>,
    },
    /// Manage saved hosts in ~/.config/kore/hosts.json (ignores -S and KORE_SERVER)
    Hosts {
        /// Output hosts as JSON (when invoked without a subcommand)
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        action: Option<HostsAction>,
    },
    /// Show caller identity, server status, and live terminal location
    Whoami {
        /// Output identity, server, and location as JSON
        #[arg(long)]
        json: bool,
    },
    /// Install, inspect, or remove agent skills and lifecycle hooks
    Skill {
        #[command(subcommand)]
        action: Option<SkillAction>,
    },
    /// [Kore-only] Inspect, install, uninstall, or run agent lifecycle hooks (claude, codex, agy)
    Hooks {
        #[command(subcommand)]
        action: Option<HooksAction>,
    },
    /// Print CLI version and supported API revision
    Version {
        /// Output version information as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show focused usage guides: browser, remote, workspace, policy, verify, mcp, layout, panels, transport
    Guide {
        /// Guide topic (omit to list topics)
        topic: Option<String>,
        /// Output the guide or topic list as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the machine-readable contract schema or check CLI/API drift
    Schema {
        #[command(subcommand)]
        action: schema_cmd::SchemaAction,
    },
    /// Help about any command
    Help {
        /// Output the grouped command index as JSON
        #[arg(long)]
        json: bool,
        /// Optional command path (unknown topics are a usage error, exit 2)
        topic: Vec<String>,
    },
    /// [Kore-only] Bridge any ACP (Agent Client Protocol) coding agent to Kore OSC status and terminal blocks
    Acp(acp_cmd::AcpArgs),
    /// [Kore-only] Internal entrypoints invoked by skill stubs and SessionStart hooks
    #[command(name = "__internal", hide = true)]
    Internal {
        #[command(subcommand)]
        action: InternalAction,
    },
}

#[derive(Subcommand)]
enum ApiAction {
    /// Call a server API method with optional JSON arguments (`JSON`, `@FILE`, or `-`)
    Call {
        /// Scope the call to session SESSION (injects `session_id` if omitted)
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// API method name (e.g. `server.version`)
        method: String,
        /// Optional JSON object argument, `@FILE`, or `-` for stdin
        args: Option<String>,
    },
    /// List available server API methods
    #[command(visible_alias = "ls")]
    List {
        /// Scope API method catalog to session SESSION (`session.help`)
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// Print method names only, one per line
        #[arg(short = 'q', long = "quiet")]
        quiet: bool,
        /// Output API method catalog as JSON
        #[arg(long)]
        json: bool,
    },
    /// Describe a server API method
    Describe {
        /// API method name to inspect
        method: String,
        /// Output method schema as JSON
        #[arg(long)]
        json: bool,
    },
    /// [Kore-only] Send a raw REST HTTP request (`kore api raw GET /api/v2/roster`)
    Raw {
        /// HTTP method (GET, POST, etc.)
        method: String,
        /// API path (e.g. `/api/v2/roster`)
        path: String,
        /// Optional JSON request body
        #[arg(short = 'd', long)]
        data: Option<String>,
    },
}

#[derive(Subcommand)]
enum HostsAction {
    /// List configured hosts
    List {
        /// Output hosts as JSON
        #[arg(long)]
        json: bool,
    },
    /// Add a host to ~/.config/kore/hosts.json
    Add {
        /// Unique host label (matched case-insensitively, max 64 chars), or a `kore://pair?...` URI
        #[arg(value_name = "LABEL")]
        label: String,
        /// One or more host endpoints tried in order (omit when LABEL is a `kore://pair?...` URI)
        #[arg(value_name = "ENDPOINT")]
        endpoints: Vec<String>,
        /// Icon name to display next to the host
        #[arg(long = "icon", value_name = "NAME")]
        icon: Option<String>,
        /// [Kore-only] Override the saved label when pairing with a `kore://pair?...` URI
        #[arg(long)]
        alias: Option<String>,
        /// [Kore-only] Bearer authentication token stored in hosts.json
        #[arg(long)]
        token: Option<String>,
        /// [Kore-only] Default federated node IP for this host
        #[arg(long)]
        node_ip: Option<String>,
        /// [Kore-only] Mark this host as the default target
        #[arg(long)]
        default: bool,
        #[arg(long)]
        json: bool,
    },
    /// Edit an existing host's label, endpoints, or icon
    Edit {
        /// Label of the host to edit (matched case-insensitively)
        #[arg(value_name = "LABEL")]
        label: String,
        /// Rename host to NEW
        #[arg(long = "label", value_name = "NEW")]
        new_label: Option<String>,
        /// Replace all endpoints of the host (repeatable)
        #[arg(long = "endpoint", value_name = "ENDPOINT")]
        endpoints: Vec<String>,
        /// Set icon NAME (empty string "" removes it)
        #[arg(long = "icon", value_name = "NAME")]
        icon: Option<String>,
        /// [Kore-only] Update stored bearer token
        #[arg(long)]
        token: Option<String>,
        /// [Kore-only] Update stored federated node IP
        #[arg(long)]
        node_ip: Option<String>,
    },
    /// Remove a host from ~/.config/kore/hosts.json
    #[command(alias = "rm")]
    Remove {
        /// Label of the host to remove (matched case-insensitively)
        #[arg(value_name = "LABEL")]
        label: String,
    },
    /// Check reachability of saved hosts in parallel
    Check {
        /// Specific host labels to check (defaults to all hosts)
        #[arg(value_name = "LABEL")]
        labels: Vec<String>,
        /// Output check results as JSON
        #[arg(long)]
        json: bool,
    },
    /// [Kore-only] Mark a configured host label as the default
    Default {
        /// Label of the host to make default
        #[arg(value_name = "LABEL")]
        alias: String,
    },
}

#[derive(Subcommand)]
enum SkillAction {
    /// Check SKILL.md stubs and lifecycle hooks across supported agents
    Status {
        /// Target agent (`claude`, `codex`, `opencode`, `pi`, `agy`, `gemini`, `shared`, `all`)
        #[arg(long = "agent", value_name = "AGENT")]
        agents: Vec<String>,
        /// [Kore-only] Override home directory (defaults to $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// Report on the current repository instead of your account
        #[arg(long)]
        project: bool,
        /// Print the status report as JSON
        #[arg(long)]
        json: bool,
    },
    /// Install Kore SKILL.md stubs and lifecycle hooks without clobbering user hooks
    #[command(alias = "install")]
    Setup {
        /// Use only AGENT (`claude`, `codex`, `opencode`, `pi`; `[Kore-only]` `agy`, `gemini`, `shared`, `all`)
        #[arg(long = "agent", value_name = "AGENT")]
        agents: Vec<String>,
        /// [Kore-only] Override home directory (defaults to $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// Set up the current repository instead of your account
        #[arg(long)]
        project: bool,
        /// Report what would change without modifying any files
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Replace a foreign SKILL.md file not installed by Kore
        #[arg(long)]
        force: bool,
        /// Tell agents to name sessions after their task
        #[arg(
            long = "session-naming",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        session_naming: Option<bool>,
        /// Print the result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove Kore-owned SKILL.md stubs and lifecycle hooks (preserves user hooks and foreign files)
    #[command(alias = "uninstall")]
    Remove {
        /// Use only AGENT (`claude`, `codex`, `opencode`, `pi`; `[Kore-only]` `agy`, `gemini`, `shared`, `all`)
        #[arg(long = "agent", value_name = "AGENT")]
        agents: Vec<String>,
        /// [Kore-only] Override home directory (defaults to $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// Remove from the current repository instead of your account
        #[arg(long)]
        project: bool,
        /// Report what would change without modifying any files
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Force removal of foreign SKILL.md files not installed by Kore
        #[arg(long)]
        force: bool,
        /// Print the result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the complete Kore v2 CLI skill guide
    Show,
    /// [Kore-only] Legacy alias for `kore __internal session-start`
    #[command(name = "hook-env", hide = true)]
    HookEnv,
}

#[derive(Subcommand)]
enum HooksAction {
    /// Inspect agent hook installation status
    Status {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Install/upgrade lifecycle hooks for claude, codex, or agy without clobbering user hooks
    #[command(alias = "setup")]
    Install {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Uninstall Kore-owned lifecycle hooks while keeping user hooks intact
    #[command(alias = "remove")]
    Uninstall {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Run a hook event emitter directly (pre-tool-use, post-tool-use, stop, notification, session-start)
    Run {
        event: String,
        #[arg(long)]
        agent: Option<String>,
        /// Emit raw OSC bytes to stdout instead of /dev/tty
        #[arg(long)]
        stdout: bool,
    },
}

#[derive(Subcommand)]
enum InternalAction {
    /// Emit the live Kore CLI guide for the installed binary version
    Skill {
        /// Include session-naming guidance in the emitted guide
        #[arg(
            long = "feature-session-naming",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        session_naming: Option<bool>,
    },
    /// Emit concise SessionStart context when inside a Kore terminal (silent otherwise)
    #[command(name = "session-start")]
    SessionStart {
        /// Agent name invoking the hook
        #[arg(long)]
        agent: Option<String>,
    },
    /// Emit OSC 7501/7577/777 sequences for an agent lifecycle hook event
    #[command(name = "hook-event")]
    HookEvent {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        event: String,
        #[arg(long)]
        stdout: bool,
    },
}

/// Normalize multicall invocation: when argv[0] is `kore-open`, rewrite to `kore open ...`.
fn normalize_multicall_args(raw: Vec<String>) -> Vec<String> {
    if let Some(first) = raw.first() {
        let stem = Path::new(first)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if stem == "kore-open" {
            let mut out = Vec::with_capacity(raw.len() + 1);
            out.push("kore".to_string());
            out.push("open".to_string());
            out.extend(raw.into_iter().skip(1));
            return out;
        }
    }
    raw
}

fn default_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

fn read_nonempty_token_with_retry(tok_path: &Path) -> Result<String> {
    for attempt in 0..25 {
        kore_proto::fs_sec::verify_private_file(tok_path)?;
        let existing = std::fs::read_to_string(tok_path)?;
        let t = existing.trim();
        if !t.is_empty() {
            return Ok(t.to_string());
        }
        if attempt < 24 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    anyhow::bail!("token file {} is empty", tok_path.display());
}

fn load_or_create_token(explicit: Option<&str>, runtime_dir: &Path) -> Result<String> {
    kore_proto::fs_sec::ensure_private_dir(runtime_dir)?;
    if let Some(t) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(t.to_string());
    }
    let tok_path = runtime_dir.join("token");
    if tok_path.exists() {
        return read_nonempty_token_with_retry(&tok_path);
    }
    let tok = generate_token();
    match kore_proto::fs_sec::write_private_file_new(&tok_path, format!("{tok}\n").as_bytes()) {
        Ok(()) => Ok(tok),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            read_nonempty_token_with_retry(&tok_path)
        }
        Err(e) => Err(e.into()),
    }
}

fn color_enabled_for_stream(color: ColorWhen, is_tty: bool) -> bool {
    match color {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => is_tty && std::env::var_os("NO_COLOR").is_none(),
    }
}

fn init_tracing(is_server: bool, verbose: u8, color: ColorWhen) {
    let default_level = match (is_server, verbose) {
        (true, 0) => "info",
        (true, 1) => "debug",
        (true, _) => "trace",
        (false, 0) => "warn",
        (false, 1) => "info",
        (false, 2) => "debug",
        (false, _) => "trace",
    };
    let stderr_ansi = color_enabled_for_stream(color, std::io::stderr().is_terminal());
    STDERR_COLOR.store(stderr_ansi, Ordering::Relaxed);
    let log_ansi = if is_server {
        color_enabled_for_stream(color, std::io::stdout().is_terminal())
    } else {
        stderr_ansi
    };
    let builder = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_level)),
        )
        .with_ansi(log_ansi)
        .with_target(false);
    if is_server {
        builder.init();
    } else {
        builder.with_writer(std::io::stderr).init();
    }
}

fn try_autostart_local_daemon(
    runtime_dir: &Path,
    timeout: Duration,
) -> std::result::Result<PathBuf, String> {
    let sock_path = runtime_dir.join("daemon.sock");
    kore_proto::fs_sec::ensure_private_dir(runtime_dir)
        .map_err(|e| format!("verify runtime dir {}: {e}", runtime_dir.display()))?;
    let exe = std::env::current_exe().map_err(|e| format!("resolve current executable: {e}"))?;

    let err_log_path = runtime_dir.join(format!("autostart.{}.stderr.log", std::process::id()));
    let err_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&err_log_path)
        .map_err(|e| format!("open autostart stderr log: {e}"))?;

    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .arg("--runtime-dir")
        .arg(runtime_dir)
        .env_remove("KORE_JOIN_URL")
        .env_remove("KORE_BIND")
        .env_remove("KORE_RELAY_URL")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(err_file));
    #[cfg(unix)]
    {
        let env_allow_root = std::env::var("KORE_ALLOW_ROOT")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "y" | "yes" | "t" | "true" | "on"
                )
            });
        if env_allow_root {
            cmd.arg("--allow-root");
        }
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn local kore daemon: {e}"))?;

    let poll_budget = timeout;
    let deadline = std::time::Instant::now() + poll_budget;
    let mut child_waited = false;
    let mut early_exit: Option<(std::process::ExitStatus, String)> = None;
    loop {
        #[cfg(unix)]
        if std::os::unix::net::UnixStream::connect(&sock_path).is_ok() {
            let _ = std::fs::remove_file(&err_log_path);
            return Ok(sock_path);
        }
        if !child_waited {
            if let Ok(Some(status)) = child.try_wait() {
                child_waited = true;
                let detail = std::fs::read_to_string(&err_log_path)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let _ = std::fs::remove_file(&err_log_path);
                let hard_refusal = detail.contains("refusing to run kore-daemon")
                    || detail.contains("refusing plaintext");
                if hard_refusal {
                    return Err(format!("daemon exited early ({status}): {detail}"));
                }
                early_exit = Some((status, detail));
            }
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let detail = if let Some((status, detail)) = early_exit {
        if detail.is_empty() {
            return Err(format!("daemon exited early with {status}"));
        }
        return Err(format!("daemon exited early ({status}): {detail}"));
    } else {
        let d = std::fs::read_to_string(&err_log_path)
            .unwrap_or_default()
            .trim()
            .to_string();
        let _ = std::fs::remove_file(&err_log_path);
        d
    };
    if detail.is_empty() {
        Err(format!("timed out after {poll_budget:?} waiting for daemon socket"))
    } else {
        Err(format!("timed out after {poll_budget:?}: {detail}"))
    }
}

fn make_client(
    server: Option<&str>,
    client_target: Option<&str>,
    token: Option<&str>,
    tls_fp: Option<&str>,
    node_override: Option<&str>,
    timeout: Duration,
    autostart: bool,
) -> Result<(KoreClient, ResolvedTarget)> {
    let cfg = HostsConfig::load_default();
    let mut resolved = resolve_target(server, token, node_override, &cfg)?;
    if let Some(fp) = tls_fp.map(str::trim).filter(|s| !s.is_empty()) {
        resolved.tls_fingerprint = Some(fp.to_string());
    }
    if resolved.source == "fallback" {
        let rdir = default_runtime_dir();
        let sock = rdir.join("daemon.sock");
        resolved.server = format!("unix://{}", sock.display());
        if autostart {
            match try_autostart_local_daemon(&rdir, timeout) {
                Ok(started) => {
                    resolved.server = format!("unix://{}", started.display());
                    resolved.source = "uds:autostart".into();
                }
                Err(detail) => {
                    return Err(CliExitError::unreachable(format!(
                        "could not start a local Kore server at {}: {detail}",
                        sock.display()
                    ))
                    .into());
                }
            }
        } else {
            resolved.source = "uds:default".into();
        }
    }
    let client = KoreClient::with_transport(
        resolved.server.clone(),
        resolved.token.clone(),
        resolved.node_ip.clone(),
        client_target.map(String::from),
        resolved.tls_fingerprint.as_deref(),
        timeout,
        autostart,
    )?;
    Ok((client, resolved))
}

fn format_error_prefix() -> &'static str {
    if STDERR_COLOR.load(Ordering::Relaxed) {
        "\x1b[1;31mError:\x1b[0m"
    } else {
        "Error:"
    }
}

fn pre_init_stderr_color_from_args(args: &[String]) {
    let mut color = ColorWhen::Auto;
    let mut i = 1;
    while i < args.len() {
        if let Some(v) = args[i].strip_prefix("--color=") {
            match v {
                "always" => color = ColorWhen::Always,
                "never" => color = ColorWhen::Never,
                "auto" => color = ColorWhen::Auto,
                _ => {}
            }
        } else if args[i] == "--color" {
            if let Some(v) = args.get(i + 1) {
                match v.as_str() {
                    "always" => color = ColorWhen::Always,
                    "never" => color = ColorWhen::Never,
                    "auto" => color = ColorWhen::Auto,
                    _ => {}
                }
                i += 1;
            }
        }
        i += 1;
    }
    let use_color = match color {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal(),
    };
    STDERR_COLOR.store(use_color, Ordering::Relaxed);
}

fn invoked_command_usage(args: &[String]) -> (String, String) {
    let (path, usage, _) = cobra_err::resolve_invoked_command(Cli::command(), args);
    (path, usage)
}

fn format_clap_error_body(e: &clap::Error, raw_args: &[String]) -> String {
    cobra_err::format_clap_error_cobra(e, Cli::command(), raw_args)
}

fn print_help_and_ok(sub_path: &[&str]) -> Result<()> {
    let owned: Vec<String> = sub_path.iter().map(|s| (*s).to_string()).collect();
    print!("{}", cobra_err::render_help_for_path(Cli::command(), &owned));
    Ok(())
}

/// True when `KORE_AGENT` marks a token-frugal Agent invocation (compact help).
fn compact_help_enabled() -> bool {
    std::env::var("KORE_AGENT")
        .map(|v| {
            let t = v.trim();
            !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
}

/// True when `KORE_OUTPUT=json` requests machine-readable output for this run.
fn env_json_requested() -> bool {
    std::env::var("KORE_OUTPUT")
        .map(|v| v.trim().eq_ignore_ascii_case("json"))
        .unwrap_or(false)
}

/// Effective JSON output mode: an explicit per-command `--json` flag OR `KORE_OUTPUT=json`.
fn json_output(flag: bool) -> bool {
    flag || env_json_requested()
}

/// True when the invocation asked for machine-readable JSON output, either via a
/// per-command `--json` flag or the `KORE_OUTPUT=json` environment variable.
fn wants_json_output(raw_args: &[String]) -> bool {
    if env_json_requested() {
        return true;
    }
    raw_args.iter().any(|a| {
        a == "--json"
            || (a.starts_with("--json=")
                && !matches!(a.as_str(), "--json=false" | "--json=0"))
    })
}

/// Compact command signature for `KORE_AGENT=1` sessions: one line per top-level
/// command plus its first sentence of help, with no long global-options block.
fn render_compact_help(sub_path: &[String]) -> String {
    if sub_path.is_empty() {
        return cobra_err::render_root_help(Cli::command(), true);
    }
    let mut root = Cli::command();
    root.build();
    let mut resolved: Vec<String> = Vec::new();
    {
        let mut probe: &clap::Command = &root;
        for name in sub_path {
            if let Some(next) = probe.find_subcommand(name) {
                resolved.push(next.get_name().to_string());
                probe = next;
            } else {
                break;
            }
        }
    }
    let mut cur: &mut clap::Command = &mut root;
    for name in &resolved {
        cur = cur
            .find_subcommand_mut(name)
            .expect("validated subcommand exists");
    }
    let mut out = String::new();
    let usage = cur.render_usage().to_string();
    let usage = usage.replace("[OPTIONS]", "[flags]");
    for line in usage.lines() {
        out.push_str(line.trim());
        out.push('\n');
    }
    if let Some(about) = cur.get_about().map(|s| s.to_string()).filter(|s| !s.is_empty()) {
        out.push_str(about.split('.').next().unwrap_or(&about).trim());
        out.push('\n');
    }
    let subs: Vec<&clap::Command> = cur.get_subcommands().filter(|c| !c.is_hide_set()).collect();
    if !subs.is_empty() {
        out.push_str("Commands:\n");
        for sub in subs {
            let about = sub
                .get_about()
                .map(|s| s.to_string())
                .unwrap_or_default();
            let short = about.split('.').next().unwrap_or(&about).trim();
            out.push_str(&format!("  {:<14} {short}\n", sub.get_name()));
        }
    }
    out.push_str("Use KORE_AGENT=0 or --help for full help. Prefer --json / KORE_OUTPUT=json.\n");
    out
}

fn print_help_path(sub_path: &[String]) {
    if compact_help_enabled() {
        print!("{}", render_compact_help(sub_path));
    } else {
        print!("{}", cobra_err::render_help_for_path(Cli::command(), sub_path));
    }
}

fn print_help_for_args(raw_args: &[String]) {
    let (_, _, sub_path) = cobra_err::resolve_invoked_command(Cli::command(), raw_args);
    print_help_path(&sub_path);
}

/// Return the structured JSON error envelope written on stderr in `--json` /
/// `KORE_OUTPUT=json` mode. Shape: `{"ok":false,"command":...,"schema_version":...,
/// "error":{code,message,exit_code,retryable}}`.
fn format_json_error_envelope(code: i32, message: &str, command: &str) -> String {
    let err_code = exit::error_code_for_exit(code);
    let retryable = matches!(code, exit::EXIT_UNREACHABLE | exit::EXIT_RUNTIME);
    serde_json::json!({
        "ok": false,
        "command": command,
        "schema_version": CONTRACT_SCHEMA_VERSION,
        "error": {
            "code": err_code,
            "message": message,
            "exit_code": code,
            "retryable": retryable,
        }
    })
    .to_string()
}

/// Build the `kore help --json` document from the contract registry. When
/// `only` names a top-level command, the document is filtered to its group and
/// that one command.
fn render_help_json(only: Option<&str>) -> Result<String> {
    let mut groups = Vec::with_capacity(group_order().len());
    for &group in group_order() {
        let mut commands = Vec::new();
        for spec in cli_commands().iter().filter(|cmd| cmd.group == group) {
            if only.is_some_and(|name| name != spec.name) {
                continue;
            }
            commands.push(serde_json::json!({
                "name": spec.name,
                "summary": spec.summary,
                "aliases": spec.aliases,
                "examples": spec.examples,
            }));
        }
        if commands.is_empty() {
            continue;
        }
        groups.push(serde_json::json!({
            "group": serde_json::to_value(group)?,
            "label": group_label(group),
            "commands": commands,
        }));
    }
    let doc = serde_json::json!({
        "schema_version": CONTRACT_SCHEMA_VERSION,
        "groups": groups,
    });
    Ok(format!("{}\n", serde_json::to_string_pretty(&doc)?))
}

/// `println!` panics when stdout is a closed pipe (`kore ls | head -n 1`). Convert
/// that specific panic into a clean exit 0 with no stderr noise.
fn install_broken_pipe_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        if msg.contains("Broken pipe") || msg.contains("failed printing to stdout") {
            std::process::exit(0);
        }
        default_hook(info);
    }));
}

#[tokio::main]
async fn main() {
    let raw_args = normalize_multicall_args(std::env::args().collect());
    install_broken_pipe_panic_hook();
    pre_init_stderr_color_from_args(&raw_args);
    let json_mode = wants_json_output(&raw_args);
    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            match e.kind() {
                ErrorKind::DisplayHelp
                | ErrorKind::DisplayVersion
                | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                    print_help_for_args(&raw_args);
                    std::process::exit(0);
                }
                _ => {
                    let (cmd_path, usage_line) = invoked_command_usage(&raw_args);
                    let err_body = format_clap_error_body(&e, &raw_args);
                    if json_mode {
                        eprintln!(
                            "{}",
                            format_json_error_envelope(exit::EXIT_USAGE, &err_body, &cmd_path)
                        );
                    } else {
                        eprintln!(
                            "{} {err_body}\n\nUsage:\n  {usage_line}\n\nRun \"{cmd_path} --help\" for more information.",
                            format_error_prefix()
                        );
                    }
                    std::process::exit(exit::EXIT_USAGE);
                }
            }
        }
    };
    if let Err(err) = run_main(cli).await {
        if exit::is_broken_pipe(&err) {
            std::process::exit(0);
        }
        let code = exit::classify_error(&err);
        let (cmd_path, usage_line) = invoked_command_usage(&raw_args);
        if json_mode {
            eprintln!(
                "{}",
                format_json_error_envelope(code, &format!("{err:#}"), &cmd_path)
            );
        } else if code == exit::EXIT_USAGE {
            eprintln!(
                "{} {err:#}\n\nUsage:\n  {usage_line}\n\nRun \"{cmd_path} --help\" for more information.",
                format_error_prefix()
            );
        } else {
            eprintln!("{} {err:#}", format_error_prefix());
        }
        std::process::exit(code);
    }
}

async fn run_main(cli: Cli) -> Result<()> {
    let Cli {
        server,
        node: global_node,
        confirm: confirm_tok,
        client: client_target,
        token,
        tls_fp,
        autostart,
        timeout,
        color,
        verbose,
        cmd,
    } = cli;
    let is_server = matches!(
        cmd,
        Command::Daemon { sub: None, .. }
            | Command::Relay { .. }
            | Command::Server {
                action: Some(server_cmds::ServerAction::Run(_)),
            }
            | Command::LoginServer(_)
    );
    init_tracing(is_server, verbose, color);
    let req_timeout = exit::parse_duration_for_flag("--timeout", &timeout)?;

    let srv = server.as_deref();
    let gnode = global_node.as_deref();
    let cli_tgt = client_target.as_deref();
    let tok = token.as_deref();
    let fp = tls_fp.as_deref();
    let mk_v21 = |c: KoreClient, explicit: bool| {
        v21_rpc::V21Client::new(c, explicit).with_confirm(confirm_tok.clone())
    };

    match cmd {
        Command::Daemon {
            sub: Some(DaemonSubcommand::Reap {
                home,
                runtime_dir,
                json,
            }),
            ..
        } => {
            let home_trimmed = home.trim();
            let home_canonical = match uuid::Uuid::parse_str(home_trimmed) {
                Ok(u) => u.hyphenated().to_string(),
                Err(_) => {
                    return Err(CliExitError::usage(format!(
                        "--home must be a valid node UUID (got {home_trimmed:?})"
                    ))
                    .into());
                }
            };
            let home_trimmed = home_canonical.as_str();
            let rdir = runtime_dir.unwrap_or_else(default_runtime_dir);
            let sock_path = rdir.join("daemon.sock");
            let (reaped_ptys, deleted_checkpoints, via_daemon) = if sock_path.exists() {
                let c = KoreClient::with_options(
                    format!("unix://{}", sock_path.display()),
                    String::new(),
                    None,
                    None,
                    req_timeout,
                    false,
                )?;
                match c
                    .api(
                        "POST",
                        "/api/v2/daemon/reap-foreign",
                        Some(&serde_json::json!({ "home_node_id": home_trimmed })),
                    )
                    .await
                {
                    Ok(v) => (
                        v["reaped_ptys"].as_u64().unwrap_or(0) as usize,
                        v["deleted_checkpoints"].as_u64().unwrap_or(0) as usize,
                        true,
                    ),
                    Err(e) if crate::exit::classify_error(&e) == crate::exit::EXIT_UNREACHABLE => {
                        let home_id = kore_proto::object_model::NodeId::from(home_trimmed);
                        let (p, cp) = kore_daemon::boot::reap_foreign_home_offline(&rdir, &home_id).await?;
                        (p, cp, false)
                    }
                    Err(e) => return Err(e),
                }
            } else {
                let home_id = kore_proto::object_model::NodeId::from(home_trimmed);
                let (p, cp) = kore_daemon::boot::reap_foreign_home_offline(&rdir, &home_id).await?;
                (p, cp, false)
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "home_node_id": home_trimmed,
                        "reaped_ptys": reaped_ptys,
                        "deleted_checkpoints": deleted_checkpoints,
                        "via_daemon": via_daemon,
                    }))?
                );
            } else {
                println!(
                    "reaped {reaped_ptys} PTY(s) and {deleted_checkpoints} checkpoint(s) for home {home_trimmed}"
                );
            }
            return Ok(());
        }
        Command::Daemon {
            sub: None,
            bind,
            tls,
            tls_cert,
            tls_key,
            tls_sans,
            allow_plaintext,
            allow_root,
            host_id,
            label,
            runtime_dir,
            relay,
            relay_token,
            relay_fp,
            peers,
            join,
        } => {
            #[cfg(unix)]
            if unsafe { libc::geteuid() } == 0 && !allow_root {
                return Err(CliExitError::usage(
                    "refusing to run kore-daemon shells as root (uid 0); pass --allow-root or set KORE_ALLOW_ROOT=1 to opt in",
                )
                .into());
            }
            let effective_tls = tls || tls_cert.is_some() || tls_key.is_some();
            if tls_cert.is_some() != tls_key.is_some() {
                return Err(CliExitError::usage(
                    "both --tls-cert and --tls-key must be provided together",
                )
                .into());
            }
            if let Some(addr) = bind {
                if !addr.ip().is_loopback() && !effective_tls && !allow_plaintext {
                    return Err(CliExitError::usage(format!(
                        "refusing plaintext non-loopback listener {addr} without TLS; pass --tls, bind loopback, omit --bind for local UDS only, or pass --allow-plaintext (KORE_ALLOW_PLAINTEXT=1)"
                    ))
                    .into());
                }
            }
            let rdir = runtime_dir.unwrap_or_else(default_runtime_dir);
            kore_proto::fs_sec::ensure_private_dir(&rdir)?;
            let lock_path = rdir.join("daemon.lock");
            let daemon_lock = kore_proto::fs_sec::acquire_exclusive_lock(&lock_path)
                .map_err(|e| anyhow::anyhow!("acquire daemon lock {}: {e}", lock_path.display()))?;
            let daemon_token = load_or_create_token(tok, &rdir)?;
            let tok_path = rdir.join("token");
            let hn = default_hostname();
            let hid = host_id.unwrap_or(hn);
            let lbl = label.unwrap_or_else(|| hid.clone());
            if let Some(addr) = bind {
                let scheme = if effective_tls { "https" } else { "http" };
                eprintln!(
                    "kore-daemon v{APP_VERSION} starting on {scheme}://{addr} + unix://{}/daemon.sock (host={hid}, token_file={})",
                    rdir.display(),
                    tok_path.display()
                );
            } else {
                eprintln!(
                    "kore-daemon v{APP_VERSION} starting local-only on unix://{}/daemon.sock (host={hid})",
                    rdir.display()
                );
            }
            serve_daemon_with_lock(
                DaemonConfig {
                    bind,
                    host_id: hid,
                    label: lbl,
                    token: daemon_token,
                    runtime_dir: rdir,
                    relay_url: relay,
                    relay_token,
                    relay_tls_fp: relay_fp.or_else(|| fp.map(ToString::to_string)),
                    peers,
                    join_url: join,
                    tls_enabled: effective_tls,
                    tls_cert,
                    tls_key,
                    tls_sans,
                },
                daemon_lock,
            )
            .await
        }
        Command::Relay {
            bind,
            tls,
            tls_cert,
            tls_key,
            tls_sans,
            runtime_dir,
        } => {
            let effective_tls = tls || tls_cert.is_some() || tls_key.is_some();
            if tls_cert.is_some() != tls_key.is_some() {
                return Err(CliExitError::usage(
                    "both --tls-cert and --tls-key must be provided together",
                )
                .into());
            }
            let rdir = runtime_dir.unwrap_or_else(default_runtime_dir);
            let relay_tok = match tok.map(str::trim).filter(|s| !s.is_empty()) {
                Some(t) => t.to_string(),
                None => {
                    let t = load_or_create_token(None, &rdir)?;
                    eprintln!("relay token saved at {}/token", rdir.display());
                    t
                }
            };
            if effective_tls {
                let mut sans = tls_sans;
                let ip_str = bind.ip().to_string();
                if ip_str != "0.0.0.0" && ip_str != "::" {
                    sans.push(ip_str);
                }
                sans.push("127.0.0.1".into());
                sans.push("localhost".into());
                let relay_tls_dir = rdir.join("relay");
                let tls_id = kore_daemon::tls::DaemonTlsIdentity::load_or_create(
                    &relay_tls_dir,
                    tls_cert.as_deref(),
                    tls_key.as_deref(),
                    &default_hostname(),
                    &sans,
                )?;
                eprintln!(
                    "kore-relay v{APP_VERSION} listening on https://{bind}\ntls_fingerprint: {}",
                    tls_id.cert_fingerprint
                );
                if let Some(ref spki) = tls_id.spki_fingerprint {
                    eprintln!("spki_fingerprint: {spki}");
                }
                let state = kore_relay::RelayState::new(relay_tok)
                    .with_tls_fingerprint(tls_id.cert_fingerprint.clone());
                let app = kore_relay::build_router(state);
                let listener = tokio::net::TcpListener::bind(bind).await?;
                kore_daemon::tls::serve_tls_listener(listener, tls_id.acceptor, app, async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await
            } else {
                eprintln!("kore-relay v{APP_VERSION} listening on http://{bind}");
                serve_relay(bind, relay_tok).await
            }
        }
        Command::Session { action } => match action {
            None => print_help_and_ok(&["session"]),
            Some(act) => {
                let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                v21_cmds::dispatch_session(&v21, act).await
            }
        },
        Command::Window { action } => match action {
            None => print_help_and_ok(&["window"]),
            Some(act) => {
                let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                v21_cmds::dispatch_window(&v21, act).await
            }
        },
        Command::Block { action } => match action {
            None => print_help_and_ok(&["block"]),
            Some(act) => {
                let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                if let Some(outcome) = v21_cmds::dispatch_block(&v21, act).await? {
                    if outcome.exit_code != 0 {
                        eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                        std::process::exit(outcome.exit_code);
                    }
                }
                Ok(())
            }
        },
        Command::Client { action } => match action {
            None => print_help_and_ok(&["client"]),
            Some(act) => {
                let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                v21_cmds::dispatch_client(&v21, act).await
            }
        },
        Command::Actions { json } => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_actions(&v21, json_output(json)).await
        }
        Command::Do(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_do(&v21, args).await
        }
        Command::New(args) => {
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_session_new(&v21, args).await
        }
        Command::Ls(args) => {
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_session_ls(&v21, args).await
        }
        Command::View(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_view(&v21, args).await
        }
        Command::Run(args) => {
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            let outcome = v21_cmds::cmd_run(&v21, args).await?;
            if outcome.exit_code != 0 {
                eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                std::process::exit(outcome.exit_code);
            }
            Ok(())
        }
        Command::Attach { target, relay_host, transport } => {
            let want_mosh = transport
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("mosh"));
            let cfg = HostsConfig::load_default();
            let resolved = resolve_target(srv, tok, gnode, &cfg)?;
            if let Ok(spec) = kore_proto::endpoint::KoreEndpointSpec::parse_or_host_port(&resolved.server) {
                if let kore_proto::endpoint::KoreEndpointSpec::Mosh(mosh_spec) = spec {
                    return mosh::run_mosh_attach(&mosh_spec, Some(&target));
                }
                if want_mosh {
                    let mosh_spec = match spec {
                        kore_proto::endpoint::KoreEndpointSpec::Ssh(s) => kore_proto::endpoint::MoshEndpoint {
                            user: s.user,
                            host: s.host,
                            ssh_port: s.ssh_port,
                            udp_port: None,
                            identity: s.identity,
                            block: Some(target.clone()),
                        },
                        kore_proto::endpoint::KoreEndpointSpec::Http(h) => kore_proto::endpoint::MoshEndpoint {
                            user: None,
                            host: h.host,
                            ssh_port: None,
                            udp_port: None,
                            identity: None,
                            block: Some(target.clone()),
                        },
                        kore_proto::endpoint::KoreEndpointSpec::Unix { .. }
                        | kore_proto::endpoint::KoreEndpointSpec::Relay(_) => {
                            return Err(CliExitError::usage(
                                "--transport mosh requires a direct remote host endpoint (mosh://, ssh://, or https://), not unix:// or relay://",
                            )
                            .into());
                        }
                        kore_proto::endpoint::KoreEndpointSpec::Mosh(m) => m,
                    };
                    return mosh::run_mosh_attach(&mosh_spec, Some(&target));
                }
            } else if want_mosh {
                return Err(CliExitError::usage(
                    "--transport mosh requires a remote host endpoint",
                )
                .into());
            }
            let (c, _) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            ws::attach(&c, &target, gnode, relay_host.as_deref()).await
        }
        Command::Send(args) => {
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_send(&v21, args).await
        }
        Command::SendKey(args) => {
            if let Some(ref b) = args.block {
                kore_proto::object_model::check_explicit_cli_target(b).map_err(CliExitError::usage)?;
            }
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_send_key(&v21, args).await
        }
        Command::Capture(args) => {
            if let Some(ref b) = args.block {
                kore_proto::object_model::check_explicit_cli_target(b).map_err(CliExitError::usage)?;
            }
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_capture(&v21, args).await
        }
        Command::Wake { target } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            commands::cmd_wake(&c, &target, gnode, false).await
        }
        Command::Kill { blocks, dry_run } => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            if dry_run {
                return v21_cmds::dry_run_block_close(&v21, &blocks, None, None).await;
            }
            v21_cmds::cmd_block_kill(&v21, &blocks, None, None).await
        }
        Command::Split(args) => {
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            let outcome = v21_cmds::cmd_split(&v21, args).await?;
            if outcome.exit_code != 0 {
                eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                std::process::exit(outcome.exit_code);
            }
            Ok(())
        }
        Command::Focus(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_focus(&v21, args).await
        }
        Command::Zoom(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_zoom(&v21, args).await
        }
        Command::Move(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_move(&v21, args).await
        }
        Command::Swap(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_swap(&v21, args).await
        }
        Command::Resize(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_resize(&v21, args).await
        }
        Command::Layout { json } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            layout_cmds::cmd_layout(&c, json_output(json)).await
        }
        Command::Cp(args) => {
            let cfg = HostsConfig::load_default();
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            cp_cmd::cmd_cp(&v21, &cfg, args).await
        }
        Command::Forward { action } => match action {
            None => print_help_and_ok(&["forward"]),
            Some(act) => {
                if let forward_v21::ForwardAction::New {
                    ref local,
                    ref remote,
                    ..
                } = act
                {
                    if local.is_empty() && remote.is_empty() {
                        return Err(
                            CliExitError::usage("give at least one -L or -R forward spec").into()
                        );
                    }
                    for raw in local.iter().chain(remote.iter()) {
                        let _ = forward_v21::parse_forward_spec(raw)?;
                    }
                }
                let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                forward_v21::dispatch_forward(&v21, act).await
            }
        },
        Command::Open(args) => {
            if args.is_panel_mode() {
                let (c, resolved) =
                    make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                v21_cmds::cmd_open_panel(&v21, args).await
            } else {
                if args.targets.is_empty() {
                    return Err(CliExitError::usage(
                        "requires at least 1 arg(s), only received 0",
                    )
                    .into());
                }
                let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                net_cmds::cmd_open(&v21, &args.targets, args.focus, verbose).await
            }
        }
        Command::Events(args) => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            v21_cmds::cmd_events(&v21, args).await
        }
        Command::Wait(args) => {
            if let Some(ref raw) = args.wait_for {
                let _ = exit::parse_duration_for_flag("--for", raw)?;
            }
            kore_proto::object_model::check_explicit_cli_target(&args.target).map_err(CliExitError::usage)?;
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            let outcome = v21_cmds::cmd_wait(&v21, args).await?;
            if outcome.exit_code != 0 {
                eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                std::process::exit(outcome.exit_code);
            }
            Ok(())
        }
        Command::Shell { action } => match action {
            shell_init::ShellAction::Init { shell, json } => {
                shell_init::run(shell, json_output(json)).await
            }
        },
        Command::Workspace { action } => {
            let (c, resolved) =
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c, resolved.explicit_server);
            workspace_cmd::dispatch_workspace(&v21, action).await
        }
        Command::Mcp => mcp_cmd::run_stdio(),
        Command::Api { action } => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            let v21 = mk_v21(c.clone(), resolved.explicit_server);
            match action {
                ApiAction::Call { method, args, session } => {
                    let mut body: serde_json::Value = match args.as_deref() {
                        Some(raw) if !raw.trim().is_empty() => v21_rpc::read_json_arg(raw)?,
                        _ => serde_json::json!({}),
                    };
                    if let Some(sq) = session.as_deref() {
                        let st = v21.resolve_session(Some(sq)).await?;
                        if let Some(sid) = st.session_id {
                            if let Some(obj) = body.as_object_mut() {
                                if let Some(existing) = obj.get("session_id").and_then(|v| v.as_str()) {
                                    if existing != sid.as_str() {
                                        return Err(CliExitError::usage(format!(
                                            "session_id {existing:?} does not match -s {sq:?} ({sid})"
                                        ))
                                        .into());
                                    }
                                } else {
                                    obj.insert("session_id".into(), serde_json::json!(sid));
                                }
                            }
                        }
                    }
                    let resp = v21
                        .call_raw(&method, Some(&body), kore_proto::object_model::CliCommand::Api)
                        .await?;
                    v21_rpc::print_json_tty_aware(&resp)
                }
                ApiAction::List { session, quiet, json } => {
                    net_cmds::cmd_api_list(&v21, session.as_deref(), quiet, json_output(json)).await
                }
                ApiAction::Describe { method, json } => {
                    net_cmds::cmd_api_describe(&c, &method, json_output(json)).await
                }
                ApiAction::Raw { method, path, data } => {
                    net_cmds::cmd_api(&c, &method, &path, data.as_deref()).await
                }
            }
        }
        Command::Server { action } => match action {
            None => print_help_and_ok(&["server"]),
            Some(server_cmds::ServerAction::Run(args)) => {
                #[cfg(unix)]
                if unsafe { libc::geteuid() } == 0 && !args.allow_root {
                    return Err(CliExitError::usage(
                        "refusing to run kore-daemon shells as root (uid 0); pass --allow-root or set KORE_ALLOW_ROOT=1 to opt in",
                    )
                    .into());
                }
                let effective_tls =
                    args.tls || args.tls_cert.is_some() || args.tls_key.is_some();
                if args.tls_cert.is_some() != args.tls_key.is_some() {
                    return Err(CliExitError::usage(
                        "both --tls-cert and --tls-key must be provided together",
                    )
                    .into());
                }
                let mut bind = args.bind;
                let mut rdir = args.runtime_dir.unwrap_or_else(default_runtime_dir);
                if let Some(ref listen) = args.listen {
                    if let Some(sock) = listen.strip_prefix("unix://") {
                        if let Some(parent) = Path::new(sock).parent() {
                            rdir = parent.to_path_buf();
                        }
                    } else {
                        let clean = listen
                            .strip_prefix("https://")
                            .or_else(|| listen.strip_prefix("http://"))
                            .unwrap_or(listen);
                        if let Ok(addr) = clean.parse::<SocketAddr>() {
                            bind = Some(addr);
                        }
                    }
                }
                if let Some(ref cfg_path) = args.config {
                    std::env::set_var("KORE_CONFIG", cfg_path);
                }
                if let Some(addr) = bind {
                    if !addr.ip().is_loopback() && !effective_tls && !args.allow_plaintext {
                        return Err(CliExitError::usage(format!(
                            "refusing plaintext non-loopback listener {addr} without TLS; pass --tls, bind loopback, omit --bind for local UDS only, or pass --allow-plaintext (KORE_ALLOW_PLAINTEXT=1)"
                        ))
                        .into());
                    }
                }
                kore_proto::fs_sec::ensure_private_dir(&rdir)?;
                let lock_path = rdir.join("daemon.lock");
                let daemon_lock = kore_proto::fs_sec::acquire_exclusive_lock(&lock_path)
                    .map_err(|e| anyhow::anyhow!("acquire daemon lock {}: {e}", lock_path.display()))?;
                let daemon_token = load_or_create_token(tok, &rdir)?;
                let hn = default_hostname();
                let hid = args.host_id.unwrap_or(hn);
                let lbl = args.label.unwrap_or_else(|| hid.clone());
                serve_daemon_with_lock(
                    DaemonConfig {
                        bind,
                        host_id: hid,
                        label: lbl,
                        token: daemon_token,
                        runtime_dir: rdir,
                        relay_url: args.relay,
                        relay_token: args.relay_token,
                        relay_tls_fp: args.relay_fp.or_else(|| fp.map(ToString::to_string)),
                        peers: args.peers,
                        join_url: args.join,
                        tls_enabled: effective_tls,
                        tls_cert: args.tls_cert,
                        tls_key: args.tls_key,
                        tls_sans: args.tls_sans,
                    },
                    daemon_lock,
                )
                .await
            }
            Some(server_cmds::ServerAction::Start(args)) => {
                server_cmds::cmd_server_start(args, req_timeout)
            }
            Some(server_cmds::ServerAction::Stop(args)) => {
                // Never autostart just to stop; never silently swallow explicit `-S`/`-N` errors!
                let explicit_srv = srv.map(str::trim).is_some_and(|s| !s.is_empty())
                    || gnode.map(str::trim).is_some_and(|s| !s.is_empty());
                let client_opt = if explicit_srv {
                    Some(make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, false)?)
                } else {
                    make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, false).ok()
                };
                let v21_opt = client_opt.map(|(c, r)| mk_v21(c, r.explicit_server));
                server_cmds::cmd_server_stop(v21_opt.as_ref(), explicit_srv, args).await
            }
            Some(server_cmds::ServerAction::Status { json }) => {
                let (c, resolved) =
                    make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, false)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                server_cmds::cmd_server_status(&v21, json).await
            }
            Some(server_cmds::ServerAction::Reload { json }) => {
                let (c, resolved) =
                    make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                let v21 = mk_v21(c, resolved.explicit_server);
                server_cmds::cmd_server_reload(&v21, json).await
            }
            Some(server_cmds::ServerAction::Logs {
                follow,
                state_dir,
                lines,
                all,
            }) => server_cmds::cmd_server_logs(state_dir, lines, all, follow).await,
            Some(server_cmds::ServerAction::Pairing { action }) => match action {
                None => print_help_and_ok(&["server", "pairing"]),
                Some(act) => {
                    let (c, resolved) =
                        make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                    let v21 = mk_v21(c, resolved.explicit_server);
                    server_cmds::cmd_server_pairing(&v21, act).await
                }
            },
            Some(server_cmds::ServerAction::Tailscale { action, json }) => {
                let client_opt =
                    make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, false).ok();
                let v21_opt = client_opt.map(|(c, r)| mk_v21(c, r.explicit_server));
                server_cmds::cmd_server_tailscale(v21_opt.as_ref(), action, json).await
            }
            Some(server_cmds::ServerAction::Apple { action }) => match action {
                None => print_help_and_ok(&["server", "apple"]),
                Some(act) => server_cmds::cmd_server_apple(act),
            },
        },
        Command::Config { action } => match action {
            None => print_help_and_ok(&["config"]),
            Some(act) => {
                // Honor KORE_OUTPUT=json across every config subcommand without
                // duplicating env handling inside config_cmds.
                let act = if env_json_requested() {
                    match act {
                        config_cmds::ConfigAction::Path { .. } => {
                            config_cmds::ConfigAction::Path { json: true }
                        }
                        config_cmds::ConfigAction::Show { .. } => {
                            config_cmds::ConfigAction::Show { json: true }
                        }
                        config_cmds::ConfigAction::Check { path, .. } => {
                            config_cmds::ConfigAction::Check { path, json: true }
                        }
                        config_cmds::ConfigAction::Reload { .. } => {
                            config_cmds::ConfigAction::Reload { json: true }
                        }
                        config_cmds::ConfigAction::Get { key, .. } => {
                            config_cmds::ConfigAction::Get { key, json: true }
                        }
                        config_cmds::ConfigAction::Set { key, value, .. } => {
                            config_cmds::ConfigAction::Set { key, value, json: true }
                        }
                    }
                } else {
                    act
                };
                let needs_server = matches!(act, config_cmds::ConfigAction::Reload { .. });
                let v21_opt = if needs_server {
                    let (c, resolved) =
                        make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                    Some(mk_v21(c, resolved.explicit_server))
                } else {
                    None
                };
                config_cmds::dispatch_config(v21_opt.as_ref(), act).await
            }
        },
        Command::Keymap(args) => {
            let local_only = args.local
                || matches!(
                    args.action,
                    Some(config_cmds::KeymapAction::List { local: true, .. })
                        | Some(config_cmds::KeymapAction::Check { local: true, .. })
                        | Some(config_cmds::KeymapAction::Export { local: true, .. })
                );
            let v21_opt = if local_only {
                None
            } else {
                let (c, resolved) =
                    make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
                Some(mk_v21(c, resolved.explicit_server))
            };
            config_cmds::dispatch_keymap(v21_opt.as_ref(), args).await
        }
        Command::LoginServer(args) => server_cmds::cmd_login_server(args, req_timeout).await,
        Command::Completion { action } => match action {
            None => print_help_and_ok(&["completion"]),
            Some(act) => config_cmds::cmd_completion(Cli::command(), act),
        },
        Command::Terminfo { action } => match action {
            None => print_help_and_ok(&["terminfo"]),
            Some(act) => config_cmds::dispatch_terminfo(act),
        },
        Command::Pair { name, ttl, addrs, transport, json } => {
            let ttl_s = match ttl {
                Some(raw) => Some(exit::parse_duration(&raw)?.as_secs()),
                None => None,
            };
            let (c, _) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            net_cmds::cmd_pair(&c, name, ttl_s, addrs, transport, json_output(json)).await
        }
        Command::Hosts { json: bare_json, action } => {
            // Rex parity: `hosts` ignores `-S` / `KORE_SERVER` and manages local hosts only.
            match action.unwrap_or(HostsAction::List { json: bare_json }) {
                HostsAction::List { json } => {
                    let cfg = HostsConfig::load_default_strict()?;
                    hosts_cmds::cmd_hosts_list(&cfg, json_output(json)).await
                }
                HostsAction::Add { label, endpoints, icon, alias, token: host_tok, node_ip, default, json } => {
                    let mut cfg = HostsConfig::load_default_strict()?;
                    if label.trim().to_ascii_lowercase().starts_with("kore://pair?") {
                        net_cmds::cmd_hosts_add(
                            &mut cfg,
                            label,
                            endpoints.into_iter().next(),
                            alias,
                            host_tok,
                            tls_fp,
                            node_ip,
                            default,
                            req_timeout,
                            json,
                        )
                        .await
                    } else if endpoints.is_empty() {
                        Err(CliExitError::usage(
                            "requires a LABEL and at least one ENDPOINT (or a kore://pair?... URI)",
                        )
                        .into())
                    } else {
                        hosts_cmds::cmd_hosts_add(&mut cfg, label, endpoints, icon, host_tok, node_ip, default)
                    }
                }
                HostsAction::Edit { label, new_label, endpoints, icon, token: host_tok, node_ip } => {
                    let mut cfg = HostsConfig::load_default_strict()?;
                    hosts_cmds::cmd_hosts_edit(&mut cfg, label, new_label, endpoints, icon, host_tok, node_ip)
                }
                HostsAction::Remove { label } => {
                    let mut cfg = HostsConfig::load_default_strict()?;
                    hosts_cmds::cmd_hosts_remove(&mut cfg, &label)
                }
                HostsAction::Check { labels, json } => {
                    let cfg = HostsConfig::load_default_strict()?;
                    hosts_cmds::cmd_hosts_check(&cfg, &labels, req_timeout, json_output(json)).await
                }
                HostsAction::Default { alias } => {
                    let mut cfg = HostsConfig::load_default_strict()?;
                    hosts_cmds::cmd_hosts_default(&mut cfg, &alias)
                }
            }
        }
        Command::Whoami { json } => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, autostart)?;
            net_cmds::cmd_whoami(&c, &resolved, json_output(json)).await
        }
        Command::Skill { action } => match action {
            None => print_help_and_ok(&["skill"]),
            Some(SkillAction::Status { agents, home, project, json }) => {
                let effective_home = if project {
                    std::env::current_dir().ok()
                } else {
                    home
                };
                let agent_arg = if agents.is_empty() { None } else { Some(agents.join(",")) };
                skill::status_with_opts(agent_arg.as_deref(), effective_home.as_deref(), project, json_output(json))
            }
            Some(SkillAction::Setup { agents, home, project, dry_run, force, session_naming, json }) => {
                let effective_home = if project {
                    std::env::current_dir().ok()
                } else {
                    home
                };
                let agent_arg = if agents.is_empty() { None } else { Some(agents.join(",")) };
                skill::setup_with_opts(
                    agent_arg.as_deref(),
                    effective_home.as_deref(),
                    project,
                    dry_run,
                    force,
                    session_naming.unwrap_or(false),
                    json_output(json),
                )
            }
            Some(SkillAction::Remove { agents, home, project, dry_run, force, json }) => {
                let effective_home = if project {
                    std::env::current_dir().ok()
                } else {
                    home
                };
                let agent_arg = if agents.is_empty() { None } else { Some(agents.join(",")) };
                skill::remove_with_opts(agent_arg.as_deref(), effective_home.as_deref(), project, dry_run, force, json_output(json))
            }
            Some(SkillAction::Show) => {
                skill::show_with_opts(false);
                Ok(())
            }
            Some(SkillAction::HookEnv) => {
                hooks::session_start(None);
                Ok(())
            }
        },
        Command::Hooks { action } => match action.unwrap_or(HooksAction::Status {
            agent: None,
            home: None,
            json: false,
        }) {
            HooksAction::Status { agent, home, json } => {
                hooks::status(agent.as_deref(), home.as_deref(), json_output(json))
            }
            HooksAction::Install { agent, home, json } => {
                hooks::install(agent.as_deref(), home.as_deref(), json_output(json))
            }
            HooksAction::Uninstall { agent, home, json } => {
                hooks::uninstall(agent.as_deref(), home.as_deref(), json_output(json))
            }
            HooksAction::Run {
                event,
                agent,
                stdout,
            } => {
                hooks::hook_event(agent.as_deref(), &event, stdout);
                Ok(())
            }
        },
        Command::Version { json } => {
            let vt_ver = kore_daemon::vt_engine_version();
            use kore_proto::object_model::{KORE_API_MIN_REVISION, KORE_API_REVISION};
            if json_output(json) {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "kore_version": APP_VERSION,
                        "contract_version": APP_VERSION,
                        "contract_schema_version": CONTRACT_SCHEMA_VERSION,
                        "platform": platform_string(),
                        "commit": BUILD_COMMIT,
                        "built_at": BUILD_TIME,
                        "dirty": BUILD_DIRTY,
                        // Legacy alias retained for one release; rex_api_revision is canonical.
                        "api_revision": API_REVISION,
                        "rex_api_revision": API_REVISION,
                        "control_api_revision": KORE_API_REVISION,
                        "min_control_api_revision": KORE_API_MIN_REVISION,
                        "protocol": PROTOCOL_VERSION,
                        "vt_engine": vt_ver,
                    }))?
                );
            } else {
                println!("kore {APP_VERSION}");
                println!("commit: {BUILD_COMMIT}");
                println!("built: {BUILD_TIME}");
                // Legacy human line retained for 0.8.4-compatible parsers; JSON carries the
                // rex/control/contract revision split.
                println!("api: revision {API_REVISION} (supports 0 to {API_REVISION})");
            }
            Ok(())
        }
        Command::Guide { topic, json } => guide::run(topic, json_output(json)).await,
        Command::Schema { action } => {
            let action = match action {
                schema_cmd::SchemaAction::Check { json } => {
                    schema_cmd::SchemaAction::Check {
                        json: json_output(json),
                    }
                }
                other => other,
            };
            schema_cmd::run(action).await
        }
        Command::Help { json, topic } => {
            let want_json = json_output(json);
            if want_json && topic.is_empty() {
                print!("{}", render_help_json(None)?);
                return Ok(());
            }
            let mut root = Cli::command();
            root.build();
            let mut resolved: Vec<String> = Vec::new();
            let mut matched = true;
            {
                let mut cur: &clap::Command = &root;
                for seg in &topic {
                    if let Some(sub) = cur.find_subcommand(seg) {
                        resolved.push(sub.get_name().to_string());
                        cur = sub;
                    } else {
                        matched = false;
                        break;
                    }
                }
            }
            if !matched {
                return Err(CliExitError::usage(if topic.is_empty() {
                    "help topic is empty".to_string()
                } else {
                    format!("unknown help topic {}", exit::go_quote(&topic.join(" ")))
                })
                .into());
            }
            if want_json {
                let only = resolved.first().map(String::as_str);
                print!("{}", render_help_json(only)?);
                return Ok(());
            }
            print_help_path(&resolved);
            Ok(())
        }
        Command::Acp(args) => {
            let v21_opt = if args.no_daemon_terminal {
                None
            } else {
                make_client(srv, cli_tgt, tok, fp, gnode, req_timeout, false)
                    .ok()
                    .map(|(c, r)| std::sync::Arc::new(mk_v21(c, r.explicit_server)))
            };
            let code = acp_cmd::cmd_acp(args, v21_opt).await?;
            if code != 0 {
                return Err(CliExitError {
                    code,
                    message: String::new(),
                }
                .into());
            }
            Ok(())
        }
        Command::Internal { action } => match action {
            InternalAction::Skill { session_naming } => {
                skill::show_with_opts(session_naming.unwrap_or(false));
                Ok(())
            }
            InternalAction::SessionStart { agent } => {
                hooks::session_start(agent.as_deref());
                Ok(())
            }
            InternalAction::HookEvent {
                agent,
                event,
                stdout,
            } => {
                hooks::hook_event(agent.as_deref(), &event, stdout);
                Ok(())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_err_cobra(argv: &[&str]) -> String {
        let owned: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
        let err = Cli::try_parse_from(&owned).err().expect("expected parse error");
        format_clap_error_body(&err, &owned)
    }

    #[test]
    fn autostart_flag_matches_cobra_bool_semantics() {
        let c1 = Cli::try_parse_from(["kore", "--autostart", "ls"]).expect("bare --autostart");
        assert!(c1.autostart);
        assert!(matches!(c1.cmd, Command::Ls { .. }));

        let c2 = Cli::try_parse_from(["kore", "--autostart=false", "ls"]).expect("--autostart=false");
        assert!(!c2.autostart);
        assert!(matches!(c2.cmd, Command::Ls { .. }));

        assert!(Cli::try_parse_from(["kore", "--autostart", "false", "ls"]).is_err());
    }

    #[test]
    fn api_call_and_new_positional_label_parse_cleanly() {
        let c1 = Cli::try_parse_from(["kore", "api", "call", "does.not.exist", "{}"])
            .expect("api call");
        assert!(matches!(
            c1.cmd,
            Command::Api {
                action: ApiAction::Call { .. }
            }
        ));

        let c2 = Cli::try_parse_from(["kore", "new", "my-session"]).expect("new positional label");
        match c2.cmd {
            Command::New(args) => assert_eq!(args.label.as_deref(), Some("my-session")),
            _ => panic!("expected Command::New"),
        }
    }

    #[test]
    fn no_global_json_flag_and_cobra_error_wording_golden() {
        // Root must NOT accept global `--json` (matching Rex).
        assert!(Cli::try_parse_from(["kore", "--json", "ls"]).is_err());
        assert!(Cli::try_parse_from(["kore", "send", "-b", "blk", "hi", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "kill", "sess", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "capture", "-b", "blk", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "capture", "--ansi"]).is_err());
        assert!(Cli::try_parse_from(["kore", "forward", "open", "8080", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "forward", "share", "8080", "--json"]).is_err());

        // Subcommands that Rex gives `--json` still accept it.
        assert!(Cli::try_parse_from(["kore", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "whoami", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "version", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "wait", "blk", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "split", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "hosts", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "hosts", "check", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "skill", "setup", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "skill", "remove", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "session", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "window", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "block", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "client", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "actions", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "forward", "ls", "--json"]).is_ok());

        // Usage helper preserves full binary + subcommand name and uses `[flags]`.
        let (path, usage) = invoked_command_usage(&["kore".into(), "ls".into()]);
        assert_eq!(path, "kore ls");
        assert_eq!(usage, "kore ls [flags]");

        // P1-10: Cobra golden error wording
        assert_eq!(parse_err_cobra(&["kore", "--version"]), "unknown flag: --version");
        assert_eq!(parse_err_cobra(&["kore", "ls", "--no-such-flag"]), "unknown flag: --no-such-flag");
        assert_eq!(parse_err_cobra(&["kore", "capture", "--ansi"]), "unknown flag: --ansi");
        assert_eq!(parse_err_cobra(&["kore", "resize", "-Z", "x"]), "unknown shorthand flag: 'Z' in -Z");
        assert_eq!(parse_err_cobra(&["kore", "nosuchcmd"]), r#"unknown command "nosuchcmd" for "kore""#);
        assert_eq!(parse_err_cobra(&["kore", "ls", "extra"]), r#"unknown command "extra" for "kore ls""#);
        assert_eq!(parse_err_cobra(&["kore", "wait"]), "accepts 1 arg(s), received 0");
        assert_eq!(parse_err_cobra(&["kore", "run"]), "command is required after --");
        assert_eq!(
            parse_err_cobra(&["kore", "--color", "purple", "ls"]),
            r#"invalid argument "purple" for "--color" flag: invalid color mode "purple" (want auto, always, or never)"#
        );
    }

    #[test]
    fn help_layout_has_options_global_options_flags_and_kore_only_markers() {
        let root_help = cobra_err::render_help_for_path(Cli::command(), &[]);
        assert!(root_help.contains("Global options:"), "missing Global options:\n{root_help}");
        assert!(root_help.contains("[flags]"), "expected [flags] in usage:\n{root_help}");
        assert!(!root_help.contains("[OPTIONS]"), "found clap [OPTIONS] in help:\n{root_help}");

        for ko in ["daemon", "relay", "attach", "wake", "layout"] {
            let line = root_help
                .lines()
                .find(|l| l.trim_start().starts_with(ko))
                .unwrap_or_else(|| panic!("missing command {ko} in root help"));
            assert!(
                line.contains("[Kore-only]"),
                "command {ko} not marked [Kore-only]: {line}"
            );
        }

        let ls_help = cobra_err::render_help_for_path(Cli::command(), &["ls".into()]);
        assert!(ls_help.contains("Options:"), "ls help missing Options:\n{ls_help}");
        assert!(ls_help.contains("Global options:"), "ls help missing Global options:\n{ls_help}");
        assert!(ls_help.contains("kore ls [flags]"), "ls usage missing [flags]:\n{ls_help}");

        // Every visible subcommand's flags must have a help description.
        let mut root = Cli::command();
        root.build();
        for sub in root.get_subcommands() {
            if sub.is_hide_set() {
                continue;
            }
            for arg in sub.get_arguments() {
                if arg.is_hide_set() || arg.get_id() == "help" {
                    continue;
                }
                assert!(
                    arg.get_help().is_some(),
                    "command '{}' arg '{}' is missing a help description",
                    sub.get_name(),
                    arg.get_id()
                );
            }
        }
    }

    #[test]
    fn multicall_kore_open_rewrites_to_open_subcommand() {
        let rewritten = normalize_multicall_args(vec![
            "/usr/local/bin/kore-open".into(),
            "https://example.com".into(),
            "README.md".into(),
        ]);
        assert_eq!(rewritten, vec!["kore", "open", "https://example.com", "README.md"]);
        let parsed = Cli::try_parse_from(&rewritten).expect("kore-open parse");
        match parsed.cmd {
            Command::Open(args) => {
                assert_eq!(args.targets, vec!["https://example.com", "README.md"]);
                assert!(!args.is_panel_mode());
            }
            _ => panic!("expected Command::Open"),
        }
    }

    #[test]
    fn daemon_boolish_env_flags_accept_1_and_0() {
        let p = clap::builder::BoolishValueParser::new();
        use clap::builder::TypedValueParser as _;
        let cmd = Cli::command();
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("1")).unwrap(), true);
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("0")).unwrap(), false);
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("true")).unwrap(), true);
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("yes")).unwrap(), true);
        // M1: `kore daemon reap --home <node_id>` parses cleanly alongside `kore daemon --bind ...`.
        assert!(Cli::try_parse_from(["kore", "daemon", "reap", "--home", "node-123", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "daemon", "--bind", "127.0.0.1:8198"]).is_ok());
    }

    #[test]
    fn multi_transport_cli_flags_and_pair_commands_parse() {
        let c1 = Cli::try_parse_from(["kore", "pair", "--name", "Studio", "--ttl", "5m", "--json"])
            .expect("kore pair");
        assert!(matches!(c1.cmd, Command::Pair { json: true, .. }));

        let c2 = Cli::try_parse_from([
            "kore",
            "hosts",
            "add",
            "kore://pair?addrs=https://192.0.2.10:8198&code=AbCdEf123456",
            "--default",
            "--json",
        ])
        .expect("kore hosts add kore://pair");
        assert!(matches!(
            c2.cmd,
            Command::Hosts {
                action: Some(HostsAction::Add { default: true, json: true, .. }),
                ..
            }
        ));

        let c3 = Cli::try_parse_from([
            "kore",
            "-S",
            "mosh://alice@192.0.2.10:2222?udp_port=60000:60010",
            "attach",
            "work",
            "--transport",
            "mosh",
        ])
        .expect("kore attach --transport mosh");
        assert!(matches!(c3.cmd, Command::Attach { .. }));

        let c4 = Cli::try_parse_from([
            "kore",
            "daemon",
            "--bind",
            "0.0.0.0:8198",
            "--tls",
            "--tls-san",
            "studio.local",
        ])
        .expect("kore daemon --tls");
        assert!(matches!(c4.cmd, Command::Daemon { tls: true, .. }));
    }

    #[test]
    fn verify_exit_code_and_json_error_envelope() {
        assert_eq!(exit::EXIT_VERIFY, 5);
        assert_eq!(exit::classify_error_code("verify_failed"), exit::EXIT_VERIFY);
        assert_eq!(exit::error_code_for_exit(exit::EXIT_VERIFY), "verify_failed");
        let e = anyhow::Error::from(CliExitError::verify("browser panel not loaded"));
        assert_eq!(exit::classify_error(&e), exit::EXIT_VERIFY);

        // Broken pipe is a clean exit, not a runtime/unreachable failure.
        let epipe = anyhow::Error::from(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "broken pipe",
        ));
        assert!(exit::is_broken_pipe(&epipe));
        let other = anyhow::Error::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "refused",
        ));
        assert!(!exit::is_broken_pipe(&other));

        let env: serde_json::Value = serde_json::from_str(&format_json_error_envelope(
            exit::EXIT_VERIFY,
            "panel not verified",
            "kore block verify",
        ))
        .unwrap();
        assert_eq!(env["ok"], serde_json::json!(false));
        assert_eq!(env["command"], serde_json::json!("kore block verify"));
        assert_eq!(env["schema_version"], CONTRACT_SCHEMA_VERSION);
        assert_eq!(env["error"]["code"], serde_json::json!("verify_failed"));
        assert_eq!(env["error"]["exit_code"], serde_json::json!(5));
        assert_eq!(env["error"]["retryable"], serde_json::json!(false));
        assert_eq!(env["error"]["message"], serde_json::json!("panel not verified"));
    }

    #[test]
    fn kore_help_json_matches_registry_groups() {
        let doc: serde_json::Value =
            serde_json::from_str(&render_help_json(None).unwrap()).unwrap();
        assert_eq!(doc["schema_version"], CONTRACT_SCHEMA_VERSION);
        let groups = doc["groups"].as_array().unwrap();
        assert_eq!(groups.len(), group_order().len());
        let names: Vec<&str> = groups
            .iter()
            .flat_map(|g| g["commands"].as_array().unwrap())
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), cli_commands().len());
        for required in ["guide", "schema", "help"] {
            assert!(names.contains(&required), "missing {required}");
        }
    }

    #[test]
    fn wants_json_output_detects_flag_and_env() {
        assert!(wants_json_output(&["kore".into(), "ls".into(), "--json".into()]));
        assert!(wants_json_output(&["kore".into(), "ls".into(), "--json=true".into()]));
        assert!(!wants_json_output(&["kore".into(), "ls".into(), "--json=false".into()]));
        assert!(!wants_json_output(&["kore".into(), "ls".into()]));
    }

    #[test]
    fn compact_help_is_much_shorter_and_lists_commands() {
        let full = cobra_err::render_help_for_path(Cli::command(), &[]);
        let compact = render_compact_help(&[]);
        assert!(compact.contains("Commands:"));
        assert!(compact.contains("events"));
        assert!(compact.len() < full.len());
        assert!(!compact.contains("Global options:"));
    }

    #[test]
    fn set_config_accepts_config_json_and_legacy_json_payload() {
        // Official form: `--config-json <JSON>` payload, `--json` is display mode.
        let official = Cli::try_parse_from([
            "kore",
            "block",
            "set-config",
            "b1",
            "--config-json",
            r#"{"url":"http://127.0.0.1:5174/"}"#,
            "--json",
        ])
        .expect("official --config-json");
        match official.cmd {
            Command::Block {
                action: Some(v21_cmds::BlockAction::SetConfig {
                    config_json,
                    json,
                    ..
                }),
                ..
            } => {
                assert_eq!(config_json.as_deref(), Some(r#"{"url":"http://127.0.0.1:5174/"}"#));
                assert_eq!(json.as_deref(), Some("true"));
            }
            _ => panic!("expected set-config"),
        }

        // Legacy form still parses: `--json='{...}'` payload implies JSON display.
        let legacy = Cli::try_parse_from([
            "kore",
            "block",
            "set-config",
            "b1",
            r#"--json={"url":"http://127.0.0.1:5174/"}"#,
        ])
        .expect("legacy --json='{...}'");
        match legacy.cmd {
            Command::Block {
                action: Some(v21_cmds::BlockAction::SetConfig {
                    config_json,
                    json,
                    ..
                }),
                ..
            } => {
                assert!(config_json.is_none());
                assert_eq!(json.as_deref(), Some(r#"{"url":"http://127.0.0.1:5174/"}"#));
            }
            _ => panic!("expected set-config"),
        }

        // Display-only form plus a path/url payload.
        let display = Cli::try_parse_from([
            "kore",
            "panel",
            "set-config",
            "b1",
            "--url",
            "http://127.0.0.1:5174/",
            "--json",
        ])
        .expect("display-only --json");
        assert!(matches!(
            display.cmd,
            Command::Block {
                action: Some(v21_cmds::BlockAction::SetConfig { json: Some(ref j), .. }),
                ..
            } if j == "true"
        ));
    }

    #[test]
    fn skill_and_hooks_cli_subcommands_parse_cleanly() {
        assert!(Cli::try_parse_from(["kore", "skill", "install", "--agent", "all", "--home", "/tmp/h", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "skill", "status", "--agent", "claude", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "skill", "uninstall", "--agent", "agy"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "hooks", "install", "--agent", "codex", "--home", "/tmp/h", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "hooks", "status", "--agent", "all", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "hooks", "uninstall", "--agent", "claude"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "hooks", "run", "pre-tool-use", "--agent", "claude", "--stdout"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "__internal", "hook-event", "--agent", "agy", "--event", "stop", "--stdout"]).is_ok());
    }
}
