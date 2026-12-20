import Foundation

/// An unrecognized SSH server host key returned when OpenSSH rejects a first-time host.
public struct KoreSSHHostKeyChallenge: Sendable, Equatable, Hashable {
    public let host: String
    public let port: UInt16
    public let keyType: String
    public let fingerprint: String
    public let rawKnownHostsLine: String

    public init(host: String, port: UInt16, keyType: String, fingerprint: String, rawKnownHostsLine: String) {
        self.host = host
        self.port = port
        self.keyType = keyType
        self.fingerprint = fingerprint
        self.rawKnownHostsLine = rawKnownHostsLine
    }
}

#if os(macOS)
import Darwin

public enum KoreSSHForwardBind: Sendable, Equatable {
    case tcp(port: UInt16)
    case unix(path: String)
}

public enum KoreSSHTunnelError: Error, Equatable, LocalizedError {
    case alreadyStarted
    case portAllocationFailed
    case sshExitedEarly(status: Int32, stderr: String)
    case unknownHostKey(KoreSSHHostKeyChallenge)
    case timedOut(stderr: String)
    case launchFailed(String)

    public var errorDescription: String? {
        switch self {
        case .alreadyStarted: return "SSH tunnel is already running"
        case .portAllocationFailed: return "could not allocate an ephemeral local TCP port"
        case .sshExitedEarly(let status, let err):
            return err.isEmpty ? "ssh exited with status \(status)" : "ssh failed (\(status)): \(err)"
        case .unknownHostKey(let challenge):
            return "Unknown SSH host key for \(challenge.host) (\(challenge.keyType) \(challenge.fingerprint))"
        case .timedOut(let err):
            return err.isEmpty ? "timed out waiting for ssh tunnel" : "timed out waiting for ssh tunnel: \(err)"
        case .launchFailed(let msg): return "failed to launch ssh: \(msg)"
        }
    }
}

/// `Process`-based OpenSSH local tunnel wrapper for macOS `ssh://` Kore endpoints.
public final class KoreSSHTunnel: @unchecked Sendable {
    public static let defaultRemotePort: UInt16 = 8198

    public let spec: KoreEndpointSpec.SshSpec
    public let sshExecutablePath: String

    private let lock = NSLock()
    private var process: Process?
    private var localBind: KoreSSHForwardBind?
    private var stderrBuffer = Data()

    public init(spec: KoreEndpointSpec.SshSpec, sshExecutablePath: String = "/usr/bin/ssh") {
        self.spec = spec
        self.sshExecutablePath = sshExecutablePath
    }

    deinit {
        stop()
    }

    /// Pure deterministic OpenSSH argument builder (unit-tested directly without spawning ssh).
    public static func buildArguments(spec: KoreEndpointSpec.SshSpec, bind: KoreSSHForwardBind) -> [String] {
        var args = [
            "-N",
            "-T",
            "-o", "BatchMode=yes",
            "-o", "ExitOnForwardFailure=yes",
            "-o", "ServerAliveInterval=15",
            "-o", "ServerAliveCountMax=3",
        ]
        if case .unix = bind {
            args += ["-o", "StreamLocalBindUnlink=yes"]
        }
        if let port = spec.sshPort {
            args += ["-p", "\(port)"]
        }
        if let identity = spec.identity {
            args += ["-i", identity]
        }

        let forward: String
        switch (bind, spec.remoteSocket) {
        case (.unix(let localSock), .some(let remoteSock)):
            forward = "\(localSock):\(remoteSock)"
        case (.unix(let localSock), .none):
            let rport = spec.remotePort ?? defaultRemotePort
            forward = "\(localSock):127.0.0.1:\(rport)"
        case (.tcp(let localPort), .some(let remoteSock)):
            forward = "127.0.0.1:\(localPort):\(remoteSock)"
        case (.tcp(let localPort), .none):
            let rport = spec.remotePort ?? defaultRemotePort
            forward = "127.0.0.1:\(localPort):127.0.0.1:\(rport)"
        }
        args += ["-L", forward, "--", spec.targetSpec]
        return args
    }

