import AppKit
import RecordcrateKit

struct DormantTab: Identifiable {
    let id: Node
    let saved: SavedTab

    init(_ saved: SavedTab) {
        self.saved = saved
        id = switch saved.content {
        case .browse(let browse): browse.object.map { .object(saved.connection, saved.database, browse.schema, $0) } ?? .database(saved.connection, saved.database)
        case .query(let id, _, _): .query(saved.connection, id)
        case .graph: .graph(saved.connection, saved.database)
        case .definition(let schema, let object): .definition(saved.connection, saved.database, schema, object)
        }
    }

    var name: String {
        switch saved.content {
        case .browse(let browse): browse.object ?? saved.database
        case .query(_, let number, _): "Query \(number)"
        case .graph: "Relationships"
        case .definition(_, let object): object.label
        }
    }

    var symbol: String {
        switch saved.content {
        case .browse(let browse): browse.object == nil ? "key" : (browse.kind ?? .table).symbol
        case .query: "apple.terminal"
        case .graph: "point.3.connected.trianglepath.dotted"
        case .definition(_, let object): object.kind.symbol
        }
    }
}

extension Tab {
    var saved: SavedTab? {
        guard let ref else { return nil }
        let content: SavedTab.Content
        switch self {
        case .browse(let tab):
            let object: String? = if case .object(_, _, _, let name) = tab.id { name } else { nil }
            content = .browse(.init(schema: tab.schema, object: object, kind: tab.kind, mode: tab.mode.rawValue, sorts: tab.sorts, filter: tab.filter, keyPattern: tab.keyPattern))
        case .query(let tab):
            guard case .query(_, let id) = tab.id else { return nil }
            content = .query(id: id, number: tab.number, text: tab.editor.text.string)
        case .graph(let tab):
            let focus = tab.mode == .around ? tab.focus : nil
            content = .graph(schema: tab.schema, table: focus?.name, tableSchema: focus?.schema)
        case .definition(let tab):
            content = .definition(schema: tab.id.schema, object: tab.object)
        case .dormant(let tab):
            return tab.saved
        case .create:
            return nil
        }
        return SavedTab(connection: ref.connection, database: ref.database, content: content)
    }
}
