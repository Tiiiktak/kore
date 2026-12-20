import SwiftUI
import CoreImage
import CoreImage.CIFilterBuiltins
import KoreDesign
import KoreProtocol
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

// MARK: - Share API Models (matches `v2/crates/kore-daemon/src/api/state.rs` & `share_store.rs`)

struct KoreSheetShareRecord: Codable, Identifiable, Hashable, Sendable {
    let id: String
    let nodeIP: String?
    let name: String?
    let scope: String?
    let mode: String?
    let defaultView: String?
    let label: String?
    let createdAt: UInt64?
    let expiresAt: UInt64
    let token: String?

    enum CodingKeys: String, CodingKey {
        case id
        case nodeIP = "node_ip"
        case name
        case scope
        case mode
        case defaultView = "default_view"
        case label
        case createdAt = "created_at"
        case expiresAt = "expires_at"
        case token
    }

    var isWriteScope: Bool {
        scope?.lowercased() == "write" || scope?.lowercased() == "collab" || scope?.lowercased() == "control"
    }
}

enum KoreShareMode: String, CaseIterable, Identifiable, Sendable {
    case readOnly = "read"
    case collaborate = "write"

    var id: String { rawValue }

    @MainActor
    var title: String {
        switch self {
        case .readOnly: return SettingsL10n.tr("share.mode.readonly")
        case .collaborate: return SettingsL10n.tr("share.mode.collab")
        }
    }

    var symbol: String {
        switch self {
        case .readOnly: return "eye.fill"
        case .collaborate: return "person.2.fill"
        }
    }

    @MainActor
    var subtitle: String {
        switch self {
        case .readOnly: return SettingsL10n.tr("share.mode.readonly_desc")
        case .collaborate: return SettingsL10n.tr("share.mode.collab_desc")
        }
    }
}

enum KoreShareTTL: UInt64, CaseIterable, Identifiable, Sendable {
    case fifteenMinutes = 900
    case oneHour = 3600
    case twentyFourHours = 86400
    case sevenDays = 604800

    var id: UInt64 { rawValue }

    @MainActor
    var title: String {
        switch self {
        case .fifteenMinutes: return SettingsL10n.tr("share.ttl.15m")
        case .oneHour: return SettingsL10n.tr("share.ttl.1h")
        case .twentyFourHours: return SettingsL10n.tr("share.ttl.24h")
        case .sevenDays: return SettingsL10n.tr("share.ttl.7d")
        }
    }
}

// MARK: - Self-Contained Share HTTP Client

