//! Registry-driven dispatch classification for control methods.
//!
//! [`CONTROL_DISPATCH_TABLE`] assigns every control method declared by
//! `kore_proto::registry::api_operations()` (surface `Control`) to the path
//! [`super::control::dispatch_control_method`] must take:
//!
//! * [`DispatchClass::Async`] — spawns PTYs or performs blocking I/O and runs
//!   outside `ModelStore::store_lock`.
//! * [`DispatchClass::Mutate`] — synchronous state mutation, atomic under
//!   `ModelStore::mutate_and_commit` (plus `batch.apply`, which replays those
//!   synchronous mutations).
//! * [`DispatchClass::ReadOnly`] — everything served under `read_locked` by
//!   `dispatch_readonly_or_runtime` (reads, runtime-only operations, hosts, server).
//!
//! `tests/registry_dispatch.rs` guards that the table covers the registry
//! exactly, so a new control method cannot be added without choosing a class.

/// How `dispatch_control_method` executes a control method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchClass {
    /// Async / PTY-spawning: must NOT hold `store_lock` across I/O.
    Async,
    /// Synchronous state mutation under `ModelStore::mutate_and_commit`
    /// (plus `batch.apply`, which replays such mutations).
    Mutate,
    /// Served under `read_locked` by `dispatch_readonly_or_runtime`.
    ReadOnly,
}

impl DispatchClass {
    pub fn as_str(self) -> &'static str {
        match self {
            DispatchClass::Async => "async",
            DispatchClass::Mutate => "mutate",
            DispatchClass::ReadOnly => "read_only",
        }
    }
}

/// `(method name, dispatch class)` for every control method in
/// `kore_proto::registry::api_operations()`. Kept in `METHODS` order.
pub const CONTROL_DISPATCH_TABLE: &[(&str, DispatchClass)] = &[
    // session lifecycle
    ("session.create", DispatchClass::Async),
    ("session.destroy", DispatchClass::Mutate),
    ("session.list", DispatchClass::ReadOnly),
    ("session.move", DispatchClass::Mutate),
    ("session.set_label", DispatchClass::Mutate),
    ("session.view", DispatchClass::ReadOnly),
    ("session.list_blocks", DispatchClass::ReadOnly),
    ("session.list_clients", DispatchClass::ReadOnly),
    ("session.help", DispatchClass::ReadOnly),
    // attachment
    ("session.attach", DispatchClass::ReadOnly),
    ("session.attach_all", DispatchClass::ReadOnly),
    ("session.bootstrap", DispatchClass::ReadOnly),
    ("session.detach", DispatchClass::ReadOnly),
    // windows
    ("session.new_window", DispatchClass::Async),
    ("session.close_window", DispatchClass::Mutate),
    ("session.focus_window", DispatchClass::Mutate),
    ("session.focus_next_window", DispatchClass::Mutate),
    ("session.focus_previous_window", DispatchClass::Mutate),
    ("session.move_window", DispatchClass::Mutate),
    ("session.set_window_label", DispatchClass::Mutate),
    ("session.transfer_window", DispatchClass::Mutate),
    // splits, blocks, panes
    ("session.new_split", DispatchClass::Async),
    ("session.new_block", DispatchClass::Async),
    ("session.describe_block", DispatchClass::ReadOnly),
    ("session.detach_block", DispatchClass::Mutate),
    ("session.move_block", DispatchClass::Mutate),
    ("session.swap_blocks", DispatchClass::Mutate),
    ("session.resize_pane", DispatchClass::Mutate),
    ("session.zoom_block", DispatchClass::Mutate),
    ("session.set_block_label", DispatchClass::Mutate),
    ("session.set_block_config", DispatchClass::Mutate),
    ("session.own_block", DispatchClass::ReadOnly),
    ("session.disown_block", DispatchClass::ReadOnly),
    // focus
    ("session.focus_block", DispatchClass::Mutate),
    ("session.focus_direction", DispatchClass::Mutate),
    ("session.focus_next_pane", DispatchClass::Mutate),
    ("session.focus_previous_pane", DispatchClass::Mutate),
    ("focus_history.reverse", DispatchClass::Mutate),
    // floating layers
    ("session.new_layer", DispatchClass::Async),
    ("session.float_block", DispatchClass::Mutate),
    ("session.close_layer", DispatchClass::Mutate),
    ("session.raise_layer", DispatchClass::Mutate),
    ("session.lower_layer", DispatchClass::Mutate),
    ("session.resize_layer", DispatchClass::Mutate),
    ("session.set_layer_state", DispatchClass::Mutate),
    // blocks
    ("block.close", DispatchClass::Mutate),
    ("block.event", DispatchClass::Async),
    ("block.method", DispatchClass::Async),
    ("block.wait", DispatchClass::Async),
    ("block_creator.list", DispatchClass::ReadOnly),
    ("data.connect", DispatchClass::ReadOnly),
    // clients
    ("client.list", DispatchClass::ReadOnly),
    ("client.inspect", DispatchClass::ReadOnly),
    ("client.set_label", DispatchClass::ReadOnly),
    ("client.undo_close", DispatchClass::Mutate),
    ("client.perform", DispatchClass::Async),
    ("client.reply", DispatchClass::ReadOnly),
    ("client.keymap", DispatchClass::ReadOnly),
    ("client.action", DispatchClass::Async),
    ("client.key", DispatchClass::Async),
    ("client.set_script", DispatchClass::ReadOnly),
    // targets
    ("target.resolve", DispatchClass::ReadOnly),
    ("target.complete", DispatchClass::ReadOnly),
    // server and hosts
    ("server.status", DispatchClass::ReadOnly),
    ("server.version", DispatchClass::ReadOnly),
    ("server.whoami", DispatchClass::ReadOnly),
    ("server.config_reload", DispatchClass::ReadOnly),
    ("server.stop", DispatchClass::ReadOnly),
    ("server.pairing.open", DispatchClass::ReadOnly),
    ("server.pairing.confirm", DispatchClass::ReadOnly),
    ("server.pairing.reject", DispatchClass::ReadOnly),
    ("server.pairing.close", DispatchClass::ReadOnly),
    ("server.pairing.remove", DispatchClass::ReadOnly),
    ("hosts.list", DispatchClass::ReadOnly),
    ("hosts.put", DispatchClass::ReadOnly),
    ("hosts.remove", DispatchClass::ReadOnly),
    // batch
    ("batch.apply", DispatchClass::Mutate),
    // discovery
    ("help.all", DispatchClass::ReadOnly),
];

/// Dispatch class for one control method, or `None` if the method is unknown.
pub fn control_dispatch_class(name: &str) -> Option<DispatchClass> {
    CONTROL_DISPATCH_TABLE
        .iter()
        .find_map(|(candidate, class)| (*candidate == name).then_some(*class))
}
