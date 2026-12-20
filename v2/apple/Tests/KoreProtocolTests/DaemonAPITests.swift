import Foundation
import XCTest
@testable import KoreProtocol

final class DaemonAPITests: XCTestCase {
    func testSysinfoDecodingAndRoundTrip() throws {
        let json = """
        {
          "ok": true,
          "at": 1734700000,
          "nodes": {
            "198.51.100.10": {
              "load1": 1.25,
              "load5": 0.9,
              "load15": 0.5,
              "cpus": 16,
              "mem_total_kb": 67108864,
              "mem_avail_kb": 33554432,
              "disk_used_kb": 1024000,
              "disk_total_kb": 2048000,
              "gpus": [{"util": 42, "mem_used": 4096, "mem_total": 24576}],
              "kore_version": "2.1.0"
            }
          }
        }
        """
        let decoded = try JSONDecoder().decode(KoreSysinfoResponse.self, from: Data(json.utf8))
        XCTAssertTrue(decoded.ok)
        XCTAssertEqual(decoded.at, 1_734_700_000)
        let node = try XCTUnwrap(decoded.nodes["198.51.100.10"])
        XCTAssertEqual(node.nodeIP, "198.51.100.10")
        XCTAssertEqual(node.cpus, 16)
        XCTAssertEqual(node.gpus.count, 1)
        XCTAssertEqual(node.gpus[0], KoreGpuMetric(util: 42, memUsed: 4096, memTotal: 24576))
        XCTAssertEqual(node.koreVersion, "2.1.0")

        let roundTripped = try JSONDecoder().decode(KoreNodeSysinfo.self, from: JSONEncoder().encode(node))
        XCTAssertEqual(roundTripped, node)
    }

    func testRosterSnapshotDecoding() throws {
        let json = """
        {
          "ok": true,
          "sessions": [
            {
              "name": "kore-claude-1",
              "node_ip": "198.51.100.10",
              "state": "busy",
              "state_since": 1734700001,
              "writable": true,
              "cwd": "/workspace/kore",
              "title": "claude",
              "generated_title": "Fix liquid glass",
              "provider": "claude",
              "fg_process": "claude",
              "entity_id": "block:abc",
              "ephemeral": false,
              "dormant": false
            }
          ],
          "nodes": [
            {"node_ip": "198.51.100.10", "self": true, "hostname": "dev-box", "agent_started": 1734690000, "pid": 4321}
          ],
          "prefix": "kore-",
          "version": "2.1.0",
          "labels": {
            "nodes": {"198.51.100.10": {"name": "代码机-v2", "icon": ""}},
            "sessions": {}
          },
          "stale": false,
          "fetched_at": 1734700002,
          "session_count": 1,
          "unreachable_nodes": []
        }
        """
        let roster = try JSONDecoder().decode(KoreRosterSnapshot.self, from: Data(json.utf8))
        XCTAssertEqual(roster.sessions.count, 1)
        XCTAssertEqual(roster.sessions[0].provider, "claude")
        XCTAssertEqual(roster.nodes.first?.isSelf, true)
        XCTAssertEqual(roster.labels.nodes["198.51.100.10"]?.name, "代码机-v2")

        let redecoded = try JSONDecoder().decode(KoreRosterSnapshot.self, from: JSONEncoder().encode(roster))
        XCTAssertEqual(redecoded, roster)
    }

    func testPairingMintAndPairedDeviceModels() throws {
        let mintJSON = """
        {
          "ok": true,
          "session_id": "pair_0123456789ab",
          "code": "SecretOneTimePairingCode",
          "verify_code": "482910",
          "uri": "kore://pair?host=studio&addrs=https%3A%2F%2F10.0.0.5%3A8198&code=SecretOneTimePairingCode",
          "qr_text": "███",
          "expires_at": 1734700300,
          "ttl_s": 300,
          "addrs": ["https://10.0.0.5:8198"],
          "tls_fingerprint": "sha256:abcd"
        }
        """
        let mint = try JSONDecoder().decode(KorePairingMintResult.self, from: Data(mintJSON.utf8))
        XCTAssertEqual(mint.verifyCode, "482910")
        XCTAssertEqual(mint.ttlS, 300)
        XCTAssertEqual(mint.tlsFingerprint, "sha256:abcd")
        XCTAssertEqual(try JSONDecoder().decode(KorePairingMintResult.self, from: JSONEncoder().encode(mint)), mint)

        let devJSON = """
        {"token_id":"dev_112233445566","device_name":"iPhone 17 Pro","client_kind":"ios","scope":["terminal","layout"],"created_at":100,"last_used_at":200}
        """
        let device = try JSONDecoder().decode(KorePairedDevice.self, from: Data(devJSON.utf8))
        XCTAssertEqual(device.id, "dev_112233445566")
        XCTAssertEqual(device.clientKind, "ios")
        XCTAssertEqual(try JSONDecoder().decode(KorePairedDevice.self, from: JSONEncoder().encode(device)), device)
    }

