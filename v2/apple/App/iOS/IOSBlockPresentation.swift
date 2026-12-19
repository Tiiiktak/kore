#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Activity priority order matching Rex (`Blocked > Error > Done > Working > Idle`).
enum IOSActivityState: Int, Comparable, CaseIterable, Sendable {
    case blocked
    case error
    case done
    case working
    case idle

    init?(block: KoreBlock?, pane: KoreTerminalPaneState? = nil) {
        let raw = block?.agent?.activity?.lowercased()
            ?? pane?.programStatus.activity.lowercased()
        switch raw {
        case "blocked", "waiting", "needs_input", "approval":
            self = .blocked
        case "error", "failed", "exited_error":
            self = .error
        case "done", "finished", "complete", "completed":
            self = .done
        case "working", "running", "busy", "thinking", "active":
            self = .working
        case "idle":
            if let exitCode = block?.exitCode, exitCode != 0 {
                self = .error
            } else {
                self = .idle
            }
        default:
            if let exitCode = block?.exitCode, exitCode != 0 {
                self = .error
            } else if block?.status.lowercased() == "exited" {
                self = .done
            } else {
                return nil
            }
        }
    }

    static func < (lhs: Self, rhs: Self) -> Bool {
        lhs.rawValue < rhs.rawValue
    }

    var badgeTitle: String {
        switch self {
        case .blocked: return "Blocked"
        case .error: return "Error"
        case .done: return "Done"
        case .working: return "Working"
        case .idle: return "Idle"
        }
    }

    var needsAttention: Bool {
        switch self {
        case .blocked, .error, .done: return true
        case .working, .idle: return false
        }
    }
}

/// Tracks per-block viewed state scoped by host ID so attention dots clear as soon as a pane
/// is opened or focused, never reappear while viewed, drop closed blocks when a host's blocks
/// load, and coalesce persistence writes to `UserDefaults` (block IDs and timestamps only; no secrets).
@MainActor
final class IOSUnreadTracker: ObservableObject {
    static let shared = IOSUnreadTracker()

    private struct Snapshot: Codable, Equatable {
        let updatedAt: UInt64
        let status: String
        let activity: String?
    }

    private struct HostState: Codable, Equatable {
        var viewed: [String: Snapshot]
        var manualUnread: [String]
    }

    private struct PersistedState: Codable {
        var hosts: [String: HostState]
    }

    private static let defaultsKey = "KoreIOSUnreadStateV2"
    private static let maxEntriesPerHost = 512
    private static let maxHosts = 32
    private static let persistDebounce: Duration = .seconds(1)

    @Published private var viewedByHost: [String: [String: Snapshot]] = [:]
    @Published private var manualUnreadByHost: [String: Set<String>] = [:]
    /// Worker/host bucket keys seen under each primary host during this app run, so closing the
    /// last block on a worker node still prunes that worker's bucket without touching other servers.
    private var seenHostsByPrimary: [String: Set<String>] = [:]

    private var persistTask: Task<Void, Never>?
    private var isDirty = false
    private var lifecycleObservers: [NSObjectProtocol] = []

