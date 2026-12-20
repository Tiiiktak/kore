import XCTest
@testable import KoreProtocol

final class HostDirectoryTests: XCTestCase {
    private let hexA = String(repeating: "ab", count: 32)
    private let hexB = String(repeating: "cd", count: 32)

    private func profile(_ label: String, _ endpoint: String, id: String? = nil,
                         lastConnected: Date? = nil, isDefault: Bool = false, fp: String? = nil) -> KoreHostProfile {
        KoreHostProfile(id: id ?? "host:\(label)", label: label, endpoints: [endpoint], tlsFingerprint: fp,
                        isDefault: isDefault, lastConnectedAt: lastConnected)
    }

    // MARK: classify

    func testClassifyAcceptsHttpHttpsWsAndHostPort() throws {
        guard case .success(.http(let h)) = KoreHostAddress.classify("  https://kore.example:9443  ") else {
            return XCTFail("https")
        }
        XCTAssertTrue(h.tls); XCTAssertEqual(h.host, "kore.example"); XCTAssertEqual(h.port, 9443)
        guard case .success(.http(let plain)) = KoreHostAddress.classify("127.0.0.1:18398") else { return XCTFail("host:port") }
        XCTAssertFalse(plain.tls); XCTAssertEqual(plain.port, 18398)
        guard case .success(.http(let ws)) = KoreHostAddress.classify("wss://box:8198") else { return XCTFail("wss") }
        XCTAssertTrue(ws.tls)
    }

    func testClassifyBareHostnameGetsDefaultPort() {
        guard case .success(.http(let h)) = KoreHostAddress.classify("devbox") else { return XCTFail("bare host") }
        XCTAssertEqual(h.host, "devbox"); XCTAssertEqual(h.port, KoreHostAddress.defaultPort)
    }

    func testClassifySSHLoginsWithAndWithoutScheme() {
        guard case .success(.ssh(let s)) = KoreHostAddress.classify("me@build.example") else { return XCTFail("me@host") }
        XCTAssertEqual(s.user, "me"); XCTAssertEqual(s.host, "build.example")
        guard case .success(.ssh(let t)) = KoreHostAddress.classify("ssh://me@build.example:2222") else { return XCTFail("ssh://") }
        XCTAssertEqual(t.sshPort, 2222)
    }

    func testClassifyPairingLink() {
        let link = "kore://pair?addrs=http%3A%2F%2F127.0.0.1%3A18398&code=TESTCODE42&name=Lab"
        guard case .success(.pairing(let uri)) = KoreHostAddress.classify(link) else { return XCTFail("pair") }
        XCTAssertEqual(uri.code, "TESTCODE42"); XCTAssertEqual(uri.name, "Lab")
        XCTAssertEqual(KoreHostAddress.pairing(uri).suggestedName, "Lab")
        XCTAssertNil(KoreHostAddress.pairing(uri).endpointString)
    }

    func testClassifyHandlesRelayUnixMoshAndRejectsInvalid() {
        XCTAssertEqual(KoreHostAddress.classify("   "), .failure(.empty))
        guard case .success(.relay(let r)) = KoreHostAddress.classify("relay://relay.example.com:8443/host-abc?fp=sha256:\(hexA)") else {
            return XCTFail("relay://")
        }
        XCTAssertEqual(r.host, "relay.example.com")
        XCTAssertEqual(r.port, 8443)
        XCTAssertEqual(r.hostID, "host-abc")
        XCTAssertTrue(r.tls)
        XCTAssertEqual(r.tlsPin?.canonical, "sha256:\(hexA)")

        #if os(macOS)
        guard case .success(.unix(let path1)) = KoreHostAddress.classify("/tmp/kore.sock") else { return XCTFail("socket path") }
        XCTAssertEqual(path1, "/tmp/kore.sock")
        guard case .success(.unix(let path2)) = KoreHostAddress.classify("unix:///tmp/kore.sock") else { return XCTFail("unix://") }
        XCTAssertEqual(path2, "/tmp/kore.sock")
        guard case .success(.mosh(let mosh)) = KoreHostAddress.classify("mosh://me@host?udp_port=60000:60010") else { return XCTFail("mosh://") }
        XCTAssertEqual(mosh.host, "host")
        XCTAssertEqual(mosh.udpPort, "60000:60010")
        #else
        if case .success = KoreHostAddress.classify("/tmp/kore.sock") { XCTFail("socket path") }
        if case .success = KoreHostAddress.classify("unix:///tmp/kore.sock") { XCTFail("unix://") }
        if case .success = KoreHostAddress.classify("mosh://me@host") { XCTFail("mosh") }
        #endif
        if case .success = KoreHostAddress.classify("ftp://host") { XCTFail("ftp") }
        if case .success = KoreHostAddress.classify("kore://pair?code=x") { XCTFail("bad pair link") }
    }

