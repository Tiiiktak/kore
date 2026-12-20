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
/// It creates a fresh block over REST and drives it through
/// `KoreTerminalStreamController` with the real `KoreWebSocket`, the path
/// the app uses, then deletes the block. Shell markers are computed by the
/// shell (`$((40+2))`) so the echoed command line never matches the output
/// being waited for.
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
        let token = try await KoreAutoConnect.readToken(at: tokenFile)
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
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        // (a) Fresh block, connect, bind identity, subscribe, first snapshot.
        var create = KoreCreateBlock(name: "kore-e2e-swift-\(UUID().uuidString.prefix(6).lowercased())")
        create.size = KoreCreateSize(cols: 80, rows: 24)
        let block = try await resources.createBlock(create)
        blockID = block.id
        log("(a) created \(block.id) \(block.size.cols)x\(block.size.rows)")

        let live = LiveSession(endpoint: endpoint, blockID: block.id)
        defer { live.controller.stop() }
        live.controller.setTrackedBlocks([block.id])
        live.controller.reportViewportSize(blockID: block.id, cols: 80, rows: 24)
        live.controller.start()
        try await live.wait("first snapshot", timeout: 15) { live.snapshots > 0 }
        try await live.wait("shell prompt", timeout: 15) { live.gridLines().contains { $0.contains("#") || $0.contains("$") } }
        let firstGrid = try XCTUnwrap(live.lastGrid)
        XCTAssertEqual(firstGrid.cols, 80)
        XCTAssertEqual(firstGrid.rows, 24)
        let welcome = try XCTUnwrap(live.welcomes.first)
        XCTAssertEqual(live.welcomes.count, 1, "one welcome per connection")
        XCTAssertEqual(welcome.protocolName, KoreControl.protocolName)
        XCTAssertFalse(welcome.client.resumed, "a first connection is a new client")
        XCTAssertTrue(welcome.bootID.hasPrefix("boot_"))
        try await live.wait("session.bootstrap answered", timeout: 10) { !live.controller.control.bootstrapOwed }
        log("(a) ok: welcome as \(welcome.client.id), instance \(live.controller.identity.clientID), boot \(welcome.bootID), features \(welcome.features), sessions \(live.controller.sessions.count), control error \(live.controller.lastControlError ?? "none"), snapshot seq \(live.stream.sync.snapshotSeq ?? 0), grid \(firstGrid.cols)x\(firstGrid.rows) gen \(firstGrid.generation)")

        // (b) TERM_INPUT, then wait for the output in a published grid.
        let printSeq = live.send("printf 'kore-e2e-%s\\n' 42\r")
        try await live.wait("kore-e2e-42 in the grid", timeout: 15) { live.gridLines().contains("kore-e2e-42") }
        try await live.wait("ack for input \(printSeq)", timeout: 5) { live.acks[printSeq] != nil }
        XCTAssertEqual(live.acks[printSeq]?.deduped, false)
        log("(b) ok: client_seq \(printSeq) acked, published grid gen \(live.lastGrid?.generation ?? 0) shows kore-e2e-42")

        // (c) Burst: 5000 lines must all arrive, in order, without a gap.
        let framesBefore = live.dataFrames
        live.send("seq 1 5000; echo kore-burst-$((40+2))\r")
        try await live.wait("burst end marker", timeout: 30) { live.gridLines().contains("kore-burst-42") }
        XCTAssertEqual(live.allLines().compactMap { Int($0) }, Array(1...5000), "engine screen + scrollback hold 1...5000 contiguously")
        let rows = live.gridLines()
        let markerRow = try XCTUnwrap(rows.firstIndex(of: "kore-burst-42"))
        XCTAssertGreaterThan(markerRow, 0)
        XCTAssertEqual(rows[markerRow - 1], "5000", "the published grid ends at 5000")
        XCTAssertEqual(live.resyncs, 0)
        let burstFrames = live.dataFrames - framesBefore
        let document = try await live.scrollDocument()
        XCTAssertEqual(document.compactMap { Int($0) }, Array(1...5000), "scrolling the pane pages through the whole document")
        log("(c) ok: 5000 lines in \(burstFrames) TERM_DATA frames; engine scrollback \(live.render.engine.scrollbackRowCount) rows; scrolled document holds 1...5000; resyncs \(live.resyncs)")

        // (d) Drop the socket mid-stream; the controller reconnects, resumes
        // with since_seq and takes the missed bytes from the delta once.
        live.send("i=0; while [ $i -lt 3000 ]; do i=$((i+1)); echo r-$i; [ $((i%150)) -eq 0 ] && sleep 0.1; done; echo kore-resume-$((40+2))\r")
        try await live.wait("resume loop running", timeout: 15) { live.allLines().contains("r-300") }
        let connections = live.controller.connectionsOpened
        live.controller.dropConnectionForTesting()
        try await live.wait("reconnect", timeout: 15) { live.controller.connectionsOpened > connections && live.controller.state == .open }
        let resumedWelcome = try XCTUnwrap(live.welcomes.last)
        XCTAssertTrue(resumedWelcome.client.resumed, "the reconnect token kept the client")
        XCTAssertEqual(resumedWelcome.client.id, welcome.client.id)
        XCTAssertEqual(resumedWelcome.bootID, welcome.bootID)
        log("(d) welcome resumed=\(resumedWelcome.client.resumed) replayed=\(resumedWelcome.client.replayed.map(String.init) ?? "nil") next_seq=\(resumedWelcome.client.nextSeq.map(String.init) ?? "nil")")
        try await live.wait("resume ack", timeout: 10) { !live.resumeAcks.isEmpty }
        let resume = try XCTUnwrap(live.resumeAcks.last)
        try await live.wait("resume marker", timeout: 30) { live.gridLines().contains("kore-resume-42") }
        XCTAssertEqual(live.allLines().filter { $0.hasPrefix("r-") }, (1...3000).map { "r-\($0)" }, "contiguous, no duplicates, nothing missing")
        XCTAssertGreaterThan(resume.deltaBytes ?? 0, 0, "the reconnect missed output, so the ack carries a delta")
        XCTAssertGreaterThan(resume.seq, resume.lastAppliedAtAck)
        XCTAssertEqual(resume.pendingAtAck, resume.seq, "the watermark waits for the delta")
        let delta = try XCTUnwrap(live.framesSinceConnect.first { $0.type == .termData && $0.seq == resume.seq })
        XCTAssertEqual(delta.bytes, resume.deltaBytes)
        XCTAssertEqual(delta.lastAppliedAfter, resume.seq, "the watermark reaches the ack's seq once the delta is applied")
        XCTAssertFalse(live.framesSinceConnect.contains { $0.type == .termViewport }, "resumed by delta, not a snapshot")
        XCTAssertEqual(live.resyncs, 0)
        log("(d) ok: reconnect \(live.controller.connectionsOpened) resumed from seq \(resume.lastAppliedAtAck); ack seq \(resume.seq) delta_bytes \(resume.deltaBytes ?? -1) applied once (\(live.heldFrames) frames held, \(live.stream.duplicateFrames) duplicates, \(live.stream.trimmedBytes) bytes trimmed); 3000 r-lines contiguous")

        // (e) Input whose ack is treated as lost is replayed by the
        // controller with the same client_seq after a reconnect; the daemon
        // must run it once.
        let dedupSeq = live.send("printf 'kore-dedup-%s\\n' $((7*6))\r", ignoreAck: true)
        try await live.wait("dedup output", timeout: 15) { live.gridLines().contains("kore-dedup-42") }
        try await live.wait("first ack", timeout: 5) { live.acks[dedupSeq] != nil }
        XCTAssertEqual(live.acks[dedupSeq]?.deduped, false)
        XCTAssertEqual(live.pane?.input.pending.map(\.clientSeq), [dedupSeq], "ack ignored, so the input stays pending")
        live.acks[dedupSeq] = nil
        live.controller.ignoredInputAcks.removeAll()
        let beforeReplay = live.controller.connectionsOpened
        live.controller.dropConnectionForTesting()
        try await live.wait("replay ack", timeout: 15) {
            live.controller.connectionsOpened > beforeReplay && live.acks[dedupSeq]?.deduped == true
        }
        try await live.wait("pending cleared", timeout: 5) { live.pane?.input.pending.isEmpty == true }
        let afterSeq = live.send("printf 'kore-after-%s\\n' $((7*6))\r")
        XCTAssertEqual(afterSeq, dedupSeq + 1, "client_seq keeps counting across reconnects")
        try await live.wait("after marker", timeout: 15) { live.gridLines().contains("kore-after-42") }
        let runs = live.allLines().filter { $0 == "kore-dedup-42" }.count
        XCTAssertEqual(runs, 1, "the replayed input must not run again")
        log("(e) ok: client_seq \(dedupSeq) replayed by the controller after reconnect -> ack deduped=true, kore-dedup-42 printed \(runs) time(s), next client_seq \(afterSeq)")

        // (f) Resize through TERM_RESIZE, as the app does on layout changes.
        live.controller.reportViewportSize(blockID: block.id, cols: 100, rows: 30)
        try await live.wait("grid 100x30", timeout: 10) { live.lastGrid?.cols == 100 && live.lastGrid?.rows == 30 }
        live.send("echo size=$(stty size) kore-size-$((40+2))\r")
        try await live.wait("stty size", timeout: 15) { live.gridLines().contains("size=30 100 kore-size-42") }
        let restSize = try await resources.blocks().first { $0.id == block.id }?.size
        XCTAssertEqual(restSize?.cols, 100)
        XCTAssertEqual(restSize?.rows, 30)
        log("(f) ok: grid \(live.lastGrid!.cols)x\(live.lastGrid!.rows), stty says 30 100, REST says \(restSize.map { "\($0.cols)x\($0.rows)" } ?? "?")")

        // (g) Render the final grid offscreen and keep it as a PNG.
        live.send("printf '\\033[1;31mred \\033[32mgreen \\033[34mblue\\033[0m kore-color-%s\\n' $((40+2))\r")
        try await live.wait("colour line", timeout: 15) { live.gridLines().contains("red green blue kore-color-42") }
        let finalGrid = try XCTUnwrap(live.lastGrid)
        try renderPNG(finalGrid)

        // (h) Soft-wrapped lines, then a wider PTY: the daemon unwraps them,
        // the pane resubscribes for a snapshot, and paging its history must
        // give every line once, in order, with nothing missing.
        live.send("awk 'BEGIN{for(i=1;i<=300;i++){s=sprintf(\"w-%04d-\",i);while(length(s)<130)s=s \"x\";print s}}'; echo kore-wrap-$((40+2))\r")
        try await live.wait("wrapped lines", timeout: 30) { live.gridLines().contains("kore-wrap-42") }
        XCTAssertTrue(live.gridLines().contains { $0.hasPrefix("w-0300-") && $0.count == 100 }, "each line wraps at 100 columns")
        let snapshotsBefore = live.snapshots
        live.controller.reportViewportSize(blockID: block.id, cols: 140, rows: 30)
        try await live.wait("the reflow snapshot", timeout: 15) {
            live.snapshots > snapshotsBefore && live.render.cols == 140 && live.render.historyAvailable
        }
        let reflowSnapshots = live.snapshots - snapshotsBefore
        try await live.wait("w-0001 paged", timeout: 30) {
            if live.pane?.scrollback.linesByIndex.values.contains(where: { $0.contains("w-0001-") }) == true { return true }
            live.controller.loadScrollback(blockID: block.id, count: 500)
            return false
        }
        let reflowed = try await live.scrollDocument()
        let wrapped = reflowed.filter { $0.hasPrefix("w-") }.map { String($0.prefix(6)) }
        XCTAssertEqual(wrapped, (1...300).map { String(format: "w-%04d", $0) }, "contiguous and unique after the reflow")
        XCTAssertTrue(reflowed.contains { $0.hasPrefix("w-0150-") && $0.count == 130 }, "lines are whole at 140 columns")
        log("(h) ok: 300 lines wrapped at 100 cols, resized to 140 -> \(reflowSnapshots) resubscribe snapshot(s); paged history holds w-0001...w-0300 once each, unwrapped")
        XCTAssertTrue(live.errors.isEmpty, "server errors: \(live.errors)")
        XCTAssertTrue(live.errors.isEmpty, "server errors: \(live.errors)")
    }

    /// Keys and pastes the app encodes, checked by their effect on a real
    /// PTY: Ctrl+C interrupts `sleep 30`, Up recalls bash history, and
    /// pastes arrive framed (or not) per mode 2004 with ESC neutralised.
    func testLiveKeyboardAndPaste() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        var create = KoreCreateBlock(name: "kore-e2e-keys-\(UUID().uuidString.prefix(6).lowercased())")
        create.size = KoreCreateSize(cols: 100, rows: 30)
        let block = try await resources.createBlock(create)
        blockID = block.id
        let live = LiveSession(endpoint: endpoint, blockID: block.id)
        defer { live.controller.stop() }
        live.controller.setTrackedBlocks([block.id])
        live.controller.reportViewportSize(blockID: block.id, cols: 100, rows: 30)
        live.controller.start()
        try await live.wait("first snapshot", timeout: 15) { live.snapshots > 0 }
        try await live.wait("shell prompt", timeout: 15) { live.gridLines().contains { $0.contains("#") || $0.contains("$") } }
        let controller = live.controller
        let id = block.id
        func type(_ text: String) { XCTAssertTrue(controller.sendTextInput(blockID: id, text)) }
        func key(_ key: KorePhysicalKey, _ mods: KoreKeyModifiers = [], _ text: String = "") {
            XCTAssertTrue(controller.sendKey(blockID: id, KoreKeyEvent(key: key, modifiers: mods, text: text)), "\(key) sent")
        }
        func count(_ line: String) -> Int { live.allLines().filter { $0 == line }.count }

        // A plain bash with readline, bracketed paste off for now.
        type("exec bash --norc --noprofile\r")
        type("PS1='kq$ '; bind 'set enable-bracketed-paste off'; echo kore-bash-$((40+2))\r")
        try await live.wait("bash", timeout: 15) { count("kore-bash-42") == 1 }

        // (k1) Ctrl+C through the key encoder interrupts sleep 30.
        type("sleep 30; echo kore-slept-$((40+2))\r")
        try await Task.sleep(nanoseconds: 700_000_000)
        let interruptedAt = Date()
        key(.c, .control, "c")
        type("echo kore-int-$((40+2))\r")
        try await live.wait("prompt after ^C", timeout: 10) { count("kore-int-42") == 1 }
        let interruptDelay = Date().timeIntervalSince(interruptedAt)
        XCTAssertLessThan(interruptDelay, 10)
        XCTAssertEqual(count("kore-slept-42"), 0, "the list was interrupted")
        log("(k1) ok: Ctrl+C (\(controller.encodeKey(blockID: id, KoreKeyEvent(key: .c, modifiers: .control, text: "c")).map { String(format: "%02x", $0) }.joined())) interrupted sleep 30 after \(String(format: "%.2f", interruptDelay))s")

        // (k2) Up recalls the last command; Enter runs it again.
        type("echo kore-hist-$((6*7))\r")
        try await live.wait("first run", timeout: 10) { count("kore-hist-42") == 1 }
        let upBytes = controller.encodeKey(blockID: id, KoreKeyEvent(key: .arrowUp))
        key(.arrowUp)
        try await live.wait("recalled line", timeout: 10) { live.gridLines().last { $0.hasPrefix("kq$ ") } == "kq$ echo kore-hist-$((6*7))" }
        key(.enter)
        try await live.wait("second run", timeout: 10) { count("kore-hist-42") == 2 }
        // Left moves the cursor inside the line being edited.
        type("echo kore-ed-2")
        key(.arrowLeft)
        type("4")
        key(.enter)
        try await live.wait("edited line", timeout: 10) { count("kore-ed-42") == 1 }
        log("(k2) ok: Up (\(String(decoding: upBytes.dropFirst(), as: UTF8.self))) recalled 'echo kore-hist-$((6*7))', ran twice; Left edited a line")

        // (k3) Paste with mode 2004 off: LF becomes CR, so it runs, and
        // the raw bytes have no markers and no ESC.
        XCTAssertEqual(live.render.engine.modeBits & KoreTerminalMode.bracketedPaste, 0)
        XCTAssertTrue(controller.sendPaste(blockID: id, "echo kore-paste-$((40+2))\n"))
        try await live.wait("unbracketed paste ran", timeout: 10) { count("kore-paste-42") == 1 }
        type("stty -echo -icanon min 1; echo kore-ready-$((40+1)); echo HEX:$(dd bs=1 count=7 2>/dev/null | od -An -tx1 | tr -d ' \\n'); stty sane\r")
        try await live.wait("raw reader (off)", timeout: 10) { count("kore-ready-41") == 1 }
        XCTAssertTrue(controller.sendPaste(blockID: id, "kore\u{1B}zz"))
        try await live.wait("raw bytes (off)", timeout: 10) { live.allLines().contains { $0.hasPrefix("HEX:") } }
        let rawOff = live.allLines().last { $0.hasPrefix("HEX:") }
        XCTAssertEqual(rawOff, "HEX:6b6f7265207a7a", "no markers; ESC became a space")

        // (k4) A program turns mode 2004 on: the paste is framed by
        // ESC[200~ / ESC[201~ and the ESC inside it is neutralised.
        type("printf '\\033[?2004h'; stty -echo -icanon min 1; echo kore-ready-$((40+2)); echo HEX2:$(dd bs=1 count=19 2>/dev/null | od -An -tx1 | tr -d ' \\n'); stty sane; printf '\\033[?2004l'\r")
        try await live.wait("raw reader (on)", timeout: 10) {
            count("kore-ready-42") == 1 && live.render.engine.modeBits & KoreTerminalMode.bracketedPaste != 0
        }
        let pasteOn = controller.encodePaste(blockID: id, "kore\u{1B}zz")
        XCTAssertTrue(controller.sendPaste(blockID: id, "kore\u{1B}zz"))
        try await live.wait("raw bytes (on)", timeout: 10) { live.allLines().contains { $0.hasPrefix("HEX2:") } }
        let rawOn = live.allLines().last { $0.hasPrefix("HEX2:") }
        XCTAssertEqual(rawOn, "HEX2:1b5b3230307e6b6f7265207a7a1b5b3230317e", "framed; the inner ESC became a space")
        try await live.wait("mode 2004 off again", timeout: 10) { live.render.engine.modeBits & KoreTerminalMode.bracketedPaste == 0 }
        log("(k3/k4) ok: paste off -> \(rawOff ?? "?"), on -> \(rawOn ?? "?") (\(pasteOn.count) bytes sent)")

        // (k5) readline with bracketed paste: a pasted newline is inserted,
        // not run, until Enter.
        type("bind 'set enable-bracketed-paste on'; echo kore-bp-on-$((40+2))\r")
        try await live.wait("bracketed readline", timeout: 10) {
            count("kore-bp-on-42") == 1 && live.render.engine.modeBits & KoreTerminalMode.bracketedPaste != 0
        }
        XCTAssertTrue(controller.sendPaste(blockID: id, "echo kore-bp-$((40+2))\n"))
        try await Task.sleep(nanoseconds: 800_000_000)
        try await live.wait("paste inserted", timeout: 10) { live.gridLines().contains { $0.hasPrefix("kq$ echo kore-bp-$((40+2))") } }
        XCTAssertEqual(count("kore-bp-42"), 0, "a bracketed paste does not run by itself")
        key(.enter)
        try await live.wait("bracketed paste ran", timeout: 10) { count("kore-bp-42") == 1 }
        log("(k5) ok: bracketed paste into readline waited for Enter, then ran")

        // (k6) Ctrl+[ is ESC, Ctrl+I is TAB and Ctrl+M is CR in legacy mode:
        // `cat -v` shows the ESC as ^[, the tab as a tab, and Ctrl+M ends
        // the line (the tty turns CR into NL), so the line comes back.
        type("cat -v\r")
        try await Task.sleep(nanoseconds: 600_000_000)
        key(.bracketLeft, .control, "[")
        type("x")
        key(.i, .control, "i")
        type("y")
        key(.m, .control, "m")
        func catLines() -> [String] { live.allLines().filter { $0.hasPrefix("^[x") } }
        try await live.wait("cat -v output", timeout: 10) { catLines().count >= 2 }
        XCTAssertTrue(catLines().allSatisfy { $0.hasSuffix("y") && $0.count > "^[xy".count }, "TAB between x and y: \(catLines())")
        key(.d, .control, "d")
        type("echo kore-cat-$((40+2))\r")
        try await live.wait("cat ended", timeout: 10) { count("kore-cat-42") == 1 }
        let awkward = [KoreKeyEvent(key: .bracketLeft, modifiers: .control, text: "["),
                       KoreKeyEvent(key: .i, modifiers: .control, text: "i"),
                       KoreKeyEvent(key: .m, modifiers: .control, text: "m")]
            .map { controller.encodeKey(blockID: id, $0).map { String(format: "%02x", $0) }.joined() }
        XCTAssertEqual(awkward, ["1b", "09", "0d"])
        log("(k6) ok: Ctrl+[ Ctrl+I Ctrl+M sent \(awkward.joined(separator: " ")); cat -v printed \(catLines().last?.debugDescription ?? "?")")

        // (k7) A 10 MiB paste goes out in chunks of at most 64 KiB, paced
        // by the daemon's acks, and every byte reaches the PTY. The tty is
        // raw and silent so neither the 4 KiB canonical line limit nor
        // echo is involved; the text has no line breaks or control bytes.
        let pasteSize = 10 * 1024 * 1024
        // The bytes land in a file, so a short count can be measured.
        type("kf=$(mktemp); stty -echo -icanon min 1; echo kore-ready-$((40+3)); head -c \(pasteSize) > \"$kf\"; wc -c < \"$kf\" | sed 's/^ */WC:/'; stty sane\r")
        try await live.wait("wc reader", timeout: 10) {
            count("kore-ready-43") == 1 && live.render.engine.modeBits & KoreTerminalMode.bracketedPaste == 0
        }
        let unit = "kore-paste-0123456789-abcdefghijklmnopqrstuvwxyz-ABCDEFGHIJKLMNOPQRSTUVWXYZ!"
        let big = String(String(repeating: unit, count: pasteSize / unit.utf8.count + 1).utf8.prefix(pasteSize))!
        XCTAssertEqual(big.utf8.count, pasteSize)
        let hellosBefore = live.welcomes.count
        let acksBefore = Set(live.acks.keys)
        let pasteStart = Date()
        XCTAssertTrue(controller.sendPaste(blockID: id, big), "10 MiB paste accepted")
        var peakInFlight = 0, peakInFlightBytes = 0, peakQueued = 0
        try await live.wait("paste drained", timeout: 180) {
            peakInFlight = max(peakInFlight, controller.inFlightInputCount(blockID: id))
            peakInFlightBytes = max(peakInFlightBytes, controller.inFlightInputBytes(blockID: id))
            peakQueued = max(peakQueued, controller.queuedInputCount(blockID: id))
            return controller.queuedInputCount(blockID: id) == 0 && controller.inFlightInputCount(blockID: id) == 0
        }
        // Every chunk is acked once the daemon wrote it, but under load the
        // shell side can lag; allow 120 s, and on a timeout report how many
        // bytes did arrive (Ctrl+C stops `head`; ISIG stays on).
        do {
            try await live.wait("wc count", timeout: 120, quiet: true) { live.allLines().contains { $0.hasPrefix("WC:") } }
        } catch {
            type("\u{03}")
            type("stty sane; wc -c < \"$kf\" | sed 's/^ */GOT:/'\r")
            try? await live.wait("byte count", timeout: 15, quiet: true) { live.allLines().contains { $0.hasPrefix("GOT:") } }
            let got = live.allLines().last { $0.hasPrefix("GOT:") } ?? "unknown"
            XCTFail("timed out waiting for wc count; PTY received \(got) of \(pasteSize) bytes; errors: \(live.errors)")
            throw error
        }
        let pasteSeconds = Date().timeIntervalSince(pasteStart)
        XCTAssertEqual(live.allLines().last { $0.hasPrefix("WC:") }, "WC:\(pasteSize)", "every pasted byte arrived")
        XCTAssertLessThanOrEqual(peakInFlight, KoreTerminalStreamController.maxInFlightBulkInputs)
        XCTAssertLessThanOrEqual(peakInFlightBytes, KoreTerminalStreamController.maxInFlightInputBytes)
        XCTAssertEqual(live.welcomes.count, hellosBefore, "the connection survived the paste (no reconnect)")
        let pasteAcks = live.acks.filter { !acksBefore.contains($0.key) }.map(\.value)
        XCTAssertGreaterThanOrEqual(pasteAcks.count, pasteSize / KoreTerminalStreamController.maxInputChunkBytes)
        XCTAssertTrue(pasteAcks.allSatisfy(\.ok), "every chunk was accepted")
        log("(k7) ok: 10 MiB paste -> \(live.allLines().last { $0.hasPrefix("WC:") } ?? "?") in \(String(format: "%.1f", pasteSeconds))s; peak in flight \(peakInFlight) chunks / \(peakInFlightBytes) bytes, peak queued \(peakQueued), \(pasteAcks.count) acks")
        XCTAssertTrue(live.errors.isEmpty, "server errors: \(live.errors)")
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

        let path = "/tmp/kore-e2e-\(UUID().uuidString.prefix(8).lowercased()).png"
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

