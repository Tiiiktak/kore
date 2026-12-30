//! Pure-data contract registry for Kore's CLI commands and API operations.
//!
//! This module is the single source of truth for the `kore schema` and `kore guide`
//! surfaces. API operation metadata is derived from [`crate::object_model::METHODS`]
//! and [`crate::object_model::TERMINAL_METHODS`] so the registry cannot drift from
//! the wire contract.

use crate::object_model::{METHODS, TERMINAL_METHODS};

/// Version of the registry schema emitted by `kore schema`.
pub const CONTRACT_SCHEMA_VERSION: u32 = 1;

/// Risk classification for an API operation.
///
/// * `R0` — read-only: list, inspect, query.
/// * `R1` — low-risk create or navigation that does not destroy state.
/// * `R2` — mutates state but is reversible.
/// * `R3` — destructive or terminating (close, kill, stop).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    R0,
    R1,
    R2,
    R3,
}

/// Which API surface accepts the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiSurface {
    Control,
    Terminal,
}

/// Metadata for one API operation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ApiOperationSpec {
    pub name: &'static str,
    pub surface: ApiSurface,
    pub summary: &'static str,
    pub risk: RiskLevel,
    pub idempotent: bool,
}

/// Top-level grouping of CLI commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CliGroup {
    Workbench,
    Layout,
    TerminalIo,
    FilesTransfers,
    AutomationAgents,
    ServerMesh,
    ConfigDiagnostics,
}

/// Metadata for one top-level CLI command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct CliCommandSpec {
    pub name: &'static str,
    pub group: CliGroup,
    pub summary: &'static str,
    pub aliases: &'static [&'static str],
    pub examples: &'static [&'static str],
}