private actor KoreShareAPIClient {
    private let endpoint: KoreEndpoint
    private let session: URLSession
    private let ownsSession: Bool
    private let http: KoreHTTPClient

    init(endpoint: KoreEndpoint) {
        self.endpoint = endpoint
        if endpoint.tlsPin != nil {
            self.session = endpoint.makeURLSession()
            self.ownsSession = true
        } else {
            self.session = .shared
            self.ownsSession = false
        }
        self.http = KoreHTTPClient(endpoint: endpoint, session: self.session)
    }

    deinit {
        if ownsSession {
            session.invalidateAndCancel()
        }
    }

    private static func queryValue(_ raw: String) -> String {
        var allowed = CharacterSet.urlQueryAllowed
        allowed.remove(charactersIn: "&=+#?;")
        return raw.addingPercentEncoding(withAllowedCharacters: allowed) ?? raw
    }

    // GET /api/v2/shares
    func listShares(nodeIP: String, name: String) async throws -> [KoreSheetShareRecord] {
        struct Resp: Decodable {
            let ok: Bool
            let shares: [KoreSheetShareRecord]?
            let error: String?
        }
        var parts: [String] = []
        if !nodeIP.isEmpty { parts.append("node_ip=\(Self.queryValue(nodeIP))") }
        if !name.isEmpty { parts.append("name=\(Self.queryValue(name))") }
        let path = parts.isEmpty ? "/api/v2/shares" : "/api/v2/shares?\(parts.joined(separator: "&"))"
        let data = try await http.send(path: path)
        let resp = try JSONDecoder().decode(Resp.self, from: data)
        guard resp.ok else {
            throw KoreAPIError.rejected(message: resp.error ?? "")
        }
        return resp.shares ?? []
    }

    // POST /api/v2/shares
    func createShare(
        nodeIP: String,
        sessionID: String?,
        blockID: String?,
        name: String,
        scope: String,
        ttlSeconds: UInt64,
        label: String
    ) async throws -> (record: KoreSheetShareRecord, shareURL: String) {
        struct Resp: Decodable {
            let ok: Bool
            let share: KoreSheetShareRecord?
            let error: String?
        }
        var payload: [String: Any] = [
            "node_ip": nodeIP,
            "name": name,
            "scope": scope,
            "mode": "terminal",
            "ttl_s": ttlSeconds,
            "label": label,
        ]
        if let sessionID, !sessionID.isEmpty { payload["session_id"] = sessionID }
        if let blockID, !blockID.isEmpty { payload["block_id"] = blockID }

        let body = try JSONSerialization.data(withJSONObject: payload)
        let data = try await http.send(path: "/api/v2/shares", method: "POST", body: body)
        let resp = try JSONDecoder().decode(Resp.self, from: data)
        guard resp.ok, let record = resp.share, let token = record.token, !token.isEmpty else {
            throw KoreAPIError.rejected(message: resp.error ?? "")
        }

        let shareURL: String
        if let reqURL = try? endpoint.request(path: "/s/\(token)").url?.absoluteString {
            shareURL = reqURL
        } else {
            let base = endpoint.baseURL.absoluteString.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            shareURL = "\(base)/s/\(token)"
        }
        return (record, shareURL)
    }

    // POST /api/v2/shares/revoke
    func revokeShare(id: String) async throws {
        struct Resp: Decodable {
            let ok: Bool
            let error: String?
        }
        let body = try JSONSerialization.data(withJSONObject: ["id": id])
        let data = try await http.send(path: "/api/v2/shares/revoke", method: "POST", body: body)
        let resp = try JSONDecoder().decode(Resp.self, from: data)
        guard resp.ok else {
            throw KoreAPIError.rejected(message: resp.error ?? "")
        }
    }
}

// MARK: - Share Session Sheet (100% Bilingual, Sliding Pickers & Compact Window Fit)