    private init() {
        loadPersistedState()
        let center = NotificationCenter.default
        for name in [UIApplication.willResignActiveNotification, UIApplication.didEnterBackgroundNotification] {
            let token = center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    self?.flushPersist()
                }
            }
            lifecycleObservers.append(token)
        }
    }

    private func hostKey(for block: KoreBlock, fallbackHostID: String?) -> String {
        if !block.hostID.isEmpty { return block.hostID }
        if let fallbackHostID, !fallbackHostID.isEmpty { return fallbackHostID }
        return "default"
    }

    func markViewed(block: KoreBlock, hostID: String? = nil) {
        let host = hostKey(for: block, fallbackHostID: hostID)
        var manual = manualUnreadByHost[host] ?? []
        let removedManual = manual.remove(block.id) != nil
        if removedManual {
            if manual.isEmpty {
                manualUnreadByHost.removeValue(forKey: host)
            } else {
                manualUnreadByHost[host] = manual
            }
        }
        let snap = Snapshot(updatedAt: block.updatedAt, status: block.status, activity: block.agent?.activity)
        var viewed = viewedByHost[host] ?? [:]
        let changedViewed = viewed[block.id] != snap
        if changedViewed {
            viewed[block.id] = snap
            viewedByHost[host] = viewed
        }
        if removedManual || changedViewed {
            schedulePersist()
        }
    }

    func toggleUnread(block: KoreBlock, hostID: String? = nil) {
        if hasUnreadAttention(block: block, pane: nil, hostID: hostID) {
            markViewed(block: block, hostID: hostID)
        } else {
            let host = hostKey(for: block, fallbackHostID: hostID)
            var manual = manualUnreadByHost[host] ?? []
            if manual.insert(block.id).inserted {
                manualUnreadByHost[host] = manual
                schedulePersist()
            }
        }
    }

    func hasUnreadAttention(
        block: KoreBlock?,
        pane: KoreTerminalPaneState? = nil,
        isCurrentlyViewed: Bool = false,
        hostID: String? = nil
    ) -> Bool {
        guard let block else { return false }
        let host = hostKey(for: block, fallbackHostID: hostID)
        if manualUnreadByHost[host]?.contains(block.id) == true { return true }
        if isCurrentlyViewed { return false }
        guard let state = IOSActivityState(block: block, pane: pane), state.needsAttention else {
            return false
        }
        if let seen = viewedByHost[host]?[block.id],
           block.updatedAt <= seen.updatedAt,
           block.status == seen.status,
           block.agent?.activity == seen.activity {
            return false
        }
        return true
    }

    /// Drops persisted unread/viewed entries for blocks that no longer exist on the connected
    /// daemon, covering the primary host, every worker node host ID present in `blocks` (or
    /// previously seen for this primary host), and the `"default"` bucket used by blocks with
    /// an empty `host_id`.
    func prune(primaryHostID: String?, blocks: [KoreBlock]) {
        var keptByHost: [String: Set<String>] = [:]
        for block in blocks {
            let key = hostKey(for: block, fallbackHostID: nil)
            keptByHost[key, default: []].insert(block.id)
        }

        let primaryKey = (primaryHostID?.isEmpty == false) ? primaryHostID! : "default"
        var hostsToPrune: Set<String> = ["default", primaryKey]
        hostsToPrune.formUnion(keptByHost.keys)
        if let seen = seenHostsByPrimary[primaryKey] {
            hostsToPrune.formUnion(seen)
        }
        seenHostsByPrimary[primaryKey, default: []].formUnion(keptByHost.keys)

        var changed = false
        for host in hostsToPrune {
            if pruneBucket(host, keeping: keptByHost[host] ?? []) {
                changed = true
            }
        }
        if changed {
            schedulePersist()
        }
    }

    private func pruneBucket(_ hostID: String, keeping blockIDs: Set<String>) -> Bool {
        var changed = false
        if let existingViewed = viewedByHost[hostID] {
            let filtered = existingViewed.filter { blockIDs.contains($0.key) }
            if filtered.count != existingViewed.count {
                if filtered.isEmpty {
                    viewedByHost.removeValue(forKey: hostID)
                } else {
                    viewedByHost[hostID] = filtered
                }
                changed = true
            }
        }
        if let existingManual = manualUnreadByHost[hostID] {
            let filtered = existingManual.intersection(blockIDs)
            if filtered.count != existingManual.count {
                if filtered.isEmpty {
                    manualUnreadByHost.removeValue(forKey: hostID)
                } else {
                    manualUnreadByHost[hostID] = filtered
                }
                changed = true
            }
        }
        return changed
    }

    private func loadPersistedState() {
        guard let data = UserDefaults.standard.data(forKey: Self.defaultsKey),
              let decoded = try? JSONDecoder().decode(PersistedState.self, from: data) else {
            return
        }
        var nextViewed: [String: [String: Snapshot]] = [:]
        var nextManual: [String: Set<String>] = [:]
        for (host, state) in decoded.hosts {
            if !state.viewed.isEmpty {
                nextViewed[host] = state.viewed
            }
            if !state.manualUnread.isEmpty {
                nextManual[host] = Set(state.manualUnread)
            }
        }
        viewedByHost = nextViewed
        manualUnreadByHost = nextManual
    }

    private func schedulePersist() {
        isDirty = true
        persistTask?.cancel()
        persistTask = Task { [weak self] in
            try? await Task.sleep(for: Self.persistDebounce)
            guard !Task.isCancelled, let self else { return }
            self.flushPersist()
        }
    }

    func flushPersist() {
        guard isDirty else { return }
        isDirty = false
        persistTask?.cancel()
        persistTask = nil

        let allHosts = Set(viewedByHost.keys).union(manualUnreadByHost.keys)
        var hostsPayload: [String: HostState] = [:]
        for host in allHosts {
            var viewed = viewedByHost[host] ?? [:]
            if viewed.count > Self.maxEntriesPerHost {
                let newest = viewed.sorted { $0.value.updatedAt > $1.value.updatedAt }
                    .prefix(Self.maxEntriesPerHost)
                viewed = Dictionary(uniqueKeysWithValues: newest.map { ($0.key, $0.value) })
                viewedByHost[host] = viewed
            }
            var manual = Array(manualUnreadByHost[host] ?? []).sorted()
            if manual.count > Self.maxEntriesPerHost {
                manual = Array(manual.suffix(Self.maxEntriesPerHost))
                manualUnreadByHost[host] = Set(manual)
            }
            if !viewed.isEmpty || !manual.isEmpty {
                hostsPayload[host] = HostState(viewed: viewed, manualUnread: manual)
            }
        }
        if hostsPayload.count > Self.maxHosts {
            let newestHosts = hostsPayload.sorted { lhs, rhs in
                let lMax = lhs.value.viewed.values.map(\.updatedAt).max() ?? 0
                let rMax = rhs.value.viewed.values.map(\.updatedAt).max() ?? 0
                return lMax > rMax
            }.prefix(Self.maxHosts)
            hostsPayload = Dictionary(uniqueKeysWithValues: newestHosts.map { ($0.key, $0.value) })
        }

        let state = PersistedState(hosts: hostsPayload)
        if let data = try? JSONEncoder().encode(state) {
            UserDefaults.standard.set(data, forKey: Self.defaultsKey)
        }
    }
}