/// The app's stream controller on a real daemon, plus counters fed by its
/// observer hooks.
@MainActor
private final class LiveSession {
    struct Ack { let seq: UInt64; let ok: Bool; let deduped: Bool }
    struct FrameRecord { let type: FrameType; let seq: UInt64; let bytes: Int; let lastAppliedAfter: UInt64 }
    struct ResumeRecord { let seq: UInt64; let deltaBytes: Int?; let lastAppliedAtAck: UInt64; let pendingAtAck: UInt64? }

    let blockID: String
    let controller: KoreTerminalStreamController
    var acks: [UInt64: Ack] = [:]
    private(set) var welcomes: [KoreControlWelcome] = []
    private(set) var snapshots = 0
    private(set) var dataFrames = 0
    private(set) var heldFrames = 0
    private(set) var resyncs = 0
    private(set) var lastGrid: KoreTerminalGrid?
    private(set) var resumeAcks: [ResumeRecord] = []
    private(set) var framesSinceConnect: [FrameRecord] = []
    private(set) var errors: [String] = []
    private var connection = 0

    init(endpoint: KoreEndpoint, blockID: String) {
        self.blockID = blockID
        let identity = KoreClientIdentity.generate(kind: "macos")
        // Frames are published by `wait`, once per 16 ms, like a display link.
        controller = KoreTerminalStreamController(identity: identity, clientKind: "macos",
                                                  frameScheduler: IdleFrameScheduler(),
                                                  reconnectDelay: { _ in 0.5 }) {
            try KoreWebSocket(endpoint: endpoint, session: URLSession(configuration: .ephemeral))
        }
        controller.onEvent = { [unowned self] in self.observe($0) }
        controller.onUpdate = { [unowned self] in self.observe(frame: $1, update: $2) }
    }