struct ShareSessionSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var lang = SettingsLanguageStore.shared
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var sessionID: String? = nil
    var blockID: String? = nil
    var sessionTitle: String? = nil
    var nodeIP: String = ""
    var onClose: (() -> Void)? = nil

    @Namespace private var modeNamespace
    @Namespace private var ttlNamespace

    @State private var selectedMode: KoreShareMode = .readOnly
    @State private var selectedTTL: KoreShareTTL = .oneHour
    @State private var labelInput: String = ""

    @State private var generatedURL: String?
    @State private var generatedQRImage: Image?
    @State private var generatedScopeNote: String?
    @State private var copiedGeneratedURL = false

    @State private var activeShares: [KoreSheetShareRecord] = []
    @State private var loadingShares = false
    @State private var creatingShare = false
    @State private var revokingIDs: Set<String> = []
    @State private var errorMessage: String?

    private var resolvedSessionID: String? {
        sessionID ?? model.selectedSession ?? model.sessions.first
    }

    private var resolvedBlockID: String? {
        if let blockID, !blockID.isEmpty { return blockID }
        if let selected = model.selectedBlock, !selected.isEmpty { return selected }
        if let sid = resolvedSessionID, let first = model.view(sid)?.activeWindow?.blockIDs.first {
            return first
        }
        return model.allPaneIDs.first
    }

    private var resolvedTitle: String {
        if let sessionTitle, !sessionTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return sessionTitle
        }
        if let bid = resolvedBlockID, let info = model.block(bid) {
            if !info.label.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return info.label }
            if !info.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return info.title }
        }
        if let sid = resolvedSessionID {
            return model.sessionLabel(sid)
        }
        return SettingsL10n.tr("share.current_session")
    }

    private var activeEndpoint: KoreEndpoint? {
        if let ep = model.activeEndpoint { return ep }
        let raw = model.address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty,
              let url = URL(string: raw.contains("://") ? raw : "http://\(raw)") else {
            return nil
        }
        return try? KoreEndpoint(
            baseURL: url,
            token: model.token,
            tlsPin: model.tlsPin,
            relayHostID: model.relayHostID
        )
    }

    var body: some View {
        VStack(spacing: 0) {
            headerBar
                .padding(.horizontal, 18)
                .padding(.top, 16)
                .padding(.bottom, 12)

            Divider().overlay(theme.divider)

            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let errorMessage {
                        errorCard(errorMessage)
                    }

                    createShareSection

                    if let generatedURL {
                        generatedLinkCard(url: generatedURL)
                            .transition(.scale(scale: 0.96).combined(with: .opacity))
                    }

                    activeSharesSection
                }
                .padding(18)
            }
            .koreScrollEdgeSoft(.vertical)
        }
        .id("share-sheet-lang-\(lang.resolvedLanguageCode)")
        #if os(macOS)
        .frame(minWidth: 440, idealWidth: 500, minHeight: 420, idealHeight: 580)
        #endif
        .background(theme.canvasBackground)
        .onAppear {
            Task { await reloadShares() }
        }
    }

    // MARK: - Header Bar

    private var headerBar: some View {
        HStack(spacing: 10) {
            Image(systemName: "link.badge.plus")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(Color.accentColor)
                .frame(width: 34, height: 34)
                .background(Color.accentColor.opacity(0.12), in: Circle())

            VStack(alignment: .leading, spacing: 2) {
                Text(SettingsL10n.tr("share.title"))
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(theme.primaryText)
                Text(resolvedTitle)
                    .font(.system(size: 11.5))
                    .foregroundStyle(theme.secondaryText)
                    .lineLimit(1)
            }

            Spacer()

            HStack(spacing: 6) {
                Button {
                    Task { await reloadShares() }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11.5, weight: .semibold))
                        .rotationEffect(.degrees(loadingShares && !reduceMotion ? 360 : 0))
                        .animation(
                            loadingShares && !reduceMotion ? .linear(duration: 0.85).repeatForever(autoreverses: false) : .default,
                            value: loadingShares
                        )
                        .frame(width: 28, height: 28)
                        .background(ShellColors.chromeControl(colorScheme), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.92))
                .foregroundStyle(theme.primaryText)
                .help(SettingsL10n.tr("share.refresh"))

                Button {
                    if let onClose {
                        onClose()
                    } else {
                        dismiss()
                    }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11.5, weight: .semibold))
                        .frame(width: 28, height: 28)
                        .background(ShellColors.chromeControl(colorScheme), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.92))
                .foregroundStyle(theme.secondaryText)
                .help(SettingsL10n.tr("share.close"))
            }
        }
    }

    // MARK: - Create Share Form

    private var createShareSection: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                Text(SettingsL10n.tr("share.access_level"))
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)

                HStack(spacing: 4) {
                    ForEach(KoreShareMode.allCases) { mode in
                        let selected = selectedMode == mode
                        Button {
                            withAnimation(reduceMotion ? nil : .snappy(duration: 0.22, extraBounce: 0.04)) {
                                selectedMode = mode
                            }
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: mode.symbol)
                                    .font(.system(size: 11.5, weight: .semibold))
                                Text(mode.title)
                                    .font(.system(size: 12.5, weight: selected ? .semibold : .medium))
                            }
                            .frame(maxWidth: .infinity)
                            .frame(height: 32)
                            .foregroundStyle(selected ? Color.white : theme.primaryText)
                            .background {
                                if selected {
                                    Capsule()
                                        .fill(Color.accentColor)
                                        .matchedGeometryEffect(id: "share-mode-pill", in: modeNamespace)
                                }
                            }
                            .contentShape(Capsule())
                        }
                        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.97))
                    }
                }
                .padding(3)
                .background(ShellColors.fieldSurface(colorScheme), in: Capsule())
                .overlay(Capsule().strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))

                Text(selectedMode.subtitle)
                    .font(.system(size: 11))
                    .foregroundStyle(theme.tertiaryText)
            }

            VStack(alignment: .leading, spacing: 6) {
                Text(SettingsL10n.tr("share.expiry"))
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)

                HStack(spacing: 4) {
                    ForEach(KoreShareTTL.allCases) { ttl in
                        let selected = selectedTTL == ttl
                        Button {
                            withAnimation(reduceMotion ? nil : .snappy(duration: 0.22, extraBounce: 0.04)) {
                                selectedTTL = ttl
                            }
                        } label: {
                            Text(ttl.title)
                                .font(.system(size: 12, weight: selected ? .semibold : .medium))
                                .frame(maxWidth: .infinity)
                                .frame(height: 28)
                                .foregroundStyle(selected ? Color.white : theme.primaryText)
                                .background {
                                    if selected {
                                        Capsule()
                                            .fill(Color.accentColor)
                                            .matchedGeometryEffect(id: "share-ttl-pill", in: ttlNamespace)
                                    }
                                }
                                .contentShape(Capsule())
                        }
                        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.97))
                    }
                }
                .padding(3)
                .background(ShellColors.fieldSurface(colorScheme), in: Capsule())
                .overlay(Capsule().strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
            }

            VStack(alignment: .leading, spacing: 6) {
                Text(SettingsL10n.tr("share.label_title"))
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)

                HStack(spacing: 8) {
                    Image(systemName: "tag")
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.tertiaryText)
                    TextField(SettingsL10n.tr("share.label_placeholder"), text: $labelInput)
                        .textFieldStyle(.plain)
                        .font(.system(size: 12.5))
                        .foregroundStyle(theme.primaryText)
                }
                .padding(.horizontal, 12)
                .frame(height: 34)
                .background(
                    ShellColors.fieldSurface(colorScheme),
                    in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
                )
            }

            Button {
                Task { await createShareLink() }
            } label: {
                HStack(spacing: 7) {
                    if creatingShare {
                        ProgressView()
                            .controlSize(.small)
                            .tint(.white)
                    } else {
                        Image(systemName: "link")
                            .font(.system(size: 13, weight: .semibold))
                    }
                    Text(creatingShare ? SettingsL10n.tr("share.generating") : SettingsL10n.tr("share.generate"))
                        .font(.system(size: 13.5, weight: .semibold))
                }
                .foregroundStyle(Color.white)
                .frame(maxWidth: .infinity)
                .frame(height: 38)
                .background(Color.accentColor, in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.98))
            .opacity((creatingShare || activeEndpoint == nil || resolvedBlockID == nil) ? 0.5 : 1)
            .disabled(creatingShare || activeEndpoint == nil || resolvedBlockID == nil)
        }
        .padding(16)
        .background(
            theme.cardBackground.opacity(colorScheme == .dark ? 0.72 : 0.90),
            in: RoundedRectangle(cornerRadius: 16, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(theme.divider, lineWidth: 0.6)
        )
    }

    // MARK: - Generated Share Link & QR Code Card

    private func generatedLinkCard(url: String) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 6) {
                Image(systemName: "checkmark.seal.fill")
                    .font(.system(size: 13))
                    .foregroundStyle(.green)
                Text(SettingsL10n.tr("share.generated_title"))
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(theme.primaryText)
                Spacer()
                if let note = generatedScopeNote {
                    Text(note)
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(theme.accent.opacity(0.12), in: Capsule())
                }
            }

            HStack(alignment: .center, spacing: 14) {
                if let qrImage = generatedQRImage {
                    qrImage
                        .interpolation(.none)
                        .resizable()
                        .scaledToFit()
                        .frame(width: 112, height: 112)
                        .padding(8)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .strokeBorder(Color.black.opacity(0.08), lineWidth: 0.5)
                        )
                }

                VStack(alignment: .leading, spacing: 10) {
                    Text(url)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(theme.primaryText)
                        .textSelection(.enabled)
                        .lineLimit(4)
                        .padding(9)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(
                            theme.paneBackground.opacity(colorScheme == .dark ? 0.6 : 0.85),
                            in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                        )

                    HStack(spacing: 8) {
                        Button {
                            Self.copyToPasteboard(url)
                            withAnimation(.easeOut(duration: 0.16)) {
                                copiedGeneratedURL = true
                            }
                            Task {
                                try? await Task.sleep(nanoseconds: 2_000_000_000)
                                copiedGeneratedURL = false
                            }
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: copiedGeneratedURL ? "checkmark" : "doc.on.doc")
                                    .font(.system(size: 11.5, weight: .semibold))
                                Text(copiedGeneratedURL ? SettingsL10n.tr("share.copied") : SettingsL10n.tr("share.copy_link"))
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            .foregroundStyle(Color.white)
                            .padding(.horizontal, 12)
                            .frame(height: 30)
                            .background(copiedGeneratedURL ? Color.green : Color.accentColor, in: Capsule())
                            .contentShape(Capsule())
                        }
                        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.96))

                        if let shareURLObj = URL(string: url) {
                            ShareLink(item: shareURLObj) {
                                HStack(spacing: 4) {
                                    Image(systemName: "square.and.arrow.up")
                                        .font(.system(size: 11.5, weight: .semibold))
                                    Text(SettingsL10n.tr("share.system_share"))
                                        .font(.system(size: 12, weight: .medium))
                                }
                                .foregroundStyle(theme.primaryText)
                                .padding(.horizontal, 11)
                                .frame(height: 30)
                                .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                                .overlay(Capsule().strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
                                .contentShape(Capsule())
                            }
                            .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.96))
                        }
                    }
                }
            }
        }
        .padding(16)
        .background(
            Color.green.opacity(colorScheme == .dark ? 0.12 : 0.07),
            in: RoundedRectangle(cornerRadius: 16, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(Color.green.opacity(0.35), lineWidth: 0.8)
        )
    }

    // MARK: - Active Shares List

    private var activeSharesSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(SettingsL10n.tr("share.active_title", activeShares.count))
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)
                    .contentTransition(reduceMotion ? .identity : .numericText(value: Double(activeShares.count)))
                    .animation(reduceMotion ? nil : .snappy(duration: 0.2), value: activeShares.count)
                Spacer()
                if loadingShares {
                    ProgressView()
                        .controlSize(.mini)
                }
            }

            if activeShares.isEmpty && !loadingShares {
                VStack(spacing: 6) {
                    Image(systemName: "link")
                        .font(.system(size: 20))
                        .foregroundStyle(theme.tertiaryText.opacity(0.6))
                    Text(SettingsL10n.tr("share.active_empty"))
                        .font(.system(size: 12))
                        .foregroundStyle(theme.tertiaryText)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 22)
                .background(
                    theme.cardBackground.opacity(colorScheme == .dark ? 0.45 : 0.7),
                    in: RoundedRectangle(cornerRadius: 14, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                        .strokeBorder(theme.divider, style: StrokeStyle(lineWidth: 0.8, dash: [5, 4]))
                )
            } else {
                TimelineView(.periodic(from: .now, by: 30)) { context in
                    VStack(spacing: 8) {
                        ForEach(activeShares) { share in
                            activeShareRow(share, now: context.date)
                        }
                    }
                }
            }
        }
    }

    private func activeShareRow(_ share: KoreSheetShareRecord, now: Date) -> some View {
        let isRevoking = revokingIDs.contains(share.id)
        let expiry = Self.formatExpiry(share.expiresAt, relativeTo: now)
        return HStack(spacing: 10) {
            Image(systemName: share.isWriteScope ? "person.2.fill" : "eye.fill")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(share.isWriteScope ? Color.orange : theme.accent)
                .frame(width: 28, height: 28)
                .background(
                    (share.isWriteScope ? Color.orange : theme.accent).opacity(0.14),
                    in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                )

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text((share.label?.isEmpty == false ? share.label! : share.id))
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(theme.primaryText)
                        .lineLimit(1)

                    Text(share.isWriteScope ? SettingsL10n.tr("share.badge.collab") : SettingsL10n.tr("share.badge.readonly"))
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(share.isWriteScope ? Color.orange : theme.accent)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 1.5)
                        .background(
                            (share.isWriteScope ? Color.orange : theme.accent).opacity(0.13),
                            in: Capsule()
                        )
                }

                HStack(spacing: 8) {
                    Text(expiry.text)
                        .font(.system(size: 11))
                        .foregroundStyle(expiry.expired ? Color.red : theme.secondaryText)
                    Text("ID: \(share.id)")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(theme.tertiaryText)
                        .lineLimit(1)
                }
            }

            Spacer(minLength: 6)

            Button {
                Task { await revokeShare(id: share.id) }
            } label: {
                HStack(spacing: 4) {
                    if isRevoking {
                        ProgressView().controlSize(.mini)
                    } else {
                        Image(systemName: "trash")
                            .font(.system(size: 11, weight: .semibold))
                    }
                    Text(SettingsL10n.tr("share.revoke"))
                        .font(.system(size: 11.5, weight: .semibold))
                }
                .foregroundStyle(Color.red)
                .padding(.horizontal, 10)
                .frame(height: 28)
                .background(Color.red.opacity(colorScheme == .dark ? 0.16 : 0.10), in: Capsule())
                .overlay(Capsule().strokeBorder(Color.red.opacity(0.28), lineWidth: 0.5))
                .contentShape(Capsule())
            }
            .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.95))
            .disabled(isRevoking)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(
            theme.cardBackground.opacity(colorScheme == .dark ? 0.72 : 0.90),
            in: RoundedRectangle(cornerRadius: 14, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(theme.divider, lineWidth: 0.6)
        )
    }

    private func errorCard(_ message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 13))
                .foregroundStyle(.red)
            Text(message)
                .font(.system(size: 12))
                .foregroundStyle(.red)
            Spacer()
            Button {
                errorMessage = nil
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.red.opacity(0.8))
            }
            .buttonStyle(.plain)
        }
        .padding(12)
        .background(Color.red.opacity(colorScheme == .dark ? 0.16 : 0.10), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    // MARK: - Networking Actions

    private func reloadShares() async {
        guard let endpoint = activeEndpoint else {
            errorMessage = SettingsL10n.tr("share.err.not_connected")
            return
        }
        loadingShares = true
        defer { loadingShares = false }
        let api = KoreShareAPIClient(endpoint: endpoint)
        do {
            let list = try await api.listShares(nodeIP: nodeIP, name: resolvedBlockID ?? "")
            activeShares = list
            errorMessage = nil
        } catch {
            errorMessage = Self.describeError(error, fallbackKey: "share.err.list_failed")
        }
    }

    private func createShareLink() async {
        guard let endpoint = activeEndpoint else {
            errorMessage = SettingsL10n.tr("share.err.not_connected")
            return
        }
        guard let targetBlock = resolvedBlockID else {
            errorMessage = SettingsL10n.tr("share.err.no_block")
            return
        }
        creatingShare = true
        errorMessage = nil
        defer { creatingShare = false }
        let api = KoreShareAPIClient(endpoint: endpoint)
        do {
            let trimmedLabel = labelInput.trimmingCharacters(in: .whitespacesAndNewlines)
            let finalLabel = trimmedLabel.isEmpty ? resolvedTitle : trimmedLabel
            let result = try await api.createShare(
                nodeIP: nodeIP,
                sessionID: resolvedSessionID,
                blockID: targetBlock,
                name: targetBlock,
                scope: selectedMode.rawValue,
                ttlSeconds: selectedTTL.rawValue,
                label: finalLabel
            )
            let qr = Self.generateQRCodeImage(for: result.shareURL)
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.28)) {
                generatedURL = result.shareURL
                generatedQRImage = qr
                generatedScopeNote = result.record.isWriteScope
                    ? SettingsL10n.tr("share.mode.collab")
                    : SettingsL10n.tr("share.mode.readonly")
            }
            labelInput = ""
            Self.copyToPasteboard(result.shareURL)
            copiedGeneratedURL = true
            Task {
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                copiedGeneratedURL = false
            }
            await reloadShares()
        } catch {
            errorMessage = Self.describeError(error, fallbackKey: "share.err.create_failed")
        }
    }

    private func revokeShare(id: String) async {
        guard let endpoint = activeEndpoint else { return }
        revokingIDs.insert(id)
        defer { revokingIDs.remove(id) }
        let api = KoreShareAPIClient(endpoint: endpoint)
        do {
            try await api.revokeShare(id: id)
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                activeShares.removeAll { $0.id == id }
            }
        } catch {
            errorMessage = Self.describeError(error, fallbackKey: "share.err.revoke_failed")
        }
    }

    // MARK: - QR Code & Formatting Helpers

    private static let ciContext = CIContext()

    private static func generateQRCodeImage(for text: String) -> Image? {
        guard let data = text.data(using: .utf8) else { return nil }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = data
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let scaled = output.transformed(by: CGAffineTransform(scaleX: 10, y: 10))
        guard let cgImage = ciContext.createCGImage(scaled, from: scaled.extent) else { return nil }
        return Image(decorative: cgImage, scale: 1.0)
    }

    private static func copyToPasteboard(_ string: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(string, forType: .string)
        #elseif canImport(UIKit)
        UIPasteboard.general.string = string
        #endif
    }

    @MainActor
    private static func formatExpiry(_ expiresAt: UInt64, relativeTo now: Date) -> (text: String, expired: Bool) {
        let nowSec = Int64(now.timeIntervalSince1970)
        let rem = Int64(expiresAt) - nowSec
        if rem <= 0 {
            return (SettingsL10n.tr("share.expiry.expired"), true)
        }
        if rem < 60 {
            return (SettingsL10n.tr("share.expiry.less_than_min"), false)
        }
        if rem < 3600 {
            return (SettingsL10n.tr("share.expiry.mins", rem / 60), false)
        }
        if rem < 86400 {
            let h = rem / 3600
            let m = (rem % 3600) / 60
            return (m > 0 ? SettingsL10n.tr("share.expiry.hours_mins", h, m) : SettingsL10n.tr("share.expiry.hours", h), false)
        }
        let d = rem / 86400
        let h = (rem % 86400) / 3600
        return (h > 0 ? SettingsL10n.tr("share.expiry.days_hours", d, h) : SettingsL10n.tr("share.expiry.days", d), false)
    }

    @MainActor
    private static func describeError(_ error: Error, fallbackKey: String) -> String {
        if let apiError = error as? KoreAPIError {
            switch apiError {
            case .invalidResponse:
                return SettingsL10n.tr("share.err.invalid_response")
            case .server(_, let message), .rejected(let message):
                return message.isEmpty ? SettingsL10n.tr(fallbackKey) : message
            }
        }
        return error.localizedDescription
    }
}
