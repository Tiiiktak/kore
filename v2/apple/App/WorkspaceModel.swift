import Foundation
import Combine
import SwiftUI
import KoreProtocol
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

struct KoreUIPrompt: Identifiable, Equatable {
    let id: String
    var title: String
    var message: String
    var kind: String
}

@MainActor
final class WorkspaceModel: ObservableObject {
    @Published var address = ""
    @Published var token = ""
    @Published var host: KoreHost?
    @Published var blocks: [KoreBlock] = []
    @Published var tree: KoreLayoutTree?
    @Published var selectedSession: String?
    @Published var selectedBlock: String?
    @Published var error: String?
    @Published var busy = false
    @Published var connected = false
    @Published var localZoom = false
    @Published private(set) var terminalState: TerminalStreamModel.State = .idle
    @Published private(set) var terminalLayoutTree: KoreLayoutTree?
    @Published private(set) var terminalPanes: [String: KoreTerminalPaneState] = [:]
    @Published private(set) var terminalRTTms: Int?
    @Published private(set) var terminalShouldRetry = false
    @Published private(set) var serverZoomedBlock: String?
    @Published private(set) var undoCloseEntries: [KoreUndoCloseEntry] = []
    @Published var pendingPrompt: KoreUIPrompt?
    @Published private(set) var lastOpenURL: URL?
    @Published private(set) var terminalNotifications: [KoreTerminalNotification] = []
    private var resources: KoreResources?
    private var terminalStream: TerminalStreamModel?
    private let clientIdentity = KoreClientIdentity.loadOrCreate(kind: "macos")
    private var terminalObservers: [AnyCancellable] = []
    private var generation = 0

    var sessions: [String] { Array(Set(blocks.map(\.sessionID))).sorted() }
    var sessionBlocks: [KoreBlock] { blocks.filter { $0.sessionID == selectedSession } }
    func block(_ id: String) -> KoreBlock? { blocks.first { $0.id == id } }

    /// The live terminal layout is authoritative once the WebSocket has
    /// delivered a tree for the current connection. REST remains the initial
    /// fallback while the terminal stream is connecting.
    var effectiveLayoutTree: KoreLayoutTree? {
        terminalLayoutTree ?? tree
    }

    var effectiveZoomedBlock: String? {
        terminalLayoutTree?.zoomedBlock ?? serverZoomedBlock ?? tree?.zoomedBlock
    }

    func connect() async {
        guard !busy else { return }
        guard let url = URL(string: address.trimmingCharacters(in: .whitespacesAndNewlines)),
              let endpoint = try? KoreEndpoint(baseURL: url, token: token) else {
            error = "请输入有效的 HTTP 或 HTTPS 地址。"; return
        }
        generation += 1
        resources = nil; host = nil; blocks = []; tree = nil
        selectedSession = nil; selectedBlock = nil; connected = false; localZoom = false
        let current = generation
        // Never send the token to a server reached via an HTTP redirect.
        let config = URLSessionConfiguration.ephemeral
        let session = URLSession(configuration: config, delegate: RedirectGuard(), delegateQueue: nil)
        let client = KoreResources(http: KoreHTTPClient(endpoint: endpoint, session: session))
        busy = true; error = nil
        do {
            async let newHost = client.host()
            async let newBlocks = client.blocks()
            async let newTree = client.layoutTree()
            let result = try await (newHost, newBlocks, newTree)
            guard generation == current else { return }
            host = result.0; blocks = result.1; tree = result.2
            resources = client; connected = true
            serverZoomedBlock = result.2.zoomedBlock
            reconcileSelection(synchronizeStream: false)
            startTerminalStream(endpoint: endpoint)
            await refreshUndoClose()
        } catch {
            guard generation == current else { return }
            self.error = Self.message(error)
        }
        if generation == current { busy = false }
    }

