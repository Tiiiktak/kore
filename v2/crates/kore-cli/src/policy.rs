//! Coarse operation risk classification for destructive command previews.
//!
//! Risk levels:
//! - `R0` read-only
//! - `R1` ephemeral / focus / resize
//! - `R2` workspace mutate (create / move / configure panels)
//! - `R3` destructive or cross-host exec (close / destroy / kill)

/// Coarse risk level for a high-level CLI operation that does not map 1:1 to a
/// single daemon RPC.
///
/// - `workspace.apply` (R2): creates windows/blocks (`session.new_window`).
/// - `workspace.undo` (R2): closes only the windows recorded by the apply
///   journal, so it stays in the workspace-mutate tier rather than arbitrary
///   destructive close.
///
/// Unknown names fall through to [`risk_level`] so RPC method names still work.
pub fn command_risk_level(command: &str) -> &'static str {
    match command {
        "workspace.apply" | "workspace.undo" => "R2",
        other => risk_level(other),
    }
}

/// Coarse risk level for a daemon RPC method name.
pub fn risk_level(action: &str) -> &'static str {
    match action {
        "session.destroy" | "block.close" | "session.close_window" | "session.close_layer"
        | "session.detach_block" | "session.disown_block" => "R3",
        "session.new_window" | "session.new_split" | "session.new_block" | "session.new_layer"
        | "session.set_block_config" | "session.set_block_label" | "session.set_window_label"
        | "session.set_label" | "session.move_block" | "session.move_window" | "session.move"
        | "session.swap_blocks" | "session.float_block" | "session.transfer_window" => "R2",
        "session.focus_block" | "session.focus_window" | "session.focus_direction"
        | "session.focus_next_pane" | "session.focus_previous_pane" | "session.focus_next_window"
        | "session.focus_previous_window" | "session.resize_pane" | "session.zoom_block"
        | "session.raise_layer" | "session.lower_layer" | "session.resize_layer"
        | "session.set_layer_state" => "R1",
        _ => "R0",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_levels_cover_the_four_tiers() {
        assert_eq!(risk_level("session.destroy"), "R3");
        assert_eq!(risk_level("block.close"), "R3");
        assert_eq!(risk_level("session.new_window"), "R2");
        assert_eq!(risk_level("session.focus_block"), "R1");
        assert_eq!(risk_level("session.view"), "R0");
        assert_eq!(risk_level("unknown.method"), "R0");
    }

    #[test]
    fn workspace_commands_are_r2_risk() {
        assert_eq!(command_risk_level("workspace.apply"), "R2");
        assert_eq!(command_risk_level("workspace.undo"), "R2");
        // RPC method names still resolve through the shared table.
        assert_eq!(command_risk_level("session.destroy"), "R3");
        assert_eq!(command_risk_level("session.new_window"), "R2");
        assert_eq!(command_risk_level("unknown.method"), "R0");
    }
}