    func testTunnelAndShareRecordsRoundTrip() throws {
        let tunJSON = """
        {"id":"tun_1","listen_port":8080,"target_host":"127.0.0.1","target_port":3000,"node_ip":"198.51.100.10","active":true,"bytes_tx":1024,"bytes_rx":4096,"created_at":1734700000}
        """
        let tun = try JSONDecoder().decode(KoreTunnelRecord.self, from: Data(tunJSON.utf8))
        XCTAssertEqual(tun.listenPort, 8080)
        XCTAssertEqual(tun.targetPort, 3000)
        XCTAssertEqual(tun.bytesRx, 4096)
        XCTAssertEqual(try JSONDecoder().decode(KoreTunnelRecord.self, from: JSONEncoder().encode(tun)), tun)

        let shareJSON = """
        {"id":"sh_abc","node_ip":"198.51.100.10","name":"block:1","scope":"read","mode":"terminal","default_view":"terminal","label":"Demo","created_at":100,"expires_at":3700,"token":"raw_tok"}
        """
        let share = try JSONDecoder().decode(KoreShareRecord.self, from: Data(shareJSON.utf8))
        XCTAssertEqual(share.id, "sh_abc")
        XCTAssertEqual(share.token, "raw_tok")
        XCTAssertEqual(try JSONDecoder().decode(KoreShareRecord.self, from: JSONEncoder().encode(share)), share)
    }

    func testServerStatusAndVersionDecoding() throws {
        let statusJSON = """
        {
          "pid": 9001,
          "instance_id": "inst-1",
          "host_id": "03d23c11-5020-4abc-9def-1234567890ab",
          "started_at": "2026-12-20T10:00:00Z",
          "exit_empty": false,
          "session_count": 3,
          "config": {"generation": 4, "hash": "deadbeef"},
          "api_revision": 1,
          "api_min_revision": 1,
          "listeners": [
            {"endpoint": "0.0.0.0:8198", "transport": "https", "addresses": ["https://198.51.100.10:8198"], "primary": true}
          ],
          "tailscale": {"state": "off"},
          "pairing": {"state": "on", "open_until": "2026-12-20T10:05:00Z"},
          "version": "2.1.0",
          "boot_id": "boot-xyz",
          "node_id": "03d23c11-5020-4abc-9def-1234567890ab",
          "foreign_blocks": 0
        }
        """
        let status = try JSONDecoder().decode(KoreServerStatus.self, from: Data(statusJSON.utf8))
        XCTAssertEqual(status.pid, 9001)
        XCTAssertEqual(status.listeners.count, 1)
        XCTAssertEqual(status.pairingState, "on")
        XCTAssertEqual(status.tailscaleState, "off")
        XCTAssertEqual(status.version, "2.1.0")
        XCTAssertEqual(try JSONDecoder().decode(KoreServerStatus.self, from: JSONEncoder().encode(status)), status)

        let versionJSON = """
        {"rex_version":"2.1.0","platform":"linux-x86_64","dirty":false,"commit":"abc1234","built_at":"2026-12-20T09:00:00Z","api_revision":1,"api_min_revision":1}
        """
        let version = try JSONDecoder().decode(KoreServerVersion.self, from: Data(versionJSON.utf8))
        XCTAssertEqual(version.rexVersion, "2.1.0")
        XCTAssertEqual(version.platform, "linux-x86_64")
        XCTAssertEqual(try JSONDecoder().decode(KoreServerVersion.self, from: JSONEncoder().encode(version)), version)
    }

