import Foundation
import Testing
@testable import RecordcrateKit

struct EngineCategoryTests {
    private func engine(_ id: String, _ name: String, _ category: String?) throws -> Engine {
        let category = category.map { #","category":"\#($0)""# } ?? ""
        let json = #"{"id":"\#(id)","name":"\#(name)"\#(category),"connection":"network","tls":false,"schemas":false,"dialect":"postgres","features":[]}"#
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(Engine.self, from: Data(json.utf8))
    }

    @Test func groupsByCategoryThenName() throws {
        let engines = [
            try engine("redis", "Redis", "key_value"),
            try engine("sqlite", "SQLite", "relational"),
            try engine("mongodb", "MongoDB", "document"),
            try engine("mysql", "MySQL", "relational"),
            try engine("future", "Future DB", "graph"),
            try engine("duckdb", "DuckDB", "analytical"),
            try engine("plugin", "Plugin", nil),
            try engine("cockroachdb", "CockroachDB", "relational"),
        ]

        let grouped = Engine.grouped(engines)
        #expect(grouped.map(\.category) == [.relational, .analytical, .document, .keyValue, .other])
        #expect(grouped.map { $0.engines.map(\.id) } == [["cockroachdb", "mysql", "sqlite"], ["duckdb"], ["mongodb"], ["redis"], ["future", "plugin"]])
    }
}
