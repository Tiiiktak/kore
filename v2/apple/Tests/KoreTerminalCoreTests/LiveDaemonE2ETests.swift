import XCTest
import KoreProtocol
@testable import KoreTerminalCore
#if canImport(Metal) && canImport(ImageIO)
import Metal
import ImageIO
import UniformTypeIdentifiers
#endif

/// End-to-end run against a real v2 daemon. Skipped unless both
/// `KORE_E2E_URL` (for example `http://127.0.0.1:18298`) and
/// `KORE_E2E_TOKEN_FILE` (a file holding the bearer token) are set.
///
/// It creates a fresh block over REST, then drives it with the real
/// `KoreWebSocket` client and the same `KoreTerminalPaneStream` and
/// `KoreTerminalPaneRenderState` the app uses, and deletes the block at the
/// end. Shell markers are computed by the shell (`$((40+2))`) so the echoed
/// command line never matches the output being waited for.
@MainActor
final class LiveDaemonE2ETests: XCTestCase {
    private var resources: KoreResources!
    private var endpoint: KoreEndpoint!
    private var blockID: String?

    override func setUp() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let url = env["KORE_E2E_URL"].flatMap(URL.init(string:)), let tokenFile = env["KORE_E2E_TOKEN_FILE"] else {
            throw XCTSkip("set KORE_E2E_URL and KORE_E2E_TOKEN_FILE to run against a live daemon")
        }
        let token = try String(contentsOfFile: tokenFile, encoding: .utf8)
        endpoint = try KoreEndpoint(baseURL: url, token: token)
        resources = KoreResources(http: KoreHTTPClient(endpoint: endpoint, session: URLSession(configuration: .ephemeral)))
    }

    override func tearDown() async throws {
        if let blockID {
            try? await resources.deleteBlock(id: blockID)
            log("deleted \(blockID)")
        }
    }

    func testLivePipeline() async throws {
        // (a) Fresh block, connect, bind identity, subscribe, first snapshot.
        var create = KoreCreateBlock(name: "kore-e2e-swift-\(UUID().uuidString.prefix(6).lowercased())")
        create.size = KoreCreateSize(cols: 80, rows: 24)
        let block = try await resources.createBlock(create)
        blockID = block.id
        log("(a) created \(block.id) \(block.size.cols)x\(block.size.rows)")

        let session = LiveSession(endpoint: endpoint, blockID: block.id)
        defer { session.disconnect() }
        try await session.connect(cols: 80, rows: 24)
        try await session.wait("first snapshot", timeout: 15) { session.snapshots > 0 }
        try await session.wait("shell prompt", timeout: 15) { session.screenText().contains("#") || session.screenText().contains("$") }
        let firstGrid = try XCTUnwrap(session.lastGrid)
        XCTAssertEqual(firstGrid.cols, 80)
        XCTAssertEqual(firstGrid.rows, 24)
        log("(a) ok: hello bound as \(session.boundClientID ?? "?"), boot \(session.bootID ?? "?"), snapshot seq \(session.stream.sync.snapshotSeq ?? 0), grid \(firstGrid.cols)x\(firstGrid.rows) gen \(firstGrid.generation)")

        // (b) TERM_INPUT, then wait for the output in a published grid.
        let printSeq = try await session.send("printf 'kore-e2e-%s\\n' 42\r")
        try await session.wait("kore-e2e-42 in the grid", timeout: 15) { session.gridLines().contains("kore-e2e-42") }
        try await session.wait("ack for input \(printSeq)", timeout: 5) { session.ack(printSeq) != nil }
        XCTAssertEqual(session.ack(printSeq)?.deduped, false)
        log("(b) ok: client_seq \(printSeq) acked, published grid gen \(session.lastGrid?.generation ?? 0) shows kore-e2e-42")

        // (c) Burst: 5000 lines must all arrive, in order, without a gap.
        let framesBefore = session.dataFrames
        let gridsBefore = session.gridsPublished
        _ = try await session.send("seq 1 5000; echo kore-burst-$((40+2))\r")
        try await session.wait("burst end marker", timeout: 30) { session.gridLines().contains("kore-burst-42") }
        let burstLines = session.allLines()
        let numbers = burstLines.compactMap { Int($0) }
        XCTAssertEqual(numbers, Array(1...5000), "engine screen + scrollback hold 1...5000 contiguously")
        let grid = try XCTUnwrap(session.lastGrid)
        let rows = session.gridLines()
        let markerRow = try XCTUnwrap(rows.firstIndex(of: "kore-burst-42"))
        XCTAssertGreaterThan(markerRow, 0)
        XCTAssertEqual(rows[markerRow - 1], "5000", "the published grid ends at 5000")
        XCTAssertEqual(session.gaps, 0)
        let burstFrames = session.dataFrames - framesBefore
        let burstGrids = session.gridsPublished - gridsBefore
        XCTAssertLessThan(burstGrids, burstFrames, "frames are coalesced into fewer grids")
        // Scrolling the render state through its whole document gives the same lines.
        let document = session.scrollDocument()
        XCTAssertEqual(document.compactMap { Int($0) }, Array(1...5000), "render-state scrollback pages")
        log("(c) ok: 5000 lines in \(burstFrames) TERM_DATA frames -> \(burstGrids) grids published (last gen \(grid.generation)); engine scrollback \(session.render.engine.scrollbackRowCount) rows; scrolled document holds 1...5000; gaps \(session.gaps)")

        // (d) Drop the socket mid-stream, reconnect with since_seq and take
        // the missed bytes from the resume delta exactly once.
        _ = try await session.send("i=0; while [ $i -lt 3000 ]; do i=$((i+1)); echo r-$i; [ $((i%150)) -eq 0 ] && sleep 0.1; done; echo kore-resume-$((40+2))\r")
        try await session.wait("resume loop running", timeout: 15) { session.allLines().contains("r-300") }
        let droppedAt = session.stream.sync.lastAppliedSeq
        session.disconnect()
        let seenBeforeDrop = session.allLines().filter { $0.hasPrefix("r-") }.count
        try await Task.sleep(nanoseconds: 800_000_000)
        let since = session.stream.resumeSinceSeq
        XCTAssertEqual(since, droppedAt)
        try await session.connect(cols: 80, rows: 24, sinceSeq: since)
        try await session.wait("resume ack", timeout: 10) { session.resumeAcks.count > 0 }
        let resume = try XCTUnwrap(session.resumeAcks.last)
        try await session.wait("resume marker", timeout: 30) { session.gridLines().contains("kore-resume-42") }
        let rLines = session.allLines().filter { $0.hasPrefix("r-") }
        XCTAssertEqual(rLines, (1...3000).map { "r-\($0)" }, "contiguous, no duplicates, nothing missing")
        XCTAssertGreaterThan(resume.deltaBytes ?? 0, 0, "the reconnect missed output, so the ack carries a delta")
        XCTAssertGreaterThan(resume.seq, since)
        XCTAssertEqual(resume.lastAppliedAtAck, since, "the watermark waits for the delta")
        XCTAssertEqual(resume.pendingAtAck, resume.seq)
        let delta = try XCTUnwrap(session.framesSinceConnect.first { $0.type == .termData })
        XCTAssertEqual(delta.seq, resume.seq, "the delta TERM_DATA carries the ack's seq")
        XCTAssertEqual(delta.bytes, resume.deltaBytes)
        XCTAssertEqual(delta.lastAppliedAfter, resume.seq, "the watermark reaches the ack's seq once the delta is applied")
        XCTAssertFalse(session.framesSinceConnect.contains { $0.type == .termViewport }, "resumed by delta, not a snapshot")
        XCTAssertEqual(session.bootID, session.firstBootID)
        log("(d) ok: dropped at seq \(droppedAt) after \(seenBeforeDrop) r-lines; resume ack seq \(resume.seq) delta_bytes \(resume.deltaBytes ?? -1), watermark held at \(resume.lastAppliedAtAck) until TERM_DATA seq \(delta.seq) (\(delta.bytes) bytes) applied; 3000 r-lines contiguous, duplicate frames dropped \(session.stream.duplicateFrames)")

        // (e) Input whose ack is treated as lost is replayed with the same
        // client_seq after a reconnect; the daemon must run it once.
        let dedupSeq = try await session.send("printf 'kore-dedup-%s\\n' $((7*6))\r", trackAck: false)
        try await session.wait("dedup output", timeout: 15) { session.gridLines().contains("kore-dedup-42") }
        try await session.wait("first ack", timeout: 5) { session.ack(dedupSeq) != nil }
        XCTAssertEqual(session.ack(dedupSeq)?.deduped, false)
        XCTAssertEqual(session.input.pending.map(\.clientSeq), [dedupSeq], "ack ignored, so the input stays pending")
        session.disconnect()
        try await session.connect(cols: 80, rows: 24, sinceSeq: session.stream.resumeSinceSeq)
        try await session.replayPending()
        try await session.wait("replay ack", timeout: 10) { session.ack(dedupSeq)?.deduped == true }
        XCTAssertTrue(session.input.pending.isEmpty)
        _ = try await session.send("printf 'kore-after-%s\\n' $((7*6))\r")
        try await session.wait("after marker", timeout: 15) { session.gridLines().contains("kore-after-42") }
        let runs = session.allLines().filter { $0 == "kore-dedup-42" }.count
        XCTAssertEqual(runs, 1, "the replayed input must not run again")
        log("(e) ok: client_seq \(dedupSeq) replayed after reconnect -> ack deduped=true, kore-dedup-42 printed \(runs) time(s)")

        // (f) Resize through the lease, as the app does on layout changes.
        try await session.resize(cols: 100, rows: 30)
        try await session.wait("grid 100x30", timeout: 10) { session.lastGrid?.cols == 100 && session.lastGrid?.rows == 30 }
        _ = try await session.send("echo size=$(stty size) kore-size-$((40+2))\r")
        try await session.wait("stty size", timeout: 15) { session.gridLines().contains("size=30 100 kore-size-42") }
        let restSize = try await resources.blocks().first { $0.id == block.id }?.size
        XCTAssertEqual(restSize?.cols, 100)
        XCTAssertEqual(restSize?.rows, 30)
        log("(f) ok: grid \(session.lastGrid!.cols)x\(session.lastGrid!.rows), stty says 30 100, REST says \(restSize.map { "\($0.cols)x\($0.rows)" } ?? "?")")

        // (g) Render the final grid offscreen and keep it as a PNG.
        _ = try await session.send("printf '\\033[1;31mred \\033[32mgreen \\033[34mblue\\033[0m kore-color-%s\\n' $((40+2))\r")
        try await session.wait("colour line", timeout: 15) { session.gridLines().contains("red green blue kore-color-42") }
        let finalGrid = try XCTUnwrap(session.lastGrid)
        try renderPNG(finalGrid)
    }

    private func renderPNG(_ grid: KoreTerminalGrid) throws {
        #if canImport(Metal) && canImport(ImageIO)
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        renderer.update(grid: grid)
        let width = Int(renderer.metrics.cellWidth) * grid.cols
        let height = Int(renderer.metrics.cellHeight) * grid.rows
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: KoreMetalRenderer.colorPixelFormat,
                                                                  width: width, height: height, mipmapped: false)
        descriptor.usage = [.renderTarget, .shaderRead]
        descriptor.storageMode = .private
        let texture = try XCTUnwrap(device.makeTexture(descriptor: descriptor))
        let readback = try XCTUnwrap(device.makeBuffer(length: width * height * 4, options: .storageModeShared))
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = texture
        let commands = try XCTUnwrap(renderer.commandQueue.makeCommandBuffer())
        XCTAssertTrue(renderer.encode(into: commands, pass: pass, viewportSize: SIMD2(Float(width), Float(height))))
        let blit = try XCTUnwrap(commands.makeBlitCommandEncoder())
        blit.copy(from: texture, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(),
                  sourceSize: MTLSize(width: width, height: height, depth: 1), to: readback,
                  destinationOffset: 0, destinationBytesPerRow: width * 4, destinationBytesPerImage: width * height * 4)
        blit.endEncoding()
        commands.commit()
        commands.waitUntilCompleted()
        XCTAssertNil(commands.error)
        let pixels = Array(UnsafeRawBufferPointer(start: readback.contents(), count: readback.length))

        // The "red" word must come out red: look inside its first cell.
        let rows = (0..<grid.rows).map { row in grid.row(row).filter { $0.width > 0 }.map(\.text).joined() }
        let colourRow = try XCTUnwrap(rows.lastIndex { $0.hasPrefix("red green blue kore-color-42") })
        let cellW = Int(renderer.metrics.cellWidth), cellH = Int(renderer.metrics.cellHeight)
        var redPixels = 0
        for y in (colourRow * cellH)..<((colourRow + 1) * cellH) {
            for x in 0..<(cellW * 3) {
                let i = (y * width + x) * 4
                if pixels[i + 2] > 150 && pixels[i + 1] < 110 && pixels[i] < 110 { redPixels += 1 }
            }
        }
        XCTAssertGreaterThan(redPixels, 10, "SGR 31 text is drawn red")
        let background = KoreColorResolver.rgba(grid.defaultBackground)
        var inked = 0
        for i in stride(from: 0, to: pixels.count, by: 4)
        where pixels[i] != background.z || pixels[i + 1] != background.y || pixels[i + 2] != background.x {
            inked += 1
        }
        XCTAssertGreaterThan(inked, 1000, "the frame has text on it")

        let path = "/tmp/kore-e2e-final.png"
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        let info = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        let provider = try XCTUnwrap(CGDataProvider(data: Data(pixels) as CFData))
        let image = try XCTUnwrap(CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32,
                                          bytesPerRow: width * 4, space: space, bitmapInfo: info, provider: provider,
                                          decode: nil, shouldInterpolate: false, intent: .defaultIntent))
        let destination = try XCTUnwrap(CGImageDestinationCreateWithURL(URL(fileURLWithPath: path) as CFURL,
                                                                         UTType.png.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(destination, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(destination))
        log("(g) ok: rendered \(grid.cols)x\(grid.rows) grid gen \(grid.generation) to \(path) (\(width)x\(height) px, \(inked) inked px, \(redPixels) red px in 'red')")
        #else
        throw XCTSkip("Metal unavailable")
        #endif
    }
}

