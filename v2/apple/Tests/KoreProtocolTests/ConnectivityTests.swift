import Foundation
import XCTest
@testable import KoreProtocol

final class ConnectivityTests: XCTestCase {
    // MARK: - KoreEndpointSpec

    func testEndpointSpecParsesAllTransportsAndRoundTrips() throws {
        let unix = try KoreEndpointSpec(parsing: "unix:///tmp/kore-v2-501/daemon.sock")
        XCTAssertEqual(unix.transportKind, .unix)
        XCTAssertEqual(unix.uriString, "unix:///tmp/kore-v2-501/daemon.sock")

        let fpHex = String(repeating: "ab", count: 32)
        let https = try KoreEndpointSpec(parsing: "https://studio.example.test:8198/proxy/?fp=SHA256:\(fpHex)")
        XCTAssertEqual(https.transportKind, .https)
        XCTAssertEqual(https.tlsPin?.canonical, "sha256:\(fpHex)")
        guard case .http(let httpSpec) = https else { return XCTFail("expected http spec") }
        XCTAssertEqual(httpSpec.baseURLString, "https://studio.example.test:8198/proxy")
        XCTAssertEqual(httpSpec.wsBaseURLString, "wss://studio.example.test:8198/proxy")

        let wss = try KoreEndpointSpec(parsing: "wss://[::1]:8198")
        XCTAssertEqual(wss.transportKind, .https)
        guard case .http(let v6Spec) = wss else { return XCTFail("expected http spec") }
        XCTAssertEqual(v6Spec.host, "::1")
        XCTAssertEqual(v6Spec.baseURLString, "https://[::1]:8198")

        let ssh = try KoreEndpointSpec(
            parsing: "ssh://alice@192.0.2.10:2222?socket=%2Ftmp%2Fkore%2Fdaemon.sock&identity=%2Fkeys%2Fid_ed25519"
        )
        XCTAssertEqual(ssh.transportKind, .ssh)
        guard case .ssh(let sshSpec) = ssh else { return XCTFail("expected ssh spec") }
        XCTAssertEqual(sshSpec.user, "alice")
        XCTAssertEqual(sshSpec.host, "192.0.2.10")
        XCTAssertEqual(sshSpec.sshPort, 2222)
        XCTAssertEqual(sshSpec.remoteSocket, "/tmp/kore/daemon.sock")
        XCTAssertEqual(sshSpec.identity, "/keys/id_ed25519")
        XCTAssertEqual(try KoreEndpointSpec(parsing: ssh.uriString), ssh)

        let mosh = try KoreEndpointSpec(
            parsing: "mosh://bob@host.example.test:2200?udp_port=60000:60010&block=work"
        )
        XCTAssertEqual(mosh.transportKind, .mosh)
        guard case .mosh(let moshSpec) = mosh else { return XCTFail("expected mosh spec") }
        XCTAssertEqual(moshSpec.user, "bob")
        XCTAssertEqual(moshSpec.host, "host.example.test")
        XCTAssertEqual(moshSpec.sshPort, 2200)
        XCTAssertEqual(moshSpec.udpPort, "60000:60010")
        XCTAssertEqual(moshSpec.block, "work")
        XCTAssertEqual(try KoreEndpointSpec(parsing: mosh.uriString), mosh)
    }

    func testEndpointSpecRejectsInjectionAndInvalidConfigs() {
        let invalid = [
            "",
            "ftp://example.test",
            "https://user:pass@example.test",
            "http://example.test?fp=sha256:\(String(repeating: "00", count: 32))",
            "ssh://-oProxyCommand=evil@host",
            "ssh://-badhost",
            "ssh://host?socket=/tmp/a.sock&port=8198",
            "mosh://-badhost",
            "mosh://host?udp_port=60010:60000",
            "unix://relative/path.sock",
        ]
        for raw in invalid {
            XCTAssertThrowsError(try KoreEndpointSpec(parsing: raw), "expected failure for \(raw)")
        }
    }

    // MARK: - TLS Pinning & DER SPKI Verification

