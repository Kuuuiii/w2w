import Foundation

public struct LogEntry: Identifiable, Equatable, Sendable {
    public let id: UUID
    public let timestamp: Date
    public let level: Level
    public let tag: String
    public let message: String

    public enum Level: String, CaseIterable, Sendable {
        case info = "INFO"
        case warn = "WARN"
        case error = "ERR"
    }

    public init(level: Level, tag: String, message: String, timestamp: Date = Date()) {
        self.id = UUID()
        self.timestamp = timestamp
        self.level = level
        self.tag = tag
        self.message = message
    }

    public var formattedLine: String {
        let df = LogEntry.timeFormatter
        return "[\(df.string(from: timestamp))] [\(level.rawValue)] [\(tag)] \(message)"
    }

    private static let timeFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss.SSS"
        return f
    }()
}

@MainActor
public final class AppLogger: ObservableObject {
    public static let shared = AppLogger()

    @Published public private(set) var entries: [LogEntry] = []
    private let maxEntries = 500

    private init() {}

    public func log(_ level: LogEntry.Level, tag: String, _ message: String) {
        let entry = LogEntry(level: level, tag: tag, message: message)
        entries.append(entry)
        if entries.count > maxEntries {
            entries.removeFirst(entries.count - maxEntries)
        }
    }

    public nonisolated func info(_ tag: String, _ message: String) {
        Task { @MainActor in
            self.log(.info, tag: tag, message)
        }
    }

    public nonisolated func warn(_ tag: String, _ message: String) {
        Task { @MainActor in
            self.log(.warn, tag: tag, message)
        }
    }

    public nonisolated func error(_ tag: String, _ message: String) {
        Task { @MainActor in
            self.log(.error, tag: tag, message)
        }
    }

    public func clear() {
        entries.removeAll()
    }

    public func exportText(privacyMask: Bool, maskFn: (String) -> String) -> String {
        entries.map { entry in
            let line = entry.formattedLine
            return privacyMask ? maskFn(line) : line
        }.joined(separator: "\n")
    }
}
