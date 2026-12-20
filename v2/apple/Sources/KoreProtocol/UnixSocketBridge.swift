#if os(macOS)
import Foundation
import Darwin

public enum KoreUnixSocketBridgeError: Error, Equatable, LocalizedError {
    case alreadyStarted
    case invalidPath(String)
    case socketNotReachable(String)
    case listenerFailed(Int32)

    public var errorDescription: String? {
        switch self {
        case .alreadyStarted:
            return "Unix socket bridge is already running"
        case .invalidPath(let path):
            return "Invalid Unix domain socket path: \(path)"
        case .socketNotReachable(let path):
            return "Cannot connect to Unix domain socket at \(path)"
        case .listenerFailed(let code):
            return "Failed to bind local loopback bridge (errno \(code))"
        }
    }
}

/// Local macOS `unix://` transport bridge: opens an ephemeral `127.0.0.1` TCP listener
/// and proxies each accepted HTTP/WebSocket connection bidirectionally to a local
/// `AF_UNIX` `SOCK_STREAM` socket so `URLSession` & `KoreEndpoint` speak directly
/// to a local Kore daemon over UDS without needing TCP exposure.
public final class KoreUnixSocketBridge: @unchecked Sendable {
    public let socketPath: String

    private let lock = NSLock()
    private var listenFD: Int32 = -1
    private var activeFDs: Set<Int32> = []
    private var acceptSource: DispatchSourceRead?
    private let queue = DispatchQueue(label: "com.kore.unix-socket-bridge", attributes: .concurrent)

    public init(socketPath: String) {
        self.socketPath = (socketPath as NSString).expandingTildeInPath
    }

    deinit {
        stop()
    }

    public var isRunning: Bool {
        lock.lock(); defer { lock.unlock() }
        return listenFD >= 0
    }

    /// Probes the Unix socket, binds an ephemeral loopback TCP listener, and returns `http://127.0.0.1:<port>`.
    public func start() throws -> URL {
        guard socketPath.hasPrefix("/"), socketPath.utf8.count < 104 else {
            throw KoreUnixSocketBridgeError.invalidPath(socketPath)
        }
        let already = lock.withLock { listenFD >= 0 }
        if already { throw KoreUnixSocketBridgeError.alreadyStarted }

        // Verify the Unix socket is alive before spinning up the bridge.
        let probeFD = try Self.connectUnixSocket(path: socketPath)
        Darwin.close(probeFD)

        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw KoreUnixSocketBridgeError.listenerFailed(errno) }

        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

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
        guard bindRC == 0, Darwin.listen(fd, 64) == 0 else {
            let err = errno
            Darwin.close(fd)
            throw KoreUnixSocketBridgeError.listenerFailed(err)
        }

        var bound = sockaddr_in()
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        let nameRC = withUnsafeMutablePointer(to: &bound) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.getsockname(fd, sa, &len)
            }
        }
        guard nameRC == 0 else {
            let err = errno
            Darwin.close(fd)
            throw KoreUnixSocketBridgeError.listenerFailed(err)
        }
        let port = UInt16(bigEndian: bound.sin_port)

        let source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        source.setEventHandler { [weak self] in
            self?.acceptPendingClient(listenFD: fd)
        }
        source.setCancelHandler {
            Darwin.close(fd)
        }

        lock.withLock {
            self.listenFD = fd
            self.acceptSource = source
        }
        source.resume()

        guard let url = URL(string: "http://127.0.0.1:\(port)") else {
            stop()
            throw KoreUnixSocketBridgeError.listenerFailed(EINVAL)
        }
        return url
    }

    public func stop() {
        let (source, fds): (DispatchSourceRead?, [Int32]) = lock.withLock {
            let s = acceptSource
            acceptSource = nil
            listenFD = -1
            let copy = Array(activeFDs)
            activeFDs.removeAll()
            return (s, copy)
        }
        source?.cancel()
        for fd in fds {
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
        }
    }

    private func acceptPendingClient(listenFD: Int32) {
        var clientAddr = sockaddr_storage()
        var len = socklen_t(MemoryLayout<sockaddr_storage>.size)
        let clientFD = withUnsafeMutablePointer(to: &clientAddr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.accept(listenFD, sa, &len)
            }
        }
        guard clientFD >= 0 else { return }

        var one: Int32 = 1
        setsockopt(clientFD, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

        let unixFD: Int32
        do {
            unixFD = try Self.connectUnixSocket(path: socketPath)
        } catch {
            Darwin.close(clientFD)
            return
        }

        lock.withLock {
            activeFDs.insert(clientFD)
            activeFDs.insert(unixFD)
        }

        let group = DispatchGroup()
        group.enter()
        queue.async {
            Self.pump(from: clientFD, to: unixFD)
            Darwin.shutdown(unixFD, SHUT_WR)
            group.leave()
        }
        group.enter()
        queue.async {
            Self.pump(from: unixFD, to: clientFD)
            Darwin.shutdown(clientFD, SHUT_WR)
            group.leave()
        }
        group.notify(queue: queue) { [weak self] in
            self?.closePair(clientFD, unixFD)
        }
    }

    private func closePair(_ a: Int32, _ b: Int32) {
        let shouldCloseA = lock.withLock { activeFDs.remove(a) != nil }
        let shouldCloseB = lock.withLock { activeFDs.remove(b) != nil }
        if shouldCloseA { Darwin.close(a) }
        if shouldCloseB { Darwin.close(b) }
    }

    private static func pump(from src: Int32, to dst: Int32) {
        var buffer = [UInt8](repeating: 0, count: 16 * 1024)
        while true {
            let n = buffer.withUnsafeMutableBytes { raw in
                Darwin.read(src, raw.baseAddress, raw.count)
            }
            if n <= 0 {
                if n < 0 && errno == EINTR { continue }
                break
            }
            var written = 0
            while written < n {
                let w = buffer.withUnsafeBytes { raw in
                    Darwin.write(dst, raw.baseAddress!.advanced(by: written), n - written)
                }
                if w <= 0 {
                    if w < 0 && errno == EINTR { continue }
                    return
                }
                written += w
            }
        }
    }

    private static func connectUnixSocket(path: String) throws -> Int32 {
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw KoreUnixSocketBridgeError.socketNotReachable(path) }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let pathBytes = Array(path.utf8)
        let maxLen = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count < maxLen else {
            Darwin.close(fd)
            throw KoreUnixSocketBridgeError.invalidPath(path)
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            for (i, b) in pathBytes.enumerated() {
                raw[i] = b
            }
            raw[pathBytes.count] = 0
        }
        let rc = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.connect(fd, sa, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard rc == 0 else {
            Darwin.close(fd)
            throw KoreUnixSocketBridgeError.socketNotReachable(path)
        }
        return fd
    }
}
#endif
