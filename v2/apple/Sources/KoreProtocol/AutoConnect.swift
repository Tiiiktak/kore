import Foundation

/// Launch-time connection for development and end-to-end checks.
///
/// Only command-line arguments are read (`ProcessInfo.arguments`), never
/// persisted defaults, so nothing stored on disk can make the app send a
/// token at launch:
///
///     -KoreAutoConnectURL http://127.0.0.1:18298 -KoreAutoConnectTokenFile /path/to/token
///
/// The URL must be http(s) to a loopback host. The token comes from a file:
/// a regular file (not a symlink), owner-only permissions, at most 4 KiB,
/// holding one non-empty line.
public enum KoreAutoConnect {
    public struct Request: Equatable, Sendable {
        public let url: URL
        public let tokenFile: String
    }

    public enum TokenError: Error, Equatable, LocalizedError {
        case unreadable
        case notRegularFile
        case tooLarge
        case sharedPermissions
        case notOwned
        case empty
        case multipleLines

        public var errorDescription: String? {
            switch self {
            case .unreadable: return "token file cannot be read"
            case .notRegularFile: return "token file must be a regular file, not a symlink"
            case .tooLarge: return "token file is larger than 4 KiB"
            case .notOwned: return "token file must be owned by the current user"
            case .sharedPermissions: return "token file must not be readable by group or others"
            case .empty: return "token file is empty"
            case .multipleLines: return "token file must hold a single line"
            }
        }
    }

    public static let maxTokenFileBytes = 4096

    /// The request named by `arguments`, or nil when there is none or the
    /// URL is not http(s) to a loopback host.
    public static func parse(arguments: [String]) -> Request? {
        func value(_ flag: String) -> String? {
            guard let index = arguments.firstIndex(of: flag), index + 1 < arguments.count else { return nil }
            let value = arguments[index + 1]
            return value.hasPrefix("-") ? nil : value
        }
        guard let raw = value("-KoreAutoConnectURL"), let url = URL(string: raw),
              let scheme = url.scheme?.lowercased(), ["http", "https"].contains(scheme),
              let host = url.host, isLoopback(host),
              let tokenFile = value("-KoreAutoConnectTokenFile"), !tokenFile.isEmpty else { return nil }
        return Request(url: url, tokenFile: tokenFile)
    }

    public static func isLoopback(_ host: String) -> Bool {
        let host = host.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
        if host == "localhost" || host == "::1" { return true }
        let parts = host.split(separator: ".")
        return parts.count == 4 && parts.first == "127" && parts.allSatisfy { UInt8($0) != nil }
    }

    /// Reads and checks the token file off the calling thread.
    public static func readToken(at path: String) async throws -> String {
        let expanded = (path as NSString).expandingTildeInPath
        return try await Task.detached(priority: .userInitiated) { try readTokenSync(at: expanded) }.value
    }

    static func readTokenSync(at path: String) throws -> String {
        // Open once without following a symlink, then check the descriptor
        // itself, so the file cannot be swapped between check and read.
        let fd = open(path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard fd >= 0 else {
            throw errno == ELOOP ? TokenError.notRegularFile : TokenError.unreadable
        }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? handle.close() }
        var info = stat()
        guard fstat(fd, &info) == 0 else { throw TokenError.unreadable }
        guard info.st_mode & S_IFMT == S_IFREG else { throw TokenError.notRegularFile }
        guard info.st_uid == getuid() else { throw TokenError.notOwned }
        guard info.st_mode & (S_IRWXG | S_IRWXO) == 0 else { throw TokenError.sharedPermissions }
        guard info.st_size <= maxTokenFileBytes else { throw TokenError.tooLarge }
        let data = (try? handle.read(upToCount: maxTokenFileBytes + 1)) ?? Data()
        guard data.count <= maxTokenFileBytes else { throw TokenError.tooLarge }
        guard let text = String(data: data, encoding: .utf8) else { throw TokenError.unreadable }
        var token = text
        if token.hasSuffix("\n") { token.removeLast() }
        if token.hasSuffix("\r") { token.removeLast() }
        token = token.trimmingCharacters(in: .whitespaces)
        guard !token.isEmpty else { throw TokenError.empty }
        guard !token.contains(where: \.isNewline) else { throw TokenError.multipleLines }
        return token
    }
}
