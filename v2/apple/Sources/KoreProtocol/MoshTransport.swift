#if os(macOS)
import Foundation

public enum KoreMoshError: Error, Equatable, LocalizedError {
    case moshNotInstalled
    case launchFailed(String)

    public var errorDescription: String? {
        switch self {
        case .moshNotInstalled:
            return "Mosh is not installed on this Mac (install with `brew install mosh`)."
        case .launchFailed(let msg):
            return "Failed to start mosh transport: \(msg)"
        }
    }
}

/// macOS `mosh://` transport helper.
///
/// Locates `mosh` / `mosh-client`, builds deterministic CLI arguments matching `kore-proto`'s
/// `MoshSpec`, and provides an SSH control-plane tunnel (`KoreSSHTunnel`) so a `mosh://` host
/// integrates seamlessly into Kore's object-model workspace while optionally bootstrapping a
/// local `mosh` session for resilient UDP roaming.
public final class KoreMoshTransport: @unchecked Sendable {
    public let spec: KoreEndpointSpec.MoshSpec
    public let moshExecutablePath: String?

    private let lock = NSLock()
    private var controlTunnel: KoreSSHTunnel?
    private var moshProcess: Process?

    public init(spec: KoreEndpointSpec.MoshSpec, moshExecutablePath: String? = nil) {
        self.spec = spec
        self.moshExecutablePath = moshExecutablePath ?? Self.locateMoshBinary()
    }

    deinit {
        stop()
    }

    public static func locateMoshBinary(searchPaths: [String] = [
        "/opt/homebrew/bin/mosh",
        "/usr/local/bin/mosh",
        "/usr/bin/mosh",
    ]) -> String? {
        let fm = FileManager.default
        for candidate in searchPaths where fm.isExecutableFile(atPath: candidate) {
            return candidate
        }
        if let pathEnv = ProcessInfo.processInfo.environment["PATH"] {
            for dir in pathEnv.split(separator: ":") {
                let candidate = "\(dir)/mosh"
                if fm.isExecutableFile(atPath: candidate) { return candidate }
            }
        }
        return nil
    }

    /// Deterministic `mosh` CLI arguments for connecting to `spec`.
    public static func buildArguments(spec: KoreEndpointSpec.MoshSpec) -> [String] {
        var args: [String] = []
        if let udpPort = spec.udpPort, !udpPort.isEmpty {
            args += ["--port=\(udpPort)"]
        }
        var sshParts = ["ssh"]
        if let sshPort = spec.sshPort {
            sshParts += ["-p", "\(sshPort)"]
        }
        if let identity = spec.identity, !identity.isEmpty {
            sshParts += ["-i", identity]
        }
        if sshParts.count > 1 {
            args += ["--ssh=\(sshParts.joined(separator: " "))"]
        }
        args.append(spec.targetSpec)
        if let block = spec.block, !block.isEmpty {
            args += ["--", "kore", "attach", block]
        }
        return args
    }

    /// Companion SSH tunnel specification used to drive Kore's object-model control plane
    /// for a `mosh://` host profile.
    public var sshControlSpec: KoreEndpointSpec.SshSpec {
        KoreEndpointSpec.SshSpec(
            user: spec.user,
            host: spec.host,
            sshPort: spec.sshPort,
            remoteSocket: nil,
            remotePort: nil,
            identity: spec.identity
        )
    }

    /// Starts the control-plane tunnel for a `mosh://` host after verifying `mosh` is installed
    /// (or returning a clear diagnostic if missing).
    public func startControlPlane(timeout: TimeInterval = 15, scheme: String = "http") async throws -> URL {
        guard moshExecutablePath != nil else {
            throw KoreMoshError.moshNotInstalled
        }
        let tunnel = KoreSSHTunnel(spec: sshControlSpec)
        lock.withLock { self.controlTunnel = tunnel }
        do {
            return try await tunnel.start(timeout: timeout, scheme: scheme)
        } catch {
            lock.withLock { self.controlTunnel = nil }
            throw error
        }
    }

    /// Launches a standalone `mosh` client process (e.g. for direct roaming terminal attach).
    public func launchMoshClient() throws -> Process {
        guard let path = moshExecutablePath else {
            throw KoreMoshError.moshNotInstalled
        }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: path)
        proc.arguments = Self.buildArguments(spec: spec)
        do {
            try proc.run()
        } catch {
            throw KoreMoshError.launchFailed(error.localizedDescription)
        }
        lock.withLock { self.moshProcess = proc }
        return proc
    }

    public func stop() {
        let (tunnel, proc): (KoreSSHTunnel?, Process?) = lock.withLock {
            let t = controlTunnel
            let p = moshProcess
            controlTunnel = nil
            moshProcess = nil
            return (t, p)
        }
        tunnel?.stop()
        if let proc, proc.isRunning {
            proc.terminate()
        }
    }
}
#endif