/// `(name, risk, idempotent, summary)` for every control method in
/// [`crate::object_model::METHODS`].
const CONTROL_OPERATION_META: &[(&str, RiskLevel, bool, &str)] = &[
    (
        "session.create",
        RiskLevel::R1,
        true,
        "Create a session, optionally with its first windows already in it.",
    ),
    (
        "session.destroy",
        RiskLevel::R3,
        false,
        "Destroy a session and close every block in it.",
    ),
    ("session.list", RiskLevel::R0, true, "List the sessions on the server."),
    (
        "session.move",
        RiskLevel::R2,
        true,
        "Move a session to another place in the order that session.list returns.",
    ),
    ("session.set_label", RiskLevel::R2, true, "Set the session's label."),
    (
        "session.view",
        RiskLevel::R0,
        true,
        "Get the session's windows, their layouts, and their blocks in one snapshot.",
    ),
    (
        "session.list_blocks",
        RiskLevel::R0,
        true,
        "List every block in the session, including detached blocks.",
    ),
    (
        "session.list_clients",
        RiskLevel::R0,
        true,
        "List the clients attached to the session.",
    ),
    (
        "session.help",
        RiskLevel::R0,
        true,
        "Describe the methods this session accepts and the methods its blocks provide.",
    ),
    (
        "session.attach",
        RiskLevel::R0,
        true,
        "Attach to a session: start receiving its events and get its current view.",
    ),
    (
        "session.attach_all",
        RiskLevel::R0,
        true,
        "Start receiving events from the whole server and get the list of sessions.",
    ),
    (
        "session.bootstrap",
        RiskLevel::R0,
        true,
        "Set up a new connection in one call: receive events, list sessions, attach, and mint data tickets.",
    ),
    (
        "session.detach",
        RiskLevel::R1,
        true,
        "Detach the connection from a session while leaving the session running.",
    ),
    (
        "session.new_window",
        RiskLevel::R1,
        true,
        "Create a window (tab) and the polymorphic panels (blocks) in its layout.",
    ),
    (
        "session.close_window",
        RiskLevel::R3,
        false,
        "Close a window and every block in it.",
    ),
    (
        "session.focus_window",
        RiskLevel::R1,
        true,
        "Make a window the active window.",
    ),
    (
        "session.focus_next_window",
        RiskLevel::R1,
        false,
        "Make the next window the active window.",
    ),
    (
        "session.focus_previous_window",
        RiskLevel::R1,
        false,
        "Make the previous window the active window.",
    ),
    (
        "session.move_window",
        RiskLevel::R2,
        true,
        "Move a window to another position in the session's window order.",
    ),
    (
        "session.set_window_label",
        RiskLevel::R2,
        true,
        "Set a window's label.",
    ),
    (
        "session.transfer_window",
        RiskLevel::R2,
        false,
        "Move a window, with its blocks still running, to another session.",
    ),
    (
        "session.new_split",
        RiskLevel::R1,
        true,
        "Create polymorphic panels (blocks) in a new split beside an existing block or split.",
    ),
    (
        "session.new_block",
        RiskLevel::R1,
        true,
        "Create a detached polymorphic panel (block) without placing it in a window.",
    ),
    (
        "session.describe_block",
        RiskLevel::R0,
        true,
        "Get a block's details and the methods, events, and actions it provides.",
    ),
    (
        "session.detach_block",
        RiskLevel::R2,
        true,
        "Take a block out of its window without closing it.",
    ),
    (
        "session.move_block",
        RiskLevel::R2,
        true,
        "Move a block, or place a detached one, in a new split beside another block.",
    ),
    (
        "session.swap_blocks",
        RiskLevel::R2,
        false,
        "Swap the places of two blocks.",
    ),
    (
        "session.resize_pane",
        RiskLevel::R2,
        true,
        "Move the border between two blocks to change their sizes.",
    ),
    (
        "session.zoom_block",
        RiskLevel::R2,
        true,
        "Zoom a block to fill its window, or undo the zoom.",
    ),
    (
        "session.set_block_label",
        RiskLevel::R2,
        true,
        "Set a block's label.",
    ),
    (
        "session.set_block_config",
        RiskLevel::R2,
        true,
        "Update a polymorphic panel block's persisted panel_config (e.g. file path or browser URL) and broadcast block_config_changed + session_view_changed.",
    ),
    (
        "session.own_block",
        RiskLevel::R2,
        true,
        "Claim blocks for the calling client.",
    ),
    (
        "session.disown_block",
        RiskLevel::R2,
        true,
        "Give up the calling client's claim on blocks.",
    ),
    (
        "session.focus_block",
        RiskLevel::R1,
        true,
        "Focus a block and make its window the active window.",
    ),
    (
        "session.focus_direction",
        RiskLevel::R1,
        false,
        "Move focus to the nearest block to the left, right, above, or below.",
    ),
    (
        "session.focus_next_pane",
        RiskLevel::R1,
        false,
        "Move focus to the next block in the active window.",
    ),
    (
        "session.focus_previous_pane",
        RiskLevel::R1,
        false,
        "Move focus to the previous block in the active window.",
    ),
    (
        "focus_history.reverse",
        RiskLevel::R1,
        false,
        "Step back through the focus changes the calling principal made.",
    ),
    (
        "session.new_layer",
        RiskLevel::R1,
        true,
        "Create polymorphic panels (blocks) in a new floating layer at the front of a window.",
    ),
    (
        "session.float_block",
        RiskLevel::R2,
        false,
        "Move a block out of its window's layout into a new floating layer.",
    ),
    (
        "session.close_layer",
        RiskLevel::R3,
        false,
        "Close a floating layer and every block in it.",
    ),
    (
        "session.raise_layer",
        RiskLevel::R2,
        true,
        "Move a floating layer to the front, or just above another floating layer.",
    ),
    (
        "session.lower_layer",
        RiskLevel::R2,
        true,
        "Move a floating layer to the back, or just below another floating layer.",
    ),
    (
        "session.resize_layer",
        RiskLevel::R2,
        true,
        "Move or resize a floating layer.",
    ),
    (
        "session.set_layer_state",
        RiskLevel::R2,
        true,
        "Minimize a floating layer or return it to normal.",
    ),
    (
        "block.close",
        RiskLevel::R3,
        false,
        "Close a block and end the program running in it.",
    ),
    (
        "block.event",
        RiskLevel::R2,
        false,
        "Send an input event, such as a key press, paste, mouse, wheel, or focus event, to a block.",
    ),
    (
        "block.method",
        RiskLevel::R2,
        false,
        "Call a method that a block provides and return its result.",
    ),
    (
        "block.wait",
        RiskLevel::R0,
        true,
        "Wait until a block reaches a semantic prompt, command, or exit transition, without polling.",
    ),
    (
        "block_creator.list",
        RiskLevel::R0,
        true,
        "List the creators the server can make blocks with, and their flavors.",
    ),
    (
        "data.connect",
        RiskLevel::R1,
        false,
        "Get a one-time ticket for opening a data connection to a block over /ws/data.",
    ),
    (
        "client.list",
        RiskLevel::R0,
        true,
        "List the clients connected to the server, in the order they connected.",
    ),
    (
        "client.inspect",
        RiskLevel::R0,
        true,
        "Get one connected client's details, including the actions it offers.",
    ),
    (
        "client.set_label",
        RiskLevel::R2,
        true,
        "Set or remove this client's label.",
    ),
    (
        "client.undo_close",
        RiskLevel::R2,
        false,
        "Reopen what this client closed most recently (a pane, window, or session).",
    ),
    (
        "client.perform",
        RiskLevel::R2,
        false,
        "Ask another connected client to perform one of its actions and wait for its answer.",
    ),
    (
        "client.reply",
        RiskLevel::R2,
        false,
        "Answer a client_call_requested, client_perform_requested, or client_prompt_requested event.",
    ),
    (
        "client.keymap",
        RiskLevel::R0,
        true,
        "Get what each key does for this client, combining client defaults, kore.toml, scripts, and overrides.",
    ),
    (
        "client.action",
        RiskLevel::R2,
        false,
        "Perform an action from the configuration file or a block, as this client.",
    ),
    (
        "client.key",
        RiskLevel::R2,
        false,
        "Send a key to a block, giving key bindings the first chance at it.",
    ),
    (
        "client.set_script",
        RiskLevel::R2,
        true,
        "Load scripts for this client, replacing any it loaded before.",
    ),
    (
        "target.resolve",
        RiskLevel::R0,
        true,
        "Look up sessions, windows, blocks, or clients by ID, label, or position.",
    ),
    (
        "target.complete",
        RiskLevel::R0,
        true,
        "List labels, window positions, and short IDs starting with a prefix.",
    ),
    (
        "server.status",
        RiskLevel::R0,
        true,
        "Get the server's identity, session count, configuration, listeners, and pairing status.",
    ),
    (
        "server.version",
        RiskLevel::R0,
        true,
        "Get the version of Kore that the server is running and how it was built.",
    ),
    (
        "server.whoami",
        RiskLevel::R0,
        true,
        "Get how the server identified the calling principal.",
    ),
    (
        "server.config_reload",
        RiskLevel::R2,
        true,
        "Reload kore.toml and hosts.json and tell every client to fetch its keymap again.",
    ),
    (
        "server.stop",
        RiskLevel::R3,
        false,
        "Shut the server down, or with if_idle, only if nothing is using it.",
    ),
    (
        "server.pairing.open",
        RiskLevel::R2,
        false,
        "Open a device pairing window and return the pairing link to show as a QR code.",
    ),
    (
        "server.pairing.confirm",
        RiskLevel::R2,
        false,
        "Confirm a pending device pairing request once the verification code matches.",
    ),
    (
        "server.pairing.reject",
        RiskLevel::R2,
        false,
        "Reject a pending device pairing request while keeping the window open.",
    ),
    (
        "server.pairing.close",
        RiskLevel::R2,
        true,
        "Close the active pairing window so no new devices can ask to pair.",
    ),
    (
        "server.pairing.remove",
        RiskLevel::R2,
        true,
        "Unpair a previously paired device so it can no longer reach the server.",
    ),
    (
        "hosts.list",
        RiskLevel::R0,
        true,
        "List the server's configured remote hosts.",
    ),
    (
        "hosts.put",
        RiskLevel::R2,
        true,
        "Add a host to the server's host list, or replace the host with the same ID.",
    ),
    (
        "hosts.remove",
        RiskLevel::R2,
        true,
        "Remove a host from the server's host list.",
    ),
    (
        "batch.apply",
        RiskLevel::R2,
        true,
        "Apply several synchronous control method calls in order, optionally stopping at the first failure.",
    ),
    (
        "help.all",
        RiskLevel::R0,
        true,
        "Describe every method the server provides, including block methods and schemas.",
    ),
];