    /// Connects at launch when the `KoreAutoConnectURL` default is set, e.g.
    /// `-KoreAutoConnectURL http://127.0.0.1:18298 -KoreAutoConnectTokenFile
    /// /path/to/token`. The token is read from the file named by
    /// `KoreAutoConnectTokenFile` so it never appears in arguments or
    /// defaults; it is kept only for this run, like a typed token.
    func autoConnectFromDefaults(_ defaults: UserDefaults = .standard) async {
        guard !connected, !busy,
              let url = defaults.string(forKey: "KoreAutoConnectURL")?.trimmingCharacters(in: .whitespacesAndNewlines),
              !url.isEmpty else { return }
        var token = ""
        if let path = defaults.string(forKey: "KoreAutoConnectTokenFile"), !path.isEmpty {
            let expanded = (path as NSString).expandingTildeInPath
            guard let contents = try? String(contentsOfFile: expanded, encoding: .utf8) else {
                error = "无法读取 Token 文件。"
                return
            }
            token = contents.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        address = url
        self.token = token
        await connect()
    }

    func refresh() async {
        guard let resources, !busy else { return }
        let current = generation
        busy = true; error = nil
        do {
            async let newHost = resources.host()
            async let newBlocks = resources.blocks()
            async let newTree = resources.layoutTree()
            let result = try await (newHost, newBlocks, newTree)
            guard generation == current else { return }
            host = result.0; blocks = result.1; tree = result.2
            serverZoomedBlock = result.2.zoomedBlock
            reconcileSelection(synchronizeStream: false)
            synchronizeTerminalStream()
            await refreshUndoClose()
        } catch {
            guard generation == current else { return }
            self.error = Self.message(error)
        }
        if generation == current { busy = false }
    }

    func split(block id: String, direction: String) async {
        guard let resources, !busy else { return }
        let current = generation
        busy = true; error = nil
        do {
            let result = try await resources.split(KoreSplitRequest(dir: direction, blockID: id))
            guard current == generation else { return }
            tree = result.tree
            if let created = result.createdBlock { blocks.removeAll { $0.id == created.id }; blocks.append(created); selectedSession = created.sessionID; selectedBlock = created.id }
            busy = false
            synchronizeTerminalStream()
            await refresh()
            // The daemon may have moved focus as part of the split; mirror it
            // over the terminal stream when the socket is already open.
            if let created = result.createdBlock {
                terminalStream?.select(block: created.id)
            }
        } catch {
            guard current == generation else { return }
            self.error = Self.message(error); busy = false
        }
    }

    func disconnect() {
        generation += 1; resources = nil; host = nil; blocks = []; tree = nil
        terminalStream?.stop()
        terminalStream = nil
        terminalLayoutTree = nil
        terminalObservers.removeAll()
        terminalState = .idle
        terminalLayoutTree = nil
        terminalPanes = [:]
        terminalRTTms = nil
        terminalShouldRetry = false
        serverZoomedBlock = nil
        undoCloseEntries = []
        pendingPrompt = nil
        lastOpenURL = nil
        terminalNotifications = []
        selectedSession = nil; selectedBlock = nil; connected = false; busy = false
        token = ""; error = nil; localZoom = false
    }
    func select(session: String) {
        selectedSession = session; selectedBlock = sessionBlocks.first?.id; localZoom = false
        synchronizeTerminalStream()
    }
    func select(block: String) {
        selectedBlock = block
        synchronizeTerminalStream()
    }

    func sendTerminalInput(blockID: String, bytes: Data, sequenced: Bool = true) {
        terminalStream?.sendInput(blockID: blockID, bytes: bytes, sequenced: sequenced)
    }

    func reportTerminalSize(blockID: String, cols: Int, rows: Int) {
        terminalStream?.reportViewportSize(blockID: blockID, cols: cols, rows: rows)
    }

    func loadScrollback(blockID: String, count: Int = 200) {
        terminalStream?.loadScrollback(blockID: blockID, count: count)
    }

    func scrollTerminal(blockID: String, lines: Int) {
        terminalStream?.scroll(blockID: blockID, lines: lines)
    }

    func scrollTerminalToBottom(blockID: String) {
        terminalStream?.scrollToBottom(blockID: blockID)
    }

    func beginTerminalSelection(blockID: String, at point: KoreGridPoint, rectangular: Bool) {
        terminalStream?.beginSelection(blockID: blockID, at: point, rectangular: rectangular)
    }

    func extendTerminalSelection(blockID: String, to point: KoreGridPoint) {
        terminalStream?.extendSelection(blockID: blockID, to: point)
    }

    func clearTerminalSelection(blockID: String) {
        terminalStream?.clearSelection(blockID: blockID)
    }

    func terminalSelectedText(blockID: String) -> String? {
        terminalStream?.selectedText(blockID: blockID)
    }

    func reconnectTerminal() {
        terminalStream?.restart()
    }

    func zoom(block id: String?) async {
        guard let resources else { return }
        do {
            let result = try await resources.zoom(blockID: id)
            serverZoomedBlock = result.zoomedBlock
            if result.tree.revision >= (terminalLayoutTree?.revision ?? 0) {
                // The stream will normally deliver the same tree; keeping the
                // REST result as a fallback avoids a one-frame flicker.
                terminalLayoutTree = result.tree
            }
        } catch {
            self.error = Self.message(error)
        }
    }

    func closeBlock(_ id: String) async {
        guard let resources else { return }
        do {
            _ = try await resources.undoClose(action: "close", name: id, undoableForSecs: 60)
            await refresh()
        } catch {
            self.error = Self.message(error)
        }
    }

    func restoreUndoClose(_ entry: KoreUndoCloseEntry) async {
        guard let resources else { return }
        do {
            let result = try await resources.undoClose(action: "restore", undoID: entry.undoID)
            if let block = result.block ?? result.session {
                if !blocks.contains(where: { $0.id == block.id }) { blocks.append(block) }
                selectedSession = block.sessionID
                selectedBlock = block.id
            }
            await refresh()
        } catch {
            self.error = Self.message(error)
        }
    }

    func refreshUndoClose() async {
        guard let resources else { return }
        do {
            let data = try await resources.http.send(path: "/api/v2/undo-close")
            undoCloseEntries = try JSONDecoder().decode(UndoCloseListResponse.self, from: data).entries
        } catch {
            // Undo-close is an enhancement; a failure must not poison the main
            // workspace error banner.
        }
    }

    func sendText(to blockID: String, text: String) async {
        guard let resources else { return }
        do {
            try await resources.sendInput(name: blockID, text: text)
        } catch {
            self.error = Self.message(error)
        }
    }

    func capture(blockID: String, lines: Int = 200) async -> KoreBlockCapture? {
        guard let resources else { return nil }
        do {
            return try await resources.captureBlock(name: blockID, lines: lines)
        } catch {
            self.error = Self.message(error)
            return nil
        }
    }

    func openURL(_ url: URL) {
        lastOpenURL = url
        #if canImport(UIKit)
        UIApplication.shared.open(url)
        #elseif canImport(AppKit)
        NSWorkspace.shared.open(url)
        #endif
    }

    func dismissNotification(_ notification: KoreTerminalNotification) {
        terminalNotifications.removeAll { $0.id == notification.id }
    }

    func terminalPane(for blockID: String) -> KoreTerminalPaneState? {
        terminalPanes[blockID]
    }

    private func startTerminalStream(endpoint: KoreEndpoint) {
        terminalStream?.stop()
        terminalObservers.removeAll()
        let stream = TerminalStreamModel(endpoint: endpoint, identity: clientIdentity)
        terminalStream = stream
        terminalObservers = [
            stream.$state.sink { [weak self, weak stream] state in
                guard self?.terminalStream === stream else { return }
                self?.terminalState = state
                if case .failed = state {
                    self?.terminalShouldRetry = true
                } else if case .open = state {
                    self?.terminalShouldRetry = false
                }
            },
            stream.$layoutTree.sink { [weak self, weak stream] tree in
                guard self?.terminalStream === stream else { return }
                self?.terminalLayoutTree = tree
                if let zoomed = tree?.zoomedBlock, !zoomed.isEmpty {
                    self?.serverZoomedBlock = zoomed
                }
                self?.synchronizeTerminalStream()
            },
            stream.$panes.sink { [weak self, weak stream] panes in
                guard self?.terminalStream === stream else { return }
                self?.terminalPanes = panes
                let merged = panes.values
                    .flatMap(\.notifications)
                    .sorted { $0.date > $1.date }
                self?.terminalNotifications = Array(merged.prefix(32))
            },
            stream.$lastRTTms.sink { [weak self, weak stream] rtt in
                guard self?.terminalStream === stream else { return }
                self?.terminalRTTms = rtt
            }
        ]
        synchronizeTerminalStream()
        stream.start()
    }

    private func synchronizeTerminalStream() {
        guard connected, let terminalStream else { return }
        let visibleIDs = Set(sessionBlocks.map(\.id))
        var tracked: [String] = []
        if let selectedBlock, visibleIDs.contains(selectedBlock) {
            tracked.append(selectedBlock)
        }
        if let zoomed = effectiveZoomedBlock,
           !zoomed.isEmpty,
           visibleIDs.contains(zoomed),
           !tracked.contains(zoomed) {
            tracked.append(zoomed)
        }
        let fallback = sessionBlocks.map(\.id).first ?? selectedBlock
        if tracked.isEmpty, let fallback {
            tracked.append(fallback)
        }
        terminalStream.setTrackedBlocks(tracked)
        for id in visibleIDs where id != selectedBlock {
            terminalStream.pause(blockID: id)
        }
        if let selectedBlock, visibleIDs.contains(selectedBlock) {
            terminalStream.resume(blockID: selectedBlock)
        }
    }

    private func reconcileSelection(synchronizeStream: Bool = true) {
        if !sessions.contains(selectedSession ?? "") { selectedSession = sessions.first }
        if !sessionBlocks.contains(where: { $0.id == selectedBlock }) { selectedBlock = sessionBlocks.first?.id }
        if synchronizeStream {
            synchronizeTerminalStream()
        }
    }
    private static func message(_ error: Error) -> String {
        if let api = error as? KoreAPIError {
            switch api {
            case .invalidResponse: return "服务器响应无效。"
            case let .server(status, message): return "服务器错误 \(status)  \(message)"
            case let .rejected(message): return "服务器拒绝请求  \(message)"
            }
        }
        return error.localizedDescription
    }

    private struct UndoCloseListResponse: Decodable {
        let entries: [KoreUndoCloseEntry]
        enum CodingKeys: String, CodingKey { case entries, items }
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            entries = try c.decodeIfPresent([KoreUndoCloseEntry].self, forKey: .entries)
                ?? c.decode([KoreUndoCloseEntry].self, forKey: .items)
        }
    }
}

final class RedirectGuard: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
