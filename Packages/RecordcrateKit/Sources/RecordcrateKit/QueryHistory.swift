import Foundation
import Observation
import os

public nonisolated struct HistoryEntry: Codable, Hashable, Identifiable, Sendable {
    public enum Outcome: Codable, Hashable, Sendable {
        case rows(count: Int, truncated: Bool)
        case affected(Int)
        case done
        case error(String)
    }

    public var id = UUID()
    public var connection: UUID
    public var database: String
    public var statement: String
    public var date: Date
    public var duration: Duration
    public var outcome: Outcome

    public init(connection: UUID, database: String, statement: String, date: Date = .now, duration: Duration, outcome: Outcome) {
        self.connection = connection
        self.database = database
        self.statement = statement
        self.date = date
        self.duration = duration
        self.outcome = outcome
    }
}

@Observable public final class QueryHistory {
    public static let defaultURL = URL.applicationSupportDirectory.appending(path: "Recordcrate/history.json")
    public static let limit = 10_000

    public private(set) var entries: [HistoryEntry]

    @ObservationIgnored private let url: URL
    @ObservationIgnored private let limit: Int
    @ObservationIgnored private let queue = DispatchQueue(label: "Recordcrate.history", qos: .utility)

    public init(url: URL = defaultURL, limit: Int = QueryHistory.limit) {
        self.url = url
        self.limit = limit
        entries = (try? JSONDecoder().decode([HistoryEntry].self, from: Data(contentsOf: url))) ?? []
    }

    public func record(_ entry: HistoryEntry) {
        entries.insert(entry, at: 0)
        if entries.count > limit { entries.removeLast(entries.count - limit) }

        let entries = entries, url = url
        queue.async { Self.write(entries, to: url) }
    }

    public func search(_ text: String, connection: UUID) -> [HistoryEntry] {
        entries.filter { $0.connection == connection && (text.isEmpty || $0.statement.range(of: text, options: .caseInsensitive) != nil) }
    }

    func waitForWrites() {
        queue.sync {}
    }

    private nonisolated static func write(_ entries: [HistoryEntry], to url: URL) {
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(entries).write(to: url, options: .atomic)
        } catch {
            Logger(subsystem: Bundle.main.bundleIdentifier ?? "RecordcrateKit", category: "history").error("Saving history failed: \(error.localizedDescription, privacy: .public)")
        }
    }
}