private func log(_ message: String) {
    print("[kore-e2e] \(message)")
}

/// One client of the daemon: a `KoreWebSocket` per connection and one
/// `KoreTerminalPaneStream` that outlives reconnects, as in the app.
@MainActor
private final class LiveSession {
    struct Ack { let seq: UInt64; let ok: Bool; let deduped: Bool }
    struct FrameRecord { let type: FrameType; let seq: UInt64; let bytes: Int; let lastAppliedAfter: UInt64 }
    struct ResumeRecord { let seq: UInt64; let deltaBytes: Int?; let lastAppliedAtAck: UInt64; let pendingAtAck: UInt64? }

    let endpoint: KoreEndpoint
    let blockID: String
    let clientID = "e2e_" + UUID().uuidString.replacingOccurrences(of: "-", with: "").prefix(16).lowercased()
    let subID: UInt16 = 7
    let render = KoreTerminalPaneRenderState(cols: 80, rows: 24)
    let stream: KoreTerminalPaneStream
    var input = KoreInputTrackingState()
    private let urlSession = URLSession(configuration: .ephemeral)
    private var socket: KoreWebSocket?
    private var reader: Task<Void, Never>?
    private var acks: [UInt64: Ack] = [:]
    private var ignoredAcks: Set<UInt64> = []

