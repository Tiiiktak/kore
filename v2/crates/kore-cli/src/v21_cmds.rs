//! Kore v2.1 Agent-Facing CLI commands (`session`, `window`, `block`, `client`,
//! `actions`, `do`, and top-level `new`, `ls`, `run`, `split`, `focus`, `zoom`,
//! `move`, `swap`, `resize`, `kill`, `send`, `send-key`, `capture`, `wait`, `events`).

use std::io::{self, IsTerminal, Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::{ArgAction, Args, Subcommand, ValueEnum};
use kore_proto::object_model::{
    is_terminal_block, short_id, AnyId, BlockCloseRequest, BlockCreatorListResponse,
    BlockEventRequest, BlockId, BlockListing, BlockMethodRequest, BlockRequest, BlockSpec,
    BoundsInput, CliCommand, ClientInspectRequest, ClientInspectResponse, ClientKind,
    ClientListRequest, ClientPerformRequest, ClientPerformResponse, CloseWindowRequest,
    DescribeBlockResponse, Empty, Event, EventScope, FloatBlockRequest, FocusDirection,
    FocusDirectionRequest, FocusWindowRequest, InitialWindowSpec, InputEvent, LayerKind,
    LayerResponse, LayoutSpec, ListBlocksResponse, ListClientsResponse, MoveBlockRequest,
    MoveBlockResponse, MoveWindowRequest, NewBlockRequest, NewBlockResponse, NewLayerRequest,
    NewLayerResponse, NewSplitRequest, NewSplitResponse, NewWindowRequest, NewWindowResponse,
    Placement, ResizePaneRequest, RevisionResponse, ServerStatus, SessionAttachResponse,
    SessionCreateRequest, SessionCreateResponse, SessionDestroyRequest, SessionEvent, SessionId,
    SessionListResponse, SessionMoveRequest, SessionRequest, SessionSetLabelRequest, SessionView,
    SetBlockConfigRequest, SetBlockLabelRequest, SetWindowLabelRequest, Side, SplitDirection,
    SwapBlocksRequest, TransferWindowRequest, ViewLayoutNode, WindowId, WrapRequest,
    ZoomBlockRequest, BROWSER_FLAVOR, FILE_FLAVOR, TERMINAL_SHELL_FLAVOR,
};
use serde_json::{json, Map, Value};

use crate::exit::CliExitError;
use crate::v21_rpc::{
    format_age_rfc3339, format_id, format_table, is_not_supported_error, print_json_pretty,
    print_json_tty_aware, read_json_arg, validate_cli_label, validate_cli_target, V21Client,
};
use crate::ws::WaitResult;

// ---------------------------------------------------------------------------
// Shared CLI Argument Types
// ---------------------------------------------------------------------------

/// Effective focus behavior for panel/pane creation commands:
/// - Explicit `--focus=true` or `--focus=false` always wins;
/// - Otherwise, when invoked inside an Agent pane (`$KORE_BLOCK` is set),
///   default to `false` (non-focus-stealing, Universal Invariant I4);
/// - For standalone human CLI usage outside a pane, default to `true`.
fn effective_focus(explicit: Option<bool>) -> bool {
    explicit.unwrap_or_else(|| {
        std::env::var("KORE_BLOCK")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .is_none()
    })
}

fn is_remote_client(v21: &V21Client) -> bool {
    let raw = v21.raw_client();
    raw.default_node.is_some()
        || (!raw.base_url.starts_with("unix://")
            && !raw.base_url.starts_with("http://127.0.0.1:")
            && !raw.base_url.starts_with("http://localhost:"))
}

#[derive(Args, Debug, Clone)]
pub struct SessionNewArgs {
    /// Optional session label (max 128 characters)
    #[arg(value_name = "LABEL")]
    pub label: Option<String>,
    /// Legacy alias for session label
    #[arg(short = 'n', long = "name", hide = true)]
    pub name: Option<String>,
    /// Start the initial terminal in directory DIR
    #[arg(short = 'c', short_alias = 'd', long = "cwd")]
    pub cwd: Option<String>,
    /// Keep the terminal open after its command exits
    #[arg(long = "keep-open")]
    pub keep_open: bool,
    /// Run COMMAND through SHELL's login environment ("none" runs directly)
    #[arg(long = "shell")]
    pub shell: Option<String>,
    /// Also read the shell's interactive startup files
    #[arg(long = "interactive")]
    pub interactive: bool,
    /// Set NAME=VALUE or copy NAME from the caller's environment (repeatable)
    #[arg(short = 'e', long = "env", value_name = "NAME[=VALUE]")]
    pub env: Vec<String>,
    /// Label the first window
    #[arg(long = "window", value_name = "LABEL")]
    pub window: Option<String>,
    /// Initial panel flavor (`terminal`, `file`, `browser`, or custom `kore.panel.*`)
    #[arg(long = "flavor")]
    pub flavor: Option<String>,
    /// Directory/file path for `file` panel (`panel_config.path`)
    #[arg(long = "path")]
    pub path: Option<String>,
    /// URL for `browser` panel (`panel_config.url`)
    #[arg(long = "url")]
    pub url: Option<String>,
    /// Raw JSON object for `panel_config`
    #[arg(long = "panel-config")]
    pub panel_config: Option<String>,
    /// [Kore-only] Ephemeral flag (kept for compat)
    #[arg(long, hide = true)]
    pub ephemeral: bool,
    /// Output the created session as JSON
    #[arg(long)]
    pub json: bool,
    /// Optional command and arguments to run instead of the default shell
    #[arg(last = true)]
    pub command: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub struct SessionLsArgs {
    /// Output sessions as JSON
    #[arg(long)]
    pub json: bool,
    /// Print full session IDs only, one per line
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,
    /// Show short IDs (--short=false shows full IDs)
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set
    )]
    pub short: bool,
}