    func testTLSPinFormatsAndDERCertAndSPKIVerification() throws {
        let colonHex = Array(repeating: "AB", count: 32).joined(separator: ":")
        let pin1 = try KoreTLSPin(parsing: "sha256:\(colonHex)")
        XCTAssertEqual(pin1.canonical, "sha256:\(String(repeating: "ab", count: 32))")
        let pin2 = try KoreTLSPin(parsing: "spki-sha256:\(colonHex)")
        XCTAssertEqual(pin2.canonical, "spki-sha256:\(String(repeating: "ab", count: 32))")
        XCTAssertThrowsError(try KoreTLSPin(parsing: "md5:aabb"))
        XCTAssertThrowsError(try KoreTLSPin(parsing: "sha256:short"))

        // Build minimal RFC 5280 DER X.509 v3 certificate containing a known SPKI TLV.
        func derTLV(_ tag: UInt8, _ body: [UInt8]) -> [UInt8] {
            var out = [tag]
            if body.count < 128 {
                out.append(UInt8(body.count))
            } else {
                out.append(0x82)
                out.append(UInt8((body.count >> 8) & 0xFF))
                out.append(UInt8(body.count & 0xFF))
            }
            out.append(contentsOf: body)
            return out
        }

        let spkiBytes = derTLV(0x30, [0x03, 0x04, 0x00, 0x04, 0x11, 0x22])
        var tbsBody: [UInt8] = []
        tbsBody += derTLV(0xA0, [0x02, 0x01, 0x02]) // v3
        tbsBody += derTLV(0x02, [0x01])             // serial
        tbsBody += derTLV(0x30, [])                 // sigAlg
        tbsBody += derTLV(0x30, [])                 // issuer
        tbsBody += derTLV(0x30, [])                 // validity
        tbsBody += derTLV(0x30, [])                 // subject
        tbsBody += spkiBytes                        // SPKI
        let tbs = derTLV(0x30, tbsBody)
        let certDER = Data(derTLV(0x30, tbs + derTLV(0x30, []) + derTLV(0x03, [0x00])))
        let otherDER = Data(derTLV(0x30, tbs + derTLV(0x30, []) + derTLV(0x03, [0x00, 0xFF])))

        XCTAssertEqual(KoreTLSVerifier.extractSPKIDER(from: certDER), Data(spkiBytes))

        let certPin = try KoreTLSPin(parsing: KoreTLSVerifier.certificateFingerprint(der: certDER))
        let spkiPin = try KoreTLSPin(parsing: XCTUnwrap(KoreTLSVerifier.spkiFingerprint(der: certDER)))

        XCTAssertTrue(KoreTLSVerifier.matches(certificateDER: certDER, pin: certPin))
        XCTAssertTrue(KoreTLSVerifier.matches(certificateDER: certDER, pin: spkiPin))
        XCTAssertFalse(KoreTLSVerifier.matches(certificateDER: otherDER, pin: certPin))
        // Same SPKI key with a rotated/different certificate signature still matches SPKI pin!
        XCTAssertTrue(KoreTLSVerifier.matches(certificateDER: otherDER, pin: spkiPin))

        let wrongPin = try KoreTLSPin(parsing: "sha256:\(String(repeating: "00", count: 32))")
        XCTAssertFalse(KoreTLSVerifier.matches(certificateDER: certDER, pin: wrongPin))

        // Delegate builds a configured URLSession cleanly.
        let delegate = KoreTLSDelegate(pin: certPin)
        let session = delegate.makeSession()
        XCTAssertTrue(session.delegate === delegate)
        session.finishTasksAndInvalidate()
    }

    // MARK: - kore://pair Parsing & Claim Flow

    func testPairingURIRoundTripAndValidation() throws {
        let fp = "sha256:\(String(repeating: "cd", count: 32))"
        let original = KorePairingURI(
            host: "studio-01",
            addrs: ["https://192.0.2.10:8198", "ssh://alice@192.0.2.10"],
            code: "Xq3vR8pL2mN0aB7cD4eF99",
            fp: fp,
            name: "Studio",
            transport: .https,
            exp: 1800000000
        )
        let encoded = original.uriString
        XCTAssertTrue(encoded.hasPrefix("kore://pair?"))
        let parsed = try KorePairingURI(parsing: encoded)
        XCTAssertEqual(parsed, original)
        XCTAssertEqual(parsed.tlsPin?.canonical, fp)

        XCTAssertThrowsError(try KorePairingURI(parsing: "https://example.test"))
        XCTAssertThrowsError(try KorePairingURI(parsing: "kore://pair?code=abcdef123456"))
        XCTAssertThrowsError(try KorePairingURI(parsing: "kore://pair?addrs=https://192.0.2.10:8198"))
        XCTAssertThrowsError(try KorePairingURI(parsing: "kore://pair?addrs=https://192.0.2.10:8198&code=abcdef123456&fp=bad"))
    }