    private(set) var boundClientID: String?
    private(set) var bootID: String?
    private(set) var firstBootID: String?
    private(set) var snapshots = 0
    private(set) var dataFrames = 0
    private(set) var gaps = 0
    private(set) var gridsPublished = 0
    private(set) var lastGrid: KoreTerminalGrid?
    private(set) var resumeAcks: [ResumeRecord] = []
    private(set) var framesSinceConnect: [FrameRecord] = []
    private(set) var errors: [String] = []

    init(endpoint: KoreEndpoint, blockID: String) {
        self.endpoint = endpoint
        self.blockID = blockID
        stream = KoreTerminalPaneStream(render: render)
    }

    func connect(cols: Int, rows: Int, sinceSeq: UInt64 = 0) async throws {
        framesSinceConnect.removeAll()
        boundClientID = nil
        let socket = try KoreWebSocket(endpoint: endpoint, session: urlSession)
        self.socket = socket
        let events = try await socket.start()
        reader = Task { [weak self] in
            do {
                for try await event in events { self?.handle(event) }
            } catch {
                self?.errors.append("socket: \(error)")
            }
        }
        try await socket.bindIdentity(clientID, kind: "macos")
        try await wait("bound hello", timeout: 10) { self.boundClientID == self.clientID }
        try await socket.subscribe(id: blockID, subID: subID, name: blockID, sinceSeq: sinceSeq, wantScrollback: false)
        try await socket.ownBlock(name: blockID, action: "take", cols: UInt16(cols), rows: UInt16(rows))
    }