    // MARK: draft

    func testDraftSavesTokenHostWithSuggestedName() throws {
        var draft = KoreHostDraft(address: "http://127.0.0.1:18398")
        draft.token = "  test-token  "
        guard case .success(.save(let p, let token)) = draft.outcome() else { return XCTFail() }
        XCTAssertEqual(p.label, "127.0.0.1")
        XCTAssertEqual(p.endpoints, ["http://127.0.0.1:18398"])
        XCTAssertEqual(token, "test-token")
        XCTAssertNil(p.tlsFingerprint)
        XCTAssertTrue(p.id.hasPrefix("host:"))
    }

    func testDraftNumbersTheSuggestedNameAndRejectsTypedDuplicates() {
        let existing = [profile("127.0.0.1", "http://127.0.0.1:18298")]
        var draft = KoreHostDraft(address: "http://127.0.0.1:18398")
        guard case .success(.save(let p, _)) = draft.outcome(existing: existing) else { return XCTFail() }
        XCTAssertEqual(p.label, "127.0.0.1 2")
        draft.name = "127.0.0.1"
        guard case .failure(.invalid(let reason)) = draft.outcome(existing: existing) else { return XCTFail() }
        XCTAssertTrue(reason.contains("already named"))
    }

    func testDraftRejectsAnEndpointAlreadySaved() {
        let existing = [profile("Lab", "http://127.0.0.1:18398")]
        var draft = KoreHostDraft(address: "127.0.0.1:18398")
        draft.name = "Other"
        XCTAssertEqual(draft.outcome(existing: existing), .failure(.invalid("That remote host is already saved.")))
    }

    func testDraftFingerprintNeedsTLSAndValidHex() {
        var plain = KoreHostDraft(address: "http://host:8198")
        XCTAssertFalse(plain.showsFingerprint)
        plain.fingerprint = "sha256:\(hexA)"
        guard case .failure = plain.outcome() else { return XCTFail("pin on http") }

        var tls = KoreHostDraft(address: "https://host:8198")
        XCTAssertTrue(tls.showsFingerprint)
        tls.fingerprint = "nope"
        guard case .failure = tls.outcome() else { return XCTFail("bad hex") }
        tls.fingerprint = hexA.uppercased()
        guard case .success(.save(let p, _)) = tls.outcome() else { return XCTFail() }
        XCTAssertEqual(p.tlsFingerprint, "sha256:\(hexA)")
    }

    func testDraftURLPinAndFieldPinMustAgree() {
        var draft = KoreHostDraft(address: "https://host:8198/?fp=sha256:\(hexA)")
        guard case .success(.save(let p, _)) = draft.outcome() else { return XCTFail("url pin") }
        XCTAssertEqual(p.tlsFingerprint, "sha256:\(hexA)")
        draft.fingerprint = "sha256:\(hexB)"
        guard case .failure = draft.outcome() else { return XCTFail("mismatch") }
    }

    func testDraftPairingCodeBuildsAPairingURI() {
        var draft = KoreHostDraft(address: "https://host:9443")
        XCTAssertTrue(draft.canUsePairingCode)
        draft.credential = .pairingCode
        draft.pairingCode = "abc"
        guard case .failure = draft.outcome() else { return XCTFail("short code") }
        draft.pairingCode = " TESTCODE42 "
        draft.fingerprint = "sha256:\(hexA)"
        draft.name = "Lab"
        guard case .success(.pair(let uri, let label)) = draft.outcome() else { return XCTFail() }
        XCTAssertEqual(uri.addrs, ["https://host:9443"])
        XCTAssertEqual(uri.code, "TESTCODE42")
        XCTAssertEqual(uri.fp, "sha256:\(hexA)")
        XCTAssertEqual(label, "Lab")
        XCTAssertFalse(KoreHostDraft(address: "ssh://me@host").canUsePairingCode)
    }

    func testDraftPairingLinkPairs() {
        let draft = KoreHostDraft(address: "kore://pair?addrs=http%3A%2F%2F10.0.0.2%3A8198&code=TESTCODE42")
        XCTAssertTrue(draft.isPairingLink)
        guard case .success(.pair(let uri, let label)) = draft.outcome() else { return XCTFail() }
        XCTAssertEqual(uri.addrs, ["http://10.0.0.2:8198"]); XCTAssertNil(label)
    }

