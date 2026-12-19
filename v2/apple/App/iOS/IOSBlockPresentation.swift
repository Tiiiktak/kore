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
        let candidates = [
            block?.agent?.provider,
            block?.fgProcess,
            block?.customTitle,
            block?.title,
            block?.name,
        ]
        .compactMap { $0?.lowercased() }
        .joined(separator: " ")

        if candidates.contains("claude") {
            self = .claude
        } else if candidates.contains("codex") || candidates.contains("openai") {
            self = .codex
        } else if candidates.contains("gemini") || candidates.contains("agy") {
            self = .gemini
        } else if candidates.contains("git") || candidates.contains("lazygit") || candidates.contains("diff") {
            self = .git
        } else if candidates.contains("nvim") || candidates.contains("neovim") || candidates.contains("vim") {
            self = .neovim
        } else if candidates.contains("turbo") {
            self = .turborepo
        } else if candidates.contains("docker") {
            self = .docker
        } else if candidates.contains("btop") || candidates.contains("htop") || candidates.contains("top") {
            self = .btop
        } else if candidates.contains("k9s") || candidates.contains("kubectl") {
            self = .k9s
        } else {
            self = .terminal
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
        let text = [host?.label, host?.hostname]
            .compactMap { $0?.lowercased() }
            .joined(separator: " ")
        if text.contains("studio") || text.contains("mini") {
            return "macstudio"
        }
        if text.contains("book") || text.contains("laptop") || text.contains("air") {
            return "laptopcomputer"
        }
        if text.contains("mac") || text.contains("desktop") {
            return "desktopcomputer"
        }
        return "server.rack"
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
