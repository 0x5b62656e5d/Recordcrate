import Foundation
import Testing
@testable import RecordcrateKit

struct SavedTabsTests {
    @Test func survivesSaving() {
        let column = Page.Column(name: "id", type: "int4", kind: .integer, values: ["1"], references: nil)
        var filter = Filter([.comparison(.equal(column, "3")), .expression("a < b")])
        filter.matchesAny = true
        let browse = SavedTab.Browse(schema: "public", object: "users", kind: .table, mode: "json", sorts: [Sort(column: "id", descending: true)], filter: filter, keyPattern: "")
        let saved = SavedTabs(tabs: [
            SavedTab(connection: UUID(), database: "main", content: .browse(browse)),
            SavedTab(connection: UUID(), database: "main", content: .query(id: UUID(), number: 4, text: "select 1")),
            SavedTab(connection: UUID(), database: "main", content: .graph(schema: "public", table: nil, tableSchema: nil)),
            SavedTab(connection: UUID(), database: "main", content: .definition(schema: "public", object: DatabaseObject(name: "add", kind: .function, signature: "integer, integer"))),
        ], active: 1)

        let url = URL.temporaryDirectory.appending(path: "\(UUID().uuidString)/tabs.json")
        let file = JSONFile<SavedTabs>(url)
        file.save(saved)
        file.waitForWrites()
        #expect(JSONFile<SavedTabs>(url).load() == saved)
    }
}
