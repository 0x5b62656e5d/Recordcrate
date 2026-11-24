import Foundation
import Testing
@testable import RecordcrateKit

struct ImportedTableTests {
    @Test func readsQuotedValues() throws {
        let table = try ImportedTable(csv: "id,\"full name\",note\r\n1,\"O\"\"Neil, A\",\"two\nlines\"\r\n2,,\"\"\r\n\r\n3,x", hasHeader: true)
        #expect(table.columns == ["id", "full name", "note"])
        #expect(table.rows == [["1", "O\"Neil, A", "two\nlines"], ["2", nil, ""], ["3", "x", nil]])
    }

    @Test func detectsTheDelimiter() throws {
        #expect(try ImportedTable(csv: "a;b;\"c,d,e,f\"\n1;2;3", hasHeader: true).columns == ["a", "b", "c,d,e,f"])
        #expect(try ImportedTable(csv: "a\tb\n1\t2", hasHeader: true).rows == [["1", "2"]])
        #expect(try ImportedTable(csv: "a\n1", hasHeader: true).rows == [["1"]])
        #expect(try ImportedTable(csv: "1|2\n3|", hasHeader: false) == ImportedTable(csv: "1,2\n3,", hasHeader: false))
    }

    @Test func namesMissingHeadersAndRejectsLongRows() throws {
        #expect(try ImportedTable(csv: "a,,c\n1,2,3", hasHeader: true).columns == ["a", "Column 2", "c"])
        #expect(throws: ImportedTable.Failure("Row 2 has 3 values, but there are 2 columns.")) { try ImportedTable(csv: "a,b\n1,2\n1,2,3", hasHeader: true) }
        #expect(throws: ImportedTable.Failure("The file has no rows.")) { try ImportedTable(csv: "", hasHeader: true) }
    }

    @Test func readsJSONArraysAndLines() throws {
        let table = try ImportedTable(json: #"[{"id": 12345678901234567890.10, "a": "x\né", "b": null}, {"id": 2, "c": {"k": [1, "}"]}, "d": true}]"#)
        #expect(table.columns == ["id", "a", "b", "c", "d"])
        #expect(table.rows == [["12345678901234567890.10", "x\né", nil, nil, nil], ["2", nil, nil, #"{"k": [1, "}"]}"#, "true"]])
        #expect(try ImportedTable(json: "{\"a\":1}\n{\"a\":2}\n").rows == [["1"], ["2"]])
        #expect(throws: ImportedTable.Failure("Expected a name on line 2.")) { try ImportedTable(json: "[{\n a: 1}]") }
        #expect(throws: ImportedTable.Failure("Expected an object on line 1.")) { try ImportedTable(json: "[1]") }
        #expect(throws: (any Error).self) { try ImportedTable(json: "[{\"a\": 1") }
        #expect(throws: ImportedTable.Failure("Missing value on line 1.")) { try ImportedTable(json: "[{\"a\": }]") }
    }

    @Test func decodesOtherEncodings() {
        #expect(ImportedTable.text(of: Data([0xEF, 0xBB, 0xBF]) + Data("é".utf8)) == "é")
        #expect(ImportedTable.text(of: "é".data(using: .utf16)!) == "é")
        #expect(ImportedTable.text(of: Data([0xE9])) == "é")
    }
}
