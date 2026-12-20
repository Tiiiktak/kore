import Foundation
import Observation
import KoreProtocol
import KoreTerminalCore

/// Fine-grained per-pane live state (`@Observable`) decoupled from `WorkspaceModel`.
///
/// Observing one property on a single pane (e.g. `entry.progress` in `PaneCardView` or
/// `entry.title` in `SidebarView`) subscribes ONLY to that property of that pane.
/// High-frequency keystroke `term_input_ack` updates (`pendingInputCount`) never
/// invalidate the sidebar, top bar, window backdrop, or sibling panes.
@MainActor
@Observable
final class PaneLiveEntry: Identifiable {
    let blockID: String
    var id: String { blockID }

    private(set) var title: String = ""
    private(set) var cwd: String = ""
    private(set) var activity: String? = nil
    private(set) var progress: KoreTerminalProgressState = KoreTerminalProgressState()
    private(set) var lastSemanticPrompt: KoreSemanticPromptEvent? = nil
    private(set) var notifications: [KoreTerminalNotification] = []
    private(set) var hasNotifications: Bool = false
    private(set) var started: Bool = false
    private(set) var paused: Bool = false
    private(set) var lastError: String? = nil
    private(set) var pendingInputCount: Int = 0
    private(set) var cols: Int = 0
    private(set) var rows: Int = 0
    private(set) var modeBits: UInt32 = 0
    private(set) var rawState: KoreTerminalPaneState? = nil

    init(blockID: String, state: KoreTerminalPaneState? = nil) {
        self.blockID = blockID
        if let state {
            apply(state)
        }
    }

    func apply(_ next: KoreTerminalPaneState?) {
        guard let next else {
            if rawState != nil { rawState = nil }
            if !title.isEmpty { title = "" }
            if !cwd.isEmpty { cwd = "" }
            if activity != nil { activity = nil }
            if progress != KoreTerminalProgressState() { progress = KoreTerminalProgressState() }
            if lastSemanticPrompt != nil { lastSemanticPrompt = nil }
            if !notifications.isEmpty { notifications = [] }
            if hasNotifications { hasNotifications = false }
            if started { started = false }
            if paused { paused = false }
            if lastError != nil { lastError = nil }
            if pendingInputCount != 0 { pendingInputCount = 0 }
            if cols != 0 { cols = 0 }
            if rows != 0 { rows = 0 }
            if modeBits != 0 { modeBits = 0 }
            return
        }

        if rawState != next { rawState = next }
        if title != next.viewport.title { title = next.viewport.title }
        if cwd != next.viewport.cwd { cwd = next.viewport.cwd }
        let nextActivity: String? = next.programStatus.records.isEmpty ? nil : next.programStatus.activity
        if activity != nextActivity { activity = nextActivity }
        if progress != next.progress { progress = next.progress }
        if lastSemanticPrompt != next.lastSemanticPrompt { lastSemanticPrompt = next.lastSemanticPrompt }
        if notifications != next.notifications { notifications = next.notifications }
        let nextHasNotif = !next.notifications.isEmpty
        if hasNotifications != nextHasNotif { hasNotifications = nextHasNotif }
        if started != next.started { started = next.started }
        if paused != next.paused { paused = next.paused }
        if lastError != next.lastError { lastError = next.lastError }
        let nextPending = next.input.pending.count
        if pendingInputCount != nextPending { pendingInputCount = nextPending }
        if cols != next.viewport.cols { cols = next.viewport.cols }
        if rows != next.viewport.rows { rows = next.viewport.rows }
        if modeBits != next.viewport.modeBits { modeBits = next.viewport.modeBits }
    }
}

/// Isolated `@Observable` store for live terminal stream status, per-pane live state,
/// and terminal notifications. Keeps high-frequency terminal streaming completely out
/// of `WorkspaceModel.objectWillChange`.
@MainActor
@Observable
final class PaneLiveStateStore {
    var terminalState: KoreTerminalStreamController.State = .idle
    var terminalShouldRetry: Bool = false
    var terminalNotifications: [KoreTerminalNotification] = []
    /// Full dictionary mirror for legacy callers (`model.terminalPanes[id]`).
    /// New views should prefer `entry(for:)` for per-pane/per-property tracking.
    private(set) var panes: [String: KoreTerminalPaneState] = [:]

