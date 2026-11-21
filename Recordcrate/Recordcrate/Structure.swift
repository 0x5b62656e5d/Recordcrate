import AppKit
import Observation
import RecordcrateKit

@Observable final class StructureEditor {
    struct Row<Value: Hashable>: Hashable, Identifiable {
        let id = UUID()
        let origin: Value?
        var value: Value
        var isRemoved = false

        init(origin: Value) {
            self.origin = origin
            value = origin
        }
    }

    struct Draft: Equatable {
        var columns: [Row<Structure.Column>] = []
        var primaryKey: [String] = []
        var indexes: [Row<Structure.Index>] = []
        var foreignKeys: [Row<Structure.ForeignKey>] = []
        var checks: [Row<Structure.Check>] = []
        var comment = ""

        init() {}

        init(_ structure: Structure) {
            columns = structure.columns.map { Row(origin: $0) }
            primaryKey = structure.primaryKey
            indexes = structure.indexes.map { Row(origin: $0) }
            foreignKeys = structure.foreignKeys.map { Row(origin: $0) }
            checks = structure.checks.map { Row(origin: $0) }
            comment = structure.comment ?? ""
        }
    }

    let id: Node
    let engine: String
    let safeMode: SavedConnection.SafeMode
    var name: String
    var original: Structure?
    var draft = Draft()
    var filter = ""
    var isLoading = false
    var error: String?

    @ObservationIgnored private let process: DriverProcess

    init(id: Node, engine: String, safeMode: SavedConnection.SafeMode, process: DriverProcess) {
        self.id = id
        self.engine = engine
        self.safeMode = safeMode
        self.process = process
        if case .object(_, _, _, let name) = id { self.name = name } else { name = "" }
    }

    var database: String {
        id.database ?? ""
    }

    var schema: String? {
        if case .object(_, _, let schema, _) = id { schema } else { nil }
    }

    var supportsComments: Bool {
        original?.options.comments ?? false
    }

    func matches(_ name: String) -> Bool {
        filter.isEmpty || name.localizedCaseInsensitiveContains(filter)
    }

    func load() async {
        isLoading = true
        error = nil
        defer { isLoading = false }

        do {
            let structure = try await process.structure(database: database, schema: schema, object: name)
            original = structure
            draft = Draft(structure)
        } catch {
            self.error = error.localizedDescription
        }
    }
}