/// Visual identity of an agent or terminal app badge matching rex-ios-ui-spec §1.1.
enum IOSProgramKind: Equatable, Sendable {
    case claude
    case codex
    case gemini
    case git
    case neovim
    case turborepo
    case docker
    case btop
    case k9s
    case terminal

    init(block: KoreBlock?) {
        // 1. Authoritative provider field (exact token match).
        if let provider = block?.agent?.provider, let kind = Self.classifyExecutableToken(provider, allowGenericTop: false) {
            self = kind
            return
        }
        // 2. Foreground process executable basename (exact token match).
        if let fg = block?.fgProcess, let kind = Self.classifyProcess(fg) {
            self = kind
            return
        }
        // 3. Last resort: title/name word-boundary tokens (skipping path segments and generic words like "top").
        for text in [block?.customTitle, block?.title, block?.name].compactMap({ $0 }) {
            if let kind = Self.classifyTitleFallback(text) {
                self = kind
                return
            }
        }
        self = .terminal
    }

    private static func classifyProcess(_ raw: String) -> IOSProgramKind? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let firstWord = trimmed.split(whereSeparator: \.isWhitespace).first.map(String.init) ?? trimmed
        let basename = (firstWord as NSString).lastPathComponent
        let cleaned = basename.hasPrefix("-") ? String(basename.dropFirst()) : basename
        return classifyExecutableToken(cleaned, allowGenericTop: true)
    }

    private static func classifyTitleFallback(_ text: String) -> IOSProgramKind? {
        // Skip whitespace-separated tokens that look like file paths (e.g. "~/claude-notes", "./Desktop").
        for rawWord in text.split(whereSeparator: \.isWhitespace) {
            let word = String(rawWord)
            if word.contains("/") || word.hasPrefix("~") { continue }
            let token = word.trimmingCharacters(in: CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-_")).inverted)
            if let kind = classifyExecutableToken(token, allowGenericTop: false) {
                return kind
            }
        }
        return nil
    }

    private static func classifyExecutableToken(_ raw: String, allowGenericTop: Bool) -> IOSProgramKind? {
        let token = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !token.isEmpty else { return nil }
        switch token {
        case "claude", "claude-code", "claude_code":
            return .claude
        case "codex", "openai":
            return .codex
        case "gemini", "gemini-cli", "agy":
            return .gemini
        case "git", "lazygit", "tig", "gitui":
            return .git
        case "nvim", "neovim", "vim", "vi":
            return .neovim
        case "turbo", "turborepo":
            return .turborepo
        case "docker", "lazydocker", "podman":
            return .docker
        case "btop", "htop", "btm", "glances":
            return .btop
        case "top":
            return allowGenericTop ? .btop : nil
        case "k9s", "kubectl":
            return .k9s
        default:
            return nil
        }
    }

    var isCodingAgent: Bool {
        switch self {
        case .claude, .codex, .gemini: return true
        default: return false
        }
    }

    var symbolName: String {
        switch self {
        case .claude: return "sun.max.fill"
        case .codex: return "cube.fill"
        case .gemini: return "sparkle"
        case .git: return "plusminus.circle"
        case .neovim: return "chevron.left.forwardslash.chevron.right"
        case .turborepo: return "circle.circle.fill"
        case .docker: return "shippingbox.fill"
        case .btop: return "gauge.with.dots.needle.33percent"
        case .k9s: return "hexagon.fill"
        case .terminal: return "terminal.fill"
        }
    }

    /// Compact monochrome glyph for the iPhone bottom Pane-Switcher Dock (spec §2.3 / S3).
    var dockSymbolName: String {
        switch self {
        case .claude: return "sparkle"
        case .codex: return "cube"
        case .gemini: return "sparkles"
        case .git: return "plusminus.circle"
        case .neovim: return "chevron.left.forwardslash.chevron.right"
        case .turborepo: return "bolt.fill"
        case .docker: return "shippingbox"
        case .btop: return "gauge.with.dots.needle.33percent"
        case .k9s: return "hexagon"
        case .terminal: return "terminal"
        }
    }

    var backgroundColor: Color {
        switch self {
        case .claude: return Color(koreHex: 0xD9603B)
        case .codex: return Color(koreHex: 0xF2A71B)
        case .gemini: return Color(koreHex: 0xFFFFFF)
        case .git: return Color(koreHex: 0x38B54A)
        case .neovim: return Color(koreHex: 0x1E9AD6)
        case .turborepo: return Color(koreHex: 0xFF1E8E)
        case .docker: return Color(koreHex: 0x1F6FEB)
        case .btop: return Color(koreHex: 0x2C2C2E)
        case .k9s: return Color(koreHex: 0x2B6CF6)
        case .terminal: return Color(koreHex: 0x2C2C2E)
        }
    }

    var foregroundColor: Color {
        switch self {
        case .gemini: return Color(koreHex: 0x4A7BFF)
        case .btop: return Color(koreHex: 0xD94141)
        default: return .white
        }
    }

    var needsBorderInAllTabs: Bool {
        self == .gemini
    }

    var needsBorderInAgentFocus: Bool {
        self == .gemini || self == .codex
    }
}

