import Foundation

public enum KoreProgramStatusKind: String, Codable, Equatable, Sendable {
    case none
    case permission
    case question
    case auth
}

public struct KoreProgramStatusRecord: Codable, Equatable, Sendable {
    public let id: String
    public let state: String
    public let kind: String
    public let progress: Int
    public let app: String
    public let title: String
    public let message: String
    public let updatedAt: UInt64

    enum CodingKeys: String, CodingKey {
        case id, state, kind, progress, app, title, message
        case updatedAt = "updated_at"
    }

    public init(
        id: String,
        state: String,
        kind: String = "none",
        progress: Int = -1,
        app: String = "",
        title: String = "",
        message: String = "",
        updatedAt: UInt64 = 0
    ) {
        self.id = id
        self.state = state
        self.kind = kind
        self.progress = progress
        self.app = app
        self.title = title
        self.message = message
        self.updatedAt = updatedAt
    }
}

public enum KoreSemanticPromptKind: String, Codable, Equatable, Sendable {
    case promptStart = "prompt_start"
    case inputStart = "input_start"
    case outputStart = "output_start"
    case commandEnd = "command_end"
}

public enum KoreSemanticPromptPromptKind: String, Codable, Equatable, Sendable {
    case primary
    case right
    case continuation
    case secondary
}

public struct KoreSemanticPromptEvent: Codable, Equatable, Sendable {
    public let kind: KoreSemanticPromptKind
    public let promptKind: KoreSemanticPromptPromptKind
    public let hasExitCode: Bool
    public let exitCode: Int32
    public let command: String
    public let error: String

    enum CodingKeys: String, CodingKey {
        case kind
        case promptKind = "prompt_kind"
        case hasExitCode = "has_exit_code"
        case exitCode = "exit_code"
        case command, error
    }

    public init(
        kind: KoreSemanticPromptKind,
        promptKind: KoreSemanticPromptPromptKind = .primary,
        hasExitCode: Bool = false,
        exitCode: Int32 = 0,
        command: String = "",
        error: String = ""
    ) {
        self.kind = kind
        self.promptKind = promptKind
        self.hasExitCode = hasExitCode
        self.exitCode = exitCode
        self.command = command
        self.error = error
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = try c.decode(KoreSemanticPromptKind.self, forKey: .kind)
        promptKind = try c.decodeIfPresent(KoreSemanticPromptPromptKind.self, forKey: .promptKind) ?? .primary
        hasExitCode = try c.decodeIfPresent(Bool.self, forKey: .hasExitCode) ?? false
        exitCode = try c.decodeIfPresent(Int32.self, forKey: .exitCode) ?? 0
        command = try c.decodeIfPresent(String.self, forKey: .command) ?? ""
        error = try c.decodeIfPresent(String.self, forKey: .error) ?? ""
    }
}

public struct KoreDesktopNotificationEvent: Codable, Equatable, Sendable {
    public let source: String
    public let title: String
    public let body: String

    public init(source: String, title: String = "", body: String) {
        self.source = source
        self.title = title
        self.body = body
    }
}

public enum KoreProgressState: String, Codable, Equatable, Sendable {
    case remove
    case set
    case error
    case indeterminate
    case pause
}

public struct KoreProgressEvent: Codable, Equatable, Sendable {
    public let state: KoreProgressState
    public let progress: Int

    public init(state: KoreProgressState, progress: Int = -1) {
        self.state = state
        self.progress = progress
    }
}

/// Terminal metadata carried by a `TERM_EVENT` binary frame (`0x08`).
public enum KoreTerminalMetadataEvent: Equatable, Sendable {
    case programStatus(record: KoreProgramStatusRecord)
    case semanticPrompt(KoreSemanticPromptEvent)
    case notification(KoreDesktopNotificationEvent)
    case progress(KoreProgressEvent)

    enum CodingKeys: String, CodingKey {
        case type
        case record
        case source, title, body
        case kind, command, error
        case promptKind = "prompt_kind"
        case hasExitCode = "has_exit_code"
        case exitCode = "exit_code"
        case state, progress
    }

    enum EventType: String, Codable {
        case programStatus = "program_status"
        case semanticPrompt = "semantic_prompt"
        case notification
        case progress
    }
}

extension KoreTerminalMetadataEvent: Decodable {
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = try c.decode(EventType.self, forKey: .type)
        switch type {
        case .programStatus:
            self = .programStatus(record: try c.decode(KoreProgramStatusRecord.self, forKey: .record))
        case .semanticPrompt:
            self = .semanticPrompt(try KoreSemanticPromptEvent(from: decoder))
        case .notification:
            self = .notification(try KoreDesktopNotificationEvent(from: decoder))
        case .progress:
            self = .progress(try KoreProgressEvent(from: decoder))
        }
    }
}

