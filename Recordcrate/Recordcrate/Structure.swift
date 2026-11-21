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

        init(new value: Value) {
            origin = nil
            self.value = value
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

        mutating func rename(_ name: String, to new: String) {
            func renamed(_ names: [String]) -> [String] {
                names.map { $0 == name ? new : $0 }
            }
            primaryKey = renamed(primaryKey)
            for index in indexes.indices { indexes[index].value.columns = renamed(indexes[index].value.columns) }
            for index in foreignKeys.indices { foreignKeys[index].value.columns = renamed(foreignKeys[index].value.columns) }
        }
    }

    static let defaults = ["now()", "CURRENT_TIMESTAMP", "gen_random_uuid()", "true", "false", "0", "''"]

    let id: Node
    let engine: String
    let safeMode: SavedConnection.SafeMode
    var name: String
    var original: Structure?
    var draft = Draft()
    var filter = ""
    var isLoading = false
    var error: String?
    var referenced: [String: [String]] = [:]
    var isSaving = false
    var saveError: String?

    @ObservationIgnored weak var undoManager: UndoManager?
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

    var types: [String] {
        original?.options.types ?? []
    }

    var isEditable: Bool {
        original?.kind == .table && safeMode != .readOnly && !isSaving
    }

    var parent: Node {
        schema.map { .schema(id.connection, database, $0) } ?? .database(id.connection, database)
    }

    var renames: [String: String] {
        Dictionary(draft.columns.compactMap { row in
            row.origin.flatMap { $0.name == row.value.name || row.isRemoved ? nil : ($0.name, row.value.name) }
        }, uniquingKeysWith: { first, _ in first })
    }

    func matches(_ name: String) -> Bool {
        filter.isEmpty || name.localizedCaseInsensitiveContains(filter)
    }

    func renamed(_ names: [String]) -> [String] {
        let renames = renames
        return names.map { renames[$0] ?? $0 }
    }

    func update<Value>(_ section: WritableKeyPath<Draft, [Row<Value>]>, _ id: Row<Value>.ID, _ action: String, _ change: (inout Value) -> Void) {
        stage(action) { draft in
            guard let index = draft[keyPath: section].firstIndex(where: { $0.id == id }) else { return }
            change(&draft[keyPath: section][index].value)
        }
    }

    func renameColumn(_ id: Row<Structure.Column>.ID, to name: String) {
        stage("Rename Column") { draft in
            guard let index = draft.columns.firstIndex(where: { $0.id == id }) else { return }
            draft.rename(draft.columns[index].value.name, to: name)
            draft.columns[index].value.name = name
        }
    }

    func setComment(_ comment: String) {
        stage("Change Comment") { $0.comment = comment }
    }

    func togglePrimaryKey(_ name: String) {
        stage("Change Primary Key") { draft in
            if draft.primaryKey.contains(name) { draft.primaryKey.removeAll { $0 == name } } else { draft.primaryKey.append(name) }
        }
    }

    func add<Value>(_ section: WritableKeyPath<Draft, [Row<Value>]>, _ value: Value, _ action: String) {
        stage(action) { $0[keyPath: section].append(Row(new: value)) }
    }

    func remove<Value>(_ section: WritableKeyPath<Draft, [Row<Value>]>, _ ids: Set<Row<Value>.ID>, _ action: String) {
        stage(action) { draft in
            let rows = draft[keyPath: section].filter { ids.contains($0.id) }
            let restore = rows.allSatisfy(\.isRemoved)
            for row in rows {
                guard let index = draft[keyPath: section].firstIndex(of: row) else { continue }
                if row.origin == nil { draft[keyPath: section].remove(at: index) } else { draft[keyPath: section][index].isRemoved = !restore }
            }
            draft.primaryKey.removeAll { name in !draft.columns.contains { $0.value.name == name && !$0.isRemoved } }
        }
    }

    func loadReferenced(_ table: String) async {
        guard !table.isEmpty, referenced[table] == nil else { return }
        referenced[table] = try? await process.structure(database: database, schema: schema, object: table).columns.map(\.name)
    }

    func uniqueName(_ base: String, in names: [String]) -> String {
        (1...).lazy.map { $0 == 1 ? base : "\(base)\($0)" }.first { !names.contains($0) } ?? base
    }

    func load() async {
        isLoading = true
        error = nil
        defer { isLoading = false }

        do {
            let structure = try await process.structure(database: database, schema: schema, object: name)
            original = structure
            draft = Draft(structure)
            saveError = nil
            undoManager?.removeAllActions(withTarget: self)
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func stage(_ action: String, _ change: (inout Draft) -> Void) {
        var next = draft
        change(&next)
        replace(with: next, action: action)
    }

    private func replace(with next: Draft, action: String) {
        guard next != draft else { return }
        let previous = draft
        draft = next
        saveError = nil
        undoManager?.registerUndo(withTarget: self) { $0.replace(with: previous, action: action) }
        undoManager?.setActionName(action)
    }
}