/// Text & metadata formatting helpers matching rex-ios-ui-spec §1.2, §2.1, §2.2.
enum IOSBlockPresentation {
    /// Matches the live Metal VT renderer background (`KoreVTTheme.kore.background`)
    /// so the header bar, pane card padding, and terminal canvas have zero seam.
    static var terminalSurfaceColor: Color {
        let c = KoreVTTheme.kore.background
        return Color(red: c.red, green: c.green, blue: c.blue)
    }

    static func displayTitle(_ block: KoreBlock?, fallback: String) -> String {
        guard let block else { return fallback }
        if let custom = block.customTitle, !custom.isEmpty { return custom }
        if let agentTitle = block.agent?.title, !agentTitle.isEmpty { return agentTitle }
        if let provider = block.agent?.provider, !provider.isEmpty {
            return canonicalProviderName(provider)
        }
        if !block.title.isEmpty { return block.title }
        if let fg = block.fgProcess, !fg.isEmpty { return fg }
        return block.name.isEmpty ? fallback : block.name
    }

    static func canonicalProviderName(_ provider: String) -> String {
        switch provider.lowercased() {
        case "claude", "claude-code", "claude_code": return "Claude Code"
        case "codex": return "Codex"
        case "gemini", "agy": return "Gemini"
        default: return provider
        }
    }