    func testPairingClientClaimsWithFallbackAndPinsTLS() async throws {
        let fp = "sha256:\(String(repeating: "ef", count: 32))"
        let uri = KorePairingURI(
            host: "studio-01",
            addrs: ["ssh://alice@192.0.2.10", "https://192.0.2.10:8198", "https://192.0.2.11:8198"],
            code: "ValidPairCode1234567890",
            fp: fp,
            name: "Studio",
            transport: .https
        )

        final class Recorder: @unchecked Sendable {
            var attemptedURLs: [String] = []
            var pins: [String?] = []
        }
        let recorder = Recorder()

        let client = KorePairingClient { request, pin in
            let urlStr = request.url?.absoluteString ?? ""
            recorder.attemptedURLs.append(urlStr)
            recorder.pins.append(pin?.canonical)
            if urlStr.contains("192.0.2.10") {
                throw URLError(.cannotConnectToHost)
            }
            let body = try JSONSerialization.data(withJSONObject: [
                "ok": true,
                "token": "kore_c_scoped_token_xyz",
                "token_id": "dev_abc123",
                "scope": ["terminal", "layout", "fs"],
                "host_id": "studio-01",
                "label": "Studio",
                "endpoints": ["https://192.0.2.11:8198", "ssh://alice@192.0.2.10"],
                "tls_fingerprint": fp,
            ])
            let resp = HTTPURLResponse(
                url: request.url!,
                statusCode: 200,
                httpVersion: "HTTP/1.1",
                headerFields: ["Content-Type": "application/json"]
            )!
            return (body, resp)
        }

        let result = try await client.claimPairing(uri: uri, deviceName: "Test Mac", clientKind: "macos")
        XCTAssertEqual(recorder.attemptedURLs, [
            "https://192.0.2.10:8198/api/v2/pair/claim",
            "https://192.0.2.11:8198/api/v2/pair/claim",
        ])
        XCTAssertEqual(recorder.pins, [fp, fp])
        XCTAssertEqual(result.token, "kore_c_scoped_token_xyz")
        XCTAssertEqual(result.tokenID, "dev_abc123")
        XCTAssertEqual(result.matchedAddress, "https://192.0.2.11:8198")
        XCTAssertEqual(result.profile.label, "Studio")
        XCTAssertEqual(result.profile.tlsFingerprint, fp)
        XCTAssertEqual(result.profile.hostID, "studio-01")
    }