/// `(name, risk, idempotent, summary)` for every terminal method in
/// [`crate::object_model::TERMINAL_METHODS`].
const TERMINAL_OPERATION_META: &[(&str, RiskLevel, bool, &str)] = &[
    (
        "blob_read",
        RiskLevel::R0,
        true,
        "Read the next chunk of a paginated format or ports blob.",
    ),
    (
        "clear",
        RiskLevel::R2,
        false,
        "Clear the terminal screen and scrollback buffer without resetting modes.",
    ),
    (
        "clipboard_read",
        RiskLevel::R0,
        true,
        "Read text copied to the clipboard via OSC 52 by a program in the terminal.",
    ),
    (
        "command_history",
        RiskLevel::R0,
        true,
        "Return the OSC 133 semantic prompt command history for this terminal block.",
    ),
    (
        "download_begin",
        RiskLevel::R1,
        false,
        "Open a file relative to the terminal cwd for download and return a /ws/data ticket.",
    ),
    (
        "format",
        RiskLevel::R0,
        true,
        "Format the terminal screen and scrollback as plain text, VT escape sequences, or HTML.",
    ),
    (
        "input_mode",
        RiskLevel::R0,
        true,
        "Get how the terminal handles typed input (echo, canonical line mode, and signals).",
    ),
    (
        "list_dir",
        RiskLevel::R0,
        true,
        "List directory entries relative to the terminal's current working directory.",
    ),
    (
        "modes",
        RiskLevel::R0,
        true,
        "List active terminal modes (alternate screen, bracketed paste, mouse reporting, etc.).",
    ),
    (
        "ports",
        RiskLevel::R0,
        true,
        "List TCP ports that processes inside the terminal's process tree are listening on.",
    ),
    (
        "process",
        RiskLevel::R0,
        true,
        "Inspect the terminal's foreground process, child process, ancestors, and last exit.",
    ),
    (
        "program_resume_records",
        RiskLevel::R0,
        true,
        "List OSC 7577 program resume records reported by programs in this terminal.",
    ),
    (
        "program_status",
        RiskLevel::R0,
        true,
        "Get OSC 7501 structured program status records and aggregate activity.",
    ),
    ("pwd", RiskLevel::R0, true, "Get the terminal's current working directory."),
    (
        "reset",
        RiskLevel::R2,
        false,
        "Reset the terminal to its initial state and clear screen and scrollback.",
    ),
    (
        "resize",
        RiskLevel::R2,
        true,
        "Request a terminal size in columns and rows (applies immediately if caller owns or block is unowned).",
    ),
    (
        "set_theme",
        RiskLevel::R2,
        true,
        "Update default foreground, background, cursor, and palette colors for the terminal.",
    ),
    (
        "size",
        RiskLevel::R0,
        true,
        "Get the terminal's current size, owner, and per-client desired sizes.",
    ),
    (
        "title",
        RiskLevel::R0,
        true,
        "Get the terminal's title and the process that set it.",
    ),
    (
        "upload_begin",
        RiskLevel::R1,
        false,
        "Reserve a file upload destination in the terminal's cwd and return a /ws/data ticket.",
    ),
    (
        "write",
        RiskLevel::R2,
        false,
        "Write raw text or bytes directly to the terminal's PTY input.",
    ),
    (
        "wake",
        RiskLevel::R1,
        false,
        "Wake a dormant or exited terminal block, re-spawning its shell or trusted resume record.",
    ),
    (
        "set_ephemeral",
        RiskLevel::R2,
        true,
        "Toggle whether a terminal block is ephemeral (skipped on checkpoint persistence).",
    ),
    (
        "capture",
        RiskLevel::R0,
        true,
        "Capture recent terminal lines or screen content as plain text, ANSI, or HTML.",
    ),
    (
        "send_key",
        RiskLevel::R2,
        false,
        "Send one or more named keys (e.g. Enter, C-c, Up, M-x) to the terminal.",
    ),
    (
        "rename",
        RiskLevel::R2,
        true,
        "Rename the terminal block's label and title.",
    ),
];