    func disconnect() {
        reader?.cancel()
        reader = nil
        let socket = self.socket
        self.socket = nil
        Task { await socket?.close() }
    }

    /// Sends one sequenced input. With `trackAck: false` its ack is recorded
    /// but not applied to `input`, as if it were lost.
    @discardableResult
    func send(_ text: String, trackAck: Bool = true) async throws -> UInt64 {
        let item = try XCTUnwrap(input.enqueue(Data(text.utf8), sequenced: true))
        if !trackAck { ignoredAcks.insert(item.clientSeq) }
        try await XCTUnwrap(socket).sendInput(subID: subID, clientSeq: item.clientSeq, bytes: item.bytes)
        return item.clientSeq
    }

    /// What the app does after reconnecting: resend every unacknowledged input.
    func replayPending() async throws {
        ignoredAcks.removeAll()
        for item in input.pending {
            try await XCTUnwrap(socket).sendInput(subID: subID, clientSeq: item.clientSeq, bytes: item.bytes)
        }
    }

    func resize(cols: Int, rows: Int) async throws {
        try await XCTUnwrap(socket).ownBlock(name: blockID, action: "take", cols: UInt16(cols), rows: UInt16(rows))
    }

    func ack(_ seq: UInt64) -> Ack? { acks[seq] }