    func testNotifyConfigRoundTrip() throws {
        let json = """
        {"enabled":true,"channels":[{"id":"ch1","name":"Slack","kind":"webhook","enabled":true,"url":"https://hooks.example.test/1","events":["waiting","done"]}],"cooldown_s":30}
        """
        let cfg = try JSONDecoder().decode(KoreNotifyConfig.self, from: Data(json.utf8))
        XCTAssertTrue(cfg.enabled)
        XCTAssertEqual(cfg.channels.count, 1)
        XCTAssertEqual(cfg.channels[0].name, "Slack")
        XCTAssertEqual(cfg.extra["cooldown_s"], .number(30))

        let redecoded = try JSONDecoder().decode(KoreNotifyConfig.self, from: JSONEncoder().encode(cfg))
        XCTAssertEqual(redecoded, cfg)
    }

    func testHostResponseDecodesNodeIDAndV21HostID() throws {
        let json = """
        {"host_id":"legacy-1","label":"代码机-v2","hostname":"devbox","version":"2.1.0","online":true,"blocks":2,"uptime_s":99,"node_id":"03d23c11-5020-4abc-9def-1234567890ab","v2_1_host_id":"03d23c11-5020-4abc-9def-1234567890ab","self_ip":"198.51.100.10"}
        """
        let host = try JSONDecoder().decode(KoreHost.self, from: Data(json.utf8))
        XCTAssertEqual(host.label, "代码机-v2")
        XCTAssertEqual(host.nodeID, "03d23c11-5020-4abc-9def-1234567890ab")
        XCTAssertEqual(host.v21HostID, "03d23c11-5020-4abc-9def-1234567890ab")
        XCTAssertEqual(host.selfIP, "198.51.100.10")
    }

