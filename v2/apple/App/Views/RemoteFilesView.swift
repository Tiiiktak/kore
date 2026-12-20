import SwiftUI
import UniformTypeIdentifiers
import KoreDesign
import KoreProtocol
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif
#if canImport(WebKit)
import WebKit
#endif

// MARK: - Remote FS Data Models (matches `v2/crates/kore-daemon/src/api/fs.rs` & `fs_api.rs`)

struct KoreRemoteFSRoot: Codable, Identifiable, Hashable, Sendable {
    let label: String
    let path: String
    var id: String { path }
}

struct KoreRemoteFSEntry: Codable, Identifiable, Hashable, Sendable {
    let name: String
    let kind: String
    let size: UInt64
    let mtime: UInt64
    let target: String?
    let broken: Bool

    var id: String { name }
    var isDirectory: Bool { kind == "dir" }
    var isSymlink: Bool { kind == "link" }

    var fileExtension: String {
        (name as NSString).pathExtension.lowercased()
    }
}

struct KoreRemoteFSSearchItem: Codable, Identifiable, Hashable, Sendable {
    let path: String
    let rel: String
    let name: String
    let kind: String

    var id: String { path }
    var isDirectory: Bool { kind == "dir" }
}

struct KoreRemoteFilePreview: Equatable, Sendable {
    let path: String
    var content: String
    let binary: Bool
    let truncated: Bool
    var size: UInt64
    var mtime: UInt64

    var fileName: String {
        (path as NSString).lastPathComponent
    }

    var fileExtension: String {
        (path as NSString).pathExtension.lowercased()
    }

    var isMarkdown: Bool {
        ["md", "markdown", "mdx"].contains(fileExtension)
    }

    var isImage: Bool {
        Self.imageExtensions.contains(fileExtension)
    }

    var isSVG: Bool {
        fileExtension == "svg"
    }

    static let imageExtensions: Set<String> = [
        "png", "jpg", "jpeg", "webp", "gif", "heic", "heif", "bmp", "tiff", "tif", "ico", "svg"
    ]
}

// MARK: - Self-Contained Remote FS HTTP Client

actor KoreRemoteFSClient {
    enum ClientError: LocalizedError {
        case disconnected
        case invalidEndpoint
        case server(String)
        case invalidEncoding

        var errorDescription: String? {
            switch self {
            case .disconnected:
                return ShellL10n.trSync("files.error.disconnected")
            case .invalidEndpoint:
                return ShellL10n.trSync("files.error.invalid_endpoint")
            case .server(let msg):
                return msg
            case .invalidEncoding:
                return ShellL10n.trSync("files.error.invalid_encoding")
            }
        }
    }

    private let endpoint: KoreEndpoint
    private let session: URLSession
    private let ownsSession: Bool
    private let http: KoreHTTPClient

    private static let uploadChunkSize = 256 * 1024
    private static let readbChunkSize = 256 * 1024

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

    private static func buildQuery(_ pairs: [(String, String)]) -> String {
        pairs
            .filter { !$0.1.isEmpty }
            .map { "\($0.0)=\(queryValue($0.1))" }
            .joined(separator: "&")
    }

    private func sendJSON<T: Decodable>(
        path: String,
        method: String = "GET",
        body: [String: Any]? = nil
    ) async throws -> T {
        let bodyData = try body.map { try JSONSerialization.data(withJSONObject: $0) }
        do {
            let data = try await http.send(path: path, method: method, body: bodyData)
            return try JSONDecoder().decode(T.self, from: data)
        } catch let err as KoreAPIError {
            switch err {
            case .invalidResponse:
                throw ClientError.server(ShellL10n.trSync("files.error.invalid_response"))
            case .server(_, let message), .rejected(let message):
                throw ClientError.server(message)
            }
        }
    }

    // GET /api/v2/fs/roots
    func listRoots(nodeIP: String = "") async throws -> [KoreRemoteFSRoot] {
        struct Resp: Decodable {
            let ok: Bool
            let roots: [KoreRemoteFSRoot]?
            let error: String?
        }
        let qs = Self.buildQuery([("node_ip", nodeIP)])
        let path = qs.isEmpty ? "/api/v2/fs/roots" : "/api/v2/fs/roots?\(qs)"
        let resp: Resp = try await sendJSON(path: path)
        guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.read_roots")) }
        return resp.roots ?? []
    }

    // GET /api/v2/fs/list
    func listDirectory(
        path targetPath: String,
        showHidden: Bool,
        nodeIP: String = ""
    ) async throws -> (resolvedPath: String, entries: [KoreRemoteFSEntry], truncated: Bool) {
        struct Resp: Decodable {
            let ok: Bool
            let path: String?
            let entries: [KoreRemoteFSEntry]?
            let truncated: Bool?
            let error: String?
        }
        var pairs: [(String, String)] = [
            ("node_ip", nodeIP),
            ("path", targetPath.isEmpty ? "~" : targetPath)
        ]
        if showHidden {
            pairs.append(("hidden", "1"))
        }
        let qs = Self.buildQuery(pairs)
        let resp: Resp = try await sendJSON(path: "/api/v2/fs/list?\(qs)")
        guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.read_dir")) }
        return (resp.path ?? targetPath, resp.entries ?? [], resp.truncated ?? false)
    }

    // GET /api/v2/fs/read
    func readFile(path filePath: String, nodeIP: String = "") async throws -> KoreRemoteFilePreview {
        struct Resp: Decodable {
            let ok: Bool
            let path: String?
            let content: String?
            let text: String?
            let binary: Bool?
            let truncated: Bool?
            let size: UInt64?
            let mtime: UInt64?
            let error: String?
        }
        let qs = Self.buildQuery([("node_ip", nodeIP), ("path", filePath)])
        let resp: Resp = try await sendJSON(path: "/api/v2/fs/read?\(qs)")
        guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.read_file")) }
        return KoreRemoteFilePreview(
            path: resp.path ?? filePath,
            content: resp.content ?? resp.text ?? "",
            binary: resp.binary ?? false,
            truncated: resp.truncated ?? false,
            size: resp.size ?? 0,
            mtime: resp.mtime ?? 0
        )
    }

    // GET /api/v2/fs/readb (chunked raw binary download for images & file download)
    func readBinaryFile(
        path filePath: String,
        nodeIP: String = "",
        maxBytes: Int = 32 * 1024 * 1024,
        onProgress: (@Sendable (Double) -> Void)? = nil
    ) async throws -> Data {
        struct Resp: Decodable {
            let ok: Bool
            let data: String?
            let len: Int?
            let size: UInt64?
            let offset: UInt64?
            let eof: Bool?
            let error: String?
        }
        var collected = Data()
        var offset: UInt64 = 0
        while true {
            let qs = Self.buildQuery([
                ("node_ip", nodeIP),
                ("path", filePath),
                ("offset", String(offset)),
                ("len", String(Self.readbChunkSize))
            ])
            let resp: Resp = try await sendJSON(path: "/api/v2/fs/readb?\(qs)")
            guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.download")) }
            if let b64 = resp.data, !b64.isEmpty {
                guard let chunk = Data(base64Encoded: b64) else {
                    throw ClientError.invalidEncoding
                }
                collected.append(chunk)
            }
            let step = UInt64(resp.len ?? 0)
            offset += step
            if let total = resp.size, total > 0 {
                onProgress?(min(1.0, Double(offset) / Double(total)))
            }
            if resp.eof == true || step == 0 || collected.count >= maxBytes {
                break
            }
        }
        return collected
    }

    // GET /api/v2/fs/search
    func search(root: String, query: String, limit: Int = 30, nodeIP: String = "") async throws -> [KoreRemoteFSSearchItem] {
        struct Resp: Decodable {
            let ok: Bool
            let items: [KoreRemoteFSSearchItem]?
            let error: String?
        }
        let qs = Self.buildQuery([
            ("node_ip", nodeIP),
            ("root", root),
            ("q", query),
            ("limit", String(limit))
        ])
        let resp: Resp = try await sendJSON(path: "/api/v2/fs/search?\(qs)")
        guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.search")) }
        return resp.items ?? []
    }

    // POST /api/v2/fs/upload (used for both file uploads and saving edited text files)
    func writeFile(
        path remotePath: String,
        data: Data,
        nodeIP: String = "",
        onProgress: (@Sendable (Double) -> Void)? = nil
    ) async throws {
        struct Resp: Decodable {
            let ok: Bool
            let error: String?
        }
        let total = max(1, data.count)
        var offset = 0
        repeat {
            let end = min(data.count, offset + Self.uploadChunkSize)
            let slice = data.subdata(in: offset..<end)
            var body: [String: Any] = [
                "path": remotePath,
                "data_b64": slice.base64EncodedString(),
                "offset": offset
            ]
            if !nodeIP.isEmpty { body["node_ip"] = nodeIP }
            let resp: Resp = try await sendJSON(path: "/api/v2/fs/upload", method: "POST", body: body)
            guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.write_file")) }
            offset = end
            onProgress?(min(1.0, Double(offset) / Double(total)))
        } while offset < data.count
    }

    // POST /api/v2/fs/mkdir
    func makeDirectory(path remotePath: String, nodeIP: String = "") async throws {
        struct Resp: Decodable {
            let ok: Bool
            let error: String?
        }
        var body: [String: Any] = ["path": remotePath]
        if !nodeIP.isEmpty { body["node_ip"] = nodeIP }
        let resp: Resp = try await sendJSON(path: "/api/v2/fs/mkdir", method: "POST", body: body)
        guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.mkdir")) }
    }

    // POST /api/v2/fs/rename
    func rename(from sourcePath: String, to destinationPath: String, nodeIP: String = "") async throws {
        struct Resp: Decodable {
            let ok: Bool
            let error: String?
        }
        var body: [String: Any] = ["path": sourcePath, "dst": destinationPath]
        if !nodeIP.isEmpty { body["node_ip"] = nodeIP }
        let resp: Resp = try await sendJSON(path: "/api/v2/fs/rename", method: "POST", body: body)
        guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.rename")) }
    }

    // POST /api/v2/fs/delete
    func delete(path remotePath: String, nodeIP: String = "") async throws {
        struct Resp: Decodable {
            let ok: Bool
            let error: String?
        }
        var body: [String: Any] = ["path": remotePath]
        if !nodeIP.isEmpty { body["node_ip"] = nodeIP }
        let resp: Resp = try await sendJSON(path: "/api/v2/fs/delete", method: "POST", body: body)
        guard resp.ok else { throw ClientError.server(resp.error ?? ShellL10n.trSync("files.error.delete")) }
    }
}

