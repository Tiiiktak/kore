//! `kore` v2 — Single static Rust binary (Daemon + Relay + Full REX-Parity Multiplexer CLI).

mod client;
mod cobra_err;
mod commands;
mod exit;
mod forward_cmds;
mod hooks;
mod hosts;
mod hosts_cmds;
mod layout_cmds;
mod mosh;
mod net_cmds;
mod send_key;
mod skill;
mod ssh_tunnel;
mod tls_client;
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

    /// Act on client CLIENT, given as a label or ID
    #[arg(
        short = 'C',
        long = "client",
        env = "KORE_CLIENT",
        global = true,
        help_heading = "Global options"
    )]
    client: Option<String>,

    /// [Kore-only] Bearer authentication token (optional over local 0600 UDS)
    #[arg(
        short = 'T',
        long = "token",
        env = "KORE_TOKEN",
        global = true,
        help_heading = "Global options"
    )]
    token: Option<String>,

    /// Expected SHA-256 TLS certificate or SPKI fingerprint pin (sha256:... or spki-sha256:...)
    #[arg(long = "fp", alias = "tls-fingerprint", env = "KORE_TLS_FP", global = true)]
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
        #[arg(long, env = "KORE_RELAY_URL")]
        relay: Option<String>,
        /// Outbound relay authentication token
        #[arg(long, env = "KORE_RELAY_TOKEN")]
        relay_token: Option<String>,
        /// Static federation peer URL (repeatable)
        #[arg(long = "peer")]
        peers: Vec<String>,
        /// Federation cluster join URL
        #[arg(long = "join", env = "KORE_JOIN_URL")]
        join: Option<String>,
    },
    /// [Kore-only] Run the stateless zero-knowledge kore-relay edge server
    Relay {
        /// TCP address to listen on
        #[arg(long, default_value = "0.0.0.0:8199")]
        bind: SocketAddr,
    },
    /// Create a new persistent terminal block
    New {
        /// Optional label for the new block (max 128 characters)
        #[arg(value_name = "LABEL")]
        label: Option<String>,
        /// [Kore-only] Label alias for the new block
        #[arg(short, long)]
        name: Option<String>,
        /// Starting working directory for the terminal
        #[arg(short = 'd', long)]
        cwd: Option<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Extra environment variable(s) (`KEY=VAL`, repeatable)
        #[arg(short = 'e', long = "env", value_name = "KEY=VAL")]
        env: Vec<String>,
        /// [Kore-only] Mark the block as ephemeral for automatic cleanup
        #[arg(long)]
        ephemeral: bool,
        /// Output creation result as JSON
        #[arg(long)]
        json: bool,
        /// Command and arguments to run instead of the default shell
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// List terminal blocks on the target host
    #[command(alias = "list")]
    Ls {
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Output list as JSON
        #[arg(long)]
        json: bool,
    },
    /// Spawn a block running a command (--wait streams output and returns child exit code)
    Run {
        /// Starting working directory for the command
        #[arg(short = 'd', long)]
        cwd: Option<String>,
        /// [Kore-only] Optional name for the spawned block
        #[arg(short, long)]
        name: Option<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Extra environment variable(s) (`KEY=VAL`, repeatable)
        #[arg(short = 'e', long = "env", value_name = "KEY=VAL")]
        env: Vec<String>,
        /// Wait until the command exits and return its exit status
        #[arg(short, long)]
        wait: bool,
        /// [Kore-only] Keep the terminal block after `run --wait` finishes
        #[arg(long)]
        keep: bool,
        /// [Kore-only] Mark the block as ephemeral for automatic cleanup
        #[arg(long)]
        ephemeral: bool,
        /// Output result as JSON
        #[arg(long)]
        json: bool,
        /// Command and arguments to execute
        #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// [Kore-only] Attach interactively to a terminal block over unified WS v2 or mosh (Ctrl-] to detach)
    Attach {
        /// Target block ID or label
        target: String,
        /// [Kore-only] Relay host ID to attach through
        #[arg(long)]
        relay_host: Option<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// [Kore-only] Transport override (auto, https, http, ssh, mosh, unix)
        #[arg(long)]
        transport: Option<String>,
    },
    /// Send text input to a terminal block (reads stdin if text is omitted)
    Send {
        /// Target block ID or label
        target: String,
        /// Literal text to send (reads stdin if omitted)
        text: Option<String>,
        /// [Kore-only] Append a carriage return after the text
        #[arg(long, alias = "submit")]
        enter: bool,
        /// [Kore-only] Send raw bytes without text encoding
        #[arg(long)]
        raw: bool,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Send Rex key events (`ctrl+c`, `shift+left`, `[KeyQ]`, `enter`, etc.) to a terminal block
    #[command(name = "send-key")]
    SendKey {
        /// Target block ID or label (when passed, all positional arguments are keys)
        #[arg(short = 'b', long = "block", value_name = "BLOCK")]
        block: Option<String>,
        /// Key action to send (`press`, `release`, or `repeat`; default press + release)
        #[arg(long = "action", value_name = "ACTION")]
        action: Option<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Target (unless -b is given) followed by one or more key specifications
        #[arg(required = true, value_name = "KEY")]
        args: Vec<String>,
    },
    /// Capture terminal screen and full scrollback output
    Capture {
        /// Select target block ID or label (defaults to positional target or $KORE_BLOCK)
        #[arg(short = 'b', long = "block", value_name = "BLOCK")]
        block: Option<String>,
        /// Output format: `text`, `html`, or `vt`
        #[arg(long = "format", default_value = "text", value_name = "FORMAT")]
        format: String,
        /// Remove trailing blank lines and trailing whitespace
        #[arg(long)]
        trim: bool,
        /// Join soft-wrapped lines
        #[arg(long)]
        unwrap: bool,
        /// [Kore-only] Limit output to the trailing N lines (default: full scrollback)
        #[arg(short = 'n', long)]
        lines: Option<usize>,
        /// [Kore-only] Capture only the visible active viewport
        #[arg(long)]
        screen: bool,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Target block ID or label (optional when -b or $KORE_BLOCK is set)
        target: Option<String>,
    },
    /// [Kore-only] Wake a dormant block restored from VtStore checkpoint
    Wake {
        /// Target block ID or label
        target: String,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Terminate one or more sessions/blocks (resolves all before destroying any)
    Kill {
        /// Target session/block IDs or labels
        #[arg(required = true, value_name = "SESSION")]
        targets: Vec<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Split a layout pane
    Split(layout_cmds::SplitArgs),
    /// Focus a block or window by ID, label, or direction
    Focus(layout_cmds::FocusArgs),
    /// Toggle zoom on a block (defaults to focused block)
    Zoom(layout_cmds::ZoomArgs),
    /// Move a block next to another block in the split tree
    Move(layout_cmds::MoveArgs),
    /// Swap two blocks in-place inside the split tree
    Swap(layout_cmds::SwapArgs),
    /// Resize a split border
    Resize(layout_cmds::ResizeArgs),
    /// [Kore-only] Print the authoritative split layout tree (--json for raw JSON)
    Layout {
        /// Output layout tree as JSON
        #[arg(long)]
        json: bool,
    },
    /// Copy files between local machine and a remote host (`:path` or `LABEL:path`)
    Cp {
        /// Copy directories and everything in them
        #[arg(short = 'r', long = "recursive")]
        recursive: bool,
        /// Show transfer progress on stderr
        #[arg(long)]
        progress: bool,
        /// Keep the temporary fs block in SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// One or more SOURCE paths followed by DEST
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<String>,
    },
    /// Forward ports and sockets between this machine and the server
    #[command(alias = "fwd")]
    Forward {
        #[command(subcommand)]
        action: Option<ForwardAction>,
    },
    /// Open one or more URLs or local files on the connected client app
    Open {
        /// URLs or local file paths to open
        #[arg(required = true, value_name = "URL|FILE")]
        targets: Vec<String>,
    },
    /// Stream live server events until interrupted
    Events {
        /// Output one JSON event object per line
        #[arg(long)]
        json: bool,
    },
    /// Wait for a block, window, or session to exit and return its exit code
    Wait {
        /// Target block, window, or session ID or label
        target: String,
        /// Maximum duration to wait (e.g. 30s, 5m)
        #[arg(long = "for", alias = "wait-timeout", value_name = "DURATION")]
        wait_for: Option<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Output final status as one-line JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect and call the Kore server API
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
    /// Help about any command
    Help {
        /// Optional command path (unknown topics print root help and exit 0)
        topic: Vec<String>,
    },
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
        /// Scope the call to session SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// API method name (e.g. `server.version`)
        method: String,
        /// Optional JSON object argument, `@FILE`, or `-` for stdin
        args: Option<String>,
    },
    /// List available server API methods
    #[command(alias = "ls")]
    List {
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
enum ForwardAction {
    /// List active port and socket forwards
    #[command(alias = "list")]
    Ls {
        /// Use session SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// List forwards in every session
        #[arg(short = 'A', long = "all")]
        all: bool,
        /// Output forwards as JSON
        #[arg(long)]
        json: bool,
        /// Print IDs only, one per line
        #[arg(short = 'q', long = "quiet")]
        quiet: bool,
        /// Show short IDs (--short=false shows full IDs) (default true)
        #[arg(
            long,
            default_value_t = true,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        short: bool,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Forward TCP ports or Unix sockets (`-L` / `-R`) in the foreground
    New {
        /// Local forward spec `[bind_address:]port:host:hostport` or socket (repeatable)
        #[arg(short = 'L', long = "local", value_name = "SPEC")]
        local: Vec<String>,
        /// Remote forward spec `[bind_address:]port:host:hostport` or socket (repeatable)
        #[arg(short = 'R', long = "remote", value_name = "SPEC")]
        remote: Vec<String>,
        /// Keep tunnel blocks in session SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Forward a server port or URL locally and open it in a browser
    Open {
        /// Listen address on this machine (default 127.0.0.1)
        #[arg(short = 'b', long = "bind", default_value = "127.0.0.1", value_name = "ADDRESS")]
        bind: String,
        /// Listen port on this machine (default: free port)
        #[arg(short = 'p', long = "port", value_name = "PORT")]
        port: Option<u16>,
        /// Keep the forward block in SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// Print the rewritten URL without opening a browser
        #[arg(long = "url-only")]
        url_only: bool,
        /// Target URL, `[host:]port`, or terminal block
        target: String,
    },
    /// Share a local port or URL onto the server
    Share {
        /// Listen address on the server (default 127.0.0.1)
        #[arg(short = 'b', long = "bind", default_value = "127.0.0.1", value_name = "ADDRESS")]
        bind: String,
        /// Listen port on the server (default: free port)
        #[arg(short = 'p', long = "port", value_name = "PORT")]
        port: Option<u16>,
        /// Keep the forward block in SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// Target URL or `[host:]port`
        target: String,
    },
    /// Forward the local SSH agent into terminals of a session
    #[command(name = "ssh-agent")]
    SshAgent {
        /// Path to an SSH agent socket (default: $SSH_AUTH_SOCK)
        #[arg(long = "agent", value_name = "PATH")]
        agent: Option<String>,
        /// Forward the agent into terminals of SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
    },
    /// Close one or more forwards
    Close {
        /// Use session SESSION
        #[arg(short = 's', long = "session", value_name = "SESSION")]
        session: Option<String>,
        /// Close every orphaned forward in the session
        #[arg(long)]
        orphaned: bool,
        /// Close every forward in the session
        #[arg(long)]
        all: bool,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Forward IDs to close
        #[arg(value_name = "FORWARD")]
        forwards: Vec<String>,
    },
    /// [Kore-only] Create a daemon-side TCP tunnel (`127.0.0.1:<listen_port>` -> `<target_host:port>`)
    Add {
        /// Local port to bind on the daemon
        listen_port: u16,
        /// Target `<host:port>` to forward traffic to
        target: String,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
        /// Output tunnel JSON
        #[arg(long)]
        json: bool,
    },
    /// [Kore-only] Remove an active daemon-side TCP tunnel by ID
    Rm {
        /// Tunnel ID to remove
        id: String,
        /// [Kore-only] Target federated cluster node IP
        #[arg(long)]
        node: Option<String>,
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
        /// [Kore-only] Target agent: claude, codex, agy, generic, or all
        #[arg(long)]
        agent: Option<String>,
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
        /// Use only AGENT (`claude`, `codex`, `opencode`, `pi`; `[Kore-only]` `agy`, `generic`, `all`)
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
        /// Use only AGENT (`claude`, `codex`, `opencode`, `pi`; `[Kore-only]` `agy`, `generic`, `all`)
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

#[tokio::main]
async fn main() {
    let raw_args = normalize_multicall_args(std::env::args().collect());
    pre_init_stderr_color_from_args(&raw_args);
    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            match e.kind() {
                ErrorKind::DisplayHelp
                | ErrorKind::DisplayVersion
                | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                    let (_, _, sub_path) = cobra_err::resolve_invoked_command(Cli::command(), &raw_args);
                    print!("{}", cobra_err::render_help_for_path(Cli::command(), &sub_path));
                    std::process::exit(0);
                }
                _ => {
                    let (cmd_path, usage_line) = invoked_command_usage(&raw_args);
                    let err_body = format_clap_error_body(&e, &raw_args);
                    eprintln!(
                        "{} {err_body}\n\nUsage:\n  {usage_line}\n\nRun \"{cmd_path} --help\" for more information.",
                        format_error_prefix()
                    );
                    std::process::exit(exit::EXIT_USAGE);
                }
            }
        }
    };
    if let Err(err) = run_main(cli).await {
        let code = exit::classify_error(&err);
        if code == exit::EXIT_USAGE {
            let (cmd_path, usage_line) = invoked_command_usage(&raw_args);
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
        client: client_target,
        token,
        tls_fp,
        autostart,
        timeout,
        color,
        verbose,
        cmd,
    } = cli;
    let is_server = matches!(cmd, Command::Daemon { sub: None, .. } | Command::Relay { .. });
    init_tracing(is_server, verbose, color);
    let req_timeout = exit::parse_duration_for_flag("--timeout", &timeout)?;

    let srv = server.as_deref();
    let cli_tgt = client_target.as_deref();
    let tok = token.as_deref();
    let fp = tls_fp.as_deref();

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
        Command::Relay { bind } => {
            let relay_tok = match tok.map(str::trim).filter(|s| !s.is_empty()) {
                Some(t) => t.to_string(),
                None => {
                    let rdir = default_runtime_dir();
                    let t = load_or_create_token(None, &rdir)?;
                    eprintln!("relay token saved at {}/token", rdir.display());
                    t
                }
            };
            eprintln!("kore-relay v{APP_VERSION} listening on http://{bind}");
            serve_relay(bind, relay_tok).await
        }
        Command::New { label, name, cwd, node, env, ephemeral, json, command } => {
            let effective_name = name.or(label);
            if let Some(ref lbl) = effective_name {
                if lbl.trim().chars().count() > 128 {
                    return Err(CliExitError::usage("label must be at most 128 characters").into());
                }
                if lbl.chars().any(char::is_control) {
                    return Err(CliExitError::usage("label must not contain control characters").into());
                }
            }
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_new(&c, effective_name, cwd, node.as_deref(), &env, ephemeral, command, json).await
        }
        Command::Ls { node, json } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_ls(&c, node.as_deref(), json).await
        }
        Command::Run { cwd, name, node, env, wait, keep, ephemeral, json, command } => {
            if let Some(ref lbl) = name {
                if lbl.trim().chars().count() > 128 {
                    return Err(CliExitError::usage("label must be at most 128 characters").into());
                }
            }
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            let outcome = commands::cmd_run(&c, name, cwd, node.as_deref(), &env, wait, keep, ephemeral, command, json).await?;
            if outcome.exit_code != 0 {
                eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                std::process::exit(outcome.exit_code);
            }
            Ok(())
        }
        Command::Attach { target, relay_host, node, transport } => {
            let want_mosh = transport
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("mosh"));
            let cfg = HostsConfig::load_default();
            let resolved = resolve_target(srv, tok, node.as_deref(), &cfg)?;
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
                        kore_proto::endpoint::KoreEndpointSpec::Unix { .. } => {
                            return Err(CliExitError::usage(
                                "--transport mosh requires a remote host endpoint (mosh://, ssh://, or https://), not unix://",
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
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            ws::attach(&c, &target, node.as_deref(), relay_host.as_deref()).await
        }
        Command::Send { target, text, enter, raw, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_send(&c, &target, text, enter, raw, node.as_deref(), false).await
        }
        Command::SendKey { block, action, node, args } => {
            let parsed_action = match action.as_deref() {
                Some(raw) => Some(send_key::KeyAction::parse(raw)?),
                None => None,
            };
            let (target, keys): (String, Vec<String>) = if let Some(b) = block {
                (b, args)
            } else if args.len() >= 2 {
                (args[0].clone(), args[1..].to_vec())
            } else if let Some(env_blk) = crate::hosts::effective_kore_block(srv.is_some()) {
                (env_blk, args)
            } else {
                return Err(CliExitError::usage(
                    "requires at least 1 key and a target (pass -b BLOCK or set $KORE_BLOCK)",
                )
                .into());
            };
            // Validate keys BEFORE connecting to the server (Rex parity: exit 2).
            let _ = send_key::encode_keys(&keys, parsed_action)?;
            exit::validate_target(&target)?;
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_send_key(&c, &target, &keys, parsed_action, node.as_deref(), false).await
        }
        Command::Capture { block, format, trim, unwrap, lines, screen, node, target } => {
            // Validate --format BEFORE connecting to the server (Rex parity: exit 2).
            let norm_fmt = commands::validate_capture_format(&format)?;
            let effective_target = block
                .or(target)
                .or_else(|| crate::hosts::effective_kore_block(srv.is_some()))
                .ok_or_else(|| {
                    CliExitError::usage(
                        "block target is required (pass -b BLOCK or set $KORE_BLOCK)",
                    )
                })?;
            exit::validate_target(&effective_target)?;
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_capture(&c, &effective_target, norm_fmt, trim, unwrap, lines, screen, node.as_deref(), false).await
        }
        Command::Wake { target, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_wake(&c, &target, node.as_deref(), false).await
        }
        Command::Kill { targets, node } => {
            for t in &targets {
                exit::validate_target(t)?;
            }
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_kill(&c, &targets, node.as_deref()).await
        }
        Command::Split(args) => {
            let json_out = args.json;
            let (c, _) = make_client(srv, cli_tgt, tok, fp, args.node.as_deref(), req_timeout, autostart)?;
            layout_cmds::cmd_split(&c, args, json_out).await
        }
        Command::Focus(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_focus(&c, args, false).await
        }
        Command::Zoom(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_zoom(&c, args, false).await
        }
        Command::Move(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_move(&c, args, false).await
        }
        Command::Swap(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_swap(&c, args, false).await
        }
        Command::Resize(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_resize(&c, args, false).await
        }
        Command::Layout { json } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_layout(&c, json).await
        }
        Command::Cp { recursive, progress, session, node, paths } => {
            let cfg = HostsConfig::load_default();
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            net_cmds::cmd_cp(
                &c,
                &paths,
                recursive,
                progress,
                session.as_deref(),
                node.as_deref(),
                &cfg,
                tok,
                req_timeout,
                autostart,
            )
            .await
        }
        Command::Forward { action } => match action {
            None => print_help_and_ok(&["forward"]),
            Some(ForwardAction::Ls { session, all, json, quiet, short, node }) => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                forward_cmds::cmd_forward_ls(&c, session.as_deref(), all, quiet, short, node.as_deref(), json).await
            }
            Some(ForwardAction::New { local, remote, session, node }) => {
                // Validate specs BEFORE connecting so malformed specs exit 2 immediately.
                if local.is_empty() && remote.is_empty() {
                    return Err(CliExitError::usage("give at least one -L or -R forward spec").into());
                }
                for raw in local.iter().chain(remote.iter()) {
                    let _ = forward_cmds::parse_forward_spec(raw)?;
                }
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                forward_cmds::cmd_forward_new(&c, &local, &remote, session.as_deref(), node.as_deref()).await
            }
            Some(ForwardAction::Open { bind, port, session, url_only, target }) => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
                forward_cmds::cmd_forward_open(&c, &target, &bind, port, session.as_deref(), url_only).await
            }
            Some(ForwardAction::Share { bind, port, session, target }) => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
                forward_cmds::cmd_forward_share(&c, &target, &bind, port, session.as_deref()).await
            }
            Some(ForwardAction::SshAgent { agent, session }) => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
                forward_cmds::cmd_forward_ssh_agent(&c, agent.as_deref(), session.as_deref()).await
            }
            Some(ForwardAction::Close { session, orphaned, all, node, forwards }) => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                forward_cmds::cmd_forward_close(&c, &forwards, session.as_deref(), orphaned, all, node.as_deref()).await
            }
            Some(ForwardAction::Add { listen_port, target, node, json }) => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                forward_cmds::cmd_forward_add(&c, listen_port, &target, node.as_deref(), json).await
            }
            Some(ForwardAction::Rm { id, node }) => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                forward_cmds::cmd_forward_rm(&c, &id, node.as_deref(), false).await
            }
        },
        Command::Open { targets } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            net_cmds::cmd_open(&c, &targets, verbose).await
        }
        Command::Events { json } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            ws::stream_events(&c, json).await
        }
        Command::Wait { target, wait_for, node, json } => {
            let wait_dur = match wait_for {
                Some(raw) => Some(exit::parse_duration_for_flag("--for", &raw)?),
                None => None,
            };
            exit::validate_target(&target)?;
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            let outcome = ws::wait_block(&c, &target, node.as_deref(), wait_dur, false)
                .await
                .map_err(|e| exit::rewrite_target_error(e, &target, "block, window, or session", true))?;
            if json {
                if outcome.exit_code == 0 {
                    println!(
                        "{}",
                        serde_json::to_string(&serde_json::json!({
                            "exit_code": 0,
                        }))?
                    );
                } else {
                    println!(
                        "{}",
                        serde_json::to_string(&serde_json::json!({
                            "exit_code": outcome.json_exit_code(),
                            "error": outcome.error_message(),
                        }))?
                    );
                }
            }
            if outcome.exit_code != 0 {
                eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                std::process::exit(outcome.exit_code);
            }
            Ok(())
        }
        Command::Api { action } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            match action {
                ApiAction::Call { session, method, args } => {
                    net_cmds::cmd_api_call(&c, &method, args.as_deref(), session.as_deref()).await
                }
                ApiAction::List { quiet, json } => net_cmds::cmd_api_list(&c, quiet, json).await,
                ApiAction::Describe { method, json } => {
                    net_cmds::cmd_api_describe(&c, &method, json).await
                }
                ApiAction::Raw { method, path, data } => {
                    net_cmds::cmd_api(&c, &method, &path, data.as_deref()).await
                }
            }
        }
        Command::Pair { name, ttl, addrs, transport, json } => {
            let ttl_s = match ttl {
                Some(raw) => Some(exit::parse_duration(&raw)?.as_secs()),
                None => None,
            };
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            net_cmds::cmd_pair(&c, name, ttl_s, addrs, transport, json).await
        }
        Command::Hosts { json: bare_json, action } => {
            // Rex parity: `hosts` ignores `-S` / `KORE_SERVER` and manages local hosts only.
            match action.unwrap_or(HostsAction::List { json: bare_json }) {
                HostsAction::List { json } => {
                    let cfg = HostsConfig::load_default();
                    hosts_cmds::cmd_hosts_list(&cfg, json)
                }
                HostsAction::Add { label, endpoints, icon, alias, token: host_tok, node_ip, default, json } => {
                    let mut cfg = HostsConfig::load_default();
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
                    let mut cfg = HostsConfig::load_default();
                    hosts_cmds::cmd_hosts_edit(&mut cfg, label, new_label, endpoints, icon, host_tok, node_ip)
                }
                HostsAction::Remove { label } => {
                    let mut cfg = HostsConfig::load_default();
                    hosts_cmds::cmd_hosts_remove(&mut cfg, &label)
                }
                HostsAction::Check { labels, json } => {
                    let cfg = HostsConfig::load_default();
                    hosts_cmds::cmd_hosts_check(&cfg, &labels, req_timeout, json).await
                }
                HostsAction::Default { alias } => {
                    let mut cfg = HostsConfig::load_default();
                    hosts_cmds::cmd_hosts_default(&mut cfg, &alias)
                }
            }
        }
        Command::Whoami { json } => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            net_cmds::cmd_whoami(&c, &resolved, json).await
        }
        Command::Skill { action } => match action {
            None => print_help_and_ok(&["skill"]),
            Some(SkillAction::Status { agent, home, project, json }) => {
                let effective_home = if project {
                    std::env::current_dir().ok()
                } else {
                    home
                };
                skill::status_with_opts(agent.as_deref(), effective_home.as_deref(), project, json)
            }
            Some(SkillAction::Setup { agents, home, project, dry_run, force, session_naming: _, json }) => {
                let effective_home = if project {
                    std::env::current_dir().ok()
                } else {
                    home
                };
                let agent_arg = if agents.is_empty() { None } else { Some(agents.join(",")) };
                skill::setup_with_opts(agent_arg.as_deref(), effective_home.as_deref(), project, dry_run, force, json)
            }
            Some(SkillAction::Remove { agents, home, project, dry_run, json }) => {
                let effective_home = if project {
                    std::env::current_dir().ok()
                } else {
                    home
                };
                let agent_arg = if agents.is_empty() { None } else { Some(agents.join(",")) };
                skill::remove_with_opts(agent_arg.as_deref(), effective_home.as_deref(), project, dry_run, false, json)
            }
            Some(SkillAction::Show) => {
                skill::show();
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
                hooks::status(agent.as_deref(), home.as_deref(), json)
            }
            HooksAction::Install { agent, home, json } => {
                hooks::install(agent.as_deref(), home.as_deref(), json)
            }
            HooksAction::Uninstall { agent, home, json } => {
                hooks::uninstall(agent.as_deref(), home.as_deref(), json)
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
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "kore_version": APP_VERSION,
                        "platform": platform_string(),
                        "commit": BUILD_COMMIT,
                        "built_at": BUILD_TIME,
                        "dirty": BUILD_DIRTY,
                        "api_revision": API_REVISION,
                        "protocol": PROTOCOL_VERSION,
                        "vt_engine": vt_ver,
                    }))?
                );
            } else {
                println!("kore {APP_VERSION}");
                println!("commit: {BUILD_COMMIT}");
                println!("built: {BUILD_TIME}");
                println!("api: revision {API_REVISION} (supports 0 to {API_REVISION})");
            }
            Ok(())
        }
        Command::Help { topic } => {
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
            if matched && !resolved.is_empty() {
                print!("{}", cobra_err::render_help_for_path(Cli::command(), &resolved));
            } else {
                print!("{}", cobra_err::render_help_for_path(Cli::command(), &[]));
            }
            Ok(())
        }
        Command::Internal { action } => match action {
            InternalAction::Skill { session_naming: _ } => {
                skill::show();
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
            Command::New { label, .. } => assert_eq!(label.as_deref(), Some("my-session")),
            _ => panic!("expected Command::New"),
        }
    }

    #[test]
    fn no_global_json_flag_and_cobra_error_wording_golden() {
        // Root must NOT accept global `--json` (matching Rex).
        assert!(Cli::try_parse_from(["kore", "--json", "ls"]).is_err());
        assert!(Cli::try_parse_from(["kore", "send", "blk", "hi", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "kill", "blk", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "capture", "blk", "--json"]).is_err());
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
        assert!(Cli::try_parse_from(["kore", "forward", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "skill", "setup", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "skill", "remove", "--json"]).is_ok());

        // Usage helper preserves full binary + subcommand name and uses `[flags]`.
        let (path, usage) = invoked_command_usage(&["kore".into(), "ls".into()]);
        assert_eq!(path, "kore ls");
        assert_eq!(usage, "kore ls [flags]");

        // P1-10: Cobra golden error wording
        assert_eq!(parse_err_cobra(&["kore", "--version"]), "unknown flag: --version");
        assert_eq!(parse_err_cobra(&["kore", "ls", "--no-such-flag"]), "unknown flag: --no-such-flag");
        assert_eq!(parse_err_cobra(&["kore", "capture", "--ansi"]), "unknown flag: --ansi");
        assert_eq!(parse_err_cobra(&["kore", "resize", "-s", "x"]), "unknown shorthand flag: 's' in -s");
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
            Command::Open { targets } => {
                assert_eq!(targets, vec!["https://example.com", "README.md"]);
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