    func testEditingKeepsIdentityAndSavedTokenWhenFieldEmpty() {
        let created = Date(timeIntervalSince1970: 1000)
        let original = KoreHostProfile(id: "host:a", label: "Lab", endpoints: ["http://10.0.0.2:8198", "http://lab.local:8198"],
                                       hostID: "h1", isDefault: true, lastConnectedAt: created, createdAt: created)
        var draft = KoreHostDraft(editing: original, hasSavedToken: true)
        XCTAssertEqual(draft.address, "http://10.0.0.2:8198")
        XCTAssertEqual(draft.name, "Lab")
        XCTAssertFalse(draft.canUsePairingCode)
        draft.address = "http://10.0.0.3:8198"
        guard case .success(.save(let p, let token)) = draft.outcome(existing: [original]) else { return XCTFail() }
        XCTAssertNil(token)
        XCTAssertEqual(p.id, "host:a"); XCTAssertEqual(p.hostID, "h1"); XCTAssertTrue(p.isDefault)
        XCTAssertEqual(p.createdAt, created)
        XCTAssertEqual(p.endpoints, ["http://10.0.0.3:8198", "http://lab.local:8198"])
        draft.token = "new-token"
        guard case .success(.save(_, let replaced)) = draft.outcome(existing: [original]) else { return XCTFail() }
        XCTAssertEqual(replaced, "new-token")
        draft.token = ""; draft.name = ""
        guard case .success(.save(let unnamed, _)) = draft.outcome(existing: [original]) else { return XCTFail() }
        XCTAssertEqual(unnamed.label, "Lab")
    }

    func testDraftRoundTripsThroughTheStore() throws {
        let defaults = UserDefaults(suiteName: "kore-hostdir-\(UUID().uuidString)")!
        let store = KoreHostStore(defaults: defaults, keychain: KoreInMemoryKeychainStore())
        var draft = KoreHostDraft(address: "https://host:9443")
        draft.token = "test-token"; draft.fingerprint = hexA
        guard case .success(.save(let p, let token)) = draft.outcome(existing: store.list()) else { return XCTFail() }
        let saved = try store.upsert(p, token: token)
        XCTAssertEqual(try store.token(forHostID: saved.id), "test-token")
        var edit = KoreHostDraft(editing: saved, hasSavedToken: true)
        edit.name = "Renamed"
        guard case .success(.save(let p2, let t2)) = edit.outcome(existing: store.list()) else { return XCTFail() }
        try store.upsert(p2, token: t2)
        XCTAssertEqual(store.list().map(\.label), ["Renamed"])
        XCTAssertEqual(try store.token(forHostID: saved.id), "test-token")
        XCTAssertEqual(store.host(id: saved.id)?.tlsFingerprint, "sha256:\(hexA)")
    }

    // MARK: route

    func testRouteResolvesDirectSSHAndUnsupported() throws {
        let pinned = profile("A", "https://host:9443", fp: "sha256:\(hexA)")
        guard case .direct(let url, let pin) = KoreHostRoute.resolve(pinned) else { return XCTFail() }
        XCTAssertEqual(url.absoluteString, "https://host:9443")
        XCTAssertEqual(pin?.canonical, "sha256:\(hexA)")
        let plain = profile("B", "http://host:8198", fp: "sha256:\(hexA)")
        guard case .direct(_, let none) = KoreHostRoute.resolve(plain) else { return XCTFail() }
        XCTAssertNil(none, "an http:// host never pins")
        guard case .sshTunnel(let ssh, _) = KoreHostRoute.resolve(profile("C", "ssh://me@box")) else { return XCTFail() }
        XCTAssertEqual(ssh.host, "box")
        #if os(macOS)
        guard case .unixSocket(let path) = KoreHostRoute.resolve(profile("D", "unix:///tmp/k.sock")) else { return XCTFail() }
        XCTAssertEqual(path, "/tmp/k.sock")
        guard case .mosh(let mosh, _) = KoreHostRoute.resolve(profile("M", "mosh://me@box")) else { return XCTFail() }
        XCTAssertEqual(mosh.host, "box")
        #else
        guard case .unsupported = KoreHostRoute.resolve(profile("D", "unix:///tmp/k.sock")) else { return XCTFail() }
        #endif
        guard case .relay(let relay, let rpin) = KoreHostRoute.resolve(profile("R", "relay://r.example.com/host-1", fp: "sha256:\(hexA)")) else {
            return XCTFail("relay route")
        }
        XCTAssertEqual(relay.hostID, "host-1")
        XCTAssertEqual(rpin?.canonical, "sha256:\(hexA)")
        guard case .unsupported = KoreHostRoute.resolve(KoreHostProfile(label: "E", endpoints: [])) else { return XCTFail() }
    }