extension KoreTerminalMetadataEvent: Encodable {
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .programStatus(record):
            try c.encode(EventType.programStatus, forKey: .type)
            try c.encode(record, forKey: .record)
        case let .semanticPrompt(event):
            try c.encode(EventType.semanticPrompt, forKey: .type)
            try c.encode(event.kind, forKey: .kind)
            try c.encode(event.promptKind, forKey: .promptKind)
            try c.encode(event.hasExitCode, forKey: .hasExitCode)
            try c.encode(event.exitCode, forKey: .exitCode)
            try c.encode(event.command, forKey: .command)
            try c.encode(event.error, forKey: .error)
        case let .notification(event):
            try c.encode(EventType.notification, forKey: .type)
            try c.encode(event.source, forKey: .source)
            try c.encode(event.title, forKey: .title)
            try c.encode(event.body, forKey: .body)
        case let .progress(event):
            try c.encode(EventType.progress, forKey: .type)
            try c.encode(event.state, forKey: .state)
            try c.encode(event.progress, forKey: .progress)
        }
    }
}

/// Decoded `TERM_EVENT` payload, including lifecycle events.
public enum KoreTerminalEvent: Equatable, Sendable {
    case metadata(KoreTerminalMetadataEvent)
    case lifecycle(type: String, seq: UInt64?, reason: String?)

    public var metadata: KoreTerminalMetadataEvent? {
        if case let .metadata(value) = self { return value }
        return nil
    }

    public var lifecycleType: String? {
        if case let .lifecycle(type, _, _) = self { return type }
        return nil
    }

    public var seq: UInt64? {
        if case let .lifecycle(_, seq, _) = self { return seq }
        return nil
    }

    public init(decoding data: Data) throws {
        let object = try JSONSerialization.jsonObject(with: data) as? [String: Any]
        let type = object?["type"] as? String ?? ""
        switch type {
        case "program_status", "semantic_prompt", "notification", "progress":
            self = .metadata(try JSONDecoder().decode(KoreTerminalMetadataEvent.self, from: data))
        default:
            let seq = (object?["seq"] as? NSNumber)?.uint64Value
            self = .lifecycle(type: type, seq: seq, reason: object?["reason"] as? String)
        }
    }
}

/// Client-side OSC 7501 record store with hierarchy clearing and activity priority.
public struct KoreProgramStatusState: Equatable, Sendable {
    public private(set) var records: [KoreProgramStatusRecord] = []
    public private(set) var activity = "idle"
    public var focusedRecordID = ""

    public init() {}

    public mutating func apply(_ record: KoreProgramStatusRecord) {
        if record.state == "clear" {
            if record.id.isEmpty {
                records.removeAll()
            } else {
                let prefix = record.id + "/"
                records.removeAll { $0.id == record.id || $0.id.hasPrefix(prefix) }
            }
            recomputeActivity()
            return
        }
        if let index = records.firstIndex(where: { $0.id == record.id }) {
            records[index] = record
        } else {
            if records.count >= 256 { records.removeFirst() }
            records.append(record)
        }
        recomputeActivity()
    }

    public mutating func clear() {
        records.removeAll()
        activity = "idle"
        focusedRecordID = ""
    }

    public mutating func clearWorkingOnPrompt() {
        records.removeAll { $0.state == "working" || $0.state == "blocked" }
        recomputeActivity()
    }

    private mutating func recomputeActivity() {
        for state in ["error", "blocked", "working", "done", "idle"] {
            if records.contains(where: { $0.state == state }) {
                activity = state
                return
            }
        }
        activity = "idle"
    }
}

/// Current terminal progress indicator state.
public struct KoreTerminalProgressState: Equatable, Sendable {
    public private(set) var state: KoreProgressState?
    public private(set) var progress = -1
    public private(set) var updatedAt: Date?

    public init() {}

    public mutating func apply(_ event: KoreProgressEvent, at date: Date = Date()) {
        state = event.state
        progress = event.progress
        updatedAt = event.state == .remove ? nil : date
    }

    public mutating func clear() {
        state = nil
        progress = -1
        updatedAt = nil
    }
}

/// One desktop notification emitted by OSC 9 or OSC 777.
public struct KoreTerminalNotification: Identifiable, Equatable, Sendable {
    public let id = UUID()
    public let source: String
    public let title: String
    public let body: String
    public let date: Date

    public init(source: String, title: String, body: String, date: Date = Date()) {
        self.source = source
        self.title = title
        self.body = body
        self.date = date
    }
}