    static func abbreviatedCwd(_ block: KoreBlock?) -> String? {
        guard let cwd = block?.cwd, !cwd.isEmpty else { return nil }
        return abbreviatePath(cwd)
    }

    static func abbreviatePath(_ path: String) -> String {
        if path == "/root" || path.hasPrefix("/root/") {
            return "~" + path.dropFirst(5)
        }
        for prefix in ["/home/", "/Users/"] where path.hasPrefix(prefix) {
            let rest = path.dropFirst(prefix.count)
            guard let slash = rest.firstIndex(of: "/") else { return "~" }
            return "~" + rest[slash...]
        }
        return path
    }

    static func sessionDisplayName(_ sessionID: String) -> String {
        if sessionID.hasPrefix("session:") {
            return String(sessionID.dropFirst("session:".count))
        }
        return sessionID
    }

    /// Returns the human-readable session subtitle for `sessionID` from `KoreSessionSummary.label`
    /// or a matching `KoreSessionView.label`, falling back to a readable block name, host label, or stripped ID.
    static func sessionSubtitle(
        sessionID: String?,
        objectModel: KoreAdaptedObjectModel?,
        sessions: [KoreSessionSummary] = [],
        block: KoreBlock? = nil,
        fallbackHost: KoreHost? = nil
    ) -> String {
        if let sid = sessionID, !sid.isEmpty {
            if let summary = sessions.first(where: { $0.sessionID == sid && !$0.label.isEmpty }) {
                return summary.label
            }
            if let view = objectModel?.view, view.sessionID == sid, !view.label.isEmpty {
                return view.label
            }
        }
        if let name = block?.name, !name.isEmpty, name != block?.id {
            return name
        }
        if let fallbackHost {
            return hostDisplayName(fallbackHost)
        }
        if let sessionID, !sessionID.isEmpty {
            return sessionDisplayName(sessionID)
        }
        return "Session"
    }

    /// Returns a human-readable header for a session group in the Sessions list:
    /// prefers a matching `KoreSessionSummary.label` or `KoreSessionView.label`, then a
    /// readable block name when distinct from the displayed title, and finally the stripped ID.
    static func sessionSectionTitle(
        sessionID: String,
        objectModel: KoreAdaptedObjectModel?,
        sessions: [KoreSessionSummary] = [],
        blocks: [KoreBlock] = []
    ) -> String {
        if let summary = sessions.first(where: { $0.sessionID == sessionID && !$0.label.isEmpty }) {
            return summary.label
        }
        if let view = objectModel?.view, view.sessionID == sessionID, !view.label.isEmpty {
            return view.label
        }
        if let first = blocks.first, !first.name.isEmpty, first.name != first.id {
            return first.name
        }
        return sessionDisplayName(sessionID)
    }