    /// Spawn OpenSSH forwarding to a local ephemeral TCP port on `127.0.0.1` and wait until ready.
    /// Note: Even when the remote endpoint is a Unix socket (`?socket=...`), forwarding to a local
    /// loopback TCP port lets `URLSession` / `KoreEndpoint` speak HTTP/WS directly over it on macOS.
    public func start(timeout: TimeInterval = 10, scheme: String = "http") async throws -> URL {
        let alreadyRunning = lock.withLock { process != nil }
        if alreadyRunning {
            throw KoreSSHTunnelError.alreadyStarted
        }

        let localPort = try Self.allocateEphemeralLoopbackPort()
        let bind = KoreSSHForwardBind.tcp(port: localPort)
        let args = Self.buildArguments(spec: spec, bind: bind)

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: sshExecutablePath)
        proc.arguments = args
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        let errPipe = Pipe()
        proc.standardError = errPipe

        errPipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            guard !chunk.isEmpty, let self else { return }
            self.lock.withLock { self.stderrBuffer.append(chunk) }
        }

        do {
            try proc.run()
        } catch {
            errPipe.fileHandleForReading.readabilityHandler = nil
            throw KoreSSHTunnelError.launchFailed(error.localizedDescription)
        }

        lock.withLock {
            self.process = proc
            self.localBind = bind
        }

        let deadline = Date().addingTimeInterval(max(0.2, timeout))
        while Date() < deadline {
            if Self.canConnectLoopbackTCP(port: localPort) {
                guard let url = URL(string: "\(scheme)://127.0.0.1:\(localPort)") else {
                    stop()
                    throw KoreSSHTunnelError.portAllocationFailed
                }
                return url
            }
            if !proc.isRunning {
                let errText = currentStderr()
                stop()
                if Self.isUnknownHostKeyError(errText),
                   let challenge = Self.scanHostKey(host: spec.host, port: spec.sshPort ?? 22) {
                    throw KoreSSHTunnelError.unknownHostKey(challenge)
                }
                throw KoreSSHTunnelError.sshExitedEarly(status: proc.terminationStatus, stderr: errText)
            }
            try await Task.sleep(nanoseconds: 25_000_000)
        }

        let errText = currentStderr()
        stop()
        throw KoreSSHTunnelError.timedOut(stderr: errText)
    }

    public func stop() {
        lock.lock()
        let proc = process
        let bind = localBind
        process = nil
        localBind = nil
        lock.unlock()

        if let proc {
            if let pipe = proc.standardError as? Pipe {
                pipe.fileHandleForReading.readabilityHandler = nil
            }
            if proc.isRunning {
                proc.terminate()
                proc.waitUntilExit()
            }
        }
        if case .unix(let path) = bind {
            try? FileManager.default.removeItem(atPath: path)
        }
    }

    public var isRunning: Bool {
        lock.lock(); defer { lock.unlock() }
        return process?.isRunning ?? false
    }

    /// Returns true when OpenSSH stderr indicates an unverified/unknown host key
    /// (as opposed to a changed/MITM key, which displays `REMOTE HOST IDENTIFICATION HAS CHANGED`).
    public static func isUnknownHostKeyError(_ stderr: String) -> Bool {
        let lower = stderr.lowercased()
        if lower.contains("remote host identification has changed") || lower.contains("offending ") {
            return false
        }
        return lower.contains("host key verification failed")
            || lower.contains("authenticity of host")
            || lower.contains("are you sure you want to continue connecting")
    }

    /// Probes the remote SSH server's public host key and SHA-256 fingerprint using `ssh-keyscan` + `ssh-keygen`.
    public static func scanHostKey(host: String, port: UInt16 = 22) -> KoreSSHHostKeyChallenge? {
        guard !host.isEmpty, !host.hasPrefix("-") else { return nil }
        let scan = Process()
        scan.executableURL = URL(fileURLWithPath: "/usr/bin/ssh-keyscan")
        scan.arguments = ["-T", "5", "-p", "\(port)", "-t", "ed25519,ecdsa,rsa", host]
        let outPipe = Pipe()
        scan.standardOutput = outPipe
        scan.standardError = FileHandle.nullDevice
        do {
            try scan.run()
            scan.waitUntilExit()
        } catch {
            return nil
        }
        let keyData = outPipe.fileHandleForReading.readDataToEndOfFile()
        guard let output = String(data: keyData, encoding: .utf8) else { return nil }
        let lines = output.split(separator: "\n")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty && !$0.hasPrefix("#") }
        guard let chosenLine = lines.first else { return nil }
        let fields = chosenLine.split(separator: " ")
        let keyType = fields.count >= 2 ? String(fields[1]) : "ssh"

        // Compute SHA-256 fingerprint via `ssh-keygen -lf -`
        let kg = Process()
        kg.executableURL = URL(fileURLWithPath: "/usr/bin/ssh-keygen")
        kg.arguments = ["-E", "sha256", "-lf", "-"]
        let inPipe = Pipe()
        let fpOutPipe = Pipe()
        kg.standardInput = inPipe
        kg.standardOutput = fpOutPipe
        kg.standardError = FileHandle.nullDevice
        do {
            try kg.run()
            inPipe.fileHandleForWriting.write(Data((chosenLine + "\n").utf8))
            inPipe.fileHandleForWriting.closeFile()
            kg.waitUntilExit()
        } catch {
            return nil
        }
        let fpData = fpOutPipe.fileHandleForReading.readDataToEndOfFile()
        let fpOutput = String(data: fpData, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let fpTokens = fpOutput.split(separator: " ")
        let fingerprint = fpTokens.count >= 2 ? String(fpTokens[1]) : fpOutput
        guard !fingerprint.isEmpty else { return nil }
        return KoreSSHHostKeyChallenge(
            host: host,
            port: port,
            keyType: keyType,
            fingerprint: fingerprint,
            rawKnownHostsLine: chosenLine
        )
    }

    /// Appends a user-approved host key line to `~/.ssh/known_hosts` (or a custom path for tests).
    public static func acceptHostKey(_ challenge: KoreSSHHostKeyChallenge, knownHostsPath: String? = nil) throws {
        let targetPath = knownHostsPath ?? (NSHomeDirectory() + "/.ssh/known_hosts")
        let targetURL = URL(fileURLWithPath: targetPath)
        let dirURL = targetURL.deletingLastPathComponent()
        let fm = FileManager.default
        if !fm.fileExists(atPath: dirURL.path) {
            try fm.createDirectory(at: dirURL, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
        let existing = (try? String(contentsOf: targetURL, encoding: .utf8)) ?? ""
        let line = challenge.rawKnownHostsLine.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !line.isEmpty else { return }
        if existing.split(separator: "\n").contains(where: { $0.trimmingCharacters(in: .whitespacesAndNewlines) == line }) {
            return
        }
        let prefix = existing.isEmpty || existing.hasSuffix("\n") ? existing : existing + "\n"
        let updated = prefix + line + "\n"
        try updated.write(to: targetURL, atomically: true, encoding: .utf8)
        try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: targetURL.path)
    }

    private func currentStderr() -> String {
        lock.lock(); defer { lock.unlock() }
        return String(data: stderrBuffer, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }

    private static func allocateEphemeralLoopbackPort() throws -> UInt16 {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw KoreSSHTunnelError.portAllocationFailed }
        defer { Darwin.close(fd) }

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = 0
        addr.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))

        let bindRC = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard bindRC == 0 else { throw KoreSSHTunnelError.portAllocationFailed }

        var bound = sockaddr_in()
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        let nameRC = withUnsafeMutablePointer(to: &bound) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.getsockname(fd, sa, &len)
            }
        }
        guard nameRC == 0 else { throw KoreSSHTunnelError.portAllocationFailed }
        return UInt16(bigEndian: bound.sin_port)
    }

    private static func canConnectLoopbackTCP(port: UInt16) -> Bool {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }
        defer { Darwin.close(fd) }

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        addr.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))

        let rc = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.connect(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        return rc == 0
    }
}
#endif