fn select_meta(
    table: &'static [(&'static str, RiskLevel, bool, &'static str)],
    name: &'static str,
) -> (RiskLevel, bool, &'static str) {
    table
        .iter()
        .find(|(candidate, ..)| *candidate == name)
        .map(|(_, risk, idempotent, summary)| (*risk, *idempotent, *summary))
        // An uncurated method still gets a usable, non-empty spec until it is
        // classified; the consistency test fails so the gap is closed quickly.
        .unwrap_or((RiskLevel::R2, false, name))
}

fn control_operation(name: &'static str) -> ApiOperationSpec {
    let (risk, idempotent, summary) = select_meta(CONTROL_OPERATION_META, name);
    ApiOperationSpec {
        name,
        surface: ApiSurface::Control,
        summary,
        risk,
        idempotent,
    }
}

fn terminal_operation(name: &'static str) -> ApiOperationSpec {
    let (risk, idempotent, summary) = select_meta(TERMINAL_OPERATION_META, name);
    ApiOperationSpec {
        name,
        surface: ApiSurface::Terminal,
        summary,
        risk,
        idempotent,
    }
}

/// Every API operation: all control methods from
/// [`crate::object_model::METHODS`] followed by all terminal methods from
/// [`crate::object_model::TERMINAL_METHODS`].
pub fn api_operations() -> Vec<ApiOperationSpec> {
    let mut operations = Vec::with_capacity(METHODS.len() + TERMINAL_METHODS.len());
    for spec in METHODS {
        operations.push(control_operation(spec.name));
    }
    for name in TERMINAL_METHODS {
        operations.push(terminal_operation(name));
    }
    operations
}

