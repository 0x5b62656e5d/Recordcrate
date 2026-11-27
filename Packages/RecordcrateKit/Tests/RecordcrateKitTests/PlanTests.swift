import Foundation
import Testing
@testable import RecordcrateKit

struct PlanTests {
    @Test func attributesCostToTheNodeThatSpendsIt() throws {
        let json = """
            {"text": "raw", "nodes": [{"title": "Join", "target": null, "details": [{"label": "Filter", "value": "a = b"}], "cost": 100, "rows": 10, "actual_rows": 500, "time": null,
              "children": [{"title": "Scan", "target": "orders", "details": [], "cost": 70, "rows": 1, "actual_rows": 0, "time": null, "children": []},
                           {"title": "Hash", "target": null, "details": [], "cost": 10, "rows": null, "actual_rows": null, "time": null, "children": []}]}]}
            """
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let steps = try decoder.decode(Plan.self, from: Data(json.utf8)).steps

        #expect(steps.map(\.depth) == [0, 1, 1])
        #expect(steps.map(\.share) == [0.2, 0.7, 0.1])
        #expect(steps.map(\.estimateError) == [50, 1, nil])
    }

    @Test func addsUpTheStepsBelowAnUnmeasuredOne() throws {
        let json = """
            {"text": "", "nodes": [{"title": "Block", "target": null, "details": [], "cost": null, "rows": null, "actual_rows": null, "time": 10, "children": [
              {"title": "Nested Loop", "target": null, "details": [], "cost": null, "rows": null, "actual_rows": null, "time": null, "children": [
                {"title": "Scan", "target": "a", "details": [], "cost": null, "rows": null, "actual_rows": null, "time": 2, "children": []},
                {"title": "Scan", "target": "b", "details": [], "cost": null, "rows": null, "actual_rows": null, "time": 7, "children": []}]}]}]}
            """
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        #expect(try decoder.decode(Plan.self, from: Data(json.utf8)).steps.map(\.share) == [0.1, 0, 0.2, 0.7])
    }
}

struct ObjectKindTests {
    @Test func readsNewKindsAndToleratesUnknownOnes() throws {
        let json = #"[{"name": "t", "kind": "table"}, {"name": "add", "kind": "function", "signature": "integer, integer"}, {"name": "m", "kind": "materialized_view"}, {"name": "x", "kind": "hologram"}]"#
        let objects = try JSONDecoder().decode([DatabaseObject].self, from: Data(json.utf8))
        #expect(objects.map(\.kind) == [.table, .function, .materializedView, .other])
        #expect(objects.map(\.label) == ["t", "add(integer, integer)", "m", "x"])
        #expect(objects.map(\.kind.hasRows) == [true, false, true, false])
    }

    @Test func encodesRenameAndCopy() throws {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        encoder.outputFormatting = .sortedKeys
        #expect(String(decoding: try encoder.encode(AlterChange.renameTable("b")), as: UTF8.self) == #"{"name":"b","op":"rename_table"}"#)
        #expect(String(decoding: try encoder.encode(AlterChange.copyTable(name: "c", data: true)), as: UTF8.self) == #"{"data":true,"name":"c","op":"copy_table"}"#)
    }
}