    @ObservationIgnored
    private var entries: [String: PaneLiveEntry] = [:]
    @ObservationIgnored
    private var latestPanes: [String: KoreTerminalPaneState] = [:]

    /// Returns a stable per-pane `@Observable` entry without subscribing to other panes
    /// or to the full `panes` dictionary.
    func entry(for blockID: String) -> PaneLiveEntry {
        if let existing = entries[blockID] {
            return existing
        }
        let created = PaneLiveEntry(blockID: blockID, state: latestPanes[blockID])
        entries[blockID] = created
        return created
    }

    func paneState(for blockID: String) -> KoreTerminalPaneState? {
        entry(for: blockID).rawState
    }

    func updateStreamState(_ state: KoreTerminalStreamController.State) {
        if terminalState != state {
            terminalState = state
        }
        if case .failed = state {
            if !terminalShouldRetry { terminalShouldRetry = true }
        } else if case .open = state {
            if terminalShouldRetry { terminalShouldRetry = false }
        }
    }

    func syncPanes(_ incoming: [String: KoreTerminalPaneState]) {
        // Update existing and added panes field-by-field.
        for (id, state) in incoming {
            if let entry = entries[id] {
                entry.apply(state)
            } else {
                entries[id] = PaneLiveEntry(blockID: id, state: state)
            }
        }
        // Clear any removed panes while preserving live observers if a view is tearing down.
        for (id, entry) in entries where incoming[id] == nil {
            entry.apply(nil)
        }
        latestPanes = incoming
        if panes != incoming {
            panes = incoming
        }
        let merged = Array(incoming.values
            .flatMap(\.notifications)
            .sorted { $0.date > $1.date }
            .prefix(32))
        if terminalNotifications != merged {
            terminalNotifications = merged
        }
    }

    func dismissNotification(_ notification: KoreTerminalNotification) {
        terminalNotifications.removeAll { $0.id == notification.id }
    }

    func reset() {
        if terminalState != .idle { terminalState = .idle }
        if terminalShouldRetry { terminalShouldRetry = false }
        if !terminalNotifications.isEmpty { terminalNotifications = [] }
        latestPanes.removeAll()
        if !panes.isEmpty { panes = [:] }
        for entry in entries.values {
            entry.apply(nil)
        }
        entries.removeAll()
    }
}

/// Isolated `@Observable` store for live host telemetry (WebSocket RTT pings and
/// `/api/v2/sysinfo` metrics) so periodic telemetry updates never re-render the
/// workspace shell, sidebar buttons, or terminal panes.
@MainActor
@Observable
final class HostTelemetryStore {
    var terminalRTTms: Int? = nil
    var nodesByIP: [String: KoreTelemetryNodeSysinfo] = [:]
    var primaryMetrics: KoreTelemetryNodeSysinfo? = nil
    var sysinfoLatencyMs: Int? = nil
    var isLoadingSysinfo: Bool = false
    var lastUpdatedAt: Date? = nil
    var lastError: String? = nil

    func updateRTT(_ rtt: Int?) {
        if terminalRTTms != rtt {
            terminalRTTms = rtt
        }
    }

    func updateSysinfo(
        nodes: [String: KoreTelemetryNodeSysinfo],
        primary: KoreTelemetryNodeSysinfo?,
        latencyMs: Int?,
        updatedAt: Date = Date()
    ) {
        if nodesByIP != nodes { nodesByIP = nodes }
        if primaryMetrics != primary { primaryMetrics = primary }
        if sysinfoLatencyMs != latencyMs { sysinfoLatencyMs = latencyMs }
        lastUpdatedAt = updatedAt
        if lastError != nil { lastError = nil }
    }

    func reset() {
        if terminalRTTms != nil { terminalRTTms = nil }
        if !nodesByIP.isEmpty { nodesByIP = [:] }
        if primaryMetrics != nil { primaryMetrics = nil }
        if sysinfoLatencyMs != nil { sysinfoLatencyMs = nil }
        if isLoadingSysinfo { isLoadingSysinfo = false }
        if lastUpdatedAt != nil { lastUpdatedAt = nil }
        if lastError != nil { lastError = nil }
    }
}