/// Look up one API operation by exact name.
pub fn api_operation(name: &str) -> Option<ApiOperationSpec> {
    if let Some(spec) = METHODS.iter().find(|spec| spec.name == name) {
        Some(control_operation(spec.name))
    } else if let Some(candidate) = TERMINAL_METHODS
        .iter()
        .find(|candidate| **candidate == name)
    {
        Some(terminal_operation(*candidate))
    } else {
        None
    }
}

const CLI_COMMANDS: &[CliCommandSpec] = &[
    CliCommandSpec {
        name: "daemon",
        group: CliGroup::ServerMesh,
        summary: "Run the native Rust kore-daemon server.",
        aliases: &[],
        examples: &["kore daemon --bind 127.0.0.1:8198"],
    },
    CliCommandSpec {
        name: "relay",
        group: CliGroup::ServerMesh,
        summary: "Run the stateless kore-relay edge server.",
        aliases: &[],
        examples: &["kore relay --bind 0.0.0.0:8199"],
    },
    CliCommandSpec {
        name: "session",
        group: CliGroup::Workbench,
        summary: "Manage sessions (new, ls, inspect, rename, move, focus, kill).",
        aliases: &[],
        examples: &["kore session ls", "kore session new --label dev"],
    },
    CliCommandSpec {
        name: "window",
        group: CliGroup::Workbench,
        summary: "Manage windows and tabs (new, ls, inspect, focus, move, rename, close).",
        aliases: &["tab"],
        examples: &["kore window ls", "kore tab new"],
    },
    CliCommandSpec {
        name: "block",
        group: CliGroup::Workbench,
        summary:
            "Manage polymorphic panels and blocks (new, ls, inspect, set-config, rename, close).",
        aliases: &["panel", "pane"],
        examples: &["kore block ls", "kore panel new --flavor browser"],
    },
    CliCommandSpec {
        name: "client",
        group: CliGroup::Workbench,
        summary: "Manage connected clients (ls, inspect, actions).",
        aliases: &[],
        examples: &["kore client ls"],
    },
    CliCommandSpec {
        name: "actions",
        group: CliGroup::AutomationAgents,
        summary: "List available server or client actions.",
        aliases: &[],
        examples: &["kore actions", "kore actions --json"],
    },
    CliCommandSpec {
        name: "do",
        group: CliGroup::AutomationAgents,
        summary: "Dispatch a block, client, or server action or script.",
        aliases: &[],
        examples: &["kore do notify --block %1", "kore do -e 'return 1 + 1'"],
    },
    CliCommandSpec {
        name: "new",
        group: CliGroup::Workbench,
        summary: "Create a new session with an initial terminal window.",
        aliases: &[],
        examples: &["kore new --label scratch"],
    },
    CliCommandSpec {
        name: "ls",
        group: CliGroup::Workbench,
        summary: "List sessions on the server.",
        aliases: &["list"],
        examples: &["kore ls", "kore list --json"],
    },
    CliCommandSpec {
        name: "view",
        group: CliGroup::Workbench,
        summary: "Show the host, session, tab, and panel hierarchy with flavors and panel config.",
        aliases: &[],
        examples: &["kore view", "kore view --json"],
    },
    CliCommandSpec {
        name: "run",
        group: CliGroup::TerminalIo,
        summary: "Run a command in a new window or split.",
        aliases: &[],
        examples: &["kore run -- make test", "kore run --split-right -- htop"],
    },
    CliCommandSpec {
        name: "attach",
        group: CliGroup::TerminalIo,
        summary: "Attach interactively to a terminal block (Ctrl-] to detach).",
        aliases: &[],
        examples: &["kore attach %1"],
    },
    CliCommandSpec {
        name: "send",
        group: CliGroup::TerminalIo,
        summary: "Send exact text input to a terminal block.",
        aliases: &[],
        examples: &["kore send %1 'echo hi\\n'", "kore send %1 'ls -la'"],
    },
    CliCommandSpec {
        name: "send-key",
        group: CliGroup::TerminalIo,
        summary: "Send named keys such as ctrl+c, enter, or shift+left to a terminal block.",
        aliases: &[],
        examples: &["kore send-key %1 ctrl+c", "kore send-key %1 enter"],
    },
    CliCommandSpec {
        name: "capture",
        group: CliGroup::TerminalIo,
        summary: "Capture screen and scrollback output from a terminal block.",
        aliases: &[],
        examples: &["kore capture %1", "kore capture %1 --ansi"],
    },
    CliCommandSpec {
        name: "wake",
        group: CliGroup::TerminalIo,
        summary: "Wake a dormant block restored from a VtStore checkpoint.",
        aliases: &[],
        examples: &["kore wake %1"],
    },
    CliCommandSpec {
        name: "shell",
        group: CliGroup::TerminalIo,
        summary: "Print shell integration snippets that emit OSC 133 semantic marks",
        aliases: &[],
        examples: &[
            "kore shell init bash",
            "kore shell init zsh",
            "kore shell init fish",
        ],
    },
    CliCommandSpec {
        name: "kill",
        group: CliGroup::Workbench,
        summary: "Close one or more terminal or panel blocks.",
        aliases: &[],
        examples: &["kore kill %1", "kore kill --dry-run %1 %2"],
    },
    CliCommandSpec {
        name: "split",
        group: CliGroup::Layout,
        summary: "Split a pane in the layout tree.",
        aliases: &[],
        examples: &["kore split %1 --direction vertical"],
    },
    CliCommandSpec {
        name: "focus",
        group: CliGroup::Layout,
        summary: "Focus a block, window, or direction (left, right, up, down, next, prev).",
        aliases: &[],
        examples: &["kore focus %1", "kore focus right"],
    },
    CliCommandSpec {
        name: "zoom",
        group: CliGroup::Layout,
        summary: "Toggle or set zoom on a block.",
        aliases: &[],
        examples: &["kore zoom %1 --on", "kore zoom %1 --off"],
    },
    CliCommandSpec {
        name: "move",
        group: CliGroup::Layout,
        summary: "Move a block beside an anchor block.",
        aliases: &[],
        examples: &["kore move %1 right %2"],
    },
    CliCommandSpec {
        name: "swap",
        group: CliGroup::Layout,
        summary: "Swap two blocks in place.",
        aliases: &[],
        examples: &["kore swap %1 %2"],
    },
    CliCommandSpec {
        name: "resize",
        group: CliGroup::Layout,
        summary: "Resize a split border containing a block.",
        aliases: &[],
        examples: &["kore resize %1 --ratio 0.6"],
    },
    CliCommandSpec {
        name: "layout",
        group: CliGroup::Layout,
        summary: "Print the authoritative split layout tree.",
        aliases: &[],
        examples: &["kore layout", "kore layout --json"],
    },
    CliCommandSpec {
        name: "cp",
        group: CliGroup::FilesTransfers,
        summary: "Copy files or directories between local and remote hosts.",
        aliases: &[],
        examples: &["kore cp ./app.py %1:/tmp/", "kore cp -r %1:/var/log ./logs"],
    },
    CliCommandSpec {
        name: "forward",
        group: CliGroup::FilesTransfers,
        summary: "Forward TCP ports and sockets between this machine and the server.",
        aliases: &["fwd"],
        examples: &["kore forward new -L 8080:localhost:80", "kore forward ls"],
    },
    CliCommandSpec {
        name: "open",
        group: CliGroup::Workbench,
        summary:
            "Open URLs or files on the connected app, or open a polymorphic panel tab or layer.",
        aliases: &[],
        examples: &[
            "kore open https://example.com",
            "kore open --flavor file --path /tmp",
        ],
    },
    CliCommandSpec {
        name: "events",
        group: CliGroup::Workbench,
        summary: "Stream live v2.1 control events until Ctrl-C.",
        aliases: &[],
        examples: &["kore events", "kore events --all --json"],
    },
    CliCommandSpec {
        name: "wait",
        group: CliGroup::Workbench,
        summary: "Wait for a terminal block, window, or session to exit or close.",
        aliases: &[],
        examples: &["kore wait %1", "kore wait --timeout 30s %1"],
    },
    CliCommandSpec {
        name: "workspace",
        group: CliGroup::AutomationAgents,
        summary: "Declarative workspace orchestration (apply, snapshot, diff, undo).",
        aliases: &[],
        examples: &["kore workspace snapshot", "kore workspace apply -f ws.json"],
    },
    CliCommandSpec {
        name: "mcp",
        group: CliGroup::AutomationAgents,
        summary: "Run a Model Context Protocol server over stdio exposing Kore tools.",
        aliases: &[],
        examples: &["kore mcp"],
    },
    CliCommandSpec {
        name: "api",
        group: CliGroup::ServerMesh,
        summary: "Inspect and call the Kore server API (call, list, describe, raw).",
        aliases: &[],
        examples: &["kore api list", "kore api call server.status"],
    },
    CliCommandSpec {
        name: "pair",
        group: CliGroup::ServerMesh,
        summary: "Generate a short-lived single-use pairing code, URI, and terminal QR code.",
        aliases: &[],
        examples: &["kore pair", "kore pair --ttl 5m"],
    },
    CliCommandSpec {
        name: "server",
        group: CliGroup::ServerMesh,
        summary: "Manage the Kore server (run, start, stop, status, reload, logs).",
        aliases: &[],
        examples: &["kore server status", "kore server restart"],
    },
    CliCommandSpec {
        name: "config",
        group: CliGroup::ConfigDiagnostics,
        summary: "Work with Kore's config file (path, show, check, get, set).",
        aliases: &[],
        examples: &["kore config check", "kore config path"],
    },
    CliCommandSpec {
        name: "keymap",
        group: CliGroup::ConfigDiagnostics,
        summary: "Show, check, or export what each key does.",
        aliases: &[],
        examples: &["kore keymap", "kore keymap --json"],
    },
    CliCommandSpec {
        name: "login-server",
        group: CliGroup::ServerMesh,
        summary: "Run the multi-account login server or SSH remote server bootstrap helper.",
        aliases: &[],
        examples: &["kore login-server"],
    },
    CliCommandSpec {
        name: "completion",
        group: CliGroup::ConfigDiagnostics,
        summary: "Generate shell completion scripts (bash, zsh, fish, powershell, nu).",
        aliases: &[],
        examples: &["kore completion bash > kore.bash"],
    },
    CliCommandSpec {
        name: "terminfo",
        group: CliGroup::ConfigDiagnostics,
        summary: "Set up and report Kore's terminal type (xterm-kore or xterm-ghostty).",
        aliases: &[],
        examples: &["kore terminfo status", "kore terminfo setup"],
    },
    CliCommandSpec {
        name: "hosts",
        group: CliGroup::ServerMesh,
        summary: "Manage saved hosts in ~/.config/kore/hosts.json.",
        aliases: &[],
        examples: &["kore hosts list", "kore hosts add dev https://dev:8198"],
    },
    CliCommandSpec {
        name: "whoami",
        group: CliGroup::ServerMesh,
        summary: "Show caller identity, server status, and live terminal location.",
        aliases: &[],
        examples: &["kore whoami", "kore whoami --json"],
    },
    CliCommandSpec {
        name: "skill",
        group: CliGroup::AutomationAgents,
        summary: "Install, inspect, or remove agent skills and lifecycle hooks.",
        aliases: &[],
        examples: &["kore skill status", "kore skill setup"],
    },
    CliCommandSpec {
        name: "hooks",
        group: CliGroup::AutomationAgents,
        summary: "Inspect, install, uninstall, or run agent lifecycle hooks.",
        aliases: &[],
        examples: &["kore hooks status", "kore hooks install"],
    },
    CliCommandSpec {
        name: "version",
        group: CliGroup::ConfigDiagnostics,
        summary: "Print CLI version and supported API revision.",
        aliases: &[],
        examples: &["kore version", "kore version --json"],
    },
    CliCommandSpec {
        name: "help",
        group: CliGroup::ConfigDiagnostics,
        summary: "Show help about any command.",
        aliases: &[],
        examples: &["kore help", "kore help session"],
    },
    CliCommandSpec {
        name: "acp",
        group: CliGroup::AutomationAgents,
        summary: "Bridge an ACP coding agent to Kore OSC status and terminal blocks.",
        aliases: &[],
        examples: &["kore acp -- codex-acp"],
    },
    CliCommandSpec {
        name: "guide",
        group: CliGroup::ConfigDiagnostics,
        summary: "Show an agent-oriented guide to Kore workflows and commands.",
        aliases: &[],
        examples: &["kore guide"],
    },
    CliCommandSpec {
        name: "schema",
        group: CliGroup::ConfigDiagnostics,
        summary: "Print the machine-readable JSON contract schema for CLI and API surfaces.",
        aliases: &[],
        examples: &["kore schema"],
    },
];

