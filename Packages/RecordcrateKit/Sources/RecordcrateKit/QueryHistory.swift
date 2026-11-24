import Foundation
import Observation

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

    @ObservationIgnored private let file: JSONFile<[HistoryEntry]>
    @ObservationIgnored private let limit: Int

    public init(url: URL = defaultURL, limit: Int = QueryHistory.limit) {
        self.limit = limit
        file = JSONFile(url)
        entries = file.load() ?? []
    }

    public func record(_ entry: HistoryEntry) {
        entries.insert(entry, at: 0)
        if entries.count > limit { entries.removeLast(entries.count - limit) }
        file.save(entries)
    }

    public func search(_ text: String, connection: UUID) -> [HistoryEntry] {
        entries.filter { $0.connection == connection && (text.isEmpty || $0.statement.range(of: text, options: .caseInsensitive) != nil) }
    }

    func waitForWrites() {
        file.waitForWrites()
    }
}
