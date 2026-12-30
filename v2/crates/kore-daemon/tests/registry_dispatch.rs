//! Coverage guard for the registry-driven control dispatch table.
//!
//! Pure unit-level: compares `CONTROL_DISPATCH_TABLE` against
//! `kore_proto::registry::api_operations()` without booting a daemon.

use std::collections::BTreeSet;

use kore_daemon::api::rpc::dispatch_table::{
    control_dispatch_class, DispatchClass, CONTROL_DISPATCH_TABLE,
};
use kore_proto::registry::{api_operations, ApiSurface};

/// The async / PTY-spawning control methods that must dispatch outside
/// `ModelStore::store_lock`.
const ASYNC_METHODS: &[&str] = &[
    "session.create",
    "session.new_window",
    "session.new_split",
    "session.new_layer",
    "session.new_block",
    "client.perform",
    "client.action",
    "client.key",
    "block.event",
    "block.method",
    "block.wait",
];

fn registry_control_names() -> BTreeSet<&'static str> {
    api_operations()
        .into_iter()
        .filter(|op| op.surface == ApiSurface::Control)
        .map(|op| op.name)
        .collect()
}

#[test]
fn dispatch_table_covers_registry_control_methods_exactly() {
    let registry_control = registry_control_names();
    let table_names: BTreeSet<&str> = CONTROL_DISPATCH_TABLE.iter().map(|(name, _)| *name).collect();

    assert_eq!(
        table_names, registry_control,
        "CONTROL_DISPATCH_TABLE must cover every registry control method exactly"
    );
    assert_eq!(CONTROL_DISPATCH_TABLE.len(), registry_control.len());
    assert_eq!(registry_control.len(), 78, "control method count changed; update the table");

    for (name, class) in CONTROL_DISPATCH_TABLE {
        assert_eq!(
            control_dispatch_class(name),
            Some(*class),
            "lookup mismatch for {name}"
        );
    }
    assert_eq!(control_dispatch_class("session.no_such_method"), None);
    assert_eq!(control_dispatch_class("write"), None, "terminal-surface method must not be classified");
}

#[test]
fn dispatch_table_has_no_duplicates() {
    let mut seen = BTreeSet::new();
    for (name, _) in CONTROL_DISPATCH_TABLE {
        assert!(seen.insert(*name), "duplicate control dispatch entry {name}");
    }
    assert_eq!(seen.len(), CONTROL_DISPATCH_TABLE.len());
}

#[test]
fn async_dispatch_set_is_exact() {
    let async_table: BTreeSet<&str> = CONTROL_DISPATCH_TABLE
        .iter()
        .filter(|(_, class)| *class == DispatchClass::Async)
        .map(|(name, _)| *name)
        .collect();
    let expected: BTreeSet<&str> = ASYNC_METHODS.iter().copied().collect();

    assert_eq!(
        async_table, expected,
        "Async class must be exactly the 11 async / PTY-spawning control methods"
    );
    assert_eq!(expected.len(), 11);
    let registry_control = registry_control_names();
    for name in ASYNC_METHODS {
        assert!(
            registry_control.contains(name),
            "async method {name} is not a registry control method"
        );
    }
}