    func testRelayEndpointRoutesRestAndWebSocket() throws {
        let spec = try KoreEndpointSpec(parsing: "relay://relay.example.com:8443/host-42?fp=sha256:\(hexA)")
        let endpoint = try KoreEndpoint(spec: spec, token: "tok")
        let rest = try endpoint.request(path: "/api/sessions")
        XCTAssertEqual(rest.url?.absoluteString, "https://relay.example.com:8443/api/relay/host-42/sessions")
        XCTAssertEqual(rest.value(forHTTPHeaderField: "Authorization"), "Bearer tok")
        let ws = try endpoint.webSocketRequest()
        XCTAssertEqual(ws.url?.absoluteString, "wss://relay.example.com:8443/ws/client/host-42")
        XCTAssertEqual(endpoint.tlsPin?.canonical, "sha256:\(hexA)")
    }

    func testMultiEndpointFailoverPriorityOrder() {
        let multi = KoreHostProfile(
            label: "Multi",
            endpoints: [
                "relay://relay.example.com/host-1",
                "ssh://me@box.example.com",
                "https://box.example.com:8443",
                "http://box.local:8198",
            ]
        )
        let routes = KoreHostRoute.prioritizedRoutes(for: multi)
        XCTAssertEqual(routes.count, 4)
        guard case .direct(let firstURL, _) = routes[0], firstURL.host == "box.local" else {
            return XCTFail("Expected LAN HTTP first, got \(routes)")
        }
        guard case .direct(let secondURL, _) = routes[1], secondURL.scheme == "https" else {
            return XCTFail("Expected HTTPS second, got \(routes)")
        }
        guard case .sshTunnel = routes[2] else {
            return XCTFail("Expected SSH third, got \(routes)")
        }
        guard case .relay = routes[3] else {
            return XCTFail("Expected Relay last, got \(routes)")
        }
    }

    #if os(macOS)
    func testSSHUnknownHostKeyDetectionAndAccept() throws {
        XCTAssertTrue(KoreSSHTunnel.isUnknownHostKeyError("Host key verification failed.\n"))
        XCTAssertTrue(KoreSSHTunnel.isUnknownHostKeyError("The authenticity of host 'example.com' can't be established."))
        XCTAssertFalse(KoreSSHTunnel.isUnknownHostKeyError("WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed."))

        let tmpFile = NSTemporaryDirectory() + "kore-known-hosts-\(UUID().uuidString)"
        defer { try? FileManager.default.removeItem(atPath: tmpFile) }
        let challenge = KoreSSHHostKeyChallenge(
            host: "box.example.com",
            port: 22,
            keyType: "ssh-ed25519",
            fingerprint: "SHA256:abcdef123456",
            rawKnownHostsLine: "box.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"
        )
        try KoreSSHTunnel.acceptHostKey(challenge, knownHostsPath: tmpFile)
        try KoreSSHTunnel.acceptHostKey(challenge, knownHostsPath: tmpFile)
        let saved = try String(contentsOfFile: tmpFile, encoding: .utf8)
        XCTAssertEqual(saved.split(separator: "\n").count, 1)
        XCTAssertTrue(saved.contains("box.example.com ssh-ed25519"))
    }

    func testMoshBuildArguments() {
        let spec = KoreEndpointSpec.MoshSpec(user: "alice", host: "dev.example.com", sshPort: 2222, udpPort: "60000:60010", identity: "/tmp/id", block: "blk_1")
        let args = KoreMoshTransport.buildArguments(spec: spec)
        XCTAssertEqual(args, ["--port=60000:60010", "--ssh=ssh -p 2222 -i /tmp/id", "alice@dev.example.com", "--", "kore", "attach", "blk_1"])
    }
    #endif

    // MARK: directory

    func testOrderPutsActiveFirstThenName() {
        let hosts = [profile("zeta", "http://z:1"), profile("Alpha", "http://a:1"), profile("mid", "http://m:1")]
        XCTAssertEqual(KoreHostDirectory.ordered(hosts, active: nil).map(\.label), ["Alpha", "mid", "zeta"])
        XCTAssertEqual(KoreHostDirectory.ordered(hosts, active: "host:zeta").map(\.label), ["zeta", "Alpha", "mid"])
    }