    var pane: KoreTerminalPaneState? { controller.panes[blockID] }
    var stream: KoreTerminalPaneStream { controller.paneStream(for: blockID)! }
    var render: KoreTerminalPaneRenderState { controller.renderState(for: blockID)! }

    /// Sends one sequenced input through the controller and returns its
    /// `client_seq`. With `ignoreAck` its ack is dropped, as if lost.
    @discardableResult
    func send(_ text: String, ignoreAck: Bool = false) -> UInt64 {
        let seq = pane?.input.nextClientSeq ?? 0
        if ignoreAck { controller.ignoredInputAcks.insert(seq) }
        XCTAssertTrue(controller.sendInput(blockID: blockID, bytes: Data(text.utf8)), "input was sent")
        return seq
    }

    /// Publishes once per 16 ms until the condition holds.
    /// With `quiet` a timeout only throws, so the caller can report it.
    func wait(_ what: String, timeout: TimeInterval, quiet: Bool = false, _ condition: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(timeout)
        while true {
            publish()
            if condition() { return }
            guard Date() < deadline else {
                if !quiet { XCTFail("timed out waiting for \(what); errors: \(errors); screen:\n\(gridLines().joined(separator: "\n"))") }
                throw CancellationError()
            }
            try await Task.sleep(nanoseconds: 16_000_000)
        }
    }