    func testPairingClientSurfacesRateLimitAndInvalidCodeRejections() async throws {
        let uri = KorePairingURI(addrs: ["https://192.0.2.10:8198"], code: "ExpiredCode12345")
        let client = KorePairingClient { request, _ in
            let body = Data(#"{"ok":false,"error":"too many failed pairing attempts"}"#.utf8)
            let resp = HTTPURLResponse(url: request.url!, statusCode: 429, httpVersion: nil, headerFields: nil)!
            return (body, resp)
        }
        do {
            _ = try await client.claimPairing(uri: uri)
            XCTFail("expected 429 rejection")
        } catch let err as KorePairingError {
            XCTAssertEqual(err, .serverRejected(status: 429, message: "too many failed pairing attempts"))
        }
    }

    // MARK: - HostStore Persistence & Keychain Isolation

    func testHostStorePersistsMetadataAndSeparatesTokensInKeychain() throws {
        let suiteName = "com.kore.tests.hoststore.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let keychain = KoreInMemoryKeychainStore()
        let store = KoreHostStore(defaults: defaults, keychain: keychain)

        let fp = "sha256:\(String(repeating: "12", count: 32))"
        let studio = try store.upsert(
            KoreHostProfile(
                label: "Studio",
                endpoints: ["https://192.0.2.10:8198?fp=\(fp)", "ssh://alice@192.0.2.10"],
                hostID: "studio-1",
                isDefault: true
            ),
            token: "kore_c_super_secret_token"
        )
        let moshBox = try store.upsert(
            KoreHostProfile(
                label: "FieldBox",
                endpoints: ["mosh://bob@192.0.2.20:2222?udp_port=60000:60010"],
                isDefault: false
            ),
            token: nil
        )

        // Verify token is stored ONLY in Keychain and NEVER serialized into UserDefaults.
        XCTAssertEqual(try store.token(forHostID: studio.id), "kore_c_super_secret_token")
        let rawDefaultsData = try XCTUnwrap(defaults.data(forKey: KoreHostStore.defaultStorageKey))
        let rawDefaultsText = String(decoding: rawDefaultsData, as: UTF8.self)
        XCTAssertFalse(rawDefaultsText.contains("kore_c_super_secret_token"))

        // Reload with a new store instance pointing to the same UserDefaults + Keychain.
        let reloaded = KoreHostStore(defaults: defaults, keychain: keychain)
        XCTAssertEqual(reloaded.list().count, 2)
        XCTAssertEqual(reloaded.host(label: "studio")?.id, studio.id)
        XCTAssertEqual(reloaded.host(label: "STUDIO")?.tlsFingerprint, fp)
        XCTAssertEqual(reloaded.defaultHost()?.id, studio.id)

        // Duplicate label (case-insensitive) is rejected.
        XCTAssertThrowsError(try reloaded.upsert(
            KoreHostProfile(label: "studio", endpoints: ["http://127.0.0.1:8198"])
        ))

        // Switch default & markConnected
        try reloaded.setDefault(id: moshBox.id)
        XCTAssertEqual(reloaded.defaultHost()?.id, moshBox.id)
        let now = Date()
        try reloaded.markConnected(id: studio.id, at: now)
        XCTAssertNotNil(reloaded.host(id: studio.id)?.lastConnectedAt)

        // Remove host also deletes its Keychain token.
        try reloaded.remove(id: studio.id)
        XCTAssertNil(reloaded.host(id: studio.id))
        XCTAssertNil(try reloaded.token(forHostID: studio.id))
        XCTAssertEqual(keychain.count, 0)
    }

    func testLocalFileHostStoreEnforces0600PermissionsAndMigratesCLIProfiles() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("kore-hoststore-test-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let storeDir = tmpDir.appendingPathComponent("AppSupport/Kore", isDirectory: true)
        let storeFile = storeDir.appendingPathComponent("hosts.json", isDirectory: false)
        let cliFile = tmpDir.appendingPathComponent("cli/hosts.json", isDirectory: false)
        try FileManager.default.createDirectory(at: cliFile.deletingLastPathComponent(), withIntermediateDirectories: true)

        // Seed a CLI hosts.json matching ~/.config/kore/hosts.json schema.
        let cliJSON = """
        {
          "hosts": [
            {
              "id": "host:cli-node-1",
              "alias": "dev-node-v2",
              "url": "http://198.51.100.205:8298",
              "endpoints": ["http://198.51.100.205:8298"],
              "updated_at": "2026-12-20T07:25:05Z",
              "token": "kore_cli_secret_token",
              "default": true
            }
          ]
        }
        """
        try Data(cliJSON.utf8).write(to: cliFile)

        // Seed a legacy UserDefaults profile matching the same endpoint (without Keychain!).
        let suiteName = "com.kore.tests.legacy.\(UUID().uuidString)"
        let legacyDefaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { legacyDefaults.removePersistentDomain(forName: suiteName) }
        let legacyProfile = KoreHostProfile(
            id: "host:legacy-1",
            label: "LegacyBox",
            endpoints: ["http://198.51.100.205:8298"],
            isDefault: true
        )
        let encodedLegacy = try JSONEncoder().encode([legacyProfile])
        legacyDefaults.set(encodedLegacy, forKey: KoreHostStore.defaultStorageKey)

        // Initialize file-backed store: migrates legacy profile + hydrates token from CLI JSON.
        let store = KoreHostStore(
            fileURL: storeFile,
            cliHostsURL: cliFile,
            legacyDefaults: legacyDefaults
        )
        XCTAssertEqual(store.storageFileURL, storeFile)
        XCTAssertEqual(store.list().count, 1)
        XCTAssertEqual(store.host(id: "host:legacy-1")?.label, "LegacyBox")
        XCTAssertEqual(try store.token(forHostID: "host:legacy-1"), "kore_cli_secret_token")

        // Verify strict POSIX 0600 file permissions and 0700 directory permissions.
        let fileAttrs = try FileManager.default.attributesOfItem(atPath: storeFile.path)
        let filePerms = (fileAttrs[.posixPermissions] as? NSNumber)?.intValue
        XCTAssertEqual(filePerms, 0o600, "hosts.json must be 0600 owner-only")

        let dirAttrs = try FileManager.default.attributesOfItem(atPath: storeDir.path)
        let dirPerms = (dirAttrs[.posixPermissions] as? NSNumber)?.intValue
        XCTAssertEqual(dirPerms, 0o700, "Application Support/Kore directory must be 0700")

        // Upsert an additional host and verify persistence across reload.
        let added = try store.upsert(
            KoreHostProfile(label: "Prod", endpoints: ["https://192.0.2.50:8443"]),
            token: "kore_prod_tok"
        )
        let reloaded = KoreHostStore(fileURL: storeFile, cliHostsURL: cliFile, legacyDefaults: legacyDefaults)
        XCTAssertEqual(reloaded.list().count, 2)
        XCTAssertEqual(try reloaded.token(forHostID: added.id), "kore_prod_tok")

        // Deleting a CLI-imported host must not resurrect it on the next launch.
        try reloaded.remove(id: "host:legacy-1")
        let afterDelete = KoreHostStore(fileURL: storeFile, cliHostsURL: cliFile, legacyDefaults: legacyDefaults)
        XCTAssertEqual(afterDelete.list().map(\.id), [added.id])
    }

    #if os(macOS)
    func testMacOSDefaultHostStoreUsesLocalFileInsteadOfKeychain() throws {
        let suite = "com.kore.tests.macfile.\(UUID().uuidString)"
        let store = KoreHostStore(keychainService: suite)
        defer {
            if let url = store.storageFileURL {
                try? FileManager.default.removeItem(at: url)
            }
        }
        let url = try XCTUnwrap(store.storageFileURL)
        let saved = try store.upsert(
            KoreHostProfile(label: "LocalNoKeychain", endpoints: ["http://127.0.0.1:8198"]),
            token: "tok_no_keychain"
        )
        XCTAssertEqual(try store.token(forHostID: saved.id), "tok_no_keychain")
        let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        XCTAssertEqual((attrs[.posixPermissions] as? NSNumber)?.intValue, 0o600)
    }
    #endif

    // MARK: - macOS SSH Tunnel Arguments

    #if os(macOS)
    func testSSHTunnelBuildsHardenedArgumentsForUDSAndTCP() throws {
        guard case .ssh(let udsSpec) = try KoreEndpointSpec(
            parsing: "ssh://alice@192.0.2.10:2222?socket=%2Ftmp%2Fkore%2Fdaemon.sock&identity=%2Fkeys%2Fid_ed25519"
        ) else { return XCTFail("expected ssh") }

        let tcpArgs = KoreSSHTunnel.buildArguments(spec: udsSpec, bind: .tcp(port: 41234))
        XCTAssertTrue(tcpArgs.contains("-N"))
        XCTAssertTrue(tcpArgs.contains("BatchMode=yes"))
        XCTAssertTrue(tcpArgs.contains("ExitOnForwardFailure=yes"))
        XCTAssertTrue(tcpArgs.contains("ServerAliveInterval=15"))
        XCTAssertTrue(tcpArgs.contains("127.0.0.1:41234:/tmp/kore/daemon.sock"))
        XCTAssertTrue(tcpArgs.contains("-p"))
        XCTAssertTrue(tcpArgs.contains("2222"))
        XCTAssertTrue(tcpArgs.contains("-i"))
        XCTAssertTrue(tcpArgs.contains("/keys/id_ed25519"))
        XCTAssertEqual(tcpArgs.last, "alice@192.0.2.10")

        let udsArgs = KoreSSHTunnel.buildArguments(spec: udsSpec, bind: .unix(path: "/tmp/kore-ssh/local.sock"))
        XCTAssertTrue(udsArgs.contains("StreamLocalBindUnlink=yes"))
        XCTAssertTrue(udsArgs.contains("/tmp/kore-ssh/local.sock:/tmp/kore/daemon.sock"))
    }
    #endif
}