    func testLaunchHostIsMostRecentThenDefault() {
        let a = profile("a", "http://a:1", lastConnected: Date(timeIntervalSince1970: 10))
        let b = profile("b", "http://b:1", lastConnected: Date(timeIntervalSince1970: 20))
        let c = profile("c", "http://c:1", isDefault: true)
        XCTAssertEqual(KoreHostDirectory.launchHost([a, b, c])?.label, "b")
        XCTAssertEqual(KoreHostDirectory.launchHost([c, profile("d", "http://d:1")])?.label, "c")
        XCTAssertNil(KoreHostDirectory.launchHost([profile("d", "http://d:1")]))
    }

    func testUniqueLabel() {
        let hosts = [profile("Lab", "http://a:1"), profile("lab 2", "http://b:1")]
        XCTAssertEqual(KoreHostDirectory.uniqueLabel("Lab", existing: hosts), "Lab 3")
        XCTAssertEqual(KoreHostDirectory.uniqueLabel("Lab", existing: hosts, excluding: "host:Lab"), "Lab")
        XCTAssertEqual(KoreHostDirectory.uniqueLabel("  ", existing: []), "Kore Host")
        XCTAssertEqual(KoreHostDirectory.uniqueLabel(String(repeating: "x", count: 90), existing: []).count, 60)
    }

    func testSameEndpointAndMatch() {
        let lab = profile("Lab", "http://Box:80")
        XCTAssertTrue(KoreHostDirectory.sameEndpoint(lab, "http://box"))
        XCTAssertFalse(KoreHostDirectory.sameEndpoint(lab, "https://box"))
        XCTAssertFalse(KoreHostDirectory.sameEndpoint(lab, "http://box:81"))
        let ssh = profile("S", "ssh://me@box")
        XCTAssertTrue(KoreHostDirectory.sameEndpoint(ssh, "ssh://me@box:22"))
        XCTAssertFalse(KoreHostDirectory.sameEndpoint(ssh, "ssh://you@box"))
        XCTAssertEqual(KoreHostDirectory.match("box:80", in: [ssh, lab])?.label, "Lab")
        XCTAssertNil(KoreHostDirectory.match("kore://pair?addrs=http%3A%2F%2Fbox&code=TESTCODE42", in: [lab]))
    }

    func testHostHeadersAppearForTwoHostsOrAnUnconnectedOne() {
        XCTAssertFalse(KoreHostDirectory.showsHostHeaders(savedCount: 0, activeIsSaved: false, connected: false))
        XCTAssertFalse(KoreHostDirectory.showsHostHeaders(savedCount: 0, activeIsSaved: false, connected: true))
        XCTAssertFalse(KoreHostDirectory.showsHostHeaders(savedCount: 1, activeIsSaved: true, connected: true))
        XCTAssertTrue(KoreHostDirectory.showsHostHeaders(savedCount: 1, activeIsSaved: false, connected: false))
        XCTAssertTrue(KoreHostDirectory.showsHostHeaders(savedCount: 1, activeIsSaved: false, connected: true))
        XCTAssertTrue(KoreHostDirectory.showsHostHeaders(savedCount: 2, activeIsSaved: true, connected: true))
    }

    // MARK: pins and the session delegate

    func testPinDisplayLines() throws {
        let pin = try KoreTLSPin(parsing: "sha256:\(hexA)")
        let lines = pin.displayLines
        XCTAssertEqual(lines.count, 2)
        XCTAssertEqual(lines[0], Array(repeating: "AB", count: 16).joined(separator: ":"))
        XCTAssertEqual(pin.algorithmLabel, "SHA-256 (certificate)")
        XCTAssertEqual(try KoreTLSPin(parsing: "spki-sha256:\(hexB)").algorithmLabel, "SHA-256 (public key)")
    }

    func testSessionDelegateRefusesRedirects() {
        let delegate = KoreConnectionSessionDelegate(pin: nil)
        let request = URLRequest(url: URL(string: "http://elsewhere/")!)
        let response = HTTPURLResponse(url: URL(string: "http://host/")!, statusCode: 302, httpVersion: nil, headerFields: nil)!
        let session = URLSession(configuration: .ephemeral)
        let task = session.dataTask(with: URL(string: "http://host/")!)
        var followed: URLRequest? = request
        delegate.urlSession(session, task: task, willPerformHTTPRedirection: response, newRequest: request) { followed = $0 }
        XCTAssertNil(followed)
        XCTAssertNil(delegate.refusedCertificate)
        session.invalidateAndCancel()
    }
}