    /// Polls once per display frame, publishing like the app's frame clock.
    func wait(_ what: String, timeout: TimeInterval, _ condition: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(timeout)
        while true {
            publish()
            if condition() { return }
            guard Date() < deadline else {
                XCTFail("timed out waiting for \(what); errors: \(errors); screen:\n\(screenText())")
                throw CancellationError()
            }
            try await Task.sleep(nanoseconds: 16_000_000)
        }
    }

    func publish() {
        guard stream.needsPublish, let grid = render.publish() else { return }
        if let previous = lastGrid {
            XCTAssertEqual(grid.generation, previous.generation + 1, "one generation per published grid")
            if grid.sourceID == previous.sourceID, grid.cols == previous.cols, grid.rows == previous.rows {
                XCTAssertEqual(grid.dirtyRows, KoreGridDiff.changedRows(from: previous, to: grid), "dirtyRows match a full diff")
            }
        }
        XCTAssertNotEqual(grid.sourceID, 0)
        lastGrid = grid
        gridsPublished += 1
    }

    func gridLines() -> [String] {
        guard let grid = lastGrid else { return [] }
        return (0..<grid.rows).map { row in
            var text = grid.row(row).filter { $0.width > 0 }.map(\.text).joined()
            while text.hasSuffix(" ") { text.removeLast() }
            return text
        }
    }

    func screenText() -> String { render.engine.viewportText() }

    /// Engine scrollback plus screen, soft-wrapped lines joined.
    func allLines() -> [String] {
        let engine = render.engine
        let last = engine.scrollbackRowCount + engine.rows - 1
        let text = engine.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: last, col: engine.cols - 1),
                               in: .screen, rectangle: false, unwrap: true) ?? ""
        return text.components(separatedBy: "\n")
    }

    /// Pages the render state from the top of its document to the bottom and
    /// returns every document row once.
    func scrollDocument() -> [String] {
        var rows: [Int: String] = [:]
        let maxOffset = render.maxScrollOffset
        var offset = maxOffset
        while true {
            render.scroll(by: offset - render.scrollOffset)
            publish()
            let top = maxOffset - offset
            for (index, line) in gridLines().enumerated() { rows[top + index] = line }
            if offset == 0 { break }
            offset = max(0, offset - render.rows)
        }
        return rows.keys.sorted().compactMap { rows[$0] }
    }

    private func handle(_ event: KoreWebSocketEvent) {
        switch event {
        case let .hello(hello):
            let bound = hello.dedupClientID ?? hello.clientID
            if bound == clientID {
                if let previous = bootID, let current = hello.bootID, previous != current { stream.restart() }
                boundClientID = bound
                bootID = hello.bootID
                if firstBootID == nil { firstBootID = hello.bootID }
            }
        case let .text(text):
            guard let object = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any],
                  let type = object["t"] as? String else { return }
            if type == "term_input_ack", let seq = (object["client_seq"] as? NSNumber)?.uint64Value {
                let ack = Ack(seq: seq, ok: object["ok"] as? Bool ?? false, deduped: object["deduped"] as? Bool ?? false)
                acks[seq] = ack
                if ack.ok, !ignoredAcks.contains(seq) { _ = input.acknowledge(seq) }
            } else if type == "err" {
                errors.append(object["error"] as? String ?? text)
            }
        case let .binary(data):
            guard let frame = try? BinaryFrame.decode(data), frame.subID == subID else { return }
            let update = stream.receive(frame)
            switch update {
            case .snapshot: snapshots += 1
            case .data: dataFrames += 1
            case .gap: gaps += 1
            case let .resumed(ack):
                resumeAcks.append(ResumeRecord(seq: frame.seq, deltaBytes: ack?.deltaBytes,
                                               lastAppliedAtAck: stream.sync.lastAppliedSeq,
                                               pendingAtAck: stream.sync.pendingResumeSeq))
            default: break
            }
            if [.termData, .termViewport, .termResumeAck].contains(frame.type) {
                framesSinceConnect.append(FrameRecord(type: frame.type, seq: frame.seq, bytes: frame.payload.count,
                                                      lastAppliedAfter: stream.sync.lastAppliedSeq))
            }
        }
    }
}