/// Every visible top-level CLI command, grouped for help and `kore schema`.
pub fn cli_commands() -> &'static [CliCommandSpec] {
    CLI_COMMANDS
}

/// Look up a top-level CLI command by its canonical name.
pub fn cli_command(name: &str) -> Option<&'static CliCommandSpec> {
    CLI_COMMANDS.iter().find(|spec| spec.name == name)
}

/// Canonical group display order.
const GROUP_ORDER: &[CliGroup] = &[
    CliGroup::Workbench,
    CliGroup::Layout,
    CliGroup::TerminalIo,
    CliGroup::FilesTransfers,
    CliGroup::AutomationAgents,
    CliGroup::ServerMesh,
    CliGroup::ConfigDiagnostics,
];

/// Every CLI group, in display order.
pub fn group_order() -> &'static [CliGroup] {
    GROUP_ORDER
}

/// Human-readable heading for a CLI group.
pub fn group_label(group: CliGroup) -> &'static str {
    match group {
        CliGroup::Workbench => "Workbench",
        CliGroup::Layout => "Layout",
        CliGroup::TerminalIo => "Terminal I/O",
        CliGroup::FilesTransfers => "Files & Transfers",
        CliGroup::AutomationAgents => "Automation & Agents",
        CliGroup::ServerMesh => "Server & Mesh",
        CliGroup::ConfigDiagnostics => "Config & Diagnostics",
    }
}