#[derive(Subcommand, Debug)]
pub enum SessionAction {
    /// Create a new session with one initial terminal window
    New(SessionNewArgs),
    /// List sessions on the server
    #[command(visible_alias = "list")]
    Ls(SessionLsArgs),
    /// Show a session, its attached clients, and its windows
    Inspect {
        /// Target session (defaults to caller/sole session)
        session: Option<String>,
        /// Output session information as JSON
        #[arg(long)]
        json: bool,
    },
    /// Rename a session (`[SESSION] LABEL`; empty LABEL restores default)
    Rename {
        /// `[SESSION] LABEL` (1 arg renames default session; 2 args rename SESSION)
        #[arg(required = true, num_args = 1..=2)]
        args: Vec<String>,
    },
    /// Move a session in server order
    Move {
        /// Target session (defaults to caller/sole session)
        session: Option<String>,
        /// Move immediately before session S
        #[arg(long)]
        before: Option<String>,
        /// Move immediately after session S
        #[arg(long)]
        after: Option<String>,
        /// Move to one-based position N
        #[arg(long)]
        index: Option<i64>,
    },
    /// Focus a session (activates its active/first window)
    Focus {
        /// Target session (defaults to caller/sole session)
        session: Option<String>,
    },
    /// Destroy one or more sessions (atomic resolution)
    #[command(alias = "close")]
    Kill {
        /// Sessions to destroy
        #[arg(required = true)]
        sessions: Vec<String>,
        /// Print the resolved targets and risk level without destroying anything
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum WindowAction {
    /// Create a new window in a session
    New {
        /// Optional window label
        #[arg(value_name = "LABEL")]
        label: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Start terminal in directory DIR
        #[arg(short = 'c', short_alias = 'd', long = "cwd")]
        cwd: Option<String>,
        /// Keep terminal open after command exits
        #[arg(long = "keep-open")]
        keep_open: bool,
        /// Run COMMAND through SHELL's login environment ("none" runs directly)
        #[arg(long = "shell")]
        shell: Option<String>,
        /// Also read shell's interactive startup files
        #[arg(long = "interactive")]
        interactive: bool,
        /// Set NAME=VALUE or copy NAME from caller shell
        #[arg(short = 'e', long = "env", value_name = "NAME[=VALUE]")]
        env: Vec<String>,
        /// Make the new window active (defaults to false inside Agent panes, true otherwise)
        #[arg(
            long,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        focus: Option<bool>,
        /// Panel flavor (`terminal`, `file`, `browser`, or custom `kore.panel.*`)
        #[arg(long = "flavor")]
        flavor: Option<String>,
        /// Directory/file path for `file` panel (`panel_config.path`)
        #[arg(long = "path")]
        path: Option<String>,
        /// URL for `browser` panel (`panel_config.url`)
        #[arg(long = "url")]
        url: Option<String>,
        /// Raw JSON object for `panel_config`
        #[arg(long = "panel-config")]
        panel_config: Option<String>,
        /// Output created window as JSON
        #[arg(long)]
        json: bool,
        /// Optional command to run in the window's terminal
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// List windows in a session (or across all sessions with -A)
    #[command(visible_alias = "list")]
    Ls {
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// List windows in every session
        #[arg(short = 'A', long = "all")]
        all: bool,
        /// Output windows as JSON
        #[arg(long)]
        json: bool,
        /// Print full window IDs only, one per line
        #[arg(short = 'q', long = "quiet")]
        quiet: bool,
        /// Show short IDs (--short=false shows full IDs)
        #[arg(
            long,
            default_value_t = true,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        short: bool,
    },
    /// Show details of a window and its blocks
    Inspect {
        /// Target window (defaults to caller/active window)
        window: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Output window information as JSON
        #[arg(long)]
        json: bool,
    },
    /// Focus a window by target, or step with `next` / `prev`
    Focus {
        /// Window target, `next`, or `prev`
        target: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Wrap `next` and `prev` at the ends
        #[arg(long)]
        wrap: bool,
    },
    /// Move a window within its session or transfer it to another session (`--to`)
    Move {
        /// Target window (defaults to caller/active window)
        window: Option<String>,
        /// Move immediately before window W
        #[arg(long)]
        before: Option<String>,
        /// Move immediately after window W
        #[arg(long)]
        after: Option<String>,
        /// Move to one-based position N
        #[arg(long)]
        index: Option<i64>,
        /// Transfer window to SESSION, keeping its blocks running
        #[arg(long = "to")]
        to_session: Option<String>,
        /// With --to, make the window active in its destination session
        #[arg(long)]
        focus: bool,
        /// Use source session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
    },
    /// Rename a window (`[WINDOW] LABEL`)
    Rename {
        /// `[WINDOW] LABEL` (1 arg renames default window; 2 args rename WINDOW)
        #[arg(required = true, num_args = 1..=2)]
        args: Vec<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
    },
    /// Close one or more windows
    Close {
        /// Windows to close
        #[arg(required = true)]
        windows: Vec<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Print the resolved targets and risk level without closing anything
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum BlockAction {
    /// Create a new detached block of the given flavor
    New {
        /// Block flavor (`terminal`, `file`, `browser`, `kore.terminal.shell`, `kore.panel.*`)
        #[arg(default_value = "terminal")]
        flavor: String,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Optional block label
        #[arg(long)]
        label: Option<String>,
        /// Optional working directory (terminal panels)
        #[arg(short = 'c', short_alias = 'd', long = "cwd")]
        cwd: Option<String>,
        /// Directory/file path for `file` panel (`panel_config.path`)
        #[arg(long = "path")]
        path: Option<String>,
        /// URL for `browser` panel (`panel_config.url`)
        #[arg(long = "url")]
        url: Option<String>,
        /// Raw JSON object for `panel_config`
        #[arg(long = "panel-config")]
        panel_config: Option<String>,
        /// Output created block as JSON
        #[arg(long)]
        json: bool,
        /// Optional command
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Update a polymorphic panel's persisted `panel_config` (`--path`, `--url`, `--config-json`, `--config`, `--json`)
    #[command(name = "set-config")]
    SetConfig {
        /// Target block (defaults to caller/focused block)
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Set `panel_config.path` (for `file` panels)
        #[arg(long = "path")]
        path: Option<String>,
        /// Set `panel_config.url` (for `browser` panels)
        #[arg(long = "url")]
        url: Option<String>,
        /// Official raw JSON object payload for `panel_config` (inline JSON, `@file`, or `-` for stdin)
        #[arg(long = "config-json", value_name = "JSON")]
        config_json: Option<String>,
        /// Raw JSON object config (inline JSON, `@file`, or `-` for stdin)
        #[arg(long = "config", alias = "panel-config")]
        config: Option<String>,
        /// Shallow-merge keys into existing `panel_config` instead of replacing
        #[arg(long)]
        merge: bool,
        /// Clear `panel_config` completely
        #[arg(long)]
        clear: bool,
        /// Output response as JSON. Legacy `--json='{...}'` is still accepted as a deprecated alias for `--config-json`
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        json: Option<String>,
    },
    /// List blocks in a session or window
    #[command(visible_alias = "list")]
    Ls {
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Filter to window WINDOW (excludes detached blocks)
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// List blocks in every session
        #[arg(short = 'A', long = "all")]
        all: bool,
        /// Output blocks as JSON
        #[arg(long)]
        json: bool,
        /// Print full block IDs only, one per line
        #[arg(short = 'q', long = "quiet")]
        quiet: bool,
        /// Show short IDs (--short=false shows full IDs)
        #[arg(
            long,
            default_value_t = true,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        short: bool,
    },
    /// Show details of a block, including its methods and events
    Inspect {
        /// Target block (defaults to caller/focused block)
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Output block information as JSON
        #[arg(long)]
        json: bool,
    },
    /// List OSC 133 command records for a block (untrusted terminal output)
    Commands {
        /// Target block (defaults to caller/focused block)
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Output command records as JSON (marked untrusted)
        #[arg(long)]
        json: bool,
    },
    /// Closed-loop verify a panel (browser/file/terminal) and exit 5 on failure
    Verify {
        /// Target block (defaults to caller/focused block)
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Output verify report as JSON
        #[arg(long)]
        json: bool,
    },
    /// Focus a block
    Focus {
        /// Target block
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
    },
    /// List available block creators and flavors
    Types {
        /// Output block types as JSON
        #[arg(long)]
        json: bool,
    },
    /// Rename a block (`[BLOCK] LABEL`)
    Rename {
        /// `[BLOCK] LABEL`
        #[arg(required = true, num_args = 1..=2)]
        args: Vec<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
    },
    /// Close one or more blocks
    Close {
        /// Blocks to close
        #[arg(required = true)]
        blocks: Vec<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Print the resolved targets and risk level without closing anything
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Move a tiled block into a floating layer
    Float {
        /// Target block (defaults to caller/focused block)
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Floating bounds as `x,y,w,h` fractions in [0, 1] (default `0.15,0.15,0.7,0.7`)
        #[arg(long)]
        bounds: Option<String>,
        #[arg(long)]
        x: Option<f64>,
        #[arg(long)]
        y: Option<f64>,
        #[arg(long = "width", alias = "w-frac")]
        width: Option<f64>,
        #[arg(long = "height", alias = "h-frac")]
        height: Option<f64>,
        /// Output layer result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Tile a floating block back into the tiled layer
    Unfloat {
        /// Target floating block (defaults to caller/focused block)
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Tiled anchor block to place beside (defaults to first tiled block in window)
        #[arg(long)]
        anchor: Option<String>,
        /// Placement side relative to anchor: right, left, above, below
        #[arg(long = "split", alias = "dir", default_value = "right")]
        split: String,
        /// Split percentage 1..=99 (default 50)
        #[arg(long, default_value_t = 50)]
        ratio: i32,
        /// Output move result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Detach a placed block from its window while keeping it running
    Detach {
        /// Target block (defaults to caller/focused block)
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
    },
    /// Attach a detached block back into a window beside an anchor block
    Attach {
        /// Detached block to attach
        block: String,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Target window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
        /// Anchor block to place beside (defaults to focused block of target window)
        #[arg(long)]
        anchor: Option<String>,
        /// Placement direction: right, left, above, below (default right)
        #[arg(long = "split", alias = "dir", default_value = "right")]
        split: String,
        /// Split percentage 1..=99 (default 50)
        #[arg(long, default_value_t = 50)]
        ratio: i32,
        /// Output move result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Call a method on a block (`kore block call METHOD [ARGS]`)
    Call {
        /// Block method short name (e.g. `process`, `format`, `write`, `size`)
        method: String,
        /// Optional JSON object inline, `@file`, or `-` for stdin
        args: Option<String>,
        /// Select block BLOCK
        #[arg(short = 'b', long = "block")]
        block: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
    },
    /// Send text input to a block (alias of `kore send`)
    Send(SendArgs),
    /// Send named keys to a block (alias of `kore send-key`)
    #[command(name = "send-key")]
    SendKey(SendKeyArgs),
    /// Capture terminal output from a block (alias of `kore capture`)
    Capture(CaptureArgs),
    /// Toggle zoom on a block (alias of `kore zoom`)
    Zoom(V21ZoomArgs),
    /// Move a block beside an anchor (alias of `kore move`)
    Move(V21MoveArgs),
    /// Swap two blocks in place (alias of `kore swap`)
    Swap(V21SwapArgs),
    /// Stream block data over `/ws/data` (`rex.data.bytes.v1`)
    Stream {
        /// Target block
        block: String,
        /// Optional data ref name (defaults to `pty`)
        data_ref: Option<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Use window WINDOW
        #[arg(short = 'w', long = "window")]
        window: Option<String>,
    },
}

#[derive(Args, Debug, Clone)]
pub struct RunArgs {
    /// Place new block in DIRECTION (`right`, `left`, `above`, `below`) instead of a new window
    #[arg(long = "split", alias = "dir")]
    pub split: Option<String>,
    /// Give the new block PCT percent of the split (1..=99, default 50)
    #[arg(long, default_value_t = 50)]
    pub ratio: i32,
    /// Use BLOCK as the split anchor (defaults to focused block)
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Start terminal in directory DIR
    #[arg(short = 'c', short_alias = 'd', long = "cwd")]
    pub cwd: Option<String>,
    /// Keep terminal open after command exits
    #[arg(long = "keep-open", alias = "keep")]
    pub keep_open: bool,
    /// Run COMMAND through SHELL's login environment ("none" runs directly)
    #[arg(long = "shell")]
    pub shell: Option<String>,
    /// Also read shell's interactive startup files
    #[arg(long = "interactive")]
    pub interactive: bool,
    /// Set NAME=VALUE or copy NAME from caller shell (repeatable)
    #[arg(short = 'e', long = "env", value_name = "NAME[=VALUE]")]
    pub env: Vec<String>,
    /// Set new block label
    #[arg(long = "label", short = 'n', alias = "name")]
    pub label: Option<String>,
    /// Focus the new block (defaults to false inside Agent panes, true otherwise)
    #[arg(
        long,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set
    )]
    pub focus: Option<bool>,
    /// Output the creation result as JSON
    #[arg(long)]
    pub json: bool,
    /// Write creation result first, then wait and exit with the child's exit code
    #[arg(long)]
    pub wait: bool,
    /// Maximum duration to wait when `--wait` is set (e.g. `30s`, `5m`)
    #[arg(long = "for", alias = "wait-timeout")]
    pub wait_timeout: Option<String>,
    /// Capture and print terminal output when `--wait` finishes
    #[arg(short = 'o', long = "output")]
    pub output: bool,
    /// Command and arguments to run
    #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub struct V21SplitArgs {
    /// Split direction: `right`, `left`, `above`/`up`, `below`/`down` (default `right`)
    #[arg(long = "split", alias = "dir", alias = "direction", default_value = "right")]
    pub split: String,
    /// Give the new block PCT percent of the split (1..=99, default 50)
    #[arg(long, default_value_t = 50)]
    pub ratio: i32,
    /// Panel flavor (`terminal`, `file`, `browser`, or custom `kore.panel.*`)
    #[arg(long = "flavor")]
    pub flavor: Option<String>,
    /// Directory/file path for `file` panel (`panel_config.path`)
    #[arg(long = "path")]
    pub path: Option<String>,
    /// URL for `browser` panel (`panel_config.url`)
    #[arg(long = "url")]
    pub url: Option<String>,
    /// Raw JSON object for `panel_config`
    #[arg(long = "panel-config")]
    pub panel_config: Option<String>,
    /// Use BLOCK as the split anchor (defaults to focused block)
    #[arg(short = 'b', long = "block", alias = "target")]
    pub block: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Start terminal in directory DIR
    #[arg(short = 'c', short_alias = 'd', long = "cwd")]
    pub cwd: Option<String>,
    /// Keep terminal open after command exits
    #[arg(long = "keep-open")]
    pub keep_open: bool,
    /// Run COMMAND through SHELL's login environment ("none" runs directly)
    #[arg(long = "shell")]
    pub shell: Option<String>,
    /// Also read shell's interactive startup files
    #[arg(long = "interactive")]
    pub interactive: bool,
    /// Set NAME=VALUE or copy NAME from caller shell (repeatable)
    #[arg(short = 'e', long = "env", value_name = "NAME[=VALUE]")]
    pub env: Vec<String>,
    /// Set new block label
    #[arg(long = "label", short = 'n', alias = "name")]
    pub label: Option<String>,
    /// Focus the new block (defaults to false inside Agent panes, true otherwise)
    #[arg(
        long,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set
    )]
    pub focus: Option<bool>,
    /// Output the split result as JSON
    #[arg(long)]
    pub json: bool,
    /// Write split result first, then wait and exit with the child's exit code
    #[arg(long)]
    pub wait: bool,
    /// Optional command and arguments to run in the new pane
    #[arg(last = true)]
    pub command: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub struct V21FocusArgs {
    /// Block/window target or direction (`left|right|up|down|next|prev`)
    pub target: String,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Wrap directional or `next`/`prev` movement at edges
    #[arg(long)]
    pub wrap: bool,
}

#[derive(Args, Debug, Clone)]
pub struct V21ZoomArgs {
    /// Optional positional block target
    pub target: Option<String>,
    /// Select block BLOCK
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Enable zoom
    #[arg(long)]
    pub on: bool,
    /// Disable zoom
    #[arg(long)]
    pub off: bool,
}

#[derive(Args, Debug, Clone)]
pub struct V21MoveArgs {
    /// `[BLOCK] DIRECTION ANCHOR` (2 args move default block; 3 args move BLOCK)
    #[arg(required = true, num_args = 2..=3)]
    pub args: Vec<String>,
    /// Give the moved block PCT percent of the resulting split (1..=99, default 50)
    #[arg(long, default_value_t = 50)]
    pub ratio: i32,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct V21SwapArgs {
    /// First block
    pub block: String,
    /// Second block
    pub other: String,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct V21ResizeArgs {
    /// Optional block whose split border to resize (defaults to caller/focused block)
    pub target: Option<String>,
    /// Select block BLOCK
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Direction of split axis to adjust (`left|right|up|down|horizontal|vertical`)
    #[arg(long)]
    pub dir: Option<String>,
    /// Relative ratio adjustment (e.g. `0.05` or `-0.05`)
    #[arg(long, allow_hyphen_values = true)]
    pub delta: Option<f64>,
    /// Explicit split percentage between 1 and 99
    #[arg(long)]
    pub ratio: Option<i32>,
}

#[derive(Args, Debug, Clone)]
pub struct SendArgs {
    /// Text to send (exact, no newline added; reads stdin if omitted and stdin is piped)
    pub text: Option<String>,
    /// Select block BLOCK
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// [Kore-only] Send Enter key after pasting text (works cleanly with bracketed paste)
    #[arg(long, alias = "submit")]
    pub enter: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum KeyAction {
    Press,
    Release,
    Repeat,
}

#[derive(Args, Debug, Clone)]
pub struct SendKeyArgs {
    /// Rex key names (e.g. `ctrl+c`, `shift+left`, `enter`, `ctrl+[KeyQ]`)
    #[arg(required = true)]
    pub keys: Vec<String>,
    /// Select block BLOCK
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Send a single action (`press`, `release`, `repeat`) instead of press+release
    #[arg(long, value_enum)]
    pub action: Option<KeyAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CaptureFormat {
    Text,
    Html,
    Vt,
}

#[derive(Args, Debug, Clone)]
pub struct CaptureArgs {
    /// Select block BLOCK
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Output format: `text`, `html`, or `vt`
    #[arg(long, value_enum, default_value_t = CaptureFormat::Text)]
    pub format: CaptureFormat,
    /// Remove trailing spaces and trailing blank lines
    #[arg(long)]
    pub trim: bool,
    /// Join soft-wrapped lines
    #[arg(long)]
    pub unwrap: bool,
    /// Limit output to the last N lines
    #[arg(short = 'n', long = "lines")]
    pub lines: Option<usize>,
    /// Capture only the visible viewport screen (exclude scrollback)
    #[arg(long)]
    pub screen: bool,
    /// Return only the last command's output (OSC 133), marked untrusted in JSON
    #[arg(long = "last-command")]
    pub last_command: bool,
}

#[derive(Args, Debug, Clone)]
pub struct WaitArgs {
    /// Target block, window, or session
    pub target: String,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Use window WINDOW
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Maximum duration to wait (e.g. `30s`, `500ms`)
    #[arg(long = "for", alias = "wait-timeout")]
    pub wait_for: Option<String>,
    /// Output terminating payload as one line of JSON
    #[arg(long)]
    pub json: bool,
    /// Wait until a TCP port is listening in the block's process tree
    #[arg(long = "until-port")]
    pub until_port: Option<u16>,
    /// Wait until captured terminal output matches a substring
    #[arg(long = "until-match")]
    pub until_match: Option<String>,
    /// Wait until the shell is idle at a prompt (OSC 133, heuristic fallback)
    #[arg(long = "until-prompt")]
    pub until_prompt: bool,
    /// Wait until the next OSC 133 command finishes (reports command + exit code)
    #[arg(long = "until-command")]
    pub until_command: bool,
    /// Wait until the block exits (default behavior)
    #[arg(long = "until-exit")]
    pub until_exit: bool,
    /// Poll interval for --until-* conditions (default 250ms)
    #[arg(long = "poll", default_value = "250ms")]
    pub poll: String,
}

#[derive(Args, Debug, Clone)]
pub struct EventsArgs {
    /// Follow one session (including its block events)
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Follow every server event (`event_scope: all`)
    #[arg(long)]
    pub all: bool,
    /// Output events as compact newline-delimited JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand, Debug)]
pub enum ClientAction {
    /// List connected clients (hides CLI clients in human mode unless --all)
    #[command(visible_alias = "list")]
    Ls {
        /// Filter to clients attached to SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Include CLI clients in human/quiet output
        #[arg(long)]
        all: bool,
        /// Output full server reply as JSON
        #[arg(long)]
        json: bool,
        /// Print full client IDs only, one per line
        #[arg(short = 'q', long = "quiet")]
        quiet: bool,
        /// Show short IDs (--short=false shows full IDs)
        #[arg(
            long,
            default_value_t = true,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        short: bool,
    },
    /// Show details of a client and the actions it offers
    Inspect {
        /// Client target (defaults to -C / KORE_CLIENT / sole app client)
        client: Option<String>,
        /// Output client details as JSON
        #[arg(long)]
        json: bool,
    },
    /// List actions offered by a client
    Actions {
        /// Client target (defaults to -C / KORE_CLIENT / sole app client)
        client: Option<String>,
        /// Output actions as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DoOrigin {
    Key,
    Palette,
    Api,
    Cli,
}

#[derive(Args, Debug, Clone)]
pub struct DoArgs {
    /// Action name, script path, or `-` for stdin (omit when using -e/--eval), followed by optional KEY=VALUE args
    pub positional: Vec<String>,
    /// Pass arguments as JSON inline, `@FILE`, or `-` for stdin
    #[arg(long = "args")]
    pub args_json: Option<String>,
    /// Use session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Apply the action to BLOCK
    #[arg(short = 'b', long = "block")]
    pub block: Option<String>,
    /// Report action origin (`key`, `palette`, `api`, `cli`)
    #[arg(long, value_enum, default_value_t = DoOrigin::Cli)]
    pub origin: DoOrigin,
    /// Evaluate inline script code
    #[arg(short = 'e', long = "eval")]
    pub eval: Option<String>,
    /// Run a named action defined by the script
    #[arg(short = 'a', long = "action")]
    pub action: Option<String>,
    /// Listen for events from every session
    #[arg(long)]
    pub all: bool,
    /// Stop listening for events after DURATION
    #[arg(long = "for")]
    pub wait_for: Option<String>,
    /// Exit at the first failing handler
    #[arg(long = "fail-fast")]
    pub fail_fast: bool,
    /// Print the result as indented JSON
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Terminal Spawn & Direction Helpers
// ---------------------------------------------------------------------------

fn parse_rex_env(entries: &[String]) -> Result<Map<String, Value>> {
    let mut map = Map::new();
    for raw in entries {
        if let Some((k, v)) = raw.split_once('=') {
            if k.is_empty() || k.contains('\0') {
                return Err(CliExitError::usage(format!(
                    "invalid --env key in '{raw}'; key must be non-empty"
                ))
                .into());
            }
            map.insert(k.to_string(), json!(v));
        } else {
            let k = raw.trim();
            if k.is_empty() || k.contains('\0') {
                return Err(CliExitError::usage(format!(
                    "invalid --env name '{raw}'"
                ))
                .into());
            }
            if let Ok(val) = std::env::var(k) {
                map.insert(k.to_string(), json!(val));
            }
        }
    }
    Ok(map)
}

fn build_terminal_options(
    cwd: Option<&str>,
    keep_open: bool,
    ephemeral: bool,
    is_remote: bool,
    shell: Option<&str>,
    interactive: bool,
    env: &[String],
    command: &[String],
) -> Result<Option<Value>> {
    let env_map = parse_rex_env(env)?;
    let mut opts = Map::new();
    if let Some(d) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        opts.insert("cwd".into(), json!(d));
    }
    if keep_open {
        opts.insert("exit".into(), json!("keep_open"));
    }
    if ephemeral {
        opts.insert("ephemeral".into(), json!(true));
    }
    if !env_map.is_empty() {
        opts.insert("env".into(), Value::Object(env_map));
    }
    let shell_trimmed = shell.map(str::trim).filter(|s| !s.is_empty());
    if !command.is_empty() {
        let effective_cmd = match shell_trimmed {
            Some("none") => command.to_vec(),
            explicit => {
                // Never forward local host's `$SHELL` path (e.g. macOS `/bin/zsh`) to a
                // remote Linux node where that binary path may not exist.
                let sh = explicit
                    .map(ToString::to_string)
                    .or_else(|| {
                        if is_remote {
                            None
                        } else {
                            std::env::var("SHELL")
                                .ok()
                                .filter(|s| !s.trim().is_empty())
                        }
                    })
                    .unwrap_or_else(|| "/bin/sh".to_string());
                let mut joined = String::new();
                for (i, arg) in command.iter().enumerate() {
                    if i > 0 {
                        joined.push(' ');
                    }
                    joined.push_str(&shell_quote(arg));
                }
                let mut v = vec![sh, "-l".to_string()];
                if interactive {
                    v.push("-i".to_string());
                }
                v.push("-c".to_string());
                v.push(joined);
                v
            }
        };
        opts.insert("command".into(), json!(effective_cmd));
    } else if let Some(sh) = shell_trimmed.filter(|s| *s != "none") {
        let mut v = vec![sh.to_string(), "-l".to_string()];
        if interactive {
            v.push("-i".to_string());
        }
        opts.insert("command".into(), json!(v));
    }
    if opts.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Object(opts)))
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&b))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Map Rex split/move direction (`left|right|above|below`, plus compat `up|down`)
/// and percentage `1..=99` to `(SplitDirection, Side, before_ratio)`.
pub fn parse_split_dir_and_ratio(dir_raw: &str, pct: i32) -> Result<(SplitDirection, Side, f64)> {
    if !(1..=99).contains(&pct) {
        return Err(CliExitError::usage("ratio must be between 1 and 99").into());
    }
    let (dir, side) = match dir_raw.trim().to_ascii_lowercase().as_str() {
        "left" => (SplitDirection::Horizontal, Side::Before),
        "right" => (SplitDirection::Horizontal, Side::After),
        "above" | "up" => (SplitDirection::Vertical, Side::Before),
        "below" | "down" => (SplitDirection::Vertical, Side::After),
        other => {
            return Err(CliExitError::usage(format!(
                "invalid direction {other:?}; expected right, left, above, or below"
            ))
            .into());
        }
    };
    let ratio = match side {
        Side::Before => pct as f64 / 100.0,
        Side::After => (100 - pct) as f64 / 100.0,
    };
    Ok((dir, side, ratio))
}

#[derive(Args, Debug, Clone)]
pub struct OpenPanelArgs {
    /// URLs or local file paths to open on the connected client app (when `--flavor` is omitted)
    #[arg(value_name = "URL|FILE")]
    pub targets: Vec<String>,
    /// Open a new polymorphic panel tab/layer (`terminal`, `file`, `browser`, or custom `kore.panel.*`)
    #[arg(long = "flavor")]
    pub flavor: Option<String>,
    /// Directory/file path for `file` panel (`panel_config.path`)
    #[arg(long = "path")]
    pub path: Option<String>,
    /// URL for `browser` panel (`panel_config.url`)
    #[arg(long = "url")]
    pub url: Option<String>,
    /// Raw JSON object for `panel_config`
    #[arg(long = "panel-config")]
    pub panel_config: Option<String>,
    /// Target session SESSION
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Target window WINDOW (used with `--floating`)
    #[arg(short = 'w', long = "window")]
    pub window: Option<String>,
    /// Optional panel label
    #[arg(long = "label", short = 'n')]
    pub label: Option<String>,
    /// Optional tab/window label (when opening a new tab)
    #[arg(long = "window-label")]
    pub window_label: Option<String>,
    /// Open as a floating panel layer in the current window instead of a new tab
    #[arg(long = "floating")]
    pub floating: bool,
    /// Floating bounds `x,y,w,h` in [0,1] (default `0.15,0.15,0.7,0.7`, with `--floating`)
    #[arg(long = "bounds")]
    pub bounds: Option<String>,
    /// Focus the new panel (defaults to false inside Agent panes, true otherwise)
    #[arg(
        long,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set
    )]
    pub focus: Option<bool>,
    /// Output creation result as JSON
    #[arg(long)]
    pub json: bool,
    /// Closed-loop verify the created panel (exit 5 with diagnostics on failure)
    #[arg(long)]
    pub verify: bool,
}

impl OpenPanelArgs {
    pub fn is_panel_mode(&self) -> bool {
        self.flavor.is_some()
            || self.path.is_some()
            || self.url.is_some()
            || self.panel_config.is_some()
            || self.floating
    }
}

#[derive(Args, Debug, Clone)]
pub struct ViewArgs {
    /// Target session (defaults to caller/sole session, or all sessions with `--all`)
    pub session: Option<String>,
    /// Show every session under this Host Node
    #[arg(short = 'A', long = "all")]
    pub all: bool,
    /// Show short IDs (`--short=false` shows full IDs)
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set
    )]
    pub short: bool,
    /// Output hierarchy as JSON
    #[arg(long)]
    pub json: bool,
}

fn resolve_cli_flavor(flavor: Option<&str>, path: Option<&str>, url: Option<&str>) -> String {
    if let Some(f) = flavor.map(str::trim).filter(|s| !s.is_empty()) {
        return match f {
            "terminal" | "shell" => TERMINAL_SHELL_FLAVOR.to_string(),
            "file" | "files" => FILE_FLAVOR.to_string(),
            "browser" | "web" => BROWSER_FLAVOR.to_string(),
            other => other.to_string(),
        };
    }
    if path.is_some() {
        return FILE_FLAVOR.to_string();
    }
    if url.is_some() {
        return BROWSER_FLAVOR.to_string();
    }
    TERMINAL_SHELL_FLAVOR.to_string()
}

fn build_panel_config(
    path: Option<&str>,
    url: Option<&str>,
    config_json: Option<&str>,
) -> Result<Option<Value>> {
    let mut map = match config_json {
        Some(raw) => {
            let v = read_json_arg(raw)?;
            if v.is_null() {
                Map::new()
            } else {
                v.as_object()
                    .cloned()
                    .ok_or_else(|| CliExitError::usage("panel_config must be a JSON object"))?
            }
        }
        None => Map::new(),
    };
    if let Some(p) = path {
        map.insert("path".into(), json!(p));
    }
    if let Some(u) = url {
        map.insert("url".into(), json!(u));
    }
    Ok((!map.is_empty()).then_some(Value::Object(map)))
}

fn format_panel_config_summary(cfg: Option<&Value>) -> String {
    let Some(Value::Object(map)) = cfg else {
        return "-".into();
    };
    if map.is_empty() {
        return "-".into();
    }
    if let Some(p) = map.get("path").and_then(Value::as_str) {
        return format!("path={p}");
    }
    if let Some(u) = map.get("url").and_then(Value::as_str) {
        return format!("url={u}");
    }
    serde_json::to_string(map).unwrap_or_else(|_| "-".into())
}

/// Percent-encode a path segment (block ids contain `:`).
fn pct_encode_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn new_idempotency_key() -> String {
    format!("cli-{}", uuid::Uuid::new_v4().simple())
}

// ---------------------------------------------------------------------------
// Session Commands (`new`, `ls`, `kill`, `session *`)
// ---------------------------------------------------------------------------

pub async fn cmd_session_new(v21: &V21Client, args: SessionNewArgs) -> Result<()> {
    let label = args.name.or(args.label);
    if let Some(ref l) = label {
        validate_cli_label(l)?;
    }
    if let Some(ref wl) = args.window {
        validate_cli_label(wl)?;
    }
    let flavor = resolve_cli_flavor(
        args.flavor.as_deref(),
        args.path.as_deref(),
        args.url.as_deref(),
    );
    let panel_config = build_panel_config(
        args.path.as_deref(),
        args.url.as_deref(),
        args.panel_config.as_deref(),
    )?;
    let options = if is_terminal_block("", &flavor) {
        build_terminal_options(
            args.cwd.as_deref(),
            args.keep_open,
            args.ephemeral,
            is_remote_client(v21),
            args.shell.as_deref(),
            args.interactive,
            &args.env,
            &args.command,
        )?
    } else {
        None
    };
    let req = SessionCreateRequest {
        idempotency_key: Some(new_idempotency_key()),
        label,
        initial_windows: vec![InitialWindowSpec {
            window_label: args.window,
            layout: LayoutSpec::Block(BlockSpec {
                flavor,
                label: None,
                options,
                panel_config,
                host: None,
            }),
        }],
    };
    let resp: SessionCreateResponse = v21.call("session.create", &req).await?;
    if args.json {
        print_json_pretty(&serde_json::to_value(&resp)?)?;
    } else {
        println!("{}", resp.session_id);
    }
    Ok(())
}

pub async fn cmd_session_ls(v21: &V21Client, args: SessionLsArgs) -> Result<()> {
    let resp: SessionListResponse = v21.call("session.list", &Empty {}).await?;
    if args.json {
        print_json_pretty(&serde_json::to_value(&resp)?)?;
        return Ok(());
    }
    if args.quiet {
        for s in &resp.sessions {
            println!("{}", s.session_id);
        }
        return Ok(());
    }
    let rows: Vec<Vec<String>> = resp
        .sessions
        .iter()
        .map(|s| vec![s.label.clone(), format_id(s.session_id.as_str(), args.short)])
        .collect();
    print!("{}", format_table(&["LABEL", "ID"], &rows));
    Ok(())
}

pub async fn cmd_session_inspect(
    v21: &V21Client,
    session: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let target = v21.resolve_session(session).await?;
    let sid = target
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let view: SessionView = v21
        .call("session.view", &SessionRequest { session_id: sid.clone() })
        .await?;
    let clients: ListClientsResponse = v21
        .call(
            "session.list_clients",
            &SessionRequest { session_id: sid },
        )
        .await?;

    if json_out {
        let mut obj = serde_json::to_value(&view)?;
        if let Some(m) = obj.as_object_mut() {
            m.insert("clients".into(), serde_json::to_value(&clients.clients)?);
        }
        print_json_pretty(&obj)?;
        return Ok(());
    }

    println!("session: {}", view.session_id);
    println!("label: {}", view.label);
    println!(
        "active-window: {}",
        view.active_window_id
            .as_ref()
            .map(|id| id.as_str())
            .unwrap_or("-")
    );
    println!("windows: {}", view.windows.len());
    println!("clients:");
    for c in &clients.clients {
        let disp = format!("{} over {}", c.principal.display, c.principal.transport);
        let age = format_age_rfc3339(&c.connected_at);
        println!("  {disp}  {age}  {}", c.client_id);
    }
    println!();
    let rows: Vec<Vec<String>> = view
        .windows
        .iter()
        .map(|w| {
            let active = view.active_window_id.as_ref() == Some(&w.window_id);
            let blocks: usize = w.layers.iter().map(|l| l.blocks.len()).sum();
            vec![
                w.window_id.0.clone(),
                w.label.clone(),
                active.to_string(),
                w.focused_block_id
                    .as_ref()
                    .map(|id| id.0.clone())
                    .unwrap_or_else(|| "-".into()),
                blocks.to_string(),
            ]
        })
        .collect();
    print!(
        "{}",
        format_table(&["WINDOW", "LABEL", "ACTIVE", "FOCUSED BLOCK", "BLOCKS"], &rows)
    );
    Ok(())
}

pub async fn cmd_session_rename(v21: &V21Client, args: &[String]) -> Result<()> {
    let (session_q, label) = match args {
        [lbl] => (None, lbl.as_str()),
        [sess, lbl] => (Some(sess.as_str()), lbl.as_str()),
        _ => return Err(CliExitError::usage("expected [SESSION] LABEL").into()),
    };
    validate_cli_label(label)?;
    let target = v21.resolve_session(session_q).await?;
    let sid = target
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let req = SessionSetLabelRequest {
        session_id: sid,
        label: Some(label.to_string()),
    };
    let _: Value = v21.call("session.set_label", &req).await?;
    Ok(())
}

pub async fn cmd_session_move(
    v21: &V21Client,
    session: Option<&str>,
    before: Option<&str>,
    after: Option<&str>,
    index: Option<i64>,
) -> Result<()> {
    let spec_count = usize::from(before.is_some())
        + usize::from(after.is_some())
        + usize::from(index.is_some());
    if spec_count != 1 {
        return Err(
            CliExitError::usage("exactly one of --before, --after, or --index is required").into(),
        );
    }
    if let Some(n) = index {
        if n < 1 {
            return Err(CliExitError::usage("--index must be a positive integer").into());
        }
    }
    let target = v21.resolve_session(session).await?;
    let sid = target
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;

    let before_session_id: Option<SessionId> = if let Some(b) = before {
        let bt = v21.resolve_session(Some(b)).await?;
        bt.session_id
    } else {
        let list: SessionListResponse = v21.call("session.list", &Empty {}).await?;
        if let Some(a) = after {
            let at = v21.resolve_session(Some(a)).await?;
            let aid = at
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let pos = list.sessions.iter().position(|s| s.session_id == aid);
            pos.and_then(|i| list.sessions.get(i + 1).map(|s| s.session_id.clone()))
        } else if let Some(idx) = index {
            let remaining: Vec<&SessionId> = list
                .sessions
                .iter()
                .map(|s| &s.session_id)
                .filter(|id| *id != &sid)
                .collect();
            let zero_idx = (idx - 1) as usize;
            remaining.get(zero_idx).map(|id| (*id).clone())
        } else {
            None
        }
    };

    if before_session_id.as_ref() == Some(&sid) {
        return Ok(());
    }
    let _: Value = v21
        .call(
            "session.move",
            &SessionMoveRequest {
                session_id: sid,
                before_session_id,
            },
        )
        .await?;
    Ok(())
}

pub async fn cmd_session_focus(v21: &V21Client, session: Option<&str>) -> Result<()> {
    let target = v21.resolve_session(session).await?;
    let sid = target
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let view: SessionView = v21
        .call("session.view", &SessionRequest { session_id: sid.clone() })
        .await?;
    let wid = view
        .active_window_id
        .or_else(|| view.windows.first().map(|w| w.window_id.clone()))
        .ok_or_else(|| CliExitError::runtime("session has no windows to focus"))?;
    let _: Value = v21
        .call(
            "session.focus_window",
            &FocusWindowRequest {
                session_id: sid,
                window_id: wid,
            },
        )
        .await?;
    Ok(())
}

/// Safe top-level `kore kill <BLOCK>...` (Universal Invariants I1 & I2):
/// kills ONLY individual blocks — NEVER destroys an entire session!
/// Uses explicit-only target resolution (`allow_implicit_default: false`) and
/// daemon 2FA confirmation for active non-shell Agent blocks.
/// Print the impact plan for a destructive command without executing it.
fn print_dry_run_plan(action: &str, resolved: &[kore_proto::object_model::TargetRef]) -> Result<()> {
    let targets: Vec<Value> = resolved
        .iter()
        .map(|t| {
            json!({
                "session_id": t.session_id.as_ref().map(|s| s.0.clone()),
                "window_id": t.window_id.as_ref().map(|w| w.0.clone()),
                "block_id": t.block_id.as_ref().map(|b| b.0.clone()),
                "label": t.label,
            })
        })
        .collect();
    print_json_pretty(&json!({
        "ok": true,
        "dry_run": true,
        "action": action,
        "risk": crate::policy::risk_level(action),
        "targets": targets,
    }))?;
    Ok(())
}

pub async fn dry_run_block_close(
    v21: &V21Client,
    blocks: &[String],
    session: Option<&str>,
    window: Option<&str>,
) -> Result<()> {
    if blocks.is_empty() {
        return Err(CliExitError::usage("block target cannot be empty").into());
    }
    let resolved = v21.resolve_blocks_explicit(session, window, blocks).await?;
    print_dry_run_plan("block.close", &resolved)
}

pub async fn dry_run_session_destroy(v21: &V21Client, sessions: &[String]) -> Result<()> {
    if sessions.is_empty() {
        return Err(CliExitError::usage("session target cannot be empty").into());
    }
    let resolved = v21.resolve_sessions_explicit(sessions).await?;
    print_dry_run_plan("session.destroy", &resolved)
}

pub async fn cmd_block_kill(
    v21: &V21Client,
    blocks: &[String],
    session: Option<&str>,
    window: Option<&str>,
) -> Result<()> {
    if blocks.is_empty() {
        return Err(CliExitError::usage("block target cannot be empty").into());
    }
    let resolved = v21
        .resolve_blocks_explicit(session, window, blocks)
        .await?;
    let mut seen = std::collections::BTreeSet::new();
    for t in resolved {
        if let (Some(sid), Some(bid)) = (t.session_id, t.block_id) {
            if seen.insert(bid.0.clone()) {
                let _: Value = v21
                    .call_destructive_2fa(
                        "block.close",
                        &BlockCloseRequest {
                            session_id: sid,
                            block_id: Some(bid),
                            window_id: None,
                            keep_last: None,
                            undoable: None,
                        },
                        None,
                    )
                    .await?;
            }
        }
    }
    Ok(())
}

pub async fn cmd_session_kill(v21: &V21Client, sessions: &[String]) -> Result<()> {
    if sessions.is_empty() {
        return Err(CliExitError::usage("session target cannot be empty").into());
    }
    // Strict explicit-only atomic resolution (Universal Invariant I1).
    let resolved = v21.resolve_sessions_explicit(sessions).await?;
    let mut seen = std::collections::BTreeSet::new();
    for t in resolved {
        if let Some(sid) = t.session_id {
            if seen.insert(sid.0.clone()) {
                let _: Value = v21
                    .call_destructive_2fa(
                        "session.destroy",
                        &SessionDestroyRequest {
                            session_id: sid,
                            undoable: Some(false),
                        },
                        None,
                    )
                    .await?;
            }
        }
    }
    Ok(())
}

pub async fn dispatch_session(v21: &V21Client, action: SessionAction) -> Result<()> {
    match action {
        SessionAction::New(args) => cmd_session_new(v21, args).await,
        SessionAction::Ls(args) => cmd_session_ls(v21, args).await,
        SessionAction::Inspect { session, json } => {
            cmd_session_inspect(v21, session.as_deref(), json).await
        }
        SessionAction::Rename { args } => cmd_session_rename(v21, &args).await,
        SessionAction::Move {
            session,
            before,
            after,
            index,
        } => {
            cmd_session_move(
                v21,
                session.as_deref(),
                before.as_deref(),
                after.as_deref(),
                index,
            )
            .await
        }
        SessionAction::Focus { session } => cmd_session_focus(v21, session.as_deref()).await,
        SessionAction::Kill { sessions, dry_run } => {
            if dry_run {
                dry_run_session_destroy(v21, &sessions).await
            } else {
                cmd_session_kill(v21, &sessions).await
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Window Commands (`window *`)
// ---------------------------------------------------------------------------

pub async fn dispatch_window(v21: &V21Client, action: WindowAction) -> Result<()> {
    match action {
        WindowAction::New {
            label,
            session,
            cwd,
            keep_open,
            shell,
            interactive,
            env,
            focus,
            flavor,
            path,
            url,
            panel_config,
            json,
            command,
        } => {
            if let Some(ref l) = label {
                validate_cli_label(l)?;
            }
            let st = v21.resolve_session(session.as_deref()).await?;
            let sid = st
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let resolved_flavor =
                resolve_cli_flavor(flavor.as_deref(), path.as_deref(), url.as_deref());
            let built_panel_config = build_panel_config(
                path.as_deref(),
                url.as_deref(),
                panel_config.as_deref(),
            )?;
            let options = if is_terminal_block("", &resolved_flavor) {
                build_terminal_options(
                    cwd.as_deref(),
                    keep_open,
                    false,
                    is_remote_client(v21),
                    shell.as_deref(),
                    interactive,
                    &env,
                    &command,
                )?
            } else {
                None
            };
            let req = NewWindowRequest {
                session_id: sid,
                focus: Some(effective_focus(focus)),
                idempotency_key: Some(new_idempotency_key()),
                layout: Some(LayoutSpec::Block(BlockSpec {
                    flavor: resolved_flavor,
                    label: None,
                    options,
                    panel_config: built_panel_config,
                    host: None,
                })),
                window_label: label,
                flavor: None,
                panel_config: None,
                label: None,
            };
            let resp: NewWindowResponse = v21.call("session.new_window", &req).await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
            } else {
                println!("{}", resp.window_id);
            }
            Ok(())
        }
        WindowAction::Ls {
            session,
            all,
            json,
            quiet,
            short,
        } => {
            if all {
                let list: SessionListResponse = v21.call("session.list", &Empty {}).await?;
                let mut views = Vec::with_capacity(list.sessions.len());
                for s in &list.sessions {
                    let v: SessionView = v21
                        .call(
                            "session.view",
                            &SessionRequest {
                                session_id: s.session_id.clone(),
                            },
                        )
                        .await?;
                    views.push(v);
                }
                if json {
                    print_json_pretty(&json!({ "sessions": views }))?;
                    return Ok(());
                }
                if quiet {
                    for v in &views {
                        for w in &v.windows {
                            println!("{}", w.window_id);
                        }
                    }
                    return Ok(());
                }
                let mut rows = Vec::new();
                for v in &views {
                    for (idx, w) in v.windows.iter().enumerate() {
                        let active = if v.active_window_id.as_ref() == Some(&w.window_id) {
                            "*"
                        } else {
                            ""
                        };
                        let blocks: usize = w.layers.iter().map(|l| l.blocks.len()).sum();
                        rows.push(vec![
                            v.label.clone(),
                            (idx + 1).to_string(),
                            w.label.clone(),
                            format_id(w.window_id.as_str(), short),
                            blocks.to_string(),
                            active.into(),
                        ]);
                    }
                }
                print!(
                    "{}",
                    format_table(&["SESSION", "#", "LABEL", "ID", "BLOCKS", "ACTIVE"], &rows)
                );
                return Ok(());
            }

            let st = v21.resolve_session(session.as_deref()).await?;
            let sid = st
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let view: SessionView = v21
                .call("session.view", &SessionRequest { session_id: sid })
                .await?;
            if json {
                print_json_pretty(&serde_json::to_value(&view)?)?;
                return Ok(());
            }
            if quiet {
                for w in &view.windows {
                    println!("{}", w.window_id);
                }
                return Ok(());
            }
            let rows: Vec<Vec<String>> = view
                .windows
                .iter()
                .enumerate()
                .map(|(idx, w)| {
                    let active = if view.active_window_id.as_ref() == Some(&w.window_id) {
                        "*"
                    } else {
                        ""
                    };
                    let blocks: usize = w.layers.iter().map(|l| l.blocks.len()).sum();
                    vec![
                        (idx + 1).to_string(),
                        w.label.clone(),
                        format_id(w.window_id.as_str(), short),
                        blocks.to_string(),
                        active.into(),
                    ]
                })
                .collect();
            print!("{}", format_table(&["#", "LABEL", "ID", "BLOCKS", "ACTIVE"], &rows));
            Ok(())
        }
        WindowAction::Inspect {
            window,
            session,
            json,
        } => {
            let wt = v21
                .resolve_window(session.as_deref(), window.as_deref())
                .await?;
            let sid = wt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let wid = wt
                .window_id
                .ok_or_else(|| CliExitError::not_found("window target not found"))?;
            let view: SessionView = v21
                .call(
                    "session.view",
                    &SessionRequest {
                        session_id: sid.clone(),
                    },
                )
                .await?;
            let win = view
                .windows
                .iter()
                .find(|w| w.window_id == wid)
                .ok_or_else(|| CliExitError::not_found(format!("window target \"{wid}\" not found")))?;

            if json {
                let mut obj = serde_json::to_value(win)?;
                if let Some(m) = obj.as_object_mut() {
                    let mut ordered = Map::new();
                    ordered.insert("session_id".into(), json!(sid));
                    for (k, v) in m.iter() {
                        ordered.insert(k.clone(), v.clone());
                    }
                    obj = Value::Object(ordered);
                }
                print_json_pretty(&obj)?;
                return Ok(());
            }

            let active = view.active_window_id.as_ref() == Some(&win.window_id);
            let all_blocks: Vec<&kore_proto::object_model::BlockView> =
                win.layers.iter().flat_map(|l| l.blocks.iter()).collect();
            println!("window: {}", win.window_id);
            println!("session: {}", view.session_id);
            println!("label: {}", win.label);
            println!("active: {active}");
            println!(
                "focused-block: {}",
                win.focused_block_id
                    .as_ref()
                    .map(|id| id.as_str())
                    .unwrap_or("-")
            );
            println!(
                "zoomed-block: {}",
                win.zoomed_block_id
                    .as_ref()
                    .map(|id| id.as_str())
                    .unwrap_or("-")
            );
            println!("blocks: {}", all_blocks.len());
            println!();
            let rows: Vec<Vec<String>> = all_blocks
                .iter()
                .map(|b| {
                    let focused = win.focused_block_id.as_ref() == Some(&b.block_id);
                    vec![
                        b.block_id.0.clone(),
                        b.label.clone(),
                        b.flavor.clone(),
                        focused.to_string(),
                    ]
                })
                .collect();
            print!("{}", format_table(&["BLOCK", "LABEL", "FLAVOR", "FOCUSED"], &rows));
            Ok(())
        }
        WindowAction::Focus {
            target,
            session,
            wrap,
        } => {
            if let Some(t) = target.as_deref() {
                let lower = t.to_ascii_lowercase();
                if lower == "next" || lower == "prev" || lower == "previous" {
                    let st = v21.resolve_session(session.as_deref()).await?;
                    let sid = st
                        .session_id
                        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
                    let method = if lower == "next" {
                        "session.focus_next_window"
                    } else {
                        "session.focus_previous_window"
                    };
                    let _: Value = v21
                        .call(
                            method,
                            &WrapRequest {
                                session_id: sid,
                                wrap: if wrap { Some(true) } else { None },
                            },
                        )
                        .await?;
                    return Ok(());
                }
            }
            let wt = v21
                .resolve_window(session.as_deref(), target.as_deref())
                .await?;
            let sid = wt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let wid = wt
                .window_id
                .ok_or_else(|| CliExitError::not_found("window target not found"))?;
            let _: Value = v21
                .call(
                    "session.focus_window",
                    &FocusWindowRequest {
                        session_id: sid,
                        window_id: wid,
                    },
                )
                .await?;
            Ok(())
        }
        WindowAction::Move {
            window,
            before,
            after,
            index,
            to_session,
            focus,
            session,
        } => {
            let spec_count = usize::from(before.is_some())
                + usize::from(after.is_some())
                + usize::from(index.is_some());
            if let Some(n) = index {
                if n < 1 {
                    return Err(CliExitError::usage("--index must be a positive integer").into());
                }
            }
            if to_session.is_none() && spec_count != 1 {
                return Err(CliExitError::usage(
                    "exactly one of --before, --after, or --index is required (or pass --to SESSION)",
                )
                .into());
            }
            if to_session.is_some() && spec_count > 1 {
                return Err(CliExitError::usage(
                    "at most one of --before, --after, or --index may be used with --to",
                )
                .into());
            }

            let wt = v21
                .resolve_window(session.as_deref(), window.as_deref())
                .await?;
            let src_sid = wt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let wid = wt
                .window_id
                .ok_or_else(|| CliExitError::not_found("window target not found"))?;

            if let Some(dest_q) = to_session.as_deref() {
                let dest_st = v21.resolve_session(Some(dest_q)).await?;
                let dest_sid = dest_st
                    .session_id
                    .ok_or_else(|| CliExitError::not_found("session target not found"))?;
                let before_wid = resolve_window_placement(
                    v21,
                    &dest_sid,
                    None,
                    before.as_deref(),
                    after.as_deref(),
                    index,
                )
                .await?;
                let _: Value = v21
                    .call(
                        "session.transfer_window",
                        &TransferWindowRequest {
                            session_id: src_sid,
                            window_id: wid,
                            to_session_id: dest_sid,
                            before_window_id: before_wid,
                            focus: if focus { Some(true) } else { None },
                        },
                    )
                    .await?;
                return Ok(());
            }

            let before_wid = resolve_window_placement(
                v21,
                &src_sid,
                Some(&wid),
                before.as_deref(),
                after.as_deref(),
                index,
            )
            .await?;
            if before_wid.as_ref() == Some(&wid) {
                return Ok(());
            }
            let _: Value = v21
                .call(
                    "session.move_window",
                    &MoveWindowRequest {
                        session_id: src_sid,
                        window_id: wid,
                        before_window_id: before_wid,
                    },
                )
                .await?;
            Ok(())
        }
        WindowAction::Rename { args, session } => {
            let (win_q, label) = match args.as_slice() {
                [lbl] => (None, lbl.as_str()),
                [w, lbl] => (Some(w.as_str()), lbl.as_str()),
                _ => return Err(CliExitError::usage("expected [WINDOW] LABEL").into()),
            };
            validate_cli_label(label)?;
            let wt = v21.resolve_window(session.as_deref(), win_q).await?;
            let sid = wt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let wid = wt
                .window_id
                .ok_or_else(|| CliExitError::not_found("window target not found"))?;
            let _: Value = v21
                .call(
                    "session.set_window_label",
                    &SetWindowLabelRequest {
                        session_id: sid,
                        window_id: wid,
                        label: Some(label.to_string()),
                    },
                )
                .await?;
            Ok(())
        }
        WindowAction::Close { windows, session, dry_run } => {
            let resolved = v21
                .resolve_windows_explicit(session.as_deref(), &windows)
                .await?;
            if dry_run {
                return print_dry_run_plan("session.close_window", &resolved);
            }
            let mut seen = std::collections::BTreeSet::new();
            for t in resolved {
                if let (Some(sid), Some(wid)) = (t.session_id, t.window_id) {
                    if seen.insert(wid.0.clone()) {
                        let _: Value = v21
                            .call_destructive_2fa(
                                "session.close_window",
                                &CloseWindowRequest {
                                    session_id: sid,
                                    window_id: Some(wid),
                                    undoable: None,
                                },
                                None,
                            )
                            .await?;
                    }
                }
            }
            Ok(())
        }
    }
}

async fn resolve_window_placement(
    v21: &V21Client,
    dest_sid: &SessionId,
    moving_wid: Option<&WindowId>,
    before: Option<&str>,
    after: Option<&str>,
    index: Option<i64>,
) -> Result<Option<WindowId>> {
    if let Some(b) = before {
        let bt = v21.resolve_window(Some(dest_sid.as_str()), Some(b)).await?;
        return Ok(bt.window_id);
    }
    if after.is_none() && index.is_none() {
        return Ok(None);
    }
    let view: SessionView = v21
        .call(
            "session.view",
            &SessionRequest {
                session_id: dest_sid.clone(),
            },
        )
        .await?;
    if let Some(a) = after {
        let at = v21.resolve_window(Some(dest_sid.as_str()), Some(a)).await?;
        let aid = at
            .window_id
            .ok_or_else(|| CliExitError::not_found("window target not found"))?;
        let pos = view.windows.iter().position(|w| w.window_id == aid);
        return Ok(pos.and_then(|i| view.windows.get(i + 1).map(|w| w.window_id.clone())));
    }
    if let Some(idx) = index {
        let remaining: Vec<&WindowId> = view
            .windows
            .iter()
            .map(|w| &w.window_id)
            .filter(|id| moving_wid.is_none_or(|m| *id != m))
            .collect();
        let zero_idx = (idx - 1) as usize;
        return Ok(remaining.get(zero_idx).map(|id| (*id).clone()));
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Block Commands (`block *`)
// ---------------------------------------------------------------------------

pub async fn dispatch_block(v21: &V21Client, action: BlockAction) -> Result<Option<WaitResult>> {
    match action {
        BlockAction::New {
            flavor,
            session,
            label,
            cwd,
            path,
            url,
            panel_config,
            json,
            command,
        } => {
            if let Some(ref l) = label {
                validate_cli_label(l)?;
            }
            let st = v21.resolve_session(session.as_deref()).await?;
            let sid = st
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let explicit_flavor = if flavor == "terminal" && (path.is_some() || url.is_some()) {
                None
            } else {
                Some(flavor.as_str())
            };
            let resolved_flavor =
                resolve_cli_flavor(explicit_flavor, path.as_deref(), url.as_deref());
            let built_panel_config = build_panel_config(
                path.as_deref(),
                url.as_deref(),
                panel_config.as_deref(),
            )?;
            let options = if is_terminal_block("", &resolved_flavor) {
                build_terminal_options(
                    cwd.as_deref(),
                    false,
                    false,
                    is_remote_client(v21),
                    None,
                    false,
                    &[],
                    &command,
                )?
            } else {
                None
            };
            let req = NewBlockRequest {
                session_id: sid,
                flavor: resolved_flavor,
                idempotency_key: Some(new_idempotency_key()),
                label,
                options,
                panel_config: built_panel_config,
                host: None,
            };
            let resp: NewBlockResponse = v21.call("session.new_block", &req).await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
            } else {
                println!("{}", resp.block_id);
            }
            Ok(None)
        }
        BlockAction::SetConfig {
            block,
            session,
            window,
            path,
            url,
            config_json,
            config,
            merge,
            clear,
            json,
        } => {
            // `--json` is the display-mode flag. For one release it still accepts the
            // deprecated `--json='{...}'` payload form, which also implies JSON output.
            let legacy_json_payload = match json.as_deref() {
                None | Some("true") | Some("") => None,
                Some(raw) => Some(raw),
            };
            let json_output = json.is_some()
                || std::env::var("KORE_OUTPUT")
                    .map(|v| v.trim().eq_ignore_ascii_case("json"))
                    .unwrap_or(false);
            if config_json.is_some() && legacy_json_payload.is_some() {
                return Err(CliExitError::usage(
                    "use either --config-json or the deprecated --json='{...}' payload, not both",
                )
                .into());
            }
            let raw_cfg = config_json
                .as_deref()
                .or(legacy_json_payload)
                .or(config.as_deref());
            if !clear && path.is_none() && url.is_none() && raw_cfg.is_none() {
                return Err(CliExitError::usage(
                    "give --path, --url, --config-json, --config, or --clear",
                )
                .into());
            }
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let built_cfg = if clear {
                None
            } else {
                build_panel_config(path.as_deref(), url.as_deref(), raw_cfg)?
            };
            let req = SetBlockConfigRequest {
                session_id: sid,
                block_id: bid.clone(),
                panel_config: built_cfg,
                merge: merge.then_some(true),
            };
            let resp: RevisionResponse = v21.call("session.set_block_config", &req).await?;
            if json_output {
                print_json_pretty(&json!({
                    "block_id": bid,
                    "revision": resp.revision,
                    "panel_config": req.panel_config,
                }))?;
            }
            Ok(None)
        }
        BlockAction::Ls {
            session,
            window,
            all,
            json,
            quiet,
            short,
        } => {
            if all {
                let list: SessionListResponse = v21.call("session.list", &Empty {}).await?;
                let mut all_blocks: Vec<BlockListing> = Vec::new();
                let mut rows: Vec<Vec<String>> = Vec::new();
                for s in &list.sessions {
                    let view: SessionView = v21
                        .call(
                            "session.view",
                            &SessionRequest {
                                session_id: s.session_id.clone(),
                            },
                        )
                        .await?;
                    let bl: ListBlocksResponse = v21
                        .call(
                            "session.list_blocks",
                            &SessionRequest {
                                session_id: s.session_id.clone(),
                            },
                        )
                        .await?;
                    for b in bl.blocks {
                        let win_pos = window_ordinal_label(&view, b.window_id.as_ref());
                        let placement = match b.placement {
                            Placement::Placed => "placed",
                            Placement::Detached => "detached",
                        };
                        let owner = b
                            .owner
                            .as_ref()
                            .map(|c| format_id(c.as_str(), short))
                            .unwrap_or_else(|| "-".into());
                        rows.push(vec![
                            s.label.clone(),
                            win_pos,
                            format_id(b.block_id.as_str(), short),
                            b.flavor.clone(),
                            b.label.clone(),
                            placement.into(),
                            owner,
                            format_panel_config_summary(b.panel_config.as_ref()),
                        ]);
                        all_blocks.push(b);
                    }
                }
                if json {
                    print_json_pretty(&json!({ "blocks": all_blocks }))?;
                    return Ok(None);
                }
                if quiet {
                    for b in &all_blocks {
                        println!("{}", b.block_id);
                    }
                    return Ok(None);
                }
                print!(
                    "{}",
                    format_table(
                        &["SESSION", "WINDOW", "ID", "FLAVOR", "LABEL", "PLACEMENT", "OWNER", "CONFIG"],
                        &rows
                    )
                );
                return Ok(None);
            }

            let (sid, filter_wid) = if let Some(wq) = window.as_deref() {
                let wt = v21.resolve_window(session.as_deref(), Some(wq)).await?;
                let sid = wt
                    .session_id
                    .ok_or_else(|| CliExitError::not_found("session target not found"))?;
                (sid, wt.window_id)
            } else {
                let st = v21.resolve_session(session.as_deref()).await?;
                let sid = st
                    .session_id
                    .ok_or_else(|| CliExitError::not_found("session target not found"))?;
                (sid, None)
            };

            let view: SessionView = v21
                .call(
                    "session.view",
                    &SessionRequest {
                        session_id: sid.clone(),
                    },
                )
                .await?;
            let mut bl: ListBlocksResponse = v21
                .call("session.list_blocks", &SessionRequest { session_id: sid })
                .await?;
            if let Some(ref fwid) = filter_wid {
                bl.blocks.retain(|b| b.window_id.as_ref() == Some(fwid));
            }
            if json {
                print_json_pretty(&serde_json::to_value(&bl)?)?;
                return Ok(None);
            }
            if quiet {
                for b in &bl.blocks {
                    println!("{}", b.block_id);
                }
                return Ok(None);
            }
            let rows: Vec<Vec<String>> = bl
                .blocks
                .iter()
                .map(|b| {
                    let win_pos = window_ordinal_label(&view, b.window_id.as_ref());
                    let placement = match b.placement {
                        Placement::Placed => "placed",
                        Placement::Detached => "detached",
                    };
                    let owner = b
                        .owner
                        .as_ref()
                        .map(|c| format_id(c.as_str(), short))
                        .unwrap_or_else(|| "-".into());
                    vec![
                        win_pos,
                        format_id(b.block_id.as_str(), short),
                        b.flavor.clone(),
                        b.label.clone(),
                        placement.into(),
                        owner,
                        format_panel_config_summary(b.panel_config.as_ref()),
                    ]
                })
                .collect();
            print!(
                "{}",
                format_table(&["WINDOW", "ID", "FLAVOR", "LABEL", "PLACEMENT", "OWNER", "CONFIG"], &rows)
            );
            Ok(None)
        }
        BlockAction::Inspect {
            block,
            session,
            window,
            json,
        } => {
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let desc: DescribeBlockResponse = v21
                .call(
                    "session.describe_block",
                    &BlockRequest {
                        session_id: sid.clone(),
                        block_id: bid.clone(),
                    },
                )
                .await?;

            if json {
                let mut out = Map::new();
                out.insert("session_id".into(), json!(sid));
                out.insert("block".into(), serde_json::to_value(&desc.block)?);
                if let Some(api) = desc.api {
                    out.insert("api".into(), serde_json::to_value(&api)?);
                }
                if let Some(ref ch) = desc.command_history {
                    out.insert("command_history".into(), ch.clone());
                    let shell_state = if ch["running_command"].as_str().is_some_and(|s| !s.is_empty()) {
                        "running_command"
                    } else if ch["last_prompt_at"].as_u64().is_some() {
                        "prompt_idle"
                    } else {
                        "unknown"
                    };
                    out.insert("shell_state".into(), json!(shell_state));
                }
                // Live foreground process + listening ports + client telemetry.
                let method_req = |m: &str| BlockMethodRequest {
                    session_id: sid.clone(),
                    block_id: bid.clone(),
                    method: m.into(),
                    args: None,
                    client_seq: None,
                };
                if let Ok(proc_resp) = v21
                    .call_raw(
                        "block.method",
                        Some(&serde_json::to_value(method_req("process"))?),
                        CliCommand::BlockCall,
                    )
                    .await
                {
                    out.insert("foreground_process".into(), proc_resp);
                }
                if let Ok(ports_resp) = v21
                    .call_raw(
                        "block.method",
                        Some(&serde_json::to_value(method_req("ports"))?),
                        CliCommand::BlockCall,
                    )
                    .await
                {
                    let ports: Vec<u64> = ports_resp["ports"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|p| p["port"].as_u64()).collect())
                        .unwrap_or_default();
                    out.insert("listening_ports".into(), json!(ports));
                }
                let tpath = format!("/api/v2/blocks/{}/telemetry", pct_encode_uri(bid.as_str()));
                if let Ok(tresp) = v21.raw_client().api("GET", &tpath, None).await {
                    if !tresp["telemetry"].is_null() {
                        out.insert("telemetry".into(), tresp["telemetry"].clone());
                    }
                }
                print_json_pretty(&Value::Object(out))?;
                return Ok(None);
            }

            let b = &desc.block;
            let placement = match b.placement {
                Placement::Placed => "placed",
                Placement::Detached => "detached",
            };
            let method_count = desc.api.as_ref().map(|a| a.methods.len()).unwrap_or(0);
            let event_count = desc.api.as_ref().map(|a| a.events.len()).unwrap_or(0);
            println!("block: {}", b.block_id);
            println!("session: {sid}");
            println!("label: {}", b.label);
            println!("creator: {}", b.creator_name);
            println!("flavor: {}", b.flavor);
            if let Some(ref cfg) = b.panel_config {
                println!(
                    "panel_config: {}",
                    serde_json::to_string(cfg).unwrap_or_default()
                );
            }
            println!("host: {}", b.host_id.0);
            println!("placement: {placement}");
            println!(
                "owner: {}",
                b.owner.as_ref().map(|c| c.as_str()).unwrap_or("-")
            );
            println!(
                "window: {}",
                b.window_id.as_ref().map(|w| w.as_str()).unwrap_or("-")
            );
            println!("methods: {method_count}");
            println!("events: {event_count}");
            if let Some(ref api) = desc.api {
                if !api.methods.is_empty() {
                    println!();
                    let mut rows = Vec::new();
                    for (mname, mspec) in &api.methods {
                        rows.push(vec![
                            mname.clone(),
                            mspec.description.clone().unwrap_or_default(),
                        ]);
                        for act in &mspec.actions {
                            rows.push(vec![
                                format!("  action {}", act.name),
                                act.title.clone(),
                            ]);
                        }
                    }
                    print!("{}", format_table(&["METHOD", "DESCRIPTION"], &rows));
                }
                if !api.events.is_empty() {
                    println!();
                    let rows: Vec<Vec<String>> =
                        api.events.keys().map(|e| vec![e.clone()]).collect();
                    print!("{}", format_table(&["EVENT"], &rows));
                }
            }
            Ok(None)
        }
        BlockAction::Commands {
            block,
            session,
            window,
            json,
        } => {
            cmd_block_commands(v21, block, session, window, json).await?;
            Ok(None)
        }
        BlockAction::Verify {
            block,
            session,
            window,
            json,
        } => {
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let path = format!("/api/v2/blocks/{}/verify", pct_encode_uri(bid.as_str()));
            let resp = v21
                .raw_client()
                .api("POST", &path, Some(&json!({})))
                .await?;
            let verified = resp["verified"].as_bool().unwrap_or(false);
            if json {
                print_json_pretty(&resp)?;
            } else if verified {
                println!("verified: {bid}");
            } else {
                let hint = resp["hint"]
                    .as_str()
                    .or_else(|| resp["verify"]["hint"].as_str())
                    .unwrap_or("panel verification failed");
                let diag = resp["verify"]["diagnostics"].clone();
                eprintln!("verify failed: {bid}: {hint}");
                if !diag.is_null() {
                    eprintln!("diagnostics: {}", diag);
                }
            }
            if verified {
                Ok(None)
            } else {
                let hint = resp["hint"]
                    .as_str()
                    .or_else(|| resp["verify"]["hint"].as_str())
                    .unwrap_or("panel verification failed");
                Err(CliExitError::verify(format!("verify failed for {bid}: {hint}")).into())
            }
        }
        BlockAction::Focus {
            block,
            session,
            window,
        } => {
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let _: Value = v21
                .call(
                    "session.focus_block",
                    &BlockRequest {
                        session_id: sid,
                        block_id: bid,
                    },
                )
                .await?;
            Ok(None)
        }
        BlockAction::Types { json } => {
            let resp: BlockCreatorListResponse = v21.call("block_creator.list", &Empty {}).await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
                return Ok(None);
            }
            let mut rows = Vec::new();
            for c in &resp.creators {
                for f in &c.flavors {
                    rows.push(vec![
                        c.name.clone(),
                        f.flavor.clone(),
                        f.title.clone(),
                        f.description.clone(),
                    ]);
                }
            }
            print!(
                "{}",
                format_table(&["CREATOR", "FLAVOR", "TITLE", "DESCRIPTION"], &rows)
            );
            Ok(None)
        }
        BlockAction::Rename {
            args,
            session,
            window,
        } => {
            let (blk_q, label) = match args.as_slice() {
                [lbl] => (None, lbl.as_str()),
                [b, lbl] => (Some(b.as_str()), lbl.as_str()),
                _ => return Err(CliExitError::usage("expected [BLOCK] LABEL").into()),
            };
            validate_cli_label(label)?;
            let bt = v21
                .resolve_block(session.as_deref(), window.as_deref(), blk_q)
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let _: Value = v21
                .call(
                    "session.set_block_label",
                    &SetBlockLabelRequest {
                        session_id: sid,
                        block_id: bid,
                        label: Some(label.to_string()),
                    },
                )
                .await?;
            Ok(None)
        }
        BlockAction::Close {
            blocks,
            session,
            window,
            dry_run,
        } => {
            if dry_run {
                dry_run_block_close(v21, &blocks, session.as_deref(), window.as_deref()).await?;
            } else {
                cmd_block_kill(v21, &blocks, session.as_deref(), window.as_deref()).await?;
            }
            Ok(None)
        }
        BlockAction::Float {
            block,
            session,
            window,
            bounds,
            x,
            y,
            width,
            height,
            json,
        } => {
            let rect = parse_float_bounds(bounds.as_deref(), x, y, width, height)?;
            let bi = BoundsInput::Array(rect);
            bi.validate()
                .map_err(|msg| CliExitError::usage(format!("invalid floating bounds: {msg}")))?;
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let resp: LayerResponse = v21
                .call(
                    "session.float_block",
                    &FloatBlockRequest {
                        session_id: sid,
                        block_id: bid,
                        bounds: bi,
                    },
                )
                .await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
            } else {
                println!("{}", resp.layer_id);
            }
            Ok(None)
        }
        BlockAction::Unfloat {
            block,
            session,
            window,
            anchor,
            split,
            ratio,
            json,
        } => {
            let (direction, side, ratio_f) = parse_split_dir_and_ratio(&split, ratio)?;
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;

            let anchor_id = if let Some(aq) = anchor.as_deref() {
                let at = v21
                    .resolve_block(Some(sid.as_str()), window.as_deref(), Some(aq))
                    .await?;
                at.block_id
                    .ok_or_else(|| CliExitError::not_found("anchor block not found"))?
            } else {
                let view: SessionView = v21
                    .call(
                        "session.view",
                        &SessionRequest {
                            session_id: sid.clone(),
                        },
                    )
                    .await?;
                let win = bt
                    .window_id
                    .as_ref()
                    .and_then(|wid| view.windows.iter().find(|w| &w.window_id == wid))
                    .or_else(|| {
                        view.windows.iter().find(|w| {
                            w.layers
                                .iter()
                                .any(|l| l.blocks.iter().any(|b| b.block_id == bid))
                        })
                    })
                    .ok_or_else(|| CliExitError::not_found("block is not placed in any window"))?;
                win.layers
                    .iter()
                    .filter(|l| l.kind == LayerKind::Tiled)
                    .flat_map(|l| l.blocks.iter())
                    .find(|b| b.block_id != bid)
                    .map(|b| b.block_id.clone())
                    .ok_or_else(|| {
                        CliExitError::runtime(
                            "no tiled anchor block available in window to unfloat beside; specify --anchor",
                        )
                    })?
            };

            let resp: MoveBlockResponse = v21
                .call(
                    "session.move_block",
                    &MoveBlockRequest {
                        session_id: sid,
                        block_id: bid,
                        anchor_block_id: anchor_id,
                        direction: Some(direction),
                        ratio: Some(ratio_f),
                        side: Some(side),
                    },
                )
                .await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
            }
            Ok(None)
        }
        BlockAction::Detach {
            block,
            session,
            window,
        } => {
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let _: Value = v21
                .call(
                    "session.detach_block",
                    &BlockRequest {
                        session_id: sid,
                        block_id: bid,
                    },
                )
                .await?;
            Ok(None)
        }
        BlockAction::Attach {
            block,
            session,
            window,
            anchor,
            split,
            ratio,
            json,
        } => {
            let (direction, side, ratio_f) = parse_split_dir_and_ratio(&split, ratio)?;
            // Detached blocks are excluded by `-w`, so resolve block at session scope first.
            let bt = v21
                .resolve_block(session.as_deref(), None, Some(&block))
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;

            let anchor_id = if let Some(aq) = anchor.as_deref() {
                let at = v21
                    .resolve_block(Some(sid.as_str()), window.as_deref(), Some(aq))
                    .await?;
                at.block_id
                    .ok_or_else(|| CliExitError::not_found("anchor block not found"))?
            } else {
                let wt = v21
                    .resolve_window(Some(sid.as_str()), window.as_deref())
                    .await?;
                let wid = wt
                    .window_id
                    .ok_or_else(|| CliExitError::not_found("window target not found"))?;
                let view: SessionView = v21
                    .call(
                        "session.view",
                        &SessionRequest {
                            session_id: sid.clone(),
                        },
                    )
                    .await?;
                let win = view
                    .windows
                    .iter()
                    .find(|w| w.window_id == wid)
                    .ok_or_else(|| CliExitError::not_found("window target not found"))?;
                win.focused_block_id
                    .clone()
                    .filter(|id| id != &bid)
                    .or_else(|| {
                        win.layers
                            .iter()
                            .flat_map(|l| l.blocks.iter())
                            .find(|b| b.block_id != bid)
                            .map(|b| b.block_id.clone())
                    })
                    .ok_or_else(|| {
                        CliExitError::runtime("no anchor block in target window to attach beside")
                    })?
            };

            let resp: MoveBlockResponse = v21
                .call(
                    "session.move_block",
                    &MoveBlockRequest {
                        session_id: sid,
                        block_id: bid,
                        anchor_block_id: anchor_id,
                        direction: Some(direction),
                        ratio: Some(ratio_f),
                        side: Some(side),
                    },
                )
                .await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
            }
            Ok(None)
        }
        BlockAction::Call {
            method,
            args,
            block,
            session,
            window,
        } => {
            // Rex validates JSON argument BEFORE contacting the server (exit 2).
            let parsed_args = match args.as_deref() {
                Some(raw) => Some(read_json_arg(raw)?),
                None => None,
            };
            let bt = v21
                .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;

            // Validate method against `session.describe_block` api.methods (Rex exact exit 1 message).
            let desc: DescribeBlockResponse = v21
                .call(
                    "session.describe_block",
                    &BlockRequest {
                        session_id: sid.clone(),
                        block_id: bid.clone(),
                    },
                )
                .await?;
            if let Some(ref api) = desc.api {
                if !api.methods.contains_key(&method) {
                    let available: Vec<&str> = api.methods.keys().map(String::as_str).collect();
                    return Err(CliExitError::runtime(format!(
                        "block {} has no method {:?}; methods: {}",
                        short_id(bid.as_str()),
                        method,
                        available.join(", ")
                    ))
                    .into());
                }
            }

            let req = BlockMethodRequest {
                session_id: sid,
                block_id: bid,
                method,
                args: parsed_args,
                client_seq: None,
            };
            let payload = serde_json::to_value(&req)?;
            let resp = v21
                .call_raw("block.method", Some(&payload), CliCommand::BlockCall)
                .await?;
            print_json_tty_aware(&resp)?;
            Ok(None)
        }
        BlockAction::Send(args) => {
            cmd_send(v21, args).await?;
            Ok(None)
        }
        BlockAction::SendKey(args) => {
            cmd_send_key(v21, args).await?;
            Ok(None)
        }
        BlockAction::Capture(args) => {
            cmd_capture(v21, args).await?;
            Ok(None)
        }
        BlockAction::Zoom(args) => {
            cmd_zoom(v21, args).await?;
            Ok(None)
        }
        BlockAction::Move(args) => {
            cmd_move(v21, args).await?;
            Ok(None)
        }
        BlockAction::Swap(args) => {
            cmd_swap(v21, args).await?;
            Ok(None)
        }
        BlockAction::Stream {
            block,
            data_ref,
            session,
            window,
        } => {
            cmd_block_stream(
                v21,
                &block,
                data_ref.as_deref(),
                session.as_deref(),
                window.as_deref(),
            )
            .await?;
            Ok(None)
        }
    }
}

async fn cmd_block_commands(
    v21: &V21Client,
    block: Option<String>,
    session: Option<String>,
    window: Option<String>,
    json: bool,
) -> Result<()> {
    let bt = v21
        .resolve_block_opt_explicit(session.as_deref(), window.as_deref(), block.as_deref())
        .await?;
    let sid = bt
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = bt
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;
    let req = BlockMethodRequest {
        session_id: sid,
        block_id: bid.clone(),
        method: "command_history".into(),
        args: None,
        client_seq: None,
    };
    let resp = v21
        .call_raw(
            "block.method",
            Some(&serde_json::to_value(&req)?),
            CliCommand::BlockCall,
        )
        .await?;
    let commands: Vec<Value> = resp
        .get("commands")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if json || env_json_requested() {
        print_json_pretty(&json!({
            "ok": true,
            "block_id": bid,
            "commands": commands,
            "untrusted": true,
            "trust": "untrusted_terminal_output",
        }))?;
        return Ok(());
    }
    if commands.is_empty() {
        println!("no commands recorded");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = commands
        .iter()
        .map(|rec| {
            let index = rec["index"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "-".into());
            let command = sanitize_untrusted_text(rec["command"].as_str().unwrap_or(""));
            let running = rec["running"].as_bool().unwrap_or(false);
            let exit = match rec["exit_code"].as_i64() {
                Some(code) => code.to_string(),
                None if running => "running".into(),
                None => "-".into(),
            };
            let duration = match rec["duration_ms"].as_u64() {
                Some(ms) => format!("{ms}ms"),
                None if running => "running".into(),
                None => "-".into(),
            };
            vec![index, command, exit, duration]
        })
        .collect();
    print!(
        "{}",
        format_table(&["INDEX", "COMMAND", "EXIT", "DURATION"], &rows)
    );
    Ok(())
}

async fn cmd_block_stream(
    v21: &V21Client,
    block: &str,
    data_ref: Option<&str>,
    session: Option<&str>,
    window: Option<&str>,
) -> Result<()> {
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let bt = v21.resolve_block(session, window, Some(block)).await?;
    let sid = bt
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = bt
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;
    let ref_id = data_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("pty");

    let mut ctrl = v21.ws_connect().await?;
    let _: SessionAttachResponse = ctrl
        .request(
            "session.attach",
            &SessionRequest {
                session_id: sid.clone(),
            },
        )
        .await?;
    let connect_resp: Value = ctrl
        .request(
            "data.connect",
            &json!({
                "session_id": sid,
                "block_id": bid,
                "data_ref_id": ref_id,
                "subprotocol": "rex.data.bytes.v1",
            }),
        )
        .await?;
    let ticket = connect_resp["ticket"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliExitError::runtime("data.connect response missing ticket"))?;

    let (_sink, mut stream) =
        crate::ws::connect_data_ws(v21.raw_client(), ticket, Some("rex.data.bytes.v1")).await?;
    let mut stdout = io::stdout();

    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        tokio::select! {
            _ = sigint.recv() => {
                return Err(CliExitError::interrupted("interrupted").into());
            }
            next = stream.next() => {
                match next {
                    Some(Ok(WsMsg::Binary(bin))) => {
                        if !bin.is_empty() {
                            stdout.write_all(&bin)?;
                            stdout.flush()?;
                        }
                    }
                    Some(Ok(WsMsg::Text(txt))) => {
                        if !txt.is_empty() {
                            stdout.write_all(txt.as_bytes())?;
                            stdout.flush()?;
                        }
                    }
                    Some(Ok(WsMsg::Close(_))) | None => {
                        break;
                    }
                    Some(Err(e)) => {
                        return Err(CliExitError::unreachable(format!("data stream error: {e}")).into());
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn parse_float_bounds(
    bounds: Option<&str>,
    x: Option<f64>,
    y: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<[f64; 4]> {
    if let Some(raw) = bounds {
        let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            return Err(CliExitError::usage(
                "--bounds must be four comma-separated numbers `x,y,w,h`",
            )
            .into());
        }
        let mut arr = [0.0f64; 4];
        for (i, p) in parts.iter().enumerate() {
            arr[i] = p.parse::<f64>().map_err(|_| {
                CliExitError::usage(format!("invalid float {p:?} in --bounds"))
            })?;
        }
        return Ok(arr);
    }
    Ok([
        x.unwrap_or(0.15),
        y.unwrap_or(0.15),
        width.unwrap_or(0.70),
        height.unwrap_or(0.70),
    ])
}

fn window_ordinal_label(view: &SessionView, wid: Option<&WindowId>) -> String {
    let Some(wid) = wid else {
        return "-".into();
    };
    view.windows
        .iter()
        .position(|w| &w.window_id == wid)
        .map(|i| (i + 1).to_string())
        .unwrap_or_else(|| "-".into())
}

// ---------------------------------------------------------------------------
// Top-Level Pane & Layout Controls (`run`, `split`, `focus`, `zoom`, `move`, `swap`, `resize`)
// ---------------------------------------------------------------------------

pub async fn cmd_run(v21: &V21Client, args: RunArgs) -> Result<WaitResult> {
    if let Some(ref lbl) = args.label {
        validate_cli_label(lbl)?;
    }
    let wait_dur = match args.wait_timeout.as_deref() {
        Some(raw) => Some(crate::exit::parse_duration(raw)?),
        None => None,
    };
    let split_params = match args.split.as_deref() {
        Some(dir_raw) => Some(parse_split_dir_and_ratio(dir_raw, args.ratio)?),
        None => None,
    };
    // When `--wait` without `--keep-open` is used, mark ephemeral so it cleans up cleanly.
    // If `--output` is also requested, keep the block open briefly until output is captured,
    // then explicitly close it right after capture.
    let ephemeral = args.wait && !args.keep_open;
    let keep_open_effective = args.keep_open || (args.wait && args.output);
    let eff_focus = effective_focus(args.focus);
    let options = build_terminal_options(
        args.cwd.as_deref(),
        keep_open_effective,
        ephemeral,
        is_remote_client(v21),
        args.shell.as_deref(),
        args.interactive,
        &args.env,
        &args.command,
    )?;

    let block_spec = BlockSpec {
        flavor: TERMINAL_SHELL_FLAVOR.to_string(),
        label: args.label,
        options,
        panel_config: None,
        host: None,
    };

    let (created_sid, created_block_id, mut wait_conn) =
        if let Some((direction, side, ratio)) = split_params {
            let anchor = v21
                .resolve_block_opt_explicit(
                    args.session.as_deref(),
                    args.window.as_deref(),
                    args.block.as_deref(),
                )
                .await?;
            let sid = anchor
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let aid = anchor
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let mut ws_conn = if args.wait && v21.raw_client().default_node.is_none() {
                let mut conn = v21.ws_connect().await?;
                let _: SessionAttachResponse = conn
                    .request(
                        "session.attach",
                        &SessionRequest {
                            session_id: sid.clone(),
                        },
                    )
                    .await?;
                Some(conn)
            } else {
                None
            };
            let req = NewSplitRequest {
                session_id: sid.clone(),
                anchor_id: Some(AnyId(aid.0)),
                direction,
                side,
                layout: Some(LayoutSpec::Block(block_spec)),
                ratio: Some(ratio),
                focus: Some(eff_focus),
                idempotency_key: Some(new_idempotency_key()),
                window_id: None,
                flavor: None,
                panel_config: None,
                label: None,
            };
            let resp: NewSplitResponse = if let Some(ref mut conn) = ws_conn {
                conn.request("session.new_split", &req).await?
            } else {
                v21.call("session.new_split", &req).await?
            };
            let bid = resp
                .block_ids
                .first()
                .cloned()
                .ok_or_else(|| CliExitError::runtime("session.new_split returned no block_id"))?;
            if args.json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
            } else if !args.output {
                println!("{bid}");
            }
            let _ = io::stdout().flush();
            (sid, bid, ws_conn)
        } else {
            let st = v21.resolve_session(args.session.as_deref()).await?;
            let sid = st
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let mut ws_conn = if args.wait && v21.raw_client().default_node.is_none() {
                let mut conn = v21.ws_connect().await?;
                let _: SessionAttachResponse = conn
                    .request(
                        "session.attach",
                        &SessionRequest {
                            session_id: sid.clone(),
                        },
                    )
                    .await?;
                Some(conn)
            } else {
                None
            };
            let req = NewWindowRequest {
                session_id: sid.clone(),
                focus: Some(eff_focus),
                idempotency_key: Some(new_idempotency_key()),
                layout: Some(LayoutSpec::Block(block_spec)),
                window_label: None,
                flavor: None,
                panel_config: None,
                label: None,
            };
            let resp: NewWindowResponse = if let Some(ref mut conn) = ws_conn {
                conn.request("session.new_window", &req).await?
            } else {
                v21.call("session.new_window", &req).await?
            };
            let bid = resp
                .block_ids
                .first()
                .cloned()
                .ok_or_else(|| CliExitError::runtime("session.new_window returned no block_id"))?;
            if args.json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
            } else if !args.output {
                println!("{bid}");
            }
            let _ = io::stdout().flush();
            (sid, bid, ws_conn)
        };

    if !args.wait {
        return Ok(WaitResult::from_raw(Some(0)));
    }
    let wait_res = if let Some(ref mut conn) = wait_conn {
        crate::ws::wait_block_on_conn(conn, v21, &created_sid, &created_block_id, wait_dur).await
    } else {
        crate::ws::wait_block_v21(v21, &created_sid, &created_block_id, wait_dur).await
    };
    match wait_res {
        Ok(outcome) => {
            if args.output {
                let cap_req = BlockMethodRequest {
                    session_id: created_sid.clone(),
                    block_id: created_block_id.clone(),
                    method: "format".into(),
                    args: Some(json!({ "format": "text", "trim": true, "unwrap": false })),
                    client_seq: None,
                };
                if let Ok(val) = v21
                    .call_raw(
                        "block.method",
                        Some(&serde_json::to_value(&cap_req)?),
                        CliCommand::BlockCall,
                    )
                    .await
                {
                    let txt = fetch_all_format_chunks(v21, &created_sid, &created_block_id, val)
                        .await
                        .unwrap_or_default();
                    if !txt.is_empty() {
                        if txt.ends_with('\n') {
                            print!("{txt}");
                        } else {
                            println!("{txt}");
                        }
                        let _ = io::stdout().flush();
                    }
                }
            }
            if ephemeral && keep_open_effective {
                let _ = v21
                    .call::<BlockCloseRequest, Value>(
                        "block.close",
                        &BlockCloseRequest {
                            session_id: created_sid,
                            block_id: Some(created_block_id),
                            window_id: None,
                            keep_last: None,
                            undoable: Some(false),
                        },
                    )
                    .await;
            }
            Ok(outcome)
        }
        Err(err) => {
            // Clean up ephemeral block on Ctrl-C / timeout so no orphan child lingers.
            if ephemeral {
                let _ = v21
                    .call::<BlockCloseRequest, Value>(
                        "block.close",
                        &BlockCloseRequest {
                            session_id: created_sid,
                            block_id: Some(created_block_id),
                            window_id: None,
                            keep_last: None,
                            undoable: Some(false),
                        },
                    )
                    .await;
            }
            Err(err)
        }
    }
}

pub async fn cmd_split(v21: &V21Client, args: V21SplitArgs) -> Result<WaitResult> {
    if let Some(ref lbl) = args.label {
        validate_cli_label(lbl)?;
    }
    let (direction, side, ratio) = parse_split_dir_and_ratio(&args.split, args.ratio)?;
    let flavor = resolve_cli_flavor(
        args.flavor.as_deref(),
        args.path.as_deref(),
        args.url.as_deref(),
    );
    let panel_config = build_panel_config(
        args.path.as_deref(),
        args.url.as_deref(),
        args.panel_config.as_deref(),
    )?;
    let ephemeral = args.wait && !args.keep_open;
    let options = if is_terminal_block("", &flavor) {
        build_terminal_options(
            args.cwd.as_deref(),
            args.keep_open,
            ephemeral,
            is_remote_client(v21),
            args.shell.as_deref(),
            args.interactive,
            &args.env,
            &args.command,
        )?
    } else {
        None
    };

    let anchor = v21
        .resolve_block_opt_explicit(
            args.session.as_deref(),
            args.window.as_deref(),
            args.block.as_deref(),
        )
        .await?;
    let sid = anchor
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let aid = anchor
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;

    let mut ws_conn = if args.wait && v21.raw_client().default_node.is_none() {
        let mut conn = v21.ws_connect().await?;
        let _: SessionAttachResponse = conn
            .request(
                "session.attach",
                &SessionRequest {
                    session_id: sid.clone(),
                },
            )
            .await?;
        Some(conn)
    } else {
        None
    };

    let req = NewSplitRequest {
        session_id: sid.clone(),
        anchor_id: Some(AnyId(aid.0)),
        direction,
        side,
        layout: Some(LayoutSpec::Block(BlockSpec {
            flavor,
            label: args.label,
            options,
            panel_config,
            host: None,
        })),
        ratio: Some(ratio),
        focus: Some(effective_focus(args.focus)),
        idempotency_key: Some(new_idempotency_key()),
        window_id: None,
        flavor: None,
        panel_config: None,
        label: None,
    };
    let resp: NewSplitResponse = if let Some(ref mut conn) = ws_conn {
        conn.request("session.new_split", &req).await?
    } else {
        v21.call("session.new_split", &req).await?
    };
    let bid = resp
        .block_ids
        .first()
        .cloned()
        .ok_or_else(|| CliExitError::runtime("session.new_split returned no block_id"))?;
    if args.json {
        print_json_pretty(&serde_json::to_value(&resp)?)?;
    } else {
        println!("{bid}");
    }
    let _ = io::stdout().flush();

    if !args.wait {
        return Ok(WaitResult::from_raw(Some(0)));
    }
    if let Some(ref mut conn) = ws_conn {
        crate::ws::wait_block_on_conn(conn, v21, &sid, &bid, None).await
    } else {
        crate::ws::wait_block_v21(v21, &sid, &bid, None).await
    }
}

pub async fn cmd_focus(v21: &V21Client, args: V21FocusArgs) -> Result<()> {
    validate_cli_target(&args.target)?;
    let lower = args.target.trim().to_ascii_lowercase();
    let wrap = if args.wrap { Some(true) } else { None };
    match lower.as_str() {
        "left" | "right" | "up" | "down" => {
            let st = v21.resolve_session(args.session.as_deref()).await?;
            let sid = st
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let direction = match lower.as_str() {
                "left" => FocusDirection::Left,
                "right" => FocusDirection::Right,
                "up" => FocusDirection::Up,
                _ => FocusDirection::Down,
            };
            let _: Value = v21
                .call(
                    "session.focus_direction",
                    &FocusDirectionRequest {
                        session_id: sid,
                        direction,
                        wrap,
                    },
                )
                .await?;
            return Ok(());
        }
        "next" | "prev" | "previous" => {
            let st = v21.resolve_session(args.session.as_deref()).await?;
            let sid = st
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let method = if lower == "next" {
                "session.focus_next_pane"
            } else {
                "session.focus_previous_pane"
            };
            let _: Value = v21
                .call(
                    method,
                    &WrapRequest {
                        session_id: sid,
                        wrap,
                    },
                )
                .await?;
            return Ok(());
        }
        _ => {}
    }

    let resolved = v21
        .resolve_focus_target(
            args.session.as_deref(),
            args.window.as_deref(),
            &args.target,
        )
        .await?;
    let sid = resolved
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    if let Some(bid) = resolved.block_id {
        let _: Value = v21
            .call(
                "session.focus_block",
                &BlockRequest {
                    session_id: sid,
                    block_id: bid,
                },
            )
            .await?;
    } else if let Some(wid) = resolved.window_id {
        let _: Value = v21
            .call(
                "session.focus_window",
                &FocusWindowRequest {
                    session_id: sid,
                    window_id: wid,
                },
            )
            .await?;
    } else {
        return Err(CliExitError::not_found("block or window target not found").into());
    }
    Ok(())
}

pub async fn cmd_zoom(v21: &V21Client, args: V21ZoomArgs) -> Result<()> {
    if args.on && args.off {
        return Err(CliExitError::usage("cannot specify both --on and --off").into());
    }
    if args.target.is_some() && args.block.is_some() {
        return Err(CliExitError::usage("specify block either positionally or with -b/--block").into());
    }
    let query = args.block.as_deref().or(args.target.as_deref());
    let bt = v21
        .resolve_block(args.session.as_deref(), args.window.as_deref(), query)
        .await?;
    let sid = bt
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = bt
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;
    let zoom = if args.on {
        Some(true)
    } else if args.off {
        Some(false)
    } else {
        None
    };
    let _: Value = v21
        .call(
            "session.zoom_block",
            &ZoomBlockRequest {
                session_id: sid,
                block_id: Some(bid),
                window_id: None,
                zoom,
            },
        )
        .await?;
    Ok(())
}

pub async fn cmd_move(v21: &V21Client, args: V21MoveArgs) -> Result<()> {
    let (block_q, dir_raw, anchor_q) = match args.args.as_slice() {
        [dir, anchor] => (None, dir.as_str(), anchor.as_str()),
        [blk, dir, anchor] => (Some(blk.as_str()), dir.as_str(), anchor.as_str()),
        _ => return Err(CliExitError::usage("expected [BLOCK] DIRECTION ANCHOR").into()),
    };
    let (direction, side, ratio) = parse_split_dir_and_ratio(dir_raw, args.ratio)?;
    let src = v21
        .resolve_block_opt_explicit(args.session.as_deref(), args.window.as_deref(), block_q)
        .await?;
    let dst = v21
        .resolve_block_opt_explicit(
            args.session.as_deref(),
            args.window.as_deref(),
            Some(anchor_q),
        )
        .await?;
    let sid = src
        .session_id
        .clone()
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = src
        .block_id
        .clone()
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;
    let aid = dst
        .block_id
        .clone()
        .ok_or_else(|| CliExitError::not_found("anchor block target not found"))?;
    let _: Value = v21
        .call(
            "session.move_block",
            &MoveBlockRequest {
                session_id: sid,
                block_id: bid,
                anchor_block_id: aid,
                direction: Some(direction),
                ratio: Some(ratio),
                side: Some(side),
            },
        )
        .await?;
    Ok(())
}

pub async fn cmd_swap(v21: &V21Client, args: V21SwapArgs) -> Result<()> {
    let queries = vec![args.block, args.other];
    let resolved = v21
        .resolve_blocks_explicit(args.session.as_deref(), args.window.as_deref(), &queries)
        .await?;
    let a = &resolved[0];
    let b = &resolved[1];
    let sid = a
        .session_id
        .clone()
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid_a = a
        .block_id
        .clone()
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;
    let bid_b = b
        .block_id
        .clone()
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;
    let _: Value = v21
        .call(
            "session.swap_blocks",
            &SwapBlocksRequest {
                session_id: sid,
                block_id: bid_a,
                other_block_id: bid_b,
            },
        )
        .await?;
    Ok(())
}

pub async fn cmd_resize(v21: &V21Client, args: V21ResizeArgs) -> Result<()> {
    if args.target.is_some() && args.block.is_some() {
        return Err(
            CliExitError::usage("specify block either positionally or with -b/--block").into(),
        );
    }
    if let Some(pct) = args.ratio {
        if !(1..=99).contains(&pct) {
            return Err(CliExitError::usage("ratio must be between 1 and 99").into());
        }
    }
    if let Some(d) = args.delta {
        if !d.is_finite() {
            return Err(CliExitError::usage("delta must be a finite number").into());
        }
    }
    let want_axis: Option<(SplitDirection, bool)> = match args.dir.as_deref() {
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "right" | "horizontal" | "h" => Some((SplitDirection::Horizontal, false)),
            "left" => Some((SplitDirection::Horizontal, true)),
            "down" | "below" | "vertical" | "v" => Some((SplitDirection::Vertical, false)),
            "up" | "above" => Some((SplitDirection::Vertical, true)),
            other => {
                return Err(CliExitError::usage(format!(
                    "invalid direction {other:?}; expected left, right, up, down, horizontal, or vertical"
                ))
                .into());
            }
        },
        None => None,
    };

    let query = args.block.as_deref().or(args.target.as_deref());
    let bt = v21
        .resolve_block(args.session.as_deref(), args.window.as_deref(), query)
        .await?;
    let sid = bt
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = bt
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;
    let view: SessionView = v21
        .call(
            "session.view",
            &SessionRequest {
                session_id: sid.clone(),
            },
        )
        .await?;

    let split_info = find_enclosing_split(&view, &bid, want_axis.map(|(d, _)| d))
        .ok_or_else(|| CliExitError::runtime("block is not inside a matching split to resize"))?;

    let new_ratio = if let Some(pct) = args.ratio {
        pct as f64 / 100.0
    } else {
        let raw_delta = args.delta.unwrap_or(0.05);
        let signed = if want_axis.is_some_and(|(_, neg)| neg) {
            -raw_delta
        } else {
            raw_delta
        };
        (split_info.current_ratio + signed).clamp(0.05, 0.95)
    };

    let _: Value = v21
        .call(
            "session.resize_pane",
            &ResizePaneRequest {
                session_id: sid,
                direction: split_info.direction,
                before_block_id: split_info.before_block_id,
                after_block_id: split_info.after_block_id,
                ratio: new_ratio,
            },
        )
        .await?;
    Ok(())
}

struct SplitMatch {
    direction: SplitDirection,
    before_block_id: BlockId,
    after_block_id: BlockId,
    current_ratio: f64,
}

fn first_leaf_block(node: &ViewLayoutNode) -> Option<BlockId> {
    if let Some(ref bid) = node.block_id {
        return Some(bid.clone());
    }
    if let Some(ref sp) = node.split {
        return first_leaf_block(&sp.before).or_else(|| first_leaf_block(&sp.after));
    }
    None
}

fn walk_split_for_block(
    node: &ViewLayoutNode,
    target: &BlockId,
    want_dir: Option<SplitDirection>,
) -> Option<(bool, Option<SplitMatch>)> {
    if let Some(ref bid) = node.block_id {
        return Some((bid == target, None));
    }
    let sp = node.split.as_ref()?;
    let (in_before, m_before) = walk_split_for_block(&sp.before, target, want_dir).unwrap_or((false, None));
    let (in_after, m_after) = walk_split_for_block(&sp.after, target, want_dir).unwrap_or((false, None));
    if !in_before && !in_after {
        return Some((false, None));
    }
    if let Some(inner) = m_before.or(m_after) {
        return Some((true, Some(inner)));
    }
    if want_dir.is_none_or(|d| d == sp.direction) {
        if let (Some(b), Some(a)) = (first_leaf_block(&sp.before), first_leaf_block(&sp.after)) {
            return Some((
                true,
                Some(SplitMatch {
                    direction: sp.direction,
                    before_block_id: b,
                    after_block_id: a,
                    current_ratio: sp.ratio,
                }),
            ));
        }
    }
    Some((true, None))
}

fn find_enclosing_split(
    view: &SessionView,
    target: &BlockId,
    want_dir: Option<SplitDirection>,
) -> Option<SplitMatch> {
    for w in &view.windows {
        for l in &w.layers {
            if let Some(ref layout) = l.layout {
                if let Some((true, Some(m))) = walk_split_for_block(layout, target, want_dir) {
                    return Some(m);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Terminal I/O Commands (`send`, `send-key`, `capture`)
// ---------------------------------------------------------------------------

pub async fn cmd_send(v21: &V21Client, args: SendArgs) -> Result<()> {
    let text = match args.text {
        Some(t) => t,
        None => {
            if io::stdin().is_terminal() {
                return Err(CliExitError::usage(
                    "no text provided (pass TEXT as an argument or pipe via stdin)",
                )
                .into());
            }
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .context("read stdin for kore send")?;
            buf
        }
    };

    let bt = v21
        .resolve_block_opt_explicit(
            args.session.as_deref(),
            args.window.as_deref(),
            args.block.as_deref(),
        )
        .await?;
    let sid = bt
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = bt
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;

    if !text.is_empty() || !args.enter {
        let req = BlockEventRequest {
            session_id: sid.clone(),
            block_id: bid.clone(),
            event: InputEvent::paste(text),
            client_seq: None,
        };
        let _: Value = v21.call("block.event", &req).await?;
    }
    if args.enter {
        // Send Enter as a dedicated key event AFTER paste so bracketed-paste applications
        // (Claude / Codex / AGY / vim) actually submit instead of inserting a literal CR.
        let enter_req = BlockEventRequest {
            session_id: sid,
            block_id: bid,
            event: InputEvent {
                kind: "key".into(),
                payload: Some(json!({
                    "key": "enter",
                    "mods": [],
                    "action": "press",
                })),
            },
            client_seq: None,
        };
        let _: Value = v21.call("block.event", &enter_req).await?;
    }
    Ok(())
}

pub async fn cmd_send_key(v21: &V21Client, args: SendKeyArgs) -> Result<()> {
    // Validate ALL keys via the single canonical `crate::send_key::parse_rex_key` parser
    // BEFORE contacting the server (exit 2 on unknown key).
    let mut parsed = Vec::with_capacity(args.keys.len());
    for k in &args.keys {
        parsed.push(crate::send_key::parse_rex_key(k)?);
    }

    let bt = v21
        .resolve_block_opt_explicit(
            args.session.as_deref(),
            args.window.as_deref(),
            args.block.as_deref(),
        )
        .await?;
    let sid = bt
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = bt
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;

    let actions: Vec<&'static str> = match args.action {
        Some(KeyAction::Press) => vec!["press"],
        Some(KeyAction::Release) => vec!["release"],
        Some(KeyAction::Repeat) => vec!["repeat"],
        None => vec!["press", "release"],
    };

    for pk in parsed {
        let mut mods_vec: Vec<&'static str> = Vec::new();
        if pk.mods.shift {
            mods_vec.push("shift");
        }
        if pk.mods.ctrl {
            mods_vec.push("ctrl");
        }
        if pk.mods.alt {
            mods_vec.push("alt");
        }
        if pk.mods.super_key {
            mods_vec.push("super");
        }
        for &act in &actions {
            // Omit pre-encoded `data` so the daemon encodes against live VT mode bits
            // (including DECCKM application cursor keys and Kitty modifiers).
            let mut payload = json!({
                "key": pk.key,
                "mods": mods_vec,
                "action": act,
                "physical": pk.physical,
            });
            if act != "release" {
                if let Some(ref txt) = pk.text {
                    payload["text"] = json!(txt);
                }
            }
            let req = BlockEventRequest {
                session_id: sid.clone(),
                block_id: bid.clone(),
                event: InputEvent {
                    kind: "key".into(),
                    payload: Some(payload),
                },
                client_seq: None,
            };
            let _: Value = v21.call("block.event", &req).await?;
        }
    }
    Ok(())
}

/// Fetch remaining chunks via `block.method("blob_read")` when `format`/`capture`
/// returns `eof: false` with a blob `id`.
async fn fetch_all_format_chunks(
    v21: &V21Client,
    sid: &SessionId,
    bid: &BlockId,
    first: Value,
) -> Result<String> {
    let mut out = first["content"].as_str().unwrap_or("").to_string();
    let mut eof = first["eof"].as_bool().unwrap_or(true);
    let blob_id = first["id"].as_u64();
    let mut pages = 0usize;
    while !eof && pages < 64 {
        let Some(id) = blob_id else { break };
        pages += 1;
        let offset = out.len() as u64;
        let req = BlockMethodRequest {
            session_id: sid.clone(),
            block_id: bid.clone(),
            method: "blob_read".into(),
            args: Some(json!({ "id": id, "offset": offset })),
            client_seq: None,
        };
        let next = v21
            .call_raw(
                "block.method",
                Some(&serde_json::to_value(&req)?),
                CliCommand::BlockCall,
            )
            .await?;
        let chunk = next["content"].as_str().unwrap_or("");
        if chunk.is_empty() {
            break;
        }
        out.push_str(chunk);
        eof = next["eof"].as_bool().unwrap_or(true);
    }
    Ok(out)
}

pub async fn cmd_capture(v21: &V21Client, args: CaptureArgs) -> Result<()> {
    let bt = v21
        .resolve_block_opt_explicit(
            args.session.as_deref(),
            args.window.as_deref(),
            args.block.as_deref(),
        )
        .await?;
    let sid = bt
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let bid = bt
        .block_id
        .ok_or_else(|| CliExitError::not_found("block target not found"))?;

    // `--last-command`: return only the most recent OSC 133 command's output,
    // with an explicit `untrusted: true` marker in JSON output.
    if args.last_command {
        let req = BlockMethodRequest {
            session_id: sid.clone(),
            block_id: bid.clone(),
            method: "command_history".into(),
            args: None,
            client_seq: None,
        };
        let hist = v21
            .call_raw(
                "block.method",
                Some(&serde_json::to_value(&req)?),
                CliCommand::BlockCall,
            )
            .await
            .map_err(|e| {
                if crate::exit::classify_error(&e) == crate::exit::EXIT_NOT_FOUND {
                    CliExitError::runtime(
                        "no command history: shell integration (OSC 133) is not active for this block",
                    )
                    .into()
                } else {
                    e
                }
            })?;
        let cmd_text = hist["last_command"]
            .as_str()
            .or_else(|| hist["running_command"].as_str())
            .unwrap_or("")
            .to_string();
        let exit_code = hist["last_exit_code"].as_i64();
        // Screen-only capture gives the post-command output area without old scrollback.
        let screen_req = BlockMethodRequest {
            session_id: sid.clone(),
            block_id: bid.clone(),
            method: "capture".into(),
            args: Some(json!({ "lines": 200, "screen": true })),
            client_seq: None,
        };
        let cap = v21
            .call_raw(
                "block.method",
                Some(&serde_json::to_value(&screen_req)?),
                CliCommand::BlockCall,
            )
            .await?;
        let output = cap["text"]
            .as_str()
            .or_else(|| cap["content"].as_str())
            .unwrap_or("")
            .to_string();
        // Decide output form: JSON when caller passed `--json` via env KORE_OUTPUT or format
        // `html`/`vt` is not meaningful here; default prints the clean output text.
        let want_json = std::env::var("KORE_OUTPUT")
            .map(|v| v.trim().eq_ignore_ascii_case("json"))
            .unwrap_or(false);
        if want_json {
            print_json_pretty(&json!({
                "block_id": bid,
                "command": cmd_text,
                "exit_code": exit_code,
                "output": output,
                "untrusted": true,
                "trust": "untrusted_terminal_output",
            }))?;
        } else {
            if !cmd_text.is_empty() {
                println!("$ {cmd_text}");
            }
            print!("{output}");
            if !output.ends_with('\n') {
                println!();
            }
        }
        return Ok(());
    }

    let fmt_str = match args.format {
        CaptureFormat::Text => "text",
        CaptureFormat::Html => "html",
        CaptureFormat::Vt => "vt",
    };

    let (method_name, method_args) = if args.screen && args.format == CaptureFormat::Text {
        (
            "capture",
            json!({
                "lines": args.lines.unwrap_or(200),
                "screen": true,
            }),
        )
    } else {
        (
            "format",
            json!({
                "format": fmt_str,
                "trim": args.trim,
                "unwrap": args.unwrap,
            }),
        )
    };

    let method_req = BlockMethodRequest {
        session_id: sid.clone(),
        block_id: bid.clone(),
        method: method_name.into(),
        args: Some(method_args),
        client_seq: None,
    };
    let mut raw_text = match v21
        .call_raw(
            "block.method",
            Some(&serde_json::to_value(&method_req)?),
            CliCommand::BlockCall,
        )
        .await
    {
        Ok(val) => fetch_all_format_chunks(v21, &sid, &bid, val).await?,
        Err(err) if is_not_supported_error(&err) => {
            let resp = v21
                .raw_client()
                .capture(
                    bid.as_str(),
                    v21.raw_client().default_node.as_deref(),
                    fmt_str,
                    args.trim,
                    args.unwrap,
                    Some(args.lines.unwrap_or(10_000)),
                    args.screen,
                )
                .await?;
            let mut txt = resp["text"]
                .as_str()
                .or_else(|| resp["output"].as_str())
                .unwrap_or("")
                .to_string();
            if args.unwrap {
                txt = txt.replace("\r\n", "\n");
            }
            if args.trim {
                let mut lines: Vec<&str> = txt.lines().map(str::trim_end).collect();
                while lines.last().is_some_and(|l| l.is_empty()) {
                    lines.pop();
                }
                txt = lines.join("\n");
            }
            if args.format == CaptureFormat::Html {
                let escaped = txt
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                txt = format!("<pre>{escaped}</pre>");
            }
            txt
        }
        Err(err) => return Err(err),
    };

    if let Some(n) = args.lines {
        let all_lines: Vec<&str> = raw_text.lines().collect();
        if all_lines.len() > n {
            raw_text = all_lines[all_lines.len() - n..].join("\n");
        }
    }

    // Rex invariant: capture output ALWAYS ends with a newline.
    if raw_text.ends_with('\n') {
        print!("{raw_text}");
    } else {
        println!("{raw_text}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Wait & Events (`wait`, `events`)
// ---------------------------------------------------------------------------

pub async fn cmd_wait(v21: &V21Client, args: WaitArgs) -> Result<WaitResult> {
    let wait_dur = match args.wait_for.as_deref() {
        Some(raw) => Some(crate::exit::parse_duration(raw)?),
        None => None,
    };
    let resolved = v21
        .resolve_wait_target(
            args.session.as_deref(),
            args.window.as_deref(),
            &args.target,
        )
        .await?;

    if let Some(bid) = resolved.block_id {
        let sid = resolved
            .session_id
            .ok_or_else(|| CliExitError::not_found("session target not found"))?;
        if args.until_port.is_some()
            || args.until_match.is_some()
            || args.until_prompt
            || args.until_command
        {
            return wait_until_condition(v21, sid.as_str(), bid.as_str(), &args, wait_dur).await;
        }
        let outcome = crate::ws::wait_block_v21(v21, &sid, &bid, wait_dur).await?;
        if args.json {
            if outcome.exit_code == 0 {
                println!("{}", serde_json::to_string(&json!({ "exit_code": 0 }))?);
            } else {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "exit_code": outcome.json_exit_code(),
                        "error": outcome.error_message(),
                    }))?
                );
            }
        }
        return Ok(outcome);
    }

    // Waiting for a window or session to close/be destroyed via WS `kore.control.v2`
    // (or pure REST polling when `-N/--node <peer>` proxies through the local Hub).
    let sid = resolved
        .session_id
        .ok_or_else(|| CliExitError::not_found("target not found"))?;
    let wid = resolved.window_id;
    let mut conn_opt = if v21.raw_client().default_node.is_none() {
        let mut c = v21.ws_connect().await?;
        let _attach: SessionAttachResponse = c
            .request(
                "session.attach",
                &SessionRequest {
                    session_id: sid.clone(),
                },
            )
            .await?;
        Some(c)
    } else {
        None
    };

    let deadline = wait_dur.map(|d| tokio::time::Instant::now() + d);
    let mut poll = tokio::time::interval(if conn_opt.is_some() {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(250)
    });
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        let timeout_fut = async {
            if let Some(dl) = deadline {
                tokio::time::sleep_until(dl).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let ws_ev_fut = async {
            if let Some(ref mut c) = conn_opt {
                c.next_event().await
            } else {
                std::future::pending().await
            }
        };
        tokio::select! {
            _ = sigint.recv() => {
                return Err(CliExitError::interrupted(format!("interrupted while waiting for '{}'", args.target)).into());
            }
            _ = timeout_fut => {
                return Err(CliExitError::runtime(format!(
                    "wait timed out after {:?}: context deadline exceeded",
                    wait_dur.unwrap_or_default()
                )).into());
            }
            _ = poll.tick() => {
                match v21.call::<SessionRequest, SessionView>("session.view", &SessionRequest { session_id: sid.clone() }).await {
                    Ok(view) => {
                        if let Some(ref target_wid) = wid {
                            if !view.windows.iter().any(|w| &w.window_id == target_wid) {
                                if args.json {
                                    println!("{}", serde_json::to_string(&json!({ "window_id": target_wid }))?);
                                }
                                return Ok(WaitResult::from_raw(Some(0)));
                            }
                        }
                    }
                    Err(err) => {
                        // Only treat explicit NotFound/SessionNotFound (exit 3) as destroyed;
                        // propagate unreachable/auth/transient errors instead of returning exit 0!
                        if crate::exit::classify_error(&err) == crate::exit::EXIT_NOT_FOUND {
                            if args.json {
                                println!("{}", serde_json::to_string(&json!({ "session_id": sid }))?);
                            }
                            return Ok(WaitResult::from_raw(Some(0)));
                        }
                        return Err(err);
                    }
                }
            }
            ev = ws_ev_fut => {
                let ev = ev?;
                match ev.payload {
                    Event::SessionDestroyed(ref r) if r.session_id == sid => {
                        if args.json {
                            println!("{}", serde_json::to_string(&json!({ "session_id": r.session_id }))?);
                        }
                        return Ok(WaitResult::from_raw(Some(0)));
                    }
                    Event::SessionEvent(ref env) if env.session_id == sid => {
                        if let SessionEvent::WindowClosed(ref wr) = env.event {
                            if wid.as_ref() == Some(&wr.window_id) {
                                if args.json {
                                    println!("{}", serde_json::to_string(&json!({ "window_id": wr.window_id }))?);
                                }
                                return Ok(WaitResult::from_raw(Some(0)));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Default server-side `block.wait` timeout when `--for` is omitted.
const DEFAULT_BLOCK_WAIT_TIMEOUT_MS: u64 = 30_000;

/// True when a server error means the `block.wait` control method is not
/// available on this server (older daemon).
fn is_block_wait_unsupported(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("code=method_not_found") || msg.contains("code=not_supported")
}

/// True when a server error or client transport error represents a wait timeout.
fn is_wait_timeout_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("code=timeout") || msg.contains("timed out")
}

fn wait_timeout_duration(wait_dur: Option<Duration>) -> Duration {
    wait_dur.unwrap_or_else(|| Duration::from_millis(DEFAULT_BLOCK_WAIT_TIMEOUT_MS))
}

fn wait_timeout_error(effective: Duration) -> anyhow::Error {
    CliExitError::runtime(format!(
        "wait timed out after {:?}: condition not met",
        effective
    ))
    .into()
}

fn wait_response_timed_out(resp: &Value) -> bool {
    resp["timed_out"].as_bool() == Some(true)
        || resp["event"].as_str().is_some_and(|e| {
            e.eq_ignore_ascii_case("timeout") || e.eq_ignore_ascii_case("timed_out")
        })
}

fn emit_wait_prompt_matched(
    bid: &str,
    confidence: &str,
    elapsed_ms: u64,
    json: bool,
) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "matched": "prompt",
                "confidence": confidence,
                "block_id": bid,
                "elapsed_ms": elapsed_ms,
            }))?
        );
    }
    Ok(())
}

/// Sanitize untrusted terminal-derived text for human output so command lines
/// cannot inject terminal escape sequences.
fn sanitize_untrusted_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_control() {
            for escaped in ch.escape_default() {
                out.push(escaped);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn env_json_requested() -> bool {
    std::env::var("KORE_OUTPUT")
        .map(|v| v.trim().eq_ignore_ascii_case("json"))
        .unwrap_or(false)
}

/// Result of probing a block's current prompt state before waiting.
enum PromptProbe {
    /// The block is already idle at a ready prompt with this confidence label.
    Ready(&'static str),
    /// OSC 133 prompt data is present; `block.wait` can observe the next prompt.
    WaitOsc133,
    /// No OSC 133 prompt has been observed (e.g. a shell without integration);
    /// preserve the legacy foreground-idle polling heuristic.
    NoIntegration,
    /// Probe failed; fall through to `block.wait` and let it report errors.
    Unknown,
}

/// Probe whether a block is already idle at a ready prompt, mirroring the
/// daemon's `is_prompt_ready` check (an OSC 133;D without a following 133;A is
/// a finished command awaiting the next prompt, not a ready prompt) and the
/// legacy foreground-idle heuristic for shells without OSC 133.
async fn probe_prompt(v21: &V21Client, sid: &str, bid: &str) -> PromptProbe {
    let sid_owned = kore_proto::object_model::SessionId::new(sid);
    let bid_owned = kore_proto::object_model::BlockId::new(bid);
    let method = |name: &str| BlockMethodRequest {
        session_id: sid_owned.clone(),
        block_id: bid_owned.clone(),
        method: name.into(),
        args: None,
        client_seq: None,
    };
    let req = method("command_history");
    let Ok(req_val) = serde_json::to_value(&req) else {
        return PromptProbe::Unknown;
    };
    let Ok(resp) = v21
        .call_raw("block.method", Some(&req_val), CliCommand::BlockCall)
        .await
    else {
        return PromptProbe::Unknown;
    };
    let running = resp["running_command"].as_str().unwrap_or("");
    let Some(prompt_at) = resp["last_prompt_at"].as_u64() else {
        // No OSC 133 prompt yet: legacy heuristic (no foreground child).
        let preq = method("process");
        let Ok(preq_val) = serde_json::to_value(&preq) else {
            return PromptProbe::NoIntegration;
        };
        let Ok(pr) = v21
            .call_raw("block.method", Some(&preq_val), CliCommand::BlockCall)
            .await
        else {
            return PromptProbe::NoIntegration;
        };
        let fg = pr["foreground"].as_str().unwrap_or("");
        if fg.is_empty() || fg == "bash" || fg == "zsh" || fg == "sh" {
            return PromptProbe::Ready("heuristic");
        }
        return PromptProbe::NoIntegration;
    };
    if !running.is_empty() {
        return PromptProbe::WaitOsc133;
    }
    let last_ended_secs = resp["commands"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .filter_map(|c| c["ended_at_ms"].as_u64())
                .max()
        })
        .map(|ms| ms / 1000);
    match last_ended_secs {
        Some(ended_secs) if prompt_at < ended_secs => PromptProbe::WaitOsc133,
        _ => PromptProbe::Ready("osc133"),
    }
}

/// Invoke `block.wait` with a transport timeout long enough to cover the wait
/// window (the global `--timeout` default is 10s, while event waits may run up
/// to 30s or more).
async fn call_block_wait(
    v21: &V21Client,
    sid: &str,
    bid: &str,
    until: &str,
    wait_dur: Option<Duration>,
) -> Result<Value> {
    let timeout_ms = wait_timeout_duration(wait_dur)
        .as_millis()
        .min(u64::MAX as u128) as u64;
    let effective = Duration::from_millis(timeout_ms);
    let payload = json!({
        "session_id": sid,
        "block_id": bid,
        "until": until,
        "timeout_ms": timeout_ms,
    });
    let request = async {
        let raw = v21.raw_client();
        if raw.timeout >= effective.saturating_add(Duration::from_secs(1)) {
            v21.call_raw("block.wait", Some(&payload), CliCommand::Api)
                .await
        } else {
            let pin = raw.tls_pin.as_ref().map(|p| p.canonical());
            let long_client = crate::client::KoreClient::with_transport(
                raw.base_url.clone(),
                raw.token.clone(),
                raw.default_node.clone(),
                raw.client_target.clone(),
                pin.as_deref(),
                effective + Duration::from_secs(2),
                raw.autostart,
            )
            .map_err(|e| {
                CliExitError::unreachable(format!("prepare block.wait request: {e:#}"))
            })?;
            let long_v21 = V21Client::new(long_client, true);
            long_v21
                .call_raw("block.wait", Some(&payload), CliCommand::Api)
                .await
        }
    };
    match tokio::time::timeout(effective, request).await {
        Ok(result) => result,
        Err(_) => Err(wait_timeout_error(effective)),
    }
}

/// Wait on a block until one of the semantic conditions holds:
/// `--until-port`, `--until-match`, `--until-command` (OSC 133 command
/// completion), or `--until-prompt` (OSC 133 prompt idle, with a
/// silence+foreground heuristic fallback flagged as `confidence: "heuristic"`).
///
/// `--until-prompt` and `--until-command` use the server-side event-driven
/// `block.wait` control method first; `--until-prompt` falls back to the legacy
/// polling loop when an older server answers `method_not_found`, while
/// `--until-command` fails clearly because polling has no command-completion
/// signal.
async fn wait_until_condition(
    v21: &V21Client,
    sid: &str,
    bid: &str,
    args: &WaitArgs,
    wait_dur: Option<Duration>,
) -> Result<WaitResult> {
    let poll = crate::exit::parse_duration(&args.poll).unwrap_or(Duration::from_millis(250));
    let started = tokio::time::Instant::now();
    let deadline = wait_dur.map(|d| started + d);

    // --- Event-driven `block.wait` for a single semantic condition ---
    if args.until_command && args.until_port.is_none() && args.until_match.is_none() {
        let effective = wait_timeout_duration(wait_dur);
        let resp = match call_block_wait(v21, sid, bid, "command_finished", wait_dur).await {
            Ok(resp) => resp,
            Err(err) if is_block_wait_unsupported(&err) => {
                return Err(CliExitError::runtime(
                    "server does not support block.wait; upgrade the server",
                )
                .into());
            }
            Err(err) if is_wait_timeout_error(&err) => return Err(wait_timeout_error(effective)),
            Err(err) => return Err(err),
        };
        if wait_response_timed_out(&resp) {
            return Err(wait_timeout_error(effective));
        }
        let event = resp["event"].as_str().unwrap_or("");
        if event == "block_exited" {
            return Err(CliExitError::runtime(
                "block exited while waiting for a command to finish",
            )
            .into());
        }
        if !event.is_empty() && event != "command_finished" && event != "command" {
            return Err(CliExitError::runtime(format!(
                "block.wait returned unexpected event {event:?} while waiting for a command"
            ))
            .into());
        }
        // Accept the CommandRecord fields at the top level, nested under
        // `record`/`command_record`, or nested under `command` as an object.
        let record = resp.get("record").or_else(|| resp.get("command_record"));
        let object = resp.get("command").filter(|v| v.is_object());
        let command = resp["command"]
            .as_str()
            .or_else(|| object.and_then(|o| o["command"].as_str()))
            .or_else(|| record.and_then(|r| r["command"].as_str()))
            .unwrap_or("")
            .to_string();
        let exit_code = resp["exit_code"]
            .as_i64()
            .or_else(|| object.and_then(|o| o["exit_code"].as_i64()))
            .or_else(|| record.and_then(|r| r["exit_code"].as_i64()));
        let waited_ms = resp["waited_ms"]
            .as_u64()
            .or_else(|| resp["elapsed_ms"].as_u64())
            .unwrap_or_else(|| started.elapsed().as_millis() as u64);
        if args.json {
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "block_id": bid,
                    "event": "command_finished",
                    "command": command,
                    "exit_code": exit_code,
                    "waited_ms": waited_ms,
                    "untrusted": true,
                    "trust": "untrusted_terminal_output",
                }))?
            );
        } else {
            if !command.is_empty() {
                println!("$ {}", sanitize_untrusted_text(&command));
            }
            match exit_code {
                Some(code) => println!("exit code: {code}"),
                None => println!("exit code: unknown"),
            }
        }
        return Ok(WaitResult::from_raw(Some(0)));
    }

    if args.until_prompt
        && !args.until_command
        && args.until_port.is_none()
        && args.until_match.is_none()
    {
        let effective = wait_timeout_duration(wait_dur);
        // Preserve interactive semantics: a block already idle at a ready
        // prompt returns immediately. An OSC 133 prompt is answered by
        // `block.wait` itself (level-triggered server-side); the foreground-idle
        // heuristic is CLI-only, so it returns without a server round trip.
        let mut use_event_wait = true;
        match probe_prompt(v21, sid, bid).await {
            PromptProbe::Ready("heuristic") => {
                emit_wait_prompt_matched(
                    bid,
                    "heuristic",
                    started.elapsed().as_millis() as u64,
                    args.json,
                )?;
                return Ok(WaitResult::from_raw(Some(0)));
            }
            PromptProbe::Ready(_) | PromptProbe::WaitOsc133 => {}
            // Shells without OSC 133 never emit prompt transitions, so the
            // foreground-idle polling loop is the only way to observe readiness.
            PromptProbe::NoIntegration => use_event_wait = false,
            PromptProbe::Unknown => {}
        }
        if use_event_wait {
            match call_block_wait(v21, sid, bid, "prompt", wait_dur).await {
                Ok(resp) => {
                    if wait_response_timed_out(&resp) {
                        return Err(wait_timeout_error(effective));
                    }
                    let event = resp["event"].as_str().unwrap_or("");
                    if !event.is_empty() && !event.starts_with("prompt") {
                        return Err(CliExitError::runtime(format!(
                            "block.wait returned unexpected event {event:?} while waiting for a prompt"
                        ))
                        .into());
                    }
                    let confidence = resp["confidence"]
                        .as_str()
                        .filter(|c| !c.is_empty())
                        .unwrap_or("osc133");
                    let elapsed_ms = resp["elapsed_ms"]
                        .as_u64()
                        .or_else(|| resp["waited_ms"].as_u64())
                        .unwrap_or_else(|| started.elapsed().as_millis() as u64);
                    emit_wait_prompt_matched(bid, confidence, elapsed_ms, args.json)?;
                    return Ok(WaitResult::from_raw(Some(0)));
                }
                Err(err) if is_block_wait_unsupported(&err) => {
                    // Older server: fall through to the legacy polling loop.
                }
                Err(err) if is_wait_timeout_error(&err) => {
                    // The prompt may have become ready right at the deadline.
                    if let PromptProbe::Ready(confidence) = probe_prompt(v21, sid, bid).await {
                        emit_wait_prompt_matched(
                            bid,
                            confidence,
                            started.elapsed().as_millis() as u64,
                            args.json,
                        )?;
                        return Ok(WaitResult::from_raw(Some(0)));
                    }
                    return Err(wait_timeout_error(effective));
                }
                Err(err) => return Err(err),
            }
        }
    }

    // --- Legacy polling loop (--until-port, --until-match, combined
    // conditions, and --until-prompt fallback on older servers) ---
    let sid_owned = kore_proto::object_model::SessionId::new(sid);
    let bid_owned = kore_proto::object_model::BlockId::new(bid);
    let method = |name: &str, a: Option<Value>| BlockMethodRequest {
        session_id: sid_owned.clone(),
        block_id: bid_owned.clone(),
        method: name.into(),
        args: a,
        client_seq: None,
    };
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        // 1) --until-port: scan the block's process tree for a listening TCP port.
        if let Some(port) = args.until_port {
            let req = method("ports", None);
            if let Ok(resp) = v21
                .call_raw(
                    "block.method",
                    Some(&serde_json::to_value(&req)?),
                    CliCommand::BlockCall,
                )
                .await
            {
                let found = resp["ports"]
                    .as_array()
                    .map(|arr| arr.iter().any(|p| p["port"].as_u64() == Some(port as u64)))
                    .unwrap_or(false);
                if found {
                    if args.json {
                        println!("{}", serde_json::to_string(&json!({
                            "matched": "port",
                            "port": port,
                            "block_id": bid,
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                        }))?);
                    }
                    return Ok(WaitResult::from_raw(Some(0)));
                }
            }
        }
        // 2) --until-match: substring on the captured viewport text.
        if let Some(ref needle) = args.until_match {
            let req = method("capture", Some(json!({ "lines": 200, "screen": true })));
            if let Ok(resp) = v21
                .call_raw(
                    "block.method",
                    Some(&serde_json::to_value(&req)?),
                    CliCommand::BlockCall,
                )
                .await
            {
                let text = resp["text"]
                    .as_str()
                    .or_else(|| resp["content"].as_str())
                    .unwrap_or("");
                if text.contains(needle.as_str()) {
                    if args.json {
                        println!("{}", serde_json::to_string(&json!({
                            "matched": "output",
                            "pattern": needle,
                            "block_id": bid,
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                        }))?);
                    }
                    return Ok(WaitResult::from_raw(Some(0)));
                }
            }
        }
        // 3) --until-prompt: OSC 133 prompt idle; heuristic fallback otherwise.
        if args.until_prompt {
            if let PromptProbe::Ready(confidence) = probe_prompt(v21, sid, bid).await {
                emit_wait_prompt_matched(
                    bid,
                    confidence,
                    started.elapsed().as_millis() as u64,
                    args.json,
                )?;
                return Ok(WaitResult::from_raw(Some(0)));
            }
        }
        if let Some(dl) = deadline {
            if tokio::time::Instant::now() >= dl {
                return Err(CliExitError::runtime(format!(
                    "wait timed out after {:?}: condition not met",
                    wait_dur.unwrap_or_default()
                ))
                .into());
            }
        }
        tokio::select! {
            _ = sigint.recv() => {
                return Err(CliExitError::interrupted("interrupted while waiting").into());
            }
            _ = tokio::time::sleep(poll) => {}
        }
    }
}

pub async fn cmd_events(v21: &V21Client, args: EventsArgs) -> Result<()> {
    let mut conn = v21.ws_connect().await?;
    if let Some(sq) = args.session.as_deref() {
        let st = v21.resolve_session(Some(sq)).await?;
        let sid = st
            .session_id
            .ok_or_else(|| CliExitError::not_found("session target not found"))?;
        let _: Value = conn
            .request("session.attach", &SessionRequest { session_id: sid })
            .await?;
    } else {
        let scope = if args.all {
            EventScope::All
        } else {
            EventScope::Session
        };
        let _: Value = conn
            .request(
                "session.attach_all",
                &kore_proto::object_model::AttachAllRequest { event_scope: scope },
            )
            .await?;
    }

    let mut stdout = io::stdout();
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        tokio::select! {
            _ = sigint.recv() => {
                return Err(CliExitError::interrupted("interrupted").into());
            }
            ev = conn.next_event() => {
                let ev = ev?;
                if args.json {
                    writeln!(stdout, "{}", serde_json::to_string(&ev.payload)?)?;
                } else {
                    writeln!(stdout, "{}", format_v21_event_human(&ev.payload))?;
                }
                stdout.flush()?;
            }
        }
    }
}

fn current_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn format_v21_event_human(ev: &Event) -> String {
    let ts = current_hms();
    let v = serde_json::to_value(ev).unwrap_or(Value::Null);
    if v["type"] == "session_event" {
        let sid = v["payload"]["session_id"].as_str().unwrap_or("");
        let inner = &v["payload"]["event"];
        let name = inner["type"].as_str().unwrap_or("event");
        let subj = inner["payload"]["block_id"]
            .as_str()
            .or_else(|| inner["payload"]["window_id"].as_str())
            .unwrap_or(sid);
        return format!(
            "{ts}  {name:<26}  …{}  session …{}",
            short_id(subj),
            short_id(sid)
        );
    }
    let name = v["type"].as_str().unwrap_or("event");
    let subj = v["payload"]["session_id"]
        .as_str()
        .or_else(|| v["payload"]["session"]["session_id"].as_str())
        .or_else(|| v["payload"]["client_id"].as_str())
        .or_else(|| v["payload"]["client"]["client_id"].as_str())
        .unwrap_or("");
    if subj.is_empty() {
        format!("{ts}  {name}")
    } else {
        format!("{ts}  {name:<26}  …{}", short_id(subj))
    }
}

// ---------------------------------------------------------------------------
// Client, Actions & Do (`client *`, `actions`, `do`)
// ---------------------------------------------------------------------------

pub async fn dispatch_client(v21: &V21Client, action: ClientAction) -> Result<()> {
    match action {
        ClientAction::Ls {
            session,
            all,
            json,
            quiet,
            short,
        } => {
            let sid = match session.as_deref() {
                Some(sq) => {
                    let st = v21.resolve_session(Some(sq)).await?;
                    st.session_id
                }
                None => None,
            };
            let resp: ListClientsResponse = v21
                .call(
                    "client.list",
                    &ClientListRequest {
                        kinds: Vec::new(),
                        session_id: sid,
                    },
                )
                .await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
                return Ok(());
            }
            let filtered: Vec<_> = resp
                .clients
                .iter()
                .filter(|c| {
                    all || c.info.as_ref().and_then(|i| i.kind) != Some(ClientKind::Cli)
                })
                .collect();
            if quiet {
                for c in filtered {
                    println!("{}", c.client_id);
                }
                return Ok(());
            }
            let rows: Vec<Vec<String>> = filtered
                .iter()
                .map(|c| {
                    let info = c.info.as_ref();
                    let label = info
                        .and_then(|i| i.label.as_deref())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("-")
                        .to_string();
                    let prog = match (
                        info.and_then(|i| i.name.as_deref()),
                        info.and_then(|i| i.version.as_deref()),
                    ) {
                        (Some(n), Some(v)) => format!("{n} {v}"),
                        (Some(n), None) => n.to_string(),
                        _ => "-".to_string(),
                    };
                    let kind = info
                        .and_then(|i| i.kind)
                        .map(|k| serde_json::to_value(k).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| "other".into()))
                        .unwrap_or_else(|| "-".into());
                    let principal = format!("{} over {}", c.principal.display, c.principal.transport);
                    let age = format_age_rfc3339(&c.connected_at);
                    vec![
                        label,
                        prog,
                        kind,
                        principal,
                        age,
                        format_id(c.client_id.as_str(), short),
                    ]
                })
                .collect();
            print!(
                "{}",
                format_table(&["LABEL", "CLIENT", "KIND", "PRINCIPAL", "AGE", "ID"], &rows)
            );
            Ok(())
        }
        ClientAction::Inspect { client, json } => {
            let ct = v21.resolve_client(client.as_deref()).await?;
            let cid = ct
                .client_id
                .ok_or_else(|| CliExitError::not_found("client target not found"))?;
            let resp: ClientInspectResponse = v21
                .call("client.inspect", &ClientInspectRequest { client_id: cid })
                .await?;
            if json {
                print_json_pretty(&serde_json::to_value(&resp)?)?;
                return Ok(());
            }
            let c = &resp.client;
            let info = c.info.as_ref();
            let label = info
                .and_then(|i| i.label.as_deref())
                .filter(|s| !s.is_empty())
                .unwrap_or("-");
            let prog = match (
                info.and_then(|i| i.name.as_deref()),
                info.and_then(|i| i.version.as_deref()),
            ) {
                (Some(n), Some(v)) => format!("{n} {v}"),
                (Some(n), None) => n.to_string(),
                _ => "-".to_string(),
            };
            let kind = info
                .and_then(|i| i.kind)
                .and_then(|k| serde_json::to_value(k).ok().and_then(|v| v.as_str().map(String::from)))
                .unwrap_or_else(|| "-".into());
            let platform = info
                .and_then(|i| i.platform)
                .and_then(|p| serde_json::to_value(p).ok().and_then(|v| v.as_str().map(String::from)))
                .unwrap_or_else(|| "-".into());
            let state = c
                .connection_state
                .and_then(|s| serde_json::to_value(s).ok().and_then(|v| v.as_str().map(String::from)))
                .unwrap_or_else(|| "connected".into());
            let sessions = if c.session_ids.is_empty() {
                "-".to_string()
            } else {
                c.session_ids
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            println!("label:      {label}");
            println!("client:     {prog}");
            println!("kind:       {kind}");
            println!("platform:   {platform}");
            println!("principal:  {} over {}", c.principal.display, c.principal.transport);
            println!("connected:  {}", format_age_rfc3339(&c.connected_at));
            println!("state:      {state}");
            println!("sessions:   {sessions}");
            println!("id:         {}", c.client_id);
            if !resp.actions.is_empty() {
                println!();
                print_actions_table(&serde_json::to_value(&resp.actions)?);
            }
            Ok(())
        }
        ClientAction::Actions { client, json } => {
            let ct = v21.resolve_client(client.as_deref()).await?;
            let cid = ct
                .client_id
                .ok_or_else(|| CliExitError::not_found("client target not found"))?;
            let resp: ClientInspectResponse = v21
                .call("client.inspect", &ClientInspectRequest { client_id: cid })
                .await?;
            let actions_val = serde_json::to_value(&resp.actions)?;
            if json {
                print_json_pretty(&json!({ "actions": actions_val }))?;
            } else {
                print_actions_table(&actions_val);
            }
            Ok(())
        }
    }
}

pub async fn cmd_actions(v21: &V21Client, json_out: bool) -> Result<()> {
    // If `-C` or `KORE_CLIENT` is set, inspect that client's actions.
    if v21.target_context().client_id.is_some() {
        let ct = v21.resolve_client(None).await?;
        let cid = ct
            .client_id
            .ok_or_else(|| CliExitError::not_found("client target not found"))?;
        let resp: ClientInspectResponse = v21
            .call("client.inspect", &ClientInspectRequest { client_id: cid })
            .await?;
        let actions_val = serde_json::to_value(&resp.actions)?;
        if json_out {
            print_json_pretty(&json!({ "actions": actions_val }))?;
        } else {
            print_actions_table(&actions_val);
        }
        return Ok(());
    }

    // Otherwise list server/block actions from `block_creator.list`.
    let creators: BlockCreatorListResponse = v21.call("block_creator.list", &Empty {}).await?;
    let mut actions: Vec<Value> = Vec::new();
    for creator in &creators.creators {
        for (mname, mspec) in &creator.api.methods {
            let mut obj = Map::new();
            obj.insert("name".into(), json!(format!("{}.{mname}", creator.name)));
            obj.insert("kind".into(), json!("block"));
            if let Some(ref desc) = mspec.description {
                obj.insert("description".into(), json!(desc));
            }
            if let Some(first_act) = mspec.actions.first() {
                if !first_act.title.is_empty() {
                    obj.insert("title".into(), json!(first_act.title));
                }
                if let Some(ref cat) = first_act.category {
                    obj.insert("category".into(), json!(cat));
                }
            }
            if let Some(ref schema) = mspec.input_schema {
                obj.insert("args".into(), schema.clone());
            }
            actions.push(Value::Object(obj));
        }
    }
    actions.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });

    let actions_val = Value::Array(actions);
    if json_out {
        print_json_pretty(&json!({ "actions": actions_val }))?;
    } else {
        print_actions_table(&actions_val);
    }
    Ok(())
}

fn format_schema_args(schema: Option<&Value>) -> String {
    let Some(s) = schema.and_then(Value::as_object) else {
        return String::new();
    };
    let Some(props) = s.get("properties").and_then(Value::as_object) else {
        if s.get("type").and_then(Value::as_str) == Some("object") {
            return "object".into();
        }
        return String::new();
    };
    let req: std::collections::BTreeSet<&str> = s
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort();
    keys.into_iter()
        .map(|k| {
            if req.contains(k.as_str()) {
                k.clone()
            } else {
                format!("{k}?")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn print_actions_table(actions: &Value) {
    let arr = actions.as_array().cloned().unwrap_or_default();
    let rows: Vec<Vec<String>> = arr
        .iter()
        .map(|a| {
            vec![
                a["name"].as_str().unwrap_or("").to_string(),
                a["title"].as_str().unwrap_or("").to_string(),
                format_schema_args(a.get("args")),
            ]
        })
        .collect();
    print!("{}", format_table(&["NAME", "TITLE", "ARGS"], &rows));
}

fn infer_kv_value(raw: &str) -> Value {
    match raw {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" => Value::Null,
        _ => {
            if let Ok(i) = raw.parse::<i64>() {
                Value::Number(i.into())
            } else if let Ok(f) = raw.parse::<f64>() {
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::String(raw.to_string()))
            } else {
                Value::String(raw.to_string())
            }
        }
    }
}

fn parse_do_kv_args(base: Option<Value>, kvs: &[String]) -> Result<Option<Value>> {
    let mut map = match base {
        Some(Value::Object(m)) => m,
        Some(_) => return Err(CliExitError::usage("--args must be a JSON object").into()),
        None => Map::new(),
    };
    for pair in kvs {
        let Some((k, v)) = pair.split_once('=') else {
            return Err(CliExitError::usage(format!(
                "invalid argument {pair:?}; expected KEY=VALUE"
            ))
            .into());
        };
        if k.is_empty() {
            return Err(CliExitError::usage(format!("empty key in {pair:?}")).into());
        }
        map.insert(k.to_string(), infer_kv_value(v));
    }
    if map.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Object(map)))
    }
}

async fn resolve_do_scope(
    v21: &V21Client,
    sess_q: Option<&str>,
    blk_q: Option<&str>,
) -> Result<(Option<SessionId>, Option<BlockId>)> {
    if blk_q.is_some() {
        let bt = v21.resolve_block(sess_q, None, blk_q).await?;
        Ok((bt.session_id, bt.block_id))
    } else if sess_q.is_some() {
        let st = v21.resolve_session(sess_q).await?;
        Ok((st.session_id, None))
    } else {
        Ok((None, None))
    }
}

pub async fn cmd_do(v21: &V21Client, args: DoArgs) -> Result<()> {
    let base_args = match args.args_json.as_deref() {
        Some(raw) => Some(read_json_arg(raw)?),
        None => None,
    };
    let wait_for_dur = match args.wait_for.as_deref() {
        Some(wf) => Some(crate::exit::parse_duration(wf)?),
        None => None,
    };
    let timeout_ms: Option<u64> = wait_for_dur.map(|d| d.as_millis().min(u64::MAX as u128) as u64);
    let origin_str = match args.origin {
        DoOrigin::Key => "key",
        DoOrigin::Palette => "palette",
        DoOrigin::Api => "api",
        DoOrigin::Cli => "cli",
    };

    // Eval mode (`-e CODE`) -> WS v2.1 `client.action`
    if let Some(code) = args.eval {
        let merged = parse_do_kv_args(base_args, &args.positional)?;
        let (sid, bid) =
            resolve_do_scope(v21, args.session.as_deref(), args.block.as_deref()).await?;
        let mut payload = json!({
            "code": code,
            "action": args.action,
            "args": merged,
            "origin": origin_str,
        });
        if let Some(s) = sid {
            payload["session_id"] = json!(s);
        }
        if let Some(b) = bid {
            payload["block_id"] = json!(b);
        }
        let resp = call_ws_client_action(v21, &payload, wait_for_dur).await?;
        print_do_result(&resp, args.json)?;
        return Ok(());
    }

    if args.positional.is_empty() {
        return Err(
            CliExitError::usage("expected ACTION, SCRIPT, or -e/--eval CODE").into(),
        );
    }
    let target_name = &args.positional[0];
    let merged_args = parse_do_kv_args(base_args, &args.positional[1..])?;

    // Script from stdin (`-`) or existing local file path -> WS v2.1 `client.action`
    if target_name == "-" || std::path::Path::new(target_name).is_file() {
        let script = if target_name == "-" {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .context("read script from stdin")?;
            buf
        } else {
            std::fs::read_to_string(target_name)
                .map_err(|e| CliExitError::runtime(format!("read script {target_name}: {e}")))?
        };
        let (sid, bid) =
            resolve_do_scope(v21, args.session.as_deref(), args.block.as_deref()).await?;
        let mut payload = json!({
            "script": script,
            "action": args.action,
            "args": merged_args,
            "origin": origin_str,
        });
        if let Some(s) = sid {
            payload["session_id"] = json!(s);
        }
        if let Some(b) = bid {
            payload["block_id"] = json!(b);
        }
        let resp = call_ws_client_action(v21, &payload, wait_for_dur).await?;
        print_do_result(&resp, args.json)?;
        return Ok(());
    }

    // Block creator action (`kore.terminal.<m>` or `com.superlogical.terminal.<m>`)
    let canon = kore_proto::object_model::canonical_terminal_name(target_name);
    if let Some((creator, method)) = canon.rsplit_once('.') {
        if kore_proto::object_model::is_terminal_creator(creator) {
            let bt = v21
                .resolve_block(args.session.as_deref(), None, args.block.as_deref())
                .await?;
            let sid = bt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            let bid = bt
                .block_id
                .ok_or_else(|| CliExitError::not_found("block target not found"))?;
            let req = BlockMethodRequest {
                session_id: sid,
                block_id: bid,
                method: method.to_string(),
                args: merged_args,
                client_seq: None,
            };
            let req_val = serde_json::to_value(&req)?;
            let fut = v21.call_raw("block.method", Some(&req_val), CliCommand::BlockCall);
            let resp = match wait_for_dur {
                Some(d) => tokio::time::timeout(d, fut)
                    .await
                    .map_err(|_| CliExitError::runtime(format!("timed out after {d:?}")))??,
                None => fut.await?,
            };
            if args.json {
                print_json_pretty(&resp)?;
            } else {
                println!("{}", serde_json::to_string(&resp)?);
            }
            return Ok(());
        }
    }

    // Dotted client action (`pane.split`, `session.select`, ...) -> WS v2.1 `client.perform`
    if target_name.contains('.') {
        let ct = v21.resolve_client(None).await?;
        let cid = ct
            .client_id
            .ok_or_else(|| CliExitError::not_found("client target not found"))?;
        let (sid, bid) =
            resolve_do_scope(v21, args.session.as_deref(), args.block.as_deref()).await?;
        let req = ClientPerformRequest {
            client_id: cid,
            action: target_name.clone(),
            args: merged_args,
            origin: Some(origin_str.into()),
            session_id: sid,
            block_id: bid,
            timeout_ms,
        };
        let mut conn = v21.ws_connect().await?;
        let resp: ClientPerformResponse = match wait_for_dur {
            Some(d) => tokio::time::timeout(d, conn.request("client.perform", &req))
                .await
                .map_err(|_| CliExitError::runtime(format!("timed out after {d:?}")))??,
            None => conn.request("client.perform", &req).await?,
        };
        match resp.result {
            Some(val) => {
                if args.json {
                    print_json_pretty(&val)?;
                } else {
                    println!("{}", serde_json::to_string(&val)?);
                }
            }
            None => {
                if args.json {
                    println!("null");
                }
            }
        }
        return Ok(());
    }

    // Named server/config action -> WS v2.1 `client.action`
    let (sid, bid) =
        resolve_do_scope(v21, args.session.as_deref(), args.block.as_deref()).await?;
    let mut payload = json!({
        "action": target_name,
        "args": merged_args,
        "origin": origin_str,
    });
    if let Some(s) = sid {
        payload["session_id"] = json!(s);
    }
    if let Some(b) = bid {
        payload["block_id"] = json!(b);
    }
    let resp = call_ws_client_action(v21, &payload, wait_for_dur).await?;
    print_do_result(&resp, args.json)?;
    Ok(())
}

async fn call_ws_client_action(
    v21: &V21Client,
    payload: &Value,
    timeout: Option<Duration>,
) -> Result<Value> {
    let mut conn = v21.ws_connect().await?;
    let fut = conn.request::<Value, Value>("client.action", payload);
    match timeout {
        Some(d) => tokio::time::timeout(d, fut)
            .await
            .map_err(|_| CliExitError::runtime(format!("timed out after {d:?}")))?,
        None => fut.await,
    }
}

fn print_do_result(resp: &Value, json_out: bool) -> Result<()> {
    let out = resp.get("result").unwrap_or(resp);
    if json_out {
        print_json_pretty(out)?;
    } else if !out.is_null() {
        println!("{}", serde_json::to_string(out)?);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Polymorphic Panel Open (`kore open --flavor ...`) & Hierarchy View (`kore view`)
// ---------------------------------------------------------------------------

pub async fn cmd_open_panel(v21: &V21Client, args: OpenPanelArgs) -> Result<()> {
    if let Some(ref l) = args.label {
        validate_cli_label(l)?;
    }
    if let Some(ref wl) = args.window_label {
        validate_cli_label(wl)?;
    }
    let flavor = resolve_cli_flavor(
        args.flavor.as_deref(),
        args.path.as_deref(),
        args.url.as_deref(),
    );
    let mut panel_config = build_panel_config(
        args.path.as_deref(),
        args.url.as_deref(),
        args.panel_config.as_deref(),
    )?;
    // If a positional target was passed alongside `--flavor file` / `--flavor browser`,
    // populate `path` or `url` conveniently when not already set.
    if let Some(first_target) = args.targets.first() {
        if flavor == FILE_FLAVOR && args.path.is_none() {
            let map = panel_config
                .get_or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut();
            if let Some(m) = map {
                m.entry("path".to_string()).or_insert_with(|| json!(first_target));
            }
        } else if flavor == BROWSER_FLAVOR && args.url.is_none() {
            let map = panel_config
                .get_or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut();
            if let Some(m) = map {
                m.entry("url".to_string()).or_insert_with(|| json!(first_target));
            }
        }
    }

    let block_spec = BlockSpec {
        flavor,
        label: args.label,
        options: None,
        panel_config,
        host: None,
    };
    let eff_focus = effective_focus(args.focus);

    if args.floating {
        let (sid, wid) = if args.window.is_some() {
            let wt = v21
                .resolve_window(args.session.as_deref(), args.window.as_deref())
                .await?;
            let sid = wt
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            (sid, wt.window_id)
        } else {
            let st = v21.resolve_session(args.session.as_deref()).await?;
            let sid = st
                .session_id
                .ok_or_else(|| CliExitError::not_found("session target not found"))?;
            (sid, None)
        };
        let bounds = parse_float_bounds(args.bounds.as_deref(), None, None, None, None)?;
        let req = NewLayerRequest {
            session_id: sid,
            bounds: BoundsInput::Array(bounds),
            layout: Some(LayoutSpec::Block(block_spec)),
            focus: Some(eff_focus),
            idempotency_key: Some(new_idempotency_key()),
            window_id: wid,
            flavor: None,
            panel_config: None,
            label: None,
        };
        let resp: NewLayerResponse = v21.call("session.new_layer", &req).await?;
        if args.verify {
            if let Some(bid) = resp.block_ids.first() {
                verify_block_cli(v21, bid.as_str(), args.json).await?;
                return Ok(());
            }
        }
        if args.json {
            print_json_pretty(&serde_json::to_value(&resp)?)?;
        } else if let Some(bid) = resp.block_ids.first() {
            println!("{bid}");
        } else {
            println!("{}", resp.layer_id);
        }
        return Ok(());
    }

    let st = v21.resolve_session(args.session.as_deref()).await?;
    let sid = st
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;
    let req = NewWindowRequest {
        session_id: sid,
        focus: Some(eff_focus),
        idempotency_key: Some(new_idempotency_key()),
        layout: Some(LayoutSpec::Block(block_spec)),
        window_label: args.window_label,
        flavor: None,
        panel_config: None,
        label: None,
    };
    let resp: NewWindowResponse = v21.call("session.new_window", &req).await?;
    if args.verify {
        if let Some(bid) = resp.block_ids.first() {
            verify_block_cli(v21, bid.as_str(), args.json).await?;
            return Ok(());
        }
    }
    if args.json {
        print_json_pretty(&serde_json::to_value(&resp)?)?;
    } else if let Some(bid) = resp.block_ids.first() {
        println!("{bid}");
    } else {
        println!("{}", resp.window_id);
    }
    Ok(())
}

/// Run `POST /api/v2/blocks/:id/verify` and map a failed verification to exit 5.
async fn verify_block_cli(v21: &V21Client, block_id: &str, json: bool) -> Result<()> {
    let path = format!("/api/v2/blocks/{}/verify", pct_encode_uri(block_id));
    let resp = v21
        .raw_client()
        .api("POST", &path, Some(&json!({})))
        .await?;
    let verified = resp["verified"].as_bool().unwrap_or(false);
    if json {
        print_json_pretty(&resp)?;
    } else if verified {
        println!("verified: {block_id}");
    } else {
        let hint = resp["hint"]
            .as_str()
            .or_else(|| resp["verify"]["hint"].as_str())
            .unwrap_or("panel verification failed");
        eprintln!("verify failed: {block_id}: {hint}");
        let diag = resp["verify"]["diagnostics"].clone();
        if !diag.is_null() {
            eprintln!("diagnostics: {diag}");
        }
    }
    if verified {
        Ok(())
    } else {
        let hint = resp["hint"]
            .as_str()
            .or_else(|| resp["verify"]["hint"].as_str())
            .unwrap_or("panel verification failed");
        Err(CliExitError::verify(format!("verify failed for {block_id}: {hint}")).into())
    }
}

pub async fn cmd_view(v21: &V21Client, args: ViewArgs) -> Result<()> {
    let status: ServerStatus = v21.call("server.status", &Empty {}).await?;
    let node_label = status
        .node_id
        .as_ref()
        .map(|n| n.0.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(status.host_id.0.as_str());

    let views: Vec<SessionView> = if args.all || args.session.is_none() {
        let list: SessionListResponse = v21.call("session.list", &Empty {}).await?;
        if !args.all && list.sessions.len() == 1 {
            let v: SessionView = v21
                .call(
                    "session.view",
                    &SessionRequest {
                        session_id: list.sessions[0].session_id.clone(),
                    },
                )
                .await?;
            vec![v]
        } else if !args.all && list.sessions.is_empty() {
            Vec::new()
        } else {
            let mut out = Vec::with_capacity(list.sessions.len());
            for s in &list.sessions {
                let v: SessionView = v21
                    .call(
                        "session.view",
                        &SessionRequest {
                            session_id: s.session_id.clone(),
                        },
                    )
                    .await?;
                out.push(v);
            }
            out
        }
    } else {
        let st = v21.resolve_session(args.session.as_deref()).await?;
        let sid = st
            .session_id
            .ok_or_else(|| CliExitError::not_found("session target not found"))?;
        let v: SessionView = v21
            .call("session.view", &SessionRequest { session_id: sid })
            .await?;
        vec![v]
    };

    if args.json {
        print_json_pretty(&json!({
            "host_id": status.host_id,
            "node_id": status.node_id,
            "sessions": views,
        }))?;
        return Ok(());
    }

    println!("Node: {node_label}");
    if views.is_empty() {
        println!("  (no sessions)");
        return Ok(());
    }
    for v in &views {
        println!(
            "  Session: {} ({}, rev {})",
            v.label,
            format_id(v.session_id.as_str(), args.short),
            v.revision
        );
        for (wi, w) in v.windows.iter().enumerate() {
            let active_mark = if v.active_window_id.as_ref() == Some(&w.window_id) {
                "*"
            } else {
                " "
            };
            println!(
                "   {active_mark}Tab {}: {} ({})",
                wi + 1,
                w.label,
                format_id(w.window_id.as_str(), args.short)
            );
            for layer in &w.layers {
                let layer_tag = match layer.kind {
                    LayerKind::Tiled => "tiled",
                    LayerKind::Floating => "floating",
                };
                for b in &layer.blocks {
                    let focus_mark = if w.focused_block_id.as_ref() == Some(&b.block_id) {
                        "*"
                    } else {
                        " "
                    };
                    let cfg = format_panel_config_summary(b.panel_config.as_ref());
                    let cfg_suffix = if cfg == "-" {
                        String::new()
                    } else {
                        format!(" [{cfg}]")
                    };
                    println!(
                        "     {focus_mark}[{layer_tag}] {} ({}) flavor={} label={}{cfg_suffix}",
                        format_id(b.block_id.as_str(), args.short),
                        b.creator_name,
                        b.flavor,
                        b.label
                    );
                }
            }
        }
        // Also surface any live detached blocks so `kore view` never hides running detached shells.
        if let Ok(bl) = v21
            .call::<SessionRequest, ListBlocksResponse>(
                "session.list_blocks",
                &SessionRequest {
                    session_id: v.session_id.clone(),
                },
            )
            .await
        {
            for b in bl.blocks.iter().filter(|b| b.placement == Placement::Detached) {
                let cfg = format_panel_config_summary(b.panel_config.as_ref());
                let cfg_suffix = if cfg == "-" {
                    String::new()
                } else {
                    format!(" [{cfg}]")
                };
                println!(
                    "     [detached] {} ({}) flavor={} label={}{cfg_suffix}",
                    format_id(b.block_id.as_str(), args.short),
                    b.creator_name,
                    b.flavor,
                    b.label
                );
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{classify_error, EXIT_USAGE};

    #[test]
    fn rex_key_parser_covers_modifiers_physical_keys_and_errors() {
        let k1 = crate::send_key::parse_rex_key("ctrl+c").unwrap();
        assert_eq!(k1.vt_bytes, vec![0x03]);
        assert!(k1.mods.ctrl);

        let k2 = crate::send_key::parse_rex_key("shift+left").unwrap();
        assert_eq!(k2.vt_bytes, b"\x1b[1;2D");
        assert!(k2.mods.shift);

        let k3 = crate::send_key::parse_rex_key("ctrl+[KeyQ]").unwrap();
        assert_eq!(k3.vt_bytes, vec![0x11]);
        assert_eq!(k3.key, "q");

        let k4 = crate::send_key::parse_rex_key("[Slash]").unwrap();
        assert_eq!(k4.vt_bytes, b"/");

        // Rex rule: bare uppercase letter `G` types lowercase `g`; `shift+g` types `G`.
        assert_eq!(crate::send_key::parse_rex_key("G").unwrap().vt_bytes, b"g");
        assert_eq!(
            crate::send_key::parse_rex_key("shift+g").unwrap().vt_bytes,
            b"G"
        );

        // Legacy shorthands still work.
        assert_eq!(
            crate::send_key::parse_rex_key("C-c").unwrap().vt_bytes,
            vec![0x03]
        );
        assert_eq!(
            crate::send_key::parse_rex_key("M-x").unwrap().vt_bytes,
            b"\x1bx"
        );
        assert_eq!(
            crate::send_key::parse_rex_key("S-Tab").unwrap().vt_bytes,
            b"\x1b[Z"
        );
        assert_eq!(
            crate::send_key::parse_rex_key("enter").unwrap().vt_bytes,
            b"\r"
        );

        // Unknown key -> exit 2 with Rex message.
        let err = crate::send_key::parse_rex_key("NotARealKeyXYZ").unwrap_err();
        assert_eq!(classify_error(&err), EXIT_USAGE);
        assert!(err.to_string().contains("unknown key"));
    }

    #[test]
    fn split_direction_and_ratio_mapping_matches_rex() {
        let (d, s, r) = parse_split_dir_and_ratio("right", 30).unwrap();
        assert_eq!((d, s), (SplitDirection::Horizontal, Side::After));
        assert!((r - 0.70).abs() < 1e-9);

        let (d2, s2, r2) = parse_split_dir_and_ratio("left", 30).unwrap();
        assert_eq!((d2, s2), (SplitDirection::Horizontal, Side::Before));
        assert!((r2 - 0.30).abs() < 1e-9);

        let (d3, s3, r3) = parse_split_dir_and_ratio("above", 40).unwrap();
        assert_eq!((d3, s3), (SplitDirection::Vertical, Side::Before));
        assert!((r3 - 0.40).abs() < 1e-9);

        let (d4, s4, r4) = parse_split_dir_and_ratio("below", 40).unwrap();
        assert_eq!((d4, s4), (SplitDirection::Vertical, Side::After));
        assert!((r4 - 0.60).abs() < 1e-9);

        let bad = parse_split_dir_and_ratio("right", 0).unwrap_err();
        assert_eq!(classify_error(&bad), EXIT_USAGE);
        assert_eq!(bad.to_string(), "ratio must be between 1 and 99");
    }

    #[test]
    fn float_bounds_parsing_validates_range() {
        let b = parse_float_bounds(Some("0.1, 0.2, 0.5, 0.6"), None, None, None, None).unwrap();
        assert_eq!(b, [0.1, 0.2, 0.5, 0.6]);
        let bad = parse_float_bounds(Some("0.1,0.2"), None, None, None, None).unwrap_err();
        assert_eq!(classify_error(&bad), EXIT_USAGE);
    }

    #[test]
    fn wait_helpers_map_timeouts_and_sanitize_untrusted_command_lines() {
        assert_eq!(
            wait_timeout_duration(None),
            Duration::from_millis(DEFAULT_BLOCK_WAIT_TIMEOUT_MS)
        );
        assert_eq!(
            wait_timeout_duration(Some(Duration::from_secs(3))),
            Duration::from_secs(3)
        );
        assert!(wait_response_timed_out(&json!({ "event": "timeout" })));
        assert!(wait_response_timed_out(&json!({ "timed_out": true })));
        assert!(wait_response_timed_out(&json!({ "event": "timed_out" })));
        assert!(!wait_response_timed_out(&json!({ "event": "command_finished" })));

        let unsupported: anyhow::Error =
            anyhow::anyhow!("no handler (status=404 code=method_not_found)");
        assert!(is_block_wait_unsupported(&unsupported));
        let timeout: anyhow::Error = anyhow::anyhow!("wait (status=504 code=timeout)");
        assert!(is_wait_timeout_error(&timeout));
        assert!(!is_wait_timeout_error(&unsupported));
        assert!(!is_block_wait_unsupported(&timeout));

        assert_eq!(
            sanitize_untrusted_text("echo \x1b[31mhi\x07\n"),
            "echo \\u{1b}[31mhi\\u{7}\\n"
        );
        assert_eq!(sanitize_untrusted_text("plain-cmd"), "plain-cmd");
    }
}