    func publish() {
        controller.publishFrame()
        guard let grid = controller.screen(for: blockID)?.grid, grid.generation != lastGrid?.generation || grid.sourceID != lastGrid?.sourceID else { return }
        if let previous = lastGrid {
            XCTAssertEqual(grid.generation, previous.generation + 1, "one generation per published grid")
            if grid.sourceID == previous.sourceID, grid.cols == previous.cols, grid.rows == previous.rows {
                XCTAssertEqual(grid.dirtyRows, KoreGridDiff.changedRows(from: previous, to: grid), "dirtyRows match a full diff")
            }
        }
        XCTAssertNotEqual(grid.sourceID, 0)
        lastGrid = grid
    }

    func gridLines() -> [String] {
        guard let grid = lastGrid else { return [] }
        return (0..<grid.rows).map { row in
            var text = grid.row(row).filter { $0.width > 0 }.map(\.text).joined()
            while text.hasSuffix(" ") { text.removeLast() }
            return text
        }
    }

    /// Engine scrollback plus screen, soft-wrapped lines joined.
    func allLines() -> [String] {
        let engine = render.engine
        let last = engine.scrollbackRowCount + engine.rows - 1
        let text = engine.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: last, col: engine.cols - 1),
                               in: .screen, rectangle: false, unwrap: true) ?? ""
        return text.components(separatedBy: "\n")
    }

    /// Scrolls the pane through the controller from the top of its document
    /// to the bottom and returns every document row once.
    func scrollDocument() async throws -> [String] {
        var rows: [Int: String] = [:]
        let maxOffset = render.maxScrollOffset
        controller.scroll(blockID: blockID, lines: maxOffset)
        var offset = render.scrollOffset
        XCTAssertEqual(offset, maxOffset)
        while true {
            publish()
            let top = maxOffset - offset
            for (index, line) in gridLines().enumerated() { rows[top + index] = line }
            if offset == 0 { break }
            let step = min(offset, render.rows)
            controller.scroll(blockID: blockID, lines: -step)
            offset -= step
            XCTAssertEqual(render.scrollOffset, offset)
        }
        return rows.keys.sorted().compactMap { rows[$0] }
    }

    private func observe(_ event: KoreWebSocketEvent) {
        switch event {
        case let .welcome(welcome):
            welcomes.append(welcome)
        case let .text(text):
            guard let object = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any],
                  let type = object["t"] as? String else { return }
            if type == "term_input_ack", let seq = (object["client_seq"] as? NSNumber)?.uint64Value {
                acks[seq] = Ack(seq: seq, ok: object["ok"] as? Bool ?? false, deduped: object["deduped"] as? Bool ?? false)
            } else if type == "err" {
                errors.append(object["error"] as? String ?? text)
            }
        case .binary:
            break
        }
    }

    private func observe(frame: BinaryFrame, update: KoreTerminalPaneStream.Update) {
        if controller.connectionsOpened != connection {
            connection = controller.connectionsOpened
            framesSinceConnect.removeAll()
        }
        switch update {
        case .snapshot: snapshots += 1
        case .data: dataFrames += 1
        case .held: heldFrames += 1
        case .lost, .woken, .gap: resyncs += 1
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

/// Leaves publishing to `LiveSession.wait`.
@MainActor
private final class IdleFrameScheduler: KoreFrameScheduler {
    var onFrame: (() -> Void)?
    func requestFrame() {}
    func invalidate() {}
}