    static func taskSummary(block: KoreBlock?, state: IOSActivityState?) -> String {
        if let prompt = block?.agent?.firstPrompt, !prompt.isEmpty {
            return prompt
        }
        if let state {
            switch state {
            case .done: return "Done"
            case .blocked: return "Waiting for approval"
            case .error: return "Exited with error"
            case .working: return block?.fgProcess.map { "Running \($0)" } ?? "Working"
            case .idle: break
            }
        }
        if let fg = block?.fgProcess, !fg.isEmpty {
            return fg
        }
        return block?.status.capitalized ?? "Running"
    }

    /// Approval prompt shown as primary title in All-Tabs mode when blocked (spec §2.1 / S1).
    static func approvalOverride(block: KoreBlock?, state: IOSActivityState?) -> String? {
        guard state == .blocked else { return nil }
        if let prompt = block?.agent?.firstPrompt, !prompt.isEmpty {
            return prompt
        }
        return nil
    }

    static func elapsedText(for block: KoreBlock?, now: Date = Date()) -> String? {
        guard let ts = block?.updatedAt, ts > 0 else { return nil }
        let elapsed = max(0, Int(now.timeIntervalSince1970) - Int(ts))
        if elapsed < 60 { return "<1m" }
        if elapsed < 3600 { return "\(elapsed / 60)m" }
        if elapsed < 86400 { return "\(elapsed / 3600)h" }
        return "\(elapsed / 86400)d"
    }

    static func hostDisplayName(_ host: KoreHost?) -> String {
        guard let host else { return "Remote Host" }
        return host.label.isEmpty ? host.hostname : host.label
    }

    static func hostDeviceSymbol(_ host: KoreHost?) -> String {
        let tokens = Set(
            [host?.label, host?.hostname]
                .compactMap { $0?.lowercased() }
                .flatMap { $0.components(separatedBy: CharacterSet.alphanumerics.inverted) }
                .filter { !$0.isEmpty }
        )
        if tokens.contains("macstudio") || tokens.contains("studio")
            || tokens.contains("macmini") || (tokens.contains("mac") && tokens.contains("mini")) {
            return "macstudio"
        }
        if tokens.contains("macbook") || tokens.contains("macbookpro") || tokens.contains("macbookair")
            || tokens.contains("laptop") || (tokens.contains("mac") && tokens.contains("book")) {
            return "laptopcomputer"
        }
        if tokens.contains("imac") || tokens.contains("macpro") || tokens.contains("desktop") || tokens.contains("mac") {
            return "desktopcomputer"
        }
        return "server.rack"
    }

    /// Builds a properly percent-encoded `kore://` deep link for a session or tab.
    static func koreLink(sessionID: String?, blockID: String? = nil) -> String {
        var components = URLComponents()
        components.scheme = "kore"
        components.host = "open"
        var queryItems: [URLQueryItem] = []
        if let sessionID, !sessionID.isEmpty {
            queryItems.append(URLQueryItem(name: "session", value: sessionID))
        }
        if let blockID, !blockID.isEmpty {
            queryItems.append(URLQueryItem(name: "block", value: blockID))
        }
        components.queryItems = queryItems.isEmpty ? nil : queryItems
        return components.string ?? "kore://open"
    }
}

/// Reusable stacked multi-pane icon + unread dot matching rex-ios-ui-spec §5.1.
struct IOSTabIconView: View {
    enum StackOrientation {
        case vertical
        case horizontal
    }

    let kind: IOSProgramKind
    var paneCount: Int = 1
    var size: CGFloat = 29
    var cornerRadius: CGFloat = 7
    var agentFocusStyle: Bool = false
    var orientation: StackOrientation = .vertical
    var hasUnreadDot: Bool = false
    var haloColor: Color = .white