    func testObjectAPIEndpointRouting() async throws {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [MockDaemonURLProtocol.self]
        let session = URLSession(configuration: config)
        let endpoint = try KoreEndpoint(baseURL: URL(string: "http://127.0.0.1:8198")!, token: "tok")
        let api = KoreObjectAPI(http: KoreHTTPClient(endpoint: endpoint, session: session))

        MockDaemonURLProtocol.handler = { req in
            let path = req.url?.path ?? ""
            let method = req.httpMethod ?? "GET"
            switch (method, path) {
            case ("GET", "/api/v2/sysinfo"):
                return (200, #"{"ok":true,"at":1,"nodes":{"10.0.0.1":{"load1":0.5,"load5":0.4,"load15":0.3,"cpus":8,"mem_total_kb":1000,"mem_avail_kb":500,"disk_used_kb":100,"disk_total_kb":200,"gpus":[],"kore_version":"2.1.0"}}}"#)
            case ("GET", "/api/v2/roster"):
                return (200, #"{"ok":true,"sessions":[],"nodes":[],"prefix":"kore-","version":"2.1.0","labels":{"nodes":{},"sessions":{}},"stale":false,"fetched_at":1,"session_count":0,"unreachable_nodes":[]}"#)
            case ("POST", "/api/v2/pair"):
                return (200, #"{"ok":true,"session_id":"pair_1","code":"ABCDEF123456","verify_code":"123456","uri":"kore://pair?addrs=http%3A%2F%2F127.0.0.1%3A8198&code=ABCDEF123456","qr_text":"QR","expires_at":999,"ttl_s":300,"addrs":["http://127.0.0.1:8198"]}"#)
            case ("GET", "/api/v2/pair/devices"):
                return (200, #"{"ok":true,"devices":[{"token_id":"dev_1","device_name":"iPad","client_kind":"ios","scope":["terminal"],"created_at":1,"last_used_at":2}]}"#)
            case ("POST", "/api/v2/pair/revoke"):
                return (200, #"{"ok":true,"revoked":"dev_1"}"#)
            case ("GET", "/api/v2/tunnels"):
                return (200, #"{"ok":true,"tunnels":[{"id":"t1","listen_port":8080,"target_host":"127.0.0.1","target_port":3000,"node_ip":"10.0.0.1","active":true,"bytes_tx":10,"bytes_rx":20,"created_at":1}]}"#)
            case ("POST", "/api/v2/tunnels"):
                return (200, #"{"ok":true,"tunnel":{"id":"t2","listen_port":9090,"target_host":"127.0.0.1","target_port":4000,"node_ip":"10.0.0.1","active":true,"bytes_tx":0,"bytes_rx":0,"created_at":2}}"#)
            case ("GET", "/api/v2/shares"):
                return (200, #"{"ok":true,"shares":[]}"#)
            case ("POST", "/api/v2/shares"):
                return (200, #"{"ok":true,"share":{"id":"sh_1","node_ip":"","name":"b1","scope":"read","mode":"terminal","default_view":"terminal","label":"L","created_at":1,"expires_at":2,"token":"t"}}"#)
            case ("POST", "/api/v2/shares/revoke"):
                return (200, #"{"ok":true}"#)
            case ("GET", "/api/v2/fs/list"):
                return (200, #"{"ok":true,"path":"/tmp","entries":[],"truncated":false}"#)
            case ("GET", "/api/v2/fs/read"):
                return (200, #"{"ok":true,"path":"/tmp/a.txt","content":"hello","size":5,"truncated":false,"binary":false}"#)
            case ("POST", "/api/v2/fs/upload"), ("POST", "/api/v2/fs/mkdir"), ("POST", "/api/v2/fs/delete"):
                return (200, #"{"ok":true}"#)
            case ("GET", "/api/v2/config"), ("POST", "/api/v2/config"):
                return (200, #"{"ok":true,"config":{"notifications":{"enabled":true,"channels":[]}}}"#)
            case ("POST", "/api/v2/call/client.set_label"):
                return (200, #"{}"#)
            case ("POST", "/api/v2/call/server.status"):
                return (200, #"{"pid":1,"instance_id":"i","host_id":"h","started_at":"2026-12-20T00:00:00Z","exit_empty":false,"session_count":1,"config":{"generation":1,"hash":"a"}}"#)
            case ("POST", "/api/v2/call/server.version"):
                return (200, #"{"rex_version":"2.1.0","platform":"darwin-arm64","dirty":false}"#)
            default:
                return (404, #"{"ok":false,"error":"not mocked: \#(method) \#(path)"}"#)
            }
        }
        defer { MockDaemonURLProtocol.handler = nil }

        let sys = try await api.sysinfo()
        XCTAssertEqual(sys.first?.nodeIP, "10.0.0.1")
        let ros = try await api.roster()
        XCTAssertEqual(ros.version, "2.1.0")
        let pair = try await api.createPairingSession(name: "Studio", ttlSeconds: 300)
        XCTAssertEqual(pair.verifyCode, "123456")
        let devs = try await api.pairedDevices()
        XCTAssertEqual(devs.first?.deviceName, "iPad")
        try await api.revokePairedDevice(id: "dev_1")
        let tuns = try await api.listTunnels()
        XCTAssertEqual(tuns.first?.listenPort, 8080)
        let createdTun = try await api.createTunnel(listenPort: 9090, targetPort: 4000)
        XCTAssertEqual(createdTun.id, "t2")
        try await api.deleteTunnel(id: "t2")
        let shares = try await api.listShares()
        XCTAssertTrue(shares.isEmpty)
        let createdShare = try await api.createShare(sessionKey: "b1")
        XCTAssertEqual(createdShare.id, "sh_1")
        try await api.deleteShare(id: "sh_1")
        let listing = try await api.listDirectory(path: "/tmp")
        XCTAssertEqual(listing.path, "/tmp")
        let file = try await api.readFile(path: "/tmp/a.txt")
        XCTAssertEqual(file.content, "hello")
        try await api.writeFile(path: "/tmp/a.txt", content: "world")
        try await api.makeDirectory(path: "/tmp/newdir")
        try await api.deletePath(path: "/tmp/newdir")
        let ncfg = try await api.notifyConfig()
        XCTAssertTrue(ncfg.enabled)
        _ = try await api.updateNotifyConfig(ncfg)
        try await api.setClientLabel("MacBook Pro")
        let st = try await api.serverStatus()
        XCTAssertEqual(st.pid, 1)
        let ver = try await api.serverVersion()
        XCTAssertEqual(ver.rexVersion, "2.1.0")
    }
}

private final class MockDaemonURLProtocol: URLProtocol, @unchecked Sendable {
    nonisolated(unsafe) static var handler: ((URLRequest) -> (Int, String))?

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        guard let handler = Self.handler, let url = request.url else {
            client?.urlProtocol(self, didFailWithError: URLError(.badURL))
            return
        }
        let (status, body) = handler(request)
        let resp = HTTPURLResponse(
            url: url,
            statusCode: status,
            httpVersion: "HTTP/1.1",
            headerFields: ["Content-Type": "application/json"]
        )!
        client?.urlProtocol(self, didReceive: resp, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}
