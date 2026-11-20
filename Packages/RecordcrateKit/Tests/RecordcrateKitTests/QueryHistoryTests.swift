import Foundation
import Testing
@testable import RecordcrateKit

struct QueryHistoryTests {
    private let url = FileManager.default.temporaryDirectory.appending(path: "\(UUID().uuidString)/history.json")
    private let connection = UUID()

    @Test func startsEmptyWithoutAFile() {
        #expect(QueryHistory(url: url).entries.isEmpty)
    }

    @Test func keepsNewestFirstAndPersists() {
        let history = QueryHistory(url: url)
        history.record(entry("SELECT 1", outcome: .rows(count: 1, truncated: false)))
        history.record(entry("UPDATE t SET a = 1", outcome: .affected(3)))
        history.record(entry("CREATE TABLE t (a int)", outcome: .done))
        history.record(entry("SELEC 1", outcome: .error("syntax error at or near \"SELEC\"")))
        history.waitForWrites()

        let statements = ["SELEC 1", "CREATE TABLE t (a int)", "UPDATE t SET a = 1", "SELECT 1"]
        #expect(history.entries.map(\.statement) == statements)
        #expect(QueryHistory(url: url).entries == history.entries)
    }

    @Test func dropsTheOldestPastTheLimit() {
        let history = QueryHistory(url: url, limit: 3)
        for index in 1...5 { history.record(entry("SELECT \(index)")) }
        history.waitForWrites()

        #expect(history.entries.map(\.statement) == ["SELECT 5", "SELECT 4", "SELECT 3"])
        #expect(QueryHistory(url: url).entries.count == 3)
        #expect(QueryHistory.limit == 10_000)
    }

    @Test func searchesStatementsOfOneConnectionIgnoringCase() {
        let history = QueryHistory(url: url)
        history.record(entry("SELECT * FROM Users"))
        history.record(entry("select name from users where id = 1"))
        history.record(entry("DELETE FROM orders"))
        history.record(HistoryEntry(connection: UUID(), database: "main", statement: "SELECT * FROM users", duration: .zero, outcome: .done))

        #expect(history.search("USERS", connection: connection).map(\.statement) == ["select name from users where id = 1", "SELECT * FROM Users"])
        #expect(history.search("", connection: connection).count == 3)
        #expect(history.search("nothing", connection: connection).isEmpty)
    }

    private func entry(_ statement: String, outcome: HistoryEntry.Outcome = .done) -> HistoryEntry {
        HistoryEntry(connection: connection, database: "main", statement: statement, duration: .milliseconds(12), outcome: outcome)
    }
}