// MARK: - Remote Files View (macOS 15+ & iOS 26+ Liquid Glass)

struct RemoteFilesView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var colorScheme
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #elseif os(macOS)
    @Environment(\.shellTitlebarReserve) private var titlebarReserve
    #endif

    var nodeIP: String = ""
    var initialPath: String = "~"
    var initialSelectedFile: String? = nil
    var embeddedInPane: Bool = false
    var onOpenTerminalAtPath: ((String) -> Void)? = nil
    var onPathChanged: ((String) -> Void)? = nil
    var onClose: (() -> Void)? = nil
    var onShowSidebar: (() -> Void)? = nil

    @State private var client: KoreRemoteFSClient?
    @State private var clientKey: String?

    @State private var roots: [KoreRemoteFSRoot] = []
    @State private var currentPath: String = "~"
    @State private var entries: [KoreRemoteFSEntry] = []
    @State private var dirTruncated = false
    @State private var showHidden = false
    @State private var loadingDir = false
    @State private var dirError: String?

    @State private var searchQuery = ""
    @State private var searchHits: [KoreRemoteFSSearchItem] = []
    @State private var searching = false
    @State private var searchTask: Task<Void, Never>?

    @State private var selectedPath: String?
    @State private var preview: KoreRemoteFilePreview?
    @State private var loadingFile = false
    @State private var previewError: String?
    @State private var imageData: Data?
    @State private var previewImage: Image?
    @State private var imageZoom: CGFloat = 1.0
    @State private var isEditing = false
    @State private var draftContent = ""
    @State private var savingFile = false
    @State private var markdownRendered = true

    @State private var showMkdirPopover = false
    @State private var newFolderName = ""
    @State private var creatingFolder = false

    @State private var renameTarget: KoreRemoteFSEntry?
    @State private var renameInput = ""

    @State private var deleteCandidatePath: String?
    @State private var deleteCandidateName: String = ""

    @State private var uploadStatus: String?
    @State private var downloadingFile = false
    @State private var toastMessage: String?
    @State private var toastIsError = false
    @State private var toastTask: Task<Void, Never>?

    @State private var compactShowingPreview = false
    @State private var containerWidth: CGFloat = 900
    @State private var lastReportedPath: String? = nil

    #if os(iOS)
    @State private var showFileImporter = false
    @State private var showFileExporter = false
    @State private var exportDocument: RemoteFileExportDocument?
    @State private var exportFileName: String = "download"
    #endif

    @Namespace private var modeNS

    private var isCompactLayout: Bool {
        #if os(iOS)
        horizontalSizeClass == .compact
        #else
        false
        #endif
    }

    /// True on compact iOS or narrow macOS/iPad Split View containers (< 560pt).
    private var isSinglePaneLayout: Bool {
        isCompactLayout || containerWidth < 560
    }

    /// Drop verbose toolbar button labels below 760pt so breadcrumbs & trailing actions never clip.
    private var isNarrowToolbar: Bool {
        isCompactLayout || containerWidth < 760
    }

    /// Move search capsule to a clean second row below 700pt so breadcrumbs keep generous width.
    private var showSecondaryToolbarRow: Bool {
        isCompactLayout || containerWidth < 700
    }

    private var parentPath: String {
        let trimmed = currentPath.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.contains("/"), trimmed != "/" else { return "/" }
        let stripped = trimmed.hasSuffix("/") ? String(trimmed.dropLast()) : trimmed
        let parent = (stripped as NSString).deletingLastPathComponent
        return parent.isEmpty ? "/" : parent
    }

    private var breadcrumbs: [(name: String, path: String)] {
        let homePath = roots.first(where: { $0.label == "~" })?.path
        if let homePath, !homePath.isEmpty, currentPath.hasPrefix(homePath) {
            let suffix = String(currentPath.dropFirst(homePath.count))
                .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            var items: [(String, String)] = [("~", homePath)]
            if !suffix.isEmpty {
                var acc = homePath
                for part in suffix.split(separator: "/") {
                    let seg = String(part)
                    acc = Self.joinPath(acc, seg)
                    items.append((seg, acc))
                }
            }
            return items
        }
        let parts = currentPath.split(separator: "/").map(String.init)
        var acc = ""
        return parts.map { part in
            acc += "/" + part
            return (part, acc)
        }
    }

    private var isDirty: Bool {
        isEditing && preview.map { draftContent != $0.content } ?? false
    }

    var body: some View {
        ZStack(alignment: .bottom) {
            VStack(spacing: 0) {
                #if os(macOS)
                let topPad: CGFloat = embeddedInPane ? 8 : (titlebarReserve > 0 ? 44 : 10)
                #else
                let topPad: CGFloat = embeddedInPane ? 6 : 10
                #endif
                topGlassToolbar
                    .padding(.horizontal, 12)
                    .padding(.top, topPad)
                    .padding(.bottom, 8)

                if let uploadStatus {
                    HStack(spacing: 8) {
                        ProgressView()
                            .controlSize(.small)
                        Text(uploadStatus)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)
                        Spacer()
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 6)
                    .koreGlassSurface(.tinted(theme.accent.opacity(0.14)), in: Capsule())
                    .padding(.horizontal, 12)
                    .padding(.bottom, 6)
                }

                contentArea
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .background(canvasBackground)

            if let toastMessage {
                HStack(spacing: 8) {
                    Image(systemName: toastIsError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(toastIsError ? Color.red : Color.green)
                    Text(toastMessage)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(theme.primaryText)
                        .lineLimit(2)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 9)
                .koreGlassSurface(
                    .tinted((toastIsError ? Color.red : Color.green).opacity(0.16)),
                    in: Capsule()
                )
                .shadow(color: .black.opacity(colorScheme == .dark ? 0.35 : 0.12), radius: 12, y: 4)
                .padding(.bottom, 16)
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
            if w > 0 { containerWidth = w }
        }
        .onAppear {
            let startPath = initialPath.isEmpty ? "~" : initialPath
            currentPath = startPath
            lastReportedPath = startPath
            bootstrapClientAndLoad()
        }
        .onDisappear {
            searchTask?.cancel()
            searchTask = nil
            toastTask?.cancel()
            toastTask = nil
        }
        .onChange(of: model.connected) { _, connected in
            if connected {
                bootstrapClientAndLoad()
            }
        }
        .onChange(of: model.activeHostID) { _, _ in
            client = nil
            clientKey = nil
            selectedPath = nil
            preview = nil
            imageData = nil
            previewImage = nil
            currentPath = initialPath.isEmpty ? "~" : initialPath
            bootstrapClientAndLoad()
        }
        .onChange(of: searchQuery) { _, newValue in
            scheduleRemoteSearch(newValue)
        }
        .confirmationDialog(
            ShellL10n.tr("files.delete.confirm_title", deleteCandidateName),
            isPresented: Binding(
                get: { deleteCandidatePath != nil },
                set: { if !$0 { deleteCandidatePath = nil } }
            ),
            titleVisibility: .visible
        ) {
            Button(ShellL10n.tr("files.delete.permanent"), role: .destructive) {
                if let path = deleteCandidatePath {
                    deleteCandidatePath = nil
                    Task { await deleteEntry(at: path) }
                }
            }
            Button(ShellL10n.tr("common.cancel"), role: .cancel) {
                deleteCandidatePath = nil
            }
        } message: {
            Text(ShellL10n.tr("files.delete.confirm_message"))
        }
        .alert(
            ShellL10n.tr("files.rename.title"),
            isPresented: Binding(
                get: { renameTarget != nil },
                set: { if !$0 { renameTarget = nil } }
            )
        ) {
            TextField(ShellL10n.tr("files.rename.placeholder"), text: $renameInput)
            Button(ShellL10n.tr("common.ok")) {
                if let target = renameTarget {
                    let nextName = renameInput.trimmingCharacters(in: .whitespacesAndNewlines)
                    renameTarget = nil
                    if !nextName.isEmpty, nextName != target.name {
                        Task { await renameEntry(target, to: nextName) }
                    }
                }
            }
            Button(ShellL10n.tr("common.cancel"), role: .cancel) { renameTarget = nil }
        } message: {
            Text(ShellL10n.tr("files.rename.message", renameTarget?.name ?? ""))
        }
        #if os(iOS)
        .fileImporter(
            isPresented: $showFileImporter,
            allowedContentTypes: [.item],
            allowsMultipleSelection: true
        ) { result in
            switch result {
            case .success(let urls):
                Task { await uploadLocalFiles(urls) }
            case .failure(let error):
                showToast(error.localizedDescription, isError: true)
            }
        }
        .fileExporter(
            isPresented: $showFileExporter,
            document: exportDocument,
            contentType: .data,
            defaultFilename: exportFileName
        ) { result in
            switch result {
            case .success:
                showToast(ShellL10n.tr("files.toast.saved"))
            case .failure(let error):
                showToast(ShellL10n.tr("files.toast.save_failed", error.localizedDescription), isError: true)
            }
        }
        #endif
    }

    private var canvasBackground: Color {
        colorScheme == .dark ? theme.canvasBackground : theme.canvasBackground
    }

    // MARK: - Top Liquid Glass Bar

    private var topGlassToolbar: some View {
        VStack(spacing: 8) {
            HStack(spacing: 8) {
                if let onShowSidebar {
                    Button(action: onShowSidebar) {
                        Image(systemName: "sidebar.left")
                            .font(.system(size: 12.5, weight: .semibold))
                            .frame(width: 28, height: 28)
                            .background(ShellColors.chromeControl(colorScheme), in: Circle())
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.primaryText)
                    .help(ShellL10n.tr("files.sidebar.show"))
                }

                if isSinglePaneLayout && compactShowingPreview {
                    Button {
                        withAnimation(.easeOut(duration: 0.18)) {
                            compactShowingPreview = false
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "chevron.left")
                                .font(.system(size: 12, weight: .semibold))
                            Text(ShellL10n.tr("files.back_to_list"))
                                .font(.system(size: 12.5, weight: .medium))
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                        }
                        .foregroundStyle(theme.primaryText)
                        .padding(.horizontal, 10)
                        .frame(height: 30)
                        .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                } else {
                    // Up directory button
                    Button {
                        Task { await loadDirectory(parentPath) }
                    } label: {
                        Image(systemName: "arrow.up")
                            .font(.system(size: 12, weight: .semibold))
                            .frame(width: 28, height: 28)
                            .background(ShellColors.chromeControl(colorScheme), in: Circle())
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.primaryText)
                    .help(ShellL10n.tr("files.parent_dir.help"))

                    // Roots menu if multiple roots available
                    if !roots.isEmpty {
                        Menu {
                            ForEach(roots) { root in
                                Button {
                                    Task { await loadDirectory(root.path) }
                                } label: {
                                    Label(root.label, systemImage: root.label == "~" ? "house" : "folder")
                                }
                            }
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "folder.badge.gearshape")
                                    .font(.system(size: 11.5, weight: .semibold))
                                if !isNarrowToolbar {
                                    Text(ShellL10n.tr("files.roots.title"))
                                        .font(.system(size: 12, weight: .medium))
                                        .lineLimit(1)
                                        .fixedSize(horizontal: true, vertical: false)
                                }
                            }
                            .foregroundStyle(theme.primaryText)
                            .padding(.horizontal, isNarrowToolbar ? 8 : 9)
                            .frame(height: 28)
                            .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                            .contentShape(Capsule())
                        }
                        .menuStyle(.borderlessButton)
                        .help(ShellL10n.tr("files.roots.help"))
                    }
                }

                // Calm Inset Interactive Breadcrumb Bar
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 3) {
                        if !breadcrumbs.contains(where: { $0.name == "~" }) {
                            Button {
                                Task { await loadDirectory("/") }
                            } label: {
                                Text("/")
                                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                                    .foregroundStyle(theme.secondaryText)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 4)
                                    .contentShape(Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                        ForEach(Array(breadcrumbs.enumerated()), id: \.offset) { idx, crumb in
                            if idx > 0 {
                                Image(systemName: "chevron.right")
                                    .font(.system(size: 9, weight: .semibold))
                                    .foregroundStyle(theme.tertiaryText)
                            }
                            let isLast = idx == breadcrumbs.count - 1
                            Button {
                                Task { await loadDirectory(crumb.path) }
                            } label: {
                                Text(crumb.name)
                                    .font(.system(size: 12, weight: isLast ? .semibold : .regular, design: .monospaced))
                                    .foregroundStyle(isLast ? theme.primaryText : theme.secondaryText)
                                    .padding(.horizontal, 7)
                                    .padding(.vertical, 3)
                                    .background(
                                        isLast ? Color.accentColor.opacity(colorScheme == .dark ? 0.18 : 0.12) : Color.clear,
                                        in: Capsule()
                                    )
                                    .contentShape(Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.horizontal, 8)
                }
                .frame(minWidth: 72, maxWidth: .infinity)
                .frame(height: 30)
                .layoutPriority(1)
                .background(ShellColors.fieldSurface(colorScheme), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
                )

                if !showSecondaryToolbarRow {
                    searchCapsule
                        .frame(minWidth: 110, idealWidth: 160, maxWidth: 190)
                }

                // Calm Finder-style Action Cluster
                HStack(spacing: 5) {
                    Button {
                        showHidden.toggle()
                        Task { await loadDirectory(currentPath, hidden: showHidden) }
                    } label: {
                        Image(systemName: showHidden ? "eye.fill" : "eye.slash")
                            .font(.system(size: 12, weight: .medium))
                            .frame(width: 28, height: 28)
                            .background(
                                Circle().fill(showHidden ? Color.accentColor.opacity(0.16) : ShellColors.chromeControl(colorScheme))
                            )
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(showHidden ? Color.accentColor : theme.secondaryText)
                    .help(showHidden ? ShellL10n.tr("files.hidden.hide") : ShellL10n.tr("files.hidden.show"))

                    Button {
                        Task { await loadDirectory(currentPath) }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 12, weight: .semibold))
                            .rotationEffect(.degrees(loadingDir ? 360 : 0))
                            .animation(
                                loadingDir ? .linear(duration: 0.9).repeatForever(autoreverses: false) : .default,
                                value: loadingDir
                            )
                            .frame(width: 28, height: 28)
                            .background(ShellColors.chromeControl(colorScheme), in: Circle())
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.primaryText)
                    .help(ShellL10n.tr("files.refresh.help"))

                    Button {
                        newFolderName = ""
                        showMkdirPopover = true
                    } label: {
                        Image(systemName: "folder.badge.plus")
                            .font(.system(size: 12, weight: .semibold))
                            .frame(width: 28, height: 28)
                            .background(ShellColors.chromeControl(colorScheme), in: Circle())
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.primaryText)
                    .help(ShellL10n.tr("files.mkdir.title"))
                    .popover(isPresented: $showMkdirPopover, arrowEdge: .bottom) {
                        mkdirPopoverContent
                    }

                    Button {
                        triggerUploadPicker()
                    } label: {
                        Image(systemName: "arrow.up.doc")
                            .font(.system(size: 12, weight: .semibold))
                            .frame(width: 28, height: 28)
                            .background(ShellColors.chromeControl(colorScheme), in: Circle())
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.primaryText)
                    .help(ShellL10n.tr("files.upload.help"))

                    if let onOpenTerminalAtPath, !showSecondaryToolbarRow {
                        Button {
                            onOpenTerminalAtPath(currentPath)
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: "terminal.fill")
                                    .font(.system(size: 11.5, weight: .semibold))
                                if !isNarrowToolbar {
                                    Text(ShellL10n.tr("files.open_terminal"))
                                        .font(.system(size: 12, weight: .semibold))
                                        .lineLimit(1)
                                        .fixedSize(horizontal: true, vertical: false)
                                }
                            }
                            .foregroundStyle(Color.white)
                            .padding(.horizontal, isNarrowToolbar ? 9 : 12)
                            .frame(height: 28)
                            .background(Color.accentColor, in: Capsule())
                            .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .help(ShellL10n.tr("files.open_terminal.help", currentPath))
                    }

                    if let onClose {
                        Button(action: onClose) {
                            Image(systemName: "xmark")
                                .font(.system(size: 11.5, weight: .semibold))
                                .frame(width: 28, height: 28)
                                .background(ShellColors.chromeControl(colorScheme), in: Circle())
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(theme.secondaryText)
                        .help(ShellL10n.tr("files.close.help"))
                    }
                }
                .fixedSize(horizontal: true, vertical: false)
            }

            if showSecondaryToolbarRow && !compactShowingPreview {
                HStack(spacing: 8) {
                    searchCapsule
                    if let onOpenTerminalAtPath {
                        Button {
                            onOpenTerminalAtPath(currentPath)
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "terminal.fill")
                                    .font(.system(size: 11, weight: .semibold))
                                Text(ShellL10n.tr("files.open_terminal"))
                                    .font(.system(size: 11.5, weight: .semibold))
                                    .lineLimit(1)
                                    .fixedSize(horizontal: true, vertical: false)
                            }
                            .foregroundStyle(Color.white)
                            .padding(.horizontal, 10)
                            .frame(height: 30)
                            .background(Color.accentColor, in: Capsule())
                            .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .help(ShellL10n.tr("files.open_terminal.help", currentPath))
                    }
                }
            }
        }
    }

    private var searchCapsule: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(theme.tertiaryText)
            TextField(ShellL10n.tr("files.search.placeholder"), text: $searchQuery)
                .textFieldStyle(.plain)
                .font(.system(size: 12))
                .foregroundStyle(theme.primaryText)
            if searching {
                ProgressView()
                    .controlSize(.mini)
            } else if !searchQuery.isEmpty {
                Button {
                    searchQuery = ""
                    searchHits = []
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(theme.tertiaryText)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 30)
        .background(ShellColors.fieldSurface(colorScheme), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
        )
    }

    private var mkdirPopoverContent: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Image(systemName: "folder.badge.plus")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(theme.accent)
                Text(ShellL10n.tr("files.mkdir.title"))
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(theme.primaryText)
            }
            Text(currentPath)
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(theme.tertiaryText)
                .lineLimit(1)
                .truncationMode(.middle)

            TextField(ShellL10n.tr("files.mkdir.placeholder"), text: $newFolderName)
                .textFieldStyle(.roundedBorder)
                .font(.system(size: 12.5))
                .onSubmit {
                    Task { await createNewFolder() }
                }

            HStack {
                Spacer()
                Button(ShellL10n.tr("files.mkdir.cancel")) {
                    showMkdirPopover = false
                }
                .koreGlassButton()

                Button {
                    Task { await createNewFolder() }
                } label: {
                    if creatingFolder {
                        ProgressView().controlSize(.small)
                    } else {
                        Text(ShellL10n.tr("files.mkdir.create"))
                    }
                }
                .koreGlassButton(tint: theme.accent, prominent: true)
                .disabled(newFolderName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || creatingFolder)
            }
        }
        .padding(14)
        .frame(width: 260)
    }

    // MARK: - Adaptive Split Layout

    @ViewBuilder
    private var contentArea: some View {
        if isSinglePaneLayout {
            if compactShowingPreview {
                previewPane
                    .padding(.horizontal, 10)
                    .padding(.bottom, 10)
                    .transition(.move(edge: .trailing).combined(with: .opacity))
            } else {
                fileListPane
                    .padding(.horizontal, 10)
                    .padding(.bottom, 10)
                    .transition(.move(edge: .leading).combined(with: .opacity))
            }
        } else {
            let listMin: CGFloat = containerWidth < 720 ? 210 : 250
            HStack(spacing: 10) {
                fileListPane
                    .frame(minWidth: listMin, idealWidth: 310, maxWidth: 400)
                previewPane
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 12)
        }
    }

    // MARK: - Left File List Pane

    private var fileListPane: some View {
        VStack(spacing: 0) {
            // Sub-header status bar
            HStack(spacing: 6) {
                Text(searchQuery.trimmingCharacters(in: .whitespaces).isEmpty ? ShellL10n.tr("files.list.header") : ShellL10n.tr("files.search.header"))
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)
                Spacer()
                let count = searchQuery.trimmingCharacters(in: .whitespaces).isEmpty ? entries.count : searchHits.count
                Text(dirTruncated ? ShellL10n.tr("files.items_count_truncated", count) : ShellL10n.tr("files.items_count", count))
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(theme.tertiaryText)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)

            Divider().overlay(theme.divider)

            if let dirError {
                VStack(spacing: 10) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 24))
                        .foregroundStyle(.orange)
                    Text(dirError)
                        .font(.system(size: 12))
                        .foregroundStyle(theme.secondaryText)
                        .multilineTextAlignment(.center)
                    Button(ShellL10n.tr("common.retry")) {
                        Task { await loadDirectory(currentPath) }
                    }
                    .koreGlassButton(tint: theme.accent, prominent: true)
                }
                .padding(20)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if loadingDir && entries.isEmpty {
                VStack(spacing: 10) {
                    ProgressView()
                    Text(ShellL10n.tr("files.dir.loading"))
                        .font(.system(size: 12))
                        .foregroundStyle(theme.secondaryText)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if !searchQuery.trimmingCharacters(in: .whitespaces).isEmpty {
                searchResultsList
            } else if entries.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: "folder")
                        .font(.system(size: 28))
                        .foregroundStyle(theme.tertiaryText.opacity(0.6))
                    Text(ShellL10n.tr("files.dir.empty"))
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                #if os(iOS)
                List {
                    ForEach(entries) { entry in
                        let fullPath = Self.joinPath(currentPath, entry.name)
                        fileRow(entry: entry, fullPath: fullPath)
                            .listRowInsets(EdgeInsets(top: 2, leading: 6, bottom: 2, trailing: 6))
                            .listRowBackground(Color.clear)
                            .listRowSeparator(.hidden)
                            .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                                Button(role: .destructive) {
                                    deleteCandidateName = entry.name
                                    deleteCandidatePath = fullPath
                                } label: {
                                    Label(ShellL10n.tr("common.delete"), systemImage: "trash")
                                }
                                if !entry.isDirectory {
                                    Button {
                                        Task { await downloadAndSaveFile(path: fullPath) }
                                    } label: {
                                        Label(ShellL10n.tr("files.action.download"), systemImage: "arrow.down.circle")
                                    }
                                    .tint(.blue)
                                }
                            }
                            .swipeActions(edge: .leading, allowsFullSwipe: true) {
                                Button {
                                    Self.copyToPasteboard(fullPath)
                                    showToast(ShellL10n.tr("files.toast.path_copied"))
                                } label: {
                                    Label(ShellL10n.tr("files.action.copy_path"), systemImage: "doc.on.doc")
                                }
                                .tint(.indigo)
                            }
                    }
                }
                .listStyle(.plain)
                .scrollContentBackground(.hidden)
                .koreScrollEdgeSoft(.vertical)
                #else
                ScrollView {
                    LazyVStack(spacing: 2) {
                        ForEach(entries) { entry in
                            let fullPath = Self.joinPath(currentPath, entry.name)
                            fileRow(entry: entry, fullPath: fullPath)
                        }
                    }
                    .padding(6)
                }
                .koreScrollEdgeSoft(.vertical)
                #endif
            }
        }
        .background(
            theme.cardBackground.opacity(colorScheme == .dark ? 0.72 : 0.88),
            in: RoundedRectangle(cornerRadius: 16, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(theme.divider, lineWidth: 0.6)
        )
    }

    private var searchResultsList: some View {
        ScrollView {
            LazyVStack(spacing: 2) {
                if searchHits.isEmpty && !searching {
                    Text(ShellL10n.tr("files.search.no_matches", searchQuery))
                        .font(.system(size: 12))
                        .foregroundStyle(theme.tertiaryText)
                        .padding(.vertical, 28)
                } else {
                    ForEach(searchHits) { hit in
                        Button {
                            searchQuery = ""
                            searchHits = []
                            if hit.isDirectory {
                                Task { await loadDirectory(hit.path) }
                            } else {
                                Task { await openFilePreview(hit.path) }
                            }
                        } label: {
                            HStack(spacing: 9) {
                                let style = Self.iconStyle(forName: hit.name, kind: hit.kind, broken: false)
                                Image(systemName: style.symbol)
                                    .font(.system(size: 13, weight: .medium))
                                    .foregroundStyle(style.color)
                                    .frame(width: 22, height: 22)
                                    .background(style.color.opacity(0.14), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(hit.name)
                                        .font(.system(size: 12.5, weight: .medium))
                                        .foregroundStyle(theme.primaryText)
                                        .lineLimit(1)
                                    Text(hit.rel)
                                        .font(.system(size: 10.5, design: .monospaced))
                                        .foregroundStyle(theme.tertiaryText)
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                }
                                Spacer()
                            }
                            .padding(.horizontal, 8)
                            .padding(.vertical, 6)
                            .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .padding(6)
        }
        .koreScrollEdgeSoft(.vertical)
    }

    private func fileRow(entry: KoreRemoteFSEntry, fullPath: String) -> some View {
        let isSelected = selectedPath == fullPath
        let style = Self.iconStyle(forName: entry.name, kind: entry.kind, broken: entry.broken)

        return Button {
            if entry.isDirectory {
                Task { await loadDirectory(fullPath) }
            } else {
                Task { await openFilePreview(fullPath) }
            }
        } label: {
            HStack(spacing: 9) {
                Image(systemName: style.symbol)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(style.color)
                    .frame(width: 26, height: 26)
                    .background(style.color.opacity(0.14), in: RoundedRectangle(cornerRadius: 7, style: .continuous))

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 5) {
                        Text(entry.name)
                            .font(.system(size: 12.5, weight: isSelected ? .semibold : .regular))
                            .foregroundStyle(entry.broken ? Color.red : theme.primaryText)
                            .lineLimit(1)
                            .truncationMode(.middle)

                        if let badge = style.badge {
                            Text(badge)
                                .font(.system(size: 8.5, weight: .bold, design: .monospaced))
                                .foregroundStyle(style.color)
                                .padding(.horizontal, 4.5)
                                .padding(.vertical, 1.5)
                                .background(style.color.opacity(0.13), in: Capsule())
                        }
                    }

                    HStack(spacing: 8) {
                        if !entry.isDirectory {
                            Text(Self.formatByteCount(entry.size))
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(theme.tertiaryText)
                        } else {
                            Text(ShellL10n.tr("files.kind.folder"))
                                .font(.system(size: 10))
                                .foregroundStyle(theme.tertiaryText)
                        }
                        if entry.mtime > 0 {
                            Text(Self.formatRelativeTime(entry.mtime))
                                .font(.system(size: 10))
                                .foregroundStyle(theme.tertiaryText)
                        }
                        if let target = entry.target, !target.isEmpty {
                            Text("→ \(target)")
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(theme.tertiaryText)
                                .lineLimit(1)
                        }
                    }
                }

                Spacer(minLength: 4)

                if entry.isDirectory {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(theme.tertiaryText.opacity(0.7))
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .background(
                isSelected
                    ? theme.accent.opacity(colorScheme == .dark ? 0.24 : 0.14)
                    : Color.clear,
                in: RoundedRectangle(cornerRadius: 10, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .buttonStyle(.plain)
        .contextMenu {
            if entry.isDirectory {
                Button {
                    Task { await loadDirectory(fullPath) }
                } label: {
                    Label(ShellL10n.tr("files.action.open_dir"), systemImage: "folder")
                }
                if let onOpenTerminalAtPath {
                    Button {
                        onOpenTerminalAtPath(fullPath)
                    } label: {
                        Label(ShellL10n.tr("files.open_terminal"), systemImage: "terminal")
                    }
                }
            } else {
                Button {
                    Task { await openFilePreview(fullPath) }
                } label: {
                    Label(ShellL10n.tr("files.action.preview"), systemImage: "eye")
                }
                Button {
                    Task { await downloadAndSaveFile(path: fullPath) }
                } label: {
                    Label(ShellL10n.tr("files.action.download"), systemImage: "arrow.down.circle")
                }
            }
            Button {
                Self.copyToPasteboard(fullPath)
                showToast(ShellL10n.tr("files.toast.path_copied"))
            } label: {
                Label(ShellL10n.tr("files.action.copy_path"), systemImage: "doc.on.doc")
            }
            Button {
                renameInput = entry.name
                renameTarget = entry
            } label: {
                Label(ShellL10n.tr("files.rename.title"), systemImage: "pencil")
            }
            Divider()
            Button(role: .destructive) {
                deleteCandidateName = entry.name
                deleteCandidatePath = fullPath
            } label: {
                Label(ShellL10n.tr("common.delete"), systemImage: "trash")
            }
        }
    }

    // MARK: - Right Preview & Editor Pane

    private var previewPane: some View {
        VStack(spacing: 0) {
            if let preview {
                previewHeader(for: preview)
                Divider().overlay(theme.divider)

                if preview.truncated && !preview.isImage {
                    HStack(spacing: 6) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 11))
                            .foregroundStyle(.orange)
                        Text(ShellL10n.tr("files.preview.truncated_notice"))
                            .font(.system(size: 11))
                            .foregroundStyle(.orange)
                        Spacer()
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .background(Color.orange.opacity(0.10))
                }

                previewBody(for: preview)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if loadingFile {
                VStack(spacing: 10) {
                    ProgressView()
                    Text(ShellL10n.tr("files.preview.loading_content"))
                        .font(.system(size: 12.5))
                        .foregroundStyle(theme.secondaryText)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let previewError {
                VStack(spacing: 10) {
                    Image(systemName: "doc.questionmark")
                        .font(.system(size: 28))
                        .foregroundStyle(.orange)
                    Text(previewError)
                        .font(.system(size: 12.5))
                        .foregroundStyle(theme.secondaryText)
                        .multilineTextAlignment(.center)
                }
                .padding(24)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                VStack(spacing: 10) {
                    Image(systemName: "doc.text.magnifyingglass")
                        .font(.system(size: 34))
                        .foregroundStyle(theme.tertiaryText.opacity(0.55))
                    Text(ShellL10n.tr("files.preview.empty_title"))
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                    Text(ShellL10n.tr("files.preview.empty_desc"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.tertiaryText)
                        .multilineTextAlignment(.center)
                }
                .padding(24)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .background(
            theme.cardBackground.opacity(colorScheme == .dark ? 0.72 : 0.88),
            in: RoundedRectangle(cornerRadius: 16, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(theme.divider, lineWidth: 0.6)
        )
    }

    private func previewHeader(for file: KoreRemoteFilePreview) -> some View {
        let style = Self.iconStyle(forName: file.fileName, kind: "file", broken: false)
        return HStack(spacing: 8) {
            Image(systemName: style.symbol)
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(style.color)

            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 5) {
                    Text(file.fileName)
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(theme.primaryText)
                        .lineLimit(1)
                    if isDirty {
                        Circle()
                            .fill(Color.orange)
                            .frame(width: 6, height: 6)
                            .help(ShellL10n.tr("files.preview.unsaved_help"))
                    }
                }
                Text("\(file.path) · \(Self.formatByteCount(file.size))")
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(theme.tertiaryText)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }

            Spacer(minLength: 4)

            HStack(spacing: 6) {
                // Markdown preview toggle
                if file.isMarkdown && !isEditing {
                    Button {
                        withAnimation(.easeOut(duration: 0.16)) {
                            markdownRendered.toggle()
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: markdownRendered ? "chevron.left.forwardslash.chevron.right" : "doc.richtext")
                                .font(.system(size: 11, weight: .semibold))
                            Text(markdownRendered ? ShellL10n.tr("files.preview.source") : ShellL10n.tr("files.preview.rendered"))
                                .font(.system(size: 11.5, weight: .medium))
                        }
                        .foregroundStyle(theme.primaryText)
                        .padding(.horizontal, 9)
                        .frame(height: 26)
                        .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                }

                // Edit / Save (⌘S) controls for non-binary, non-truncated text files
                if !file.binary && !file.isImage && !file.truncated {
                    if isEditing {
                        Button {
                            isEditing = false
                            draftContent = file.content
                        } label: {
                            Text(ShellL10n.tr("common.cancel"))
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(theme.secondaryText)
                                .padding(.horizontal, 9)
                                .frame(height: 26)
                                .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                                .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)

                        Button {
                            Task { await saveEditedFile() }
                        } label: {
                            HStack(spacing: 4) {
                                if savingFile {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 11, weight: .bold))
                                }
                                Text(ShellL10n.tr("common.save"))
                                    .font(.system(size: 11.5, weight: .semibold))
                            }
                            .foregroundStyle(Color.white)
                            .padding(.horizontal, 10)
                            .frame(height: 26)
                            .background(Color.accentColor, in: Capsule())
                            .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .opacity((savingFile || !isDirty) ? 0.45 : 1)
                        .disabled(savingFile || !isDirty)
                        .keyboardShortcut("s", modifiers: .command)
                    } else {
                        Button {
                            draftContent = file.content
                            isEditing = true
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "pencil")
                                    .font(.system(size: 11, weight: .semibold))
                                Text(ShellL10n.tr("common.edit"))
                                    .font(.system(size: 11.5, weight: .medium))
                            }
                            .foregroundStyle(theme.primaryText)
                            .padding(.horizontal, 9)
                            .frame(height: 26)
                            .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                            .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                }

                // Copy Content
                if !file.binary && !file.isImage {
                    Button {
                        Self.copyToPasteboard(isEditing ? draftContent : file.content)
                        showToast(ShellL10n.tr("files.toast.content_copied"))
                    } label: {
                        Image(systemName: "doc.on.doc")
                            .font(.system(size: 11.5, weight: .medium))
                            .frame(width: 26, height: 26)
                            .background(ShellColors.chromeControl(colorScheme), in: Circle())
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.primaryText)
                    .help(ShellL10n.tr("files.action.copy_content"))
                }

                // Download
                Button {
                    Task { await downloadAndSaveFile(path: file.path) }
                } label: {
                    Group {
                        if downloadingFile {
                            ProgressView().controlSize(.mini)
                        } else {
                            Image(systemName: "arrow.down.circle")
                                .font(.system(size: 12, weight: .semibold))
                        }
                    }
                    .frame(width: 26, height: 26)
                    .background(ShellColors.chromeControl(colorScheme), in: Circle())
                    .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(theme.primaryText)
                .disabled(downloadingFile)
                .help(ShellL10n.tr("files.action.download_file"))
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }

    @ViewBuilder
    private func previewBody(for file: KoreRemoteFilePreview) -> some View {
        if loadingFile {
            VStack(spacing: 10) {
                ProgressView()
                Text(ShellL10n.tr("files.preview.loading_short"))
                    .font(.system(size: 12))
                    .foregroundStyle(theme.secondaryText)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if file.isImage {
            imagePreviewView(for: file)
        } else if file.binary {
            VStack(spacing: 12) {
                Image(systemName: "doc.zipper")
                    .font(.system(size: 36))
                    .foregroundStyle(theme.tertiaryText)
                Text(ShellL10n.tr("files.preview.binary_title", Self.formatByteCount(file.size)))
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(theme.primaryText)
                Text(ShellL10n.tr("files.preview.binary_desc"))
                    .font(.system(size: 11.5))
                    .foregroundStyle(theme.secondaryText)
                Button {
                    Task { await downloadAndSaveFile(path: file.path) }
                } label: {
                    Label(ShellL10n.tr("files.action.download_file"), systemImage: "arrow.down.circle.fill")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(Color.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .background(Color.accentColor, in: Capsule())
                }
                .buttonStyle(.plain)
            }
            .padding(24)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if isEditing {
            TextEditor(text: $draftContent)
                .font(.system(size: 12.5, design: .monospaced))
                .foregroundStyle(theme.primaryText)
                .scrollContentBackground(.hidden)
                .padding(10)
                .background(theme.paneBackground.opacity(colorScheme == .dark ? 0.65 : 0.9))
        } else if file.isMarkdown && markdownRendered {
            ScrollView {
                RemoteMarkdownRendererView(markdown: file.content, theme: theme)
                    .padding(18)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .koreScrollEdgeSoft(.vertical)
            .textSelection(.enabled)
        } else {
            codeWithLineNumbersView(text: file.content)
        }
    }

    private func codeWithLineNumbersView(text: String) -> some View {
        let lines = text.isEmpty ? [""] : text.components(separatedBy: "\n")
        let gutterDigits = max(2, String(lines.count).count)
        let gutterWidth = CGFloat(gutterDigits) * 8.5 + 16

        return ScrollView([.vertical, .horizontal]) {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(Array(lines.enumerated()), id: \.offset) { idx, line in
                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        Text("\(idx + 1)")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(theme.tertiaryText.opacity(0.7))
                            .frame(width: gutterWidth, alignment: .trailing)
                            .padding(.trailing, 4)
                            .background(theme.divider.opacity(0.18))

                        Text(line.isEmpty ? " " : line)
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(theme.primaryText)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    .frame(minHeight: 18)
                }
            }
            .padding(.vertical, 10)
            .padding(.trailing, 16)
            .textSelection(.enabled)
        }
        .koreScrollEdgeSoft(.vertical)
        .background(theme.paneBackground.opacity(colorScheme == .dark ? 0.55 : 0.7))
    }

    @ViewBuilder
    private func imagePreviewView(for file: KoreRemoteFilePreview) -> some View {
        VStack(spacing: 0) {
            ZStack {
                if file.isSVG, let data = imageData, let svgText = String(data: data, encoding: .utf8) {
                    RemoteSVGPreviewWebView(svgMarkup: svgText)
                } else if let swiftUIImage = previewImage {
                    ScrollView([.horizontal, .vertical]) {
                        swiftUIImage
                            .resizable()
                            .scaledToFit()
                            .scaleEffect(imageZoom)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .padding(20)
                    }
                    .gesture(
                        MagnifyGesture()
                            .onChanged { value in
                                imageZoom = max(0.25, min(6.0, value.magnification))
                            }
                    )
                } else {
                    VStack(spacing: 10) {
                        ProgressView()
                        Text(ShellL10n.tr("files.preview.loading_image"))
                            .font(.system(size: 12))
                            .foregroundStyle(theme.secondaryText)
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(
                colorScheme == .dark
                    ? Color.black.opacity(0.32)
                    : Color.black.opacity(0.04)
            )

            if !file.isSVG {
                HStack(spacing: 6) {
                    Spacer()
                    HStack(spacing: 4) {
                        Button {
                            withAnimation(.easeOut(duration: 0.16)) {
                                imageZoom = max(0.25, imageZoom - 0.25)
                            }
                        } label: {
                            Image(systemName: "minus.magnifyingglass")
                                .font(.system(size: 12))
                                .frame(width: 26, height: 26)
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(theme.primaryText)

                        Button {
                            withAnimation(.easeOut(duration: 0.16)) {
                                imageZoom = 1.0
                            }
                        } label: {
                            Text("\(Int(round(imageZoom * 100)))%")
                                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                .padding(.horizontal, 8)
                                .frame(height: 26)
                                .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(theme.primaryText)

                        Button {
                            withAnimation(.easeOut(duration: 0.16)) {
                                imageZoom = min(6.0, imageZoom + 0.25)
                            }
                        } label: {
                            Image(systemName: "plus.magnifyingglass")
                                .font(.system(size: 12))
                                .frame(width: 26, height: 26)
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(theme.primaryText)
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 3)
                    .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                    .overlay(Capsule().strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
                    Spacer()
                }
                .padding(.vertical, 8)
            }
        }
    }

    // MARK: - Actions & Networking

    private func resolveClient() -> KoreRemoteFSClient? {
        let resolvedEndpoint: KoreEndpoint?
        if let endpoint = model.activeEndpoint {
            resolvedEndpoint = endpoint
        } else {
            let trimmedAddr = model.address.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedAddr.isEmpty,
               let url = URL(string: trimmedAddr.contains("://") ? trimmedAddr : "http://\(trimmedAddr)") {
                resolvedEndpoint = try? KoreEndpoint(
                    baseURL: url,
                    token: model.token,
                    tlsPin: model.tlsPin,
                    relayHostID: model.relayHostID
                )
            } else {
                resolvedEndpoint = nil
            }
        }
        guard let endpoint = resolvedEndpoint else { return nil }
        let key = "\(model.activeHostID ?? "")|\(endpoint.baseURL.absoluteString)|\(endpoint.relayHostID ?? "")|\(endpoint.tlsPin?.canonical ?? "")|\(model.token.hashValue)"
        if let client, clientKey == key {
            return client
        }
        let created = KoreRemoteFSClient(endpoint: endpoint)
        client = created
        clientKey = key
        return created
    }

    private func bootstrapClientAndLoad() {
        guard resolveClient() != nil else {
            dirError = ShellL10n.tr("files.error.disconnected_prompt")
            return
        }
        Task {
            await loadRoots()
            await loadDirectory(currentPath)
            if let initialSelectedFile, !initialSelectedFile.isEmpty {
                await openFilePreview(initialSelectedFile)
            }
        }
    }

    private func loadRoots() async {
        guard let fs = resolveClient() else { return }
        if let fetched = try? await fs.listRoots(nodeIP: nodeIP) {
            roots = fetched
        }
    }

    private func loadDirectory(_ path: String, hidden: Bool? = nil) async {
        guard let fs = resolveClient() else {
            dirError = ShellL10n.tr("files.error.not_connected")
            return
        }
        loadingDir = true
        dirError = nil
        defer { loadingDir = false }
        do {
            let result = try await fs.listDirectory(
                path: path,
                showHidden: hidden ?? showHidden,
                nodeIP: nodeIP
            )
            currentPath = result.resolvedPath
            entries = result.entries
            dirTruncated = result.truncated
            if lastReportedPath != result.resolvedPath {
                // Skip initial ~ -> /home/... auto-resolution when user didn't navigate away,
                // unless initialPath was explicitly different and non-tilde.
                let isInitialTildeResolution = (lastReportedPath == "~" && path == "~")
                lastReportedPath = result.resolvedPath
                if !isInitialTildeResolution {
                    onPathChanged?(result.resolvedPath)
                }
            }
        } catch {
            dirError = error.localizedDescription
        }
    }

    private func scheduleRemoteSearch(_ raw: String) {
        searchTask?.cancel()
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            searchHits = []
            searching = false
            return
        }
        searchTask = Task {
            try? await Task.sleep(nanoseconds: 240_000_000)
            guard !Task.isCancelled, let fs = resolveClient() else { return }
            searching = true
            defer { searching = false }
            do {
                let hits = try await fs.search(root: currentPath, query: trimmed, limit: 30, nodeIP: nodeIP)
                if !Task.isCancelled {
                    searchHits = hits
                }
            } catch {
                if !Task.isCancelled {
                    searchHits = []
                }
            }
        }
    }

    private func openFilePreview(_ filePath: String) async {
        guard let fs = resolveClient() else { return }
        selectedPath = filePath
        loadingFile = true
        previewError = nil
        isEditing = false
        imageData = nil
        previewImage = nil
        imageZoom = 1.0
        if isSinglePaneLayout {
            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                compactShowingPreview = true
            }
        }
        defer {
            if selectedPath == filePath {
                loadingFile = false
            }
        }
        do {
            let loaded = try await fs.readFile(path: filePath, nodeIP: nodeIP)
            guard selectedPath == filePath else { return }
            preview = loaded
            draftContent = loaded.content
            if loaded.isImage {
                if loaded.isSVG && !loaded.content.isEmpty {
                    imageData = loaded.content.data(using: .utf8)
                } else {
                    let raw = try await fs.readBinaryFile(path: filePath, nodeIP: nodeIP, maxBytes: 16 * 1024 * 1024)
                    guard selectedPath == filePath else { return }
                    imageData = raw
                    previewImage = Self.makePlatformImage(from: raw)
                }
            }
        } catch {
            guard selectedPath == filePath else { return }
            preview = nil
            previewError = error.localizedDescription
            showToast(error.localizedDescription, isError: true)
        }
    }

    private func saveEditedFile() async {
        guard let fs = resolveClient(), var current = preview else { return }
        savingFile = true
        defer { savingFile = false }
        do {
            let payload = Data(draftContent.utf8)
            try await fs.writeFile(path: current.path, data: payload, nodeIP: nodeIP)
            current.content = draftContent
            current.size = UInt64(payload.count)
            current.mtime = UInt64(Date().timeIntervalSince1970)
            preview = current
            isEditing = false
            showToast(ShellL10n.tr("files.toast.saved_named", current.fileName))
            await loadDirectory(currentPath)
        } catch {
            showToast(ShellL10n.tr("files.toast.save_failed", error.localizedDescription), isError: true)
        }
    }

    private func createNewFolder() async {
        guard let fs = resolveClient() else { return }
        let name = newFolderName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        creatingFolder = true
        defer { creatingFolder = false }
        do {
            try await fs.makeDirectory(path: Self.joinPath(currentPath, name), nodeIP: nodeIP)
            showMkdirPopover = false
            newFolderName = ""
            showToast(ShellL10n.tr("files.toast.mkdir_ok", name))
            await loadDirectory(currentPath)
        } catch {
            showToast(ShellL10n.tr("files.toast.mkdir_failed", error.localizedDescription), isError: true)
        }
    }

    private func renameEntry(_ entry: KoreRemoteFSEntry, to nextName: String) async {
        guard let fs = resolveClient() else { return }
        let src = Self.joinPath(currentPath, entry.name)
        let dst = Self.joinPath(currentPath, nextName)
        do {
            try await fs.rename(from: src, to: dst, nodeIP: nodeIP)
            if selectedPath == src { selectedPath = dst }
            showToast(ShellL10n.tr("files.toast.renamed", nextName))
            await loadDirectory(currentPath)
        } catch {
            showToast(ShellL10n.tr("files.toast.rename_failed", error.localizedDescription), isError: true)
        }
    }

    private func deleteEntry(at fullPath: String) async {
        guard let fs = resolveClient() else { return }
        do {
            try await fs.delete(path: fullPath, nodeIP: nodeIP)
            if selectedPath == fullPath {
                selectedPath = nil
                preview = nil
                imageData = nil
                isEditing = false
            }
            showToast(ShellL10n.tr("files.toast.deleted"))
            await loadDirectory(currentPath)
        } catch {
            showToast(ShellL10n.tr("files.toast.delete_failed", error.localizedDescription), isError: true)
        }
    }

    private func triggerUploadPicker() {
        #if os(macOS)
        let panel = NSOpenPanel()
        panel.title = ShellL10n.tr("files.upload.panel_title", currentPath)
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = true
        if panel.runModal() == .OK, !panel.urls.isEmpty {
            Task { await uploadLocalFiles(panel.urls) }
        }
        #else
        showFileImporter = true
        #endif
    }

    private func uploadLocalFiles(_ urls: [URL]) async {
        guard let fs = resolveClient(), !urls.isEmpty else { return }
        defer { uploadStatus = nil }
        do {
            for (index, url) in urls.enumerated() {
                let data = try await Task.detached(priority: .userInitiated) {
                    let scoped = url.startAccessingSecurityScopedResource()
                    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                    return try Data(contentsOf: url)
                }.value
                let filename = url.lastPathComponent
                let remotePath = Self.joinPath(currentPath, filename)
                uploadStatus = ShellL10n.tr("files.upload.progress", filename, index + 1, urls.count)
                try await fs.writeFile(path: remotePath, data: data, nodeIP: nodeIP) { progress in
                    let pct = Int(round(progress * 100))
                    Task { @MainActor in
                        uploadStatus = ShellL10n.tr("files.upload.progress_pct", filename, index + 1, urls.count, pct)
                    }
                }
            }
            showToast(ShellL10n.tr("files.toast.uploaded_count", urls.count))
            await loadDirectory(currentPath)
        } catch {
            showToast(ShellL10n.tr("files.toast.upload_failed", error.localizedDescription), isError: true)
        }
    }

    private func downloadAndSaveFile(path remotePath: String) async {
        guard let fs = resolveClient() else { return }
        downloadingFile = true
        defer { downloadingFile = false }
        do {
            let data = try await fs.readBinaryFile(path: remotePath, nodeIP: nodeIP)
            let fileName = (remotePath as NSString).lastPathComponent
            #if os(macOS)
            let panel = NSSavePanel()
            panel.nameFieldStringValue = fileName.isEmpty ? "download" : fileName
            panel.canCreateDirectories = true
            if panel.runModal() == .OK, let destination = panel.url {
                try await Task.detached(priority: .userInitiated) {
                    try data.write(to: destination, options: .atomic)
                }.value
                showToast(ShellL10n.tr("files.toast.downloaded_to", destination.lastPathComponent))
            }
            #else
            exportFileName = fileName.isEmpty ? "download" : fileName
            exportDocument = RemoteFileExportDocument(data: data)
            showFileExporter = true
            #endif
        } catch {
            showToast(ShellL10n.tr("files.toast.download_failed", error.localizedDescription), isError: true)
        }
    }

    private func showToast(_ message: String, isError: Bool = false) {
        toastTask?.cancel()
        withAnimation(.spring(response: 0.25, dampingFraction: 0.88)) {
            toastMessage = message
            toastIsError = isError
        }
        toastTask = Task {
            try? await Task.sleep(nanoseconds: 2_600_000_000)
            guard !Task.isCancelled else { return }
            withAnimation(.easeOut(duration: 0.2)) {
                toastMessage = nil
            }
        }
    }

    // MARK: - Helpers

    private static func joinPath(_ dir: String, _ name: String) -> String {
        if dir.isEmpty || dir == "/" { return "/\(name)" }
        return dir.hasSuffix("/") ? "\(dir)\(name)" : "\(dir)/\(name)"
    }

    private static func copyToPasteboard(_ string: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(string, forType: .string)
        #elseif canImport(UIKit)
        UIPasteboard.general.string = string
        #endif
    }

    private static func makePlatformImage(from data: Data) -> Image? {
        #if os(macOS)
        guard let img = NSImage(data: data) else { return nil }
        return Image(nsImage: img)
        #elseif canImport(UIKit)
        guard let img = UIImage(data: data) else { return nil }
        return Image(uiImage: img)
        #else
        return nil
        #endif
    }

    private static func formatByteCount(_ bytes: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(min(bytes, UInt64(Int64.max))), countStyle: .file)
    }

    private static let isoDayFormatter: DateFormatter = {
        let fmt = DateFormatter()
        fmt.dateFormat = "yyyy-MM-dd"
        return fmt
    }()

    @MainActor
    private static func formatRelativeTime(_ unixSeconds: UInt64) -> String {
        guard unixSeconds > 0 else { return "" }
        let now = Date().timeIntervalSince1970
        let diff = max(0, Int(now - Double(unixSeconds)))
        if diff < 60 { return ShellL10n.tr("files.time.just_now") }
        if diff < 3600 { return ShellL10n.tr("files.time.minutes_ago", diff / 60) }
        if diff < 86400 { return ShellL10n.tr("files.time.hours_ago", diff / 3600) }
        if diff < 86400 * 30 { return ShellL10n.tr("files.time.days_ago", diff / 86400) }
        let date = Date(timeIntervalSince1970: Double(unixSeconds))
        return isoDayFormatter.string(from: date)
    }

    private struct FileIconStyle {
        let symbol: String
        let color: Color
        let badge: String?
    }

    private static func iconStyle(forName name: String, kind: String, broken: Bool) -> FileIconStyle {
        if kind == "dir" {
            return FileIconStyle(
                symbol: "folder.fill",
                color: Color.accentColor,
                badge: nil
            )
        }
        if kind == "link" {
            return FileIconStyle(
                symbol: "link",
                color: broken ? .red : .cyan,
                badge: broken ? "BROKEN" : "LINK"
            )
        }
        let ext = (name as NSString).pathExtension.lowercased()
        switch ext {
        case "swift":
            return FileIconStyle(symbol: "swift", color: .orange, badge: "SWIFT")
        case "rs":
            return FileIconStyle(symbol: "gearshape.2.fill", color: Color(red: 0.86, green: 0.37, blue: 0.16), badge: "RS")
        case "ts", "tsx":
            return FileIconStyle(symbol: "curlybraces", color: .blue, badge: ext.uppercased())
        case "js", "jsx", "mjs", "cjs":
            return FileIconStyle(symbol: "curlybraces", color: .yellow, badge: ext.uppercased())
        case "py":
            return FileIconStyle(symbol: "chevron.left.forwardslash.chevron.right", color: .teal, badge: "PY")
        case "go":
            return FileIconStyle(symbol: "chevron.left.forwardslash.chevron.right", color: .cyan, badge: "GO")
        case "json", "yaml", "yml", "toml":
            return FileIconStyle(symbol: "doc.badge.gearshape", color: .purple, badge: ext.uppercased())
        case "md", "markdown", "mdx":
            return FileIconStyle(symbol: "doc.richtext", color: .indigo, badge: "MD")
        case "png", "jpg", "jpeg", "webp", "gif", "heic", "svg", "bmp", "ico":
            return FileIconStyle(symbol: "photo.fill", color: .pink, badge: ext.uppercased())
        case "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar":
            return FileIconStyle(symbol: "doc.zipper", color: .brown, badge: ext.uppercased())
        case "sh", "zsh", "bash":
            return FileIconStyle(symbol: "terminal.fill", color: .green, badge: ext.uppercased())
        case "html", "htm", "css", "scss":
            return FileIconStyle(symbol: "globe", color: .mint, badge: ext.uppercased())
        case "pdf":
            return FileIconStyle(symbol: "doc.fill", color: .red, badge: "PDF")
        default:
            return FileIconStyle(symbol: "doc.text", color: .secondary, badge: ext.isEmpty ? nil : ext.uppercased())
        }
    }
}

// MARK: - Native Markdown Renderer

private struct RemoteMarkdownRendererView: View {
    let markdown: String
    let theme: KoreTheme

    private enum Block: Identifiable {
        case heading(id: Int, level: Int, text: String)
        case code(id: Int, language: String, content: String)
        case bullet(id: Int, text: String)
        case divider(id: Int)
        case paragraph(id: Int, text: String)

        var id: Int {
            switch self {
            case .heading(let id, _, _),
                 .code(let id, _, _),
                 .bullet(let id, _),
                 .divider(let id),
                 .paragraph(let id, _):
                return id
            }
        }
    }

    private var blocks: [Block] {
        var result: [Block] = []
        let lines = markdown.components(separatedBy: "\n")
        var i = 0
        var nextID = 0
        while i < lines.count {
            let line = lines[i]
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("```") {
                let lang = String(trimmed.dropFirst(3)).trimmingCharacters(in: .whitespaces)
                var codeLines: [String] = []
                i += 1
                while i < lines.count && !lines[i].trimmingCharacters(in: .whitespaces).hasPrefix("```") {
                    codeLines.append(lines[i])
                    i += 1
                }
                result.append(.code(id: nextID, language: lang, content: codeLines.joined(separator: "\n")))
                nextID += 1
                i += 1
                continue
            }
            if trimmed == "---" || trimmed == "***" || trimmed == "___" {
                result.append(.divider(id: nextID))
                nextID += 1
                i += 1
                continue
            }
            if trimmed.hasPrefix("#") {
                let level = trimmed.prefix(while: { $0 == "#" }).count
                if level <= 6 {
                    let body = String(trimmed.dropFirst(level)).trimmingCharacters(in: .whitespaces)
                    result.append(.heading(id: nextID, level: level, text: body))
                    nextID += 1
                    i += 1
                    continue
                }
            }
            if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") {
                result.append(.bullet(id: nextID, text: String(trimmed.dropFirst(2))))
                nextID += 1
                i += 1
                continue
            }
            if trimmed.isEmpty {
                i += 1
                continue
            }
            var paraLines: [String] = [line]
            i += 1
            while i < lines.count {
                let next = lines[i].trimmingCharacters(in: .whitespaces)
                if next.isEmpty || next.hasPrefix("#") || next.hasPrefix("```") || next.hasPrefix("- ") || next.hasPrefix("* ") || next == "---" {
                    break
                }
                paraLines.append(lines[i])
                i += 1
            }
            result.append(.paragraph(id: nextID, text: paraLines.joined(separator: "\n")))
            nextID += 1
        }
        return result
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(blocks) { block in
                switch block {
                case .heading(_, let level, let text):
                    Text(inlineMarkdown(text))
                        .font(.system(size: headingSize(level), weight: .bold))
                        .foregroundStyle(theme.primaryText)
                        .padding(.top, level <= 2 ? 6 : 2)
                case .code(_, let language, let content):
                    VStack(alignment: .leading, spacing: 4) {
                        if !language.isEmpty {
                            Text(language)
                                .font(.system(size: 10, weight: .semibold, design: .monospaced))
                                .foregroundStyle(theme.tertiaryText)
                        }
                        ScrollView(.horizontal, showsIndicators: false) {
                            Text(content)
                                .font(.system(size: 12, design: .monospaced))
                                .foregroundStyle(theme.primaryText)
                        }
                    }
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(theme.paneBackground.opacity(0.75), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(theme.divider, lineWidth: 0.6)
                    )
                case .bullet(_, let text):
                    HStack(alignment: .top, spacing: 8) {
                        Text("•")
                            .font(.system(size: 13, weight: .bold))
                            .foregroundStyle(theme.accent)
                        Text(inlineMarkdown(text))
                            .font(.system(size: 13))
                            .foregroundStyle(theme.primaryText)
                    }
                case .divider:
                    Divider().overlay(theme.divider)
                case .paragraph(_, let text):
                    Text(inlineMarkdown(text))
                        .font(.system(size: 13))
                        .foregroundStyle(theme.primaryText)
                        .lineSpacing(4)
                }
            }
        }
    }

    private func headingSize(_ level: Int) -> CGFloat {
        switch level {
        case 1: return 22
        case 2: return 18
        case 3: return 15.5
        default: return 14
        }
    }

    private func inlineMarkdown(_ raw: String) -> AttributedString {
        (try? AttributedString(markdown: raw, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
            ?? AttributedString(raw)
    }
}

// MARK: - Lightweight SVG Renderer via WKWebView

#if canImport(WebKit)
private enum RemoteSVGPreviewSupport {
    static func makeSandboxedWebView() -> WKWebView {
        let config = WKWebViewConfiguration()
        config.defaultWebpagePreferences.allowsContentJavaScript = false
        return WKWebView(frame: .zero, configuration: config)
    }

    static func wrappedHTML(for svgMarkup: String) -> String {
        """
        <!doctype html><html><head>
        <meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline';">
        <meta name="viewport" content="width=device-width,initial-scale=1">
        <style>html,body{margin:0;padding:16px;height:100%;display:flex;align-items:center;justify-content:center;background:transparent;}svg{max-width:100%;max-height:100%;}</style>
        </head><body>\(svgMarkup)</body></html>
        """
    }

    final class Coordinator {
        var lastMarkup: String?
    }
}

#if os(macOS)
private struct RemoteSVGPreviewWebView: NSViewRepresentable {
    let svgMarkup: String

    func makeCoordinator() -> RemoteSVGPreviewSupport.Coordinator { .init() }

    func makeNSView(context: Context) -> WKWebView {
        let web = RemoteSVGPreviewSupport.makeSandboxedWebView()
        web.setValue(false, forKey: "drawsBackground")
        return web
    }

    func updateNSView(_ webView: WKWebView, context: Context) {
        guard context.coordinator.lastMarkup != svgMarkup else { return }
        context.coordinator.lastMarkup = svgMarkup
        webView.loadHTMLString(RemoteSVGPreviewSupport.wrappedHTML(for: svgMarkup), baseURL: nil)
    }
}
#elseif os(iOS)
private struct RemoteSVGPreviewWebView: UIViewRepresentable {
    let svgMarkup: String

    func makeCoordinator() -> RemoteSVGPreviewSupport.Coordinator { .init() }

    func makeUIView(context: Context) -> WKWebView {
        let web = RemoteSVGPreviewSupport.makeSandboxedWebView()
        web.isOpaque = false
        web.backgroundColor = .clear
        return web
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        guard context.coordinator.lastMarkup != svgMarkup else { return }
        context.coordinator.lastMarkup = svgMarkup
        webView.loadHTMLString(RemoteSVGPreviewSupport.wrappedHTML(for: svgMarkup), baseURL: nil)
    }
}
#endif
#endif

// MARK: - iOS File Exporter Document

#if os(iOS)
private struct RemoteFileExportDocument: FileDocument {
    static var readableContentTypes: [UTType] { [.data] }
    var data: Data

    init(data: Data) {
        self.data = data
    }

    init(configuration: ReadConfiguration) throws {
        self.data = configuration.file.regularFileContents ?? Data()
    }

    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: data)
    }
}
#endif