    private var extraLayers: Int {
        agentFocusStyle ? 0 : min(max(paneCount - 1, 0), 2)
    }

    var body: some View {
        ZStack(alignment: .center) {
            if extraLayers >= 2 {
                peekingCard(layer: 2, color: Color(koreHex: 0x3A3A3C))
            }
            if extraLayers >= 1 {
                peekingCard(layer: 1, color: Color(koreHex: 0x6C5CE7))
            }
            frontBadge
        }
        .frame(width: size, height: size)
        .overlay(alignment: .topTrailing) {
            if hasUnreadDot {
                Circle()
                    .fill(Color(koreHex: KorePalette.accent))
                    .frame(width: 8, height: 8)
                    .overlay(
                        Circle()
                            .stroke(haloColor, lineWidth: 1.5)
                    )
                    .offset(x: 2, y: -2)
            }
        }
    }

    @ViewBuilder
    private func peekingCard(layer: Int, color: Color) -> some View {
        let inset = CGFloat(layer) * 4
        let offset = CGFloat(layer) * 2.5
        if orientation == .vertical {
            RoundedRectangle(cornerRadius: max(4, cornerRadius - CGFloat(layer)), style: .continuous)
                .fill(color)
                .frame(width: max(8, size - inset), height: size)
                .offset(y: -offset)
        } else {
            RoundedRectangle(cornerRadius: max(4, cornerRadius - CGFloat(layer)), style: .continuous)
                .fill(color)
                .frame(width: size, height: max(8, size - inset))
                .offset(x: offset)
        }
    }

    private var frontBadge: some View {
        let isWhiteAgentCard = agentFocusStyle && (kind == .codex || kind == .gemini)
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        return ZStack {
            if kind == .turborepo && !agentFocusStyle {
                shape.fill(
                    LinearGradient(
                        colors: [Color(koreHex: 0xFF1E8E), Color(koreHex: 0x4A7BFF)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    )
                )
            } else {
                shape.fill(isWhiteAgentCard ? Color.white : kind.backgroundColor)
            }

            Image(systemName: agentFocusStyle && kind == .codex ? "circle.hexagongrid.fill" : kind.symbolName)
                .font(.system(size: size * 0.50, weight: .semibold))
                .foregroundStyle(isWhiteAgentCard && kind == .codex ? Color(koreHex: 0x1C1C1E) : kind.foregroundColor)
        }
        .frame(width: size, height: size)
        .overlay {
            if (agentFocusStyle && kind.needsBorderInAgentFocus) || (!agentFocusStyle && kind.needsBorderInAllTabs) {
                shape.strokeBorder(Color(koreHex: KorePalette.hairlineLight), lineWidth: 0.5)
            }
        }
    }
}

/// Trailing status indicator matching rex-ios-ui-spec §1.1, §2.1, §2.2.
struct IOSActivityStatusBadge: View {
    @Environment(\.colorScheme) private var colorScheme
    let state: IOSActivityState

    var body: some View {
        switch state {
        case .blocked:
            Text("Blocked")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(colorScheme == .dark ? Color.white : Color(koreHex: 0x3A3A3C))
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
                .background(
                    colorScheme == .dark ? Color(koreHex: 0x3A3A3C) : Color(koreHex: 0xE5E5EA),
                    in: Capsule()
                )
        case .error:
            Text("Error")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Color(koreHex: colorScheme == .dark ? 0xFF453A : 0xFF3B30))
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
                .background(
                    Color(koreHex: colorScheme == .dark ? 0xFF453A : 0xFF3B30).opacity(0.16),
                    in: Capsule()
                )
        case .working:
            Image(systemName: "ellipsis")
                .font(.system(size: 14, weight: .bold))
                .foregroundStyle(Color(koreHex: KorePalette.textTertiary))
                .symbolEffect(.pulse, options: .repeating)
        case .done, .idle:
            EmptyView()
        }
    }
}
#endif
