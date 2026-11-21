import AppKit
import Observation
import RecordcrateKit

@Observable final class StructureEditor {
    enum Pane {
        case definition, triggers, ddl
    }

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
        var triggers: [Row<Structure.Trigger>] = []
        var comment = ""

        init() {}

        init(_ structure: Structure) {
            columns = structure.columns.map { Row(origin: $0) }
            primaryKey = structure.primaryKey
            indexes = structure.indexes.map { Row(origin: $0) }
            foreignKeys = structure.foreignKeys.map { Row(origin: $0) }
            checks = structure.checks.map { Row(origin: $0) }
            triggers = structure.triggers.map { Row(origin: $0) }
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
    var pane = Pane.definition
    var filter = ""
    var isLoading = false
    var error: String?
    var referenced: [String: [String]] = [:]
    var isSaving = false
    var saveError: String?
    var preview: String?

    @ObservationIgnored weak var undoManager: UndoManager?
    @ObservationIgnored var saved: (() -> Void)?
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

    var changeCount: Int {
        guard let diff else { return 0 }
        return diff.columns.count + diff.indexes.count + diff.foreignKeys.count + diff.checks.count + droppedTriggers.count + (diff.primaryKey ? 1 : 0) + (diff.comment ? 1 : 0)
    }

    var changes: [AlterChange] {
        guard let diff else { return [] }
        let alters = diff.columns.compactMap { row -> AlterChange? in
            guard let origin = row.origin, !row.isRemoved else { return nil }
            let value = row.value
            return .alterColumn(
                name: origin.name,
                rename: value.name == origin.name ? nil : value.name,
                type: value.type == origin.type ? nil : value.type,
                nullable: value.nullable == origin.nullable ? nil : value.nullable,
                default: value.default == origin.default ? nil : value.default ?? "",
                comment: value.comment == origin.comment ? nil : value.comment ?? ""
            )
        }

        var changes: [AlterChange] = diff.foreignKeys.compactMap(\.origin).map { .dropForeignKey($0.name) }
        changes += diff.checks.compactMap(\.origin).map { .dropCheck($0.name) }
        changes += diff.indexes.compactMap(\.origin).map { .dropIndex($0.name) }
        changes += droppedTriggers.map { .dropTrigger($0.name) }
        changes += diff.columns.filter(\.isRemoved).compactMap(\.origin).map { .dropColumn($0.name) }
        changes += diff.columns.filter { $0.origin == nil }.map { .addColumn($0.value) }
        changes += alters
        if diff.primaryKey { changes.append(.setPrimaryKey(draft.primaryKey)) }
        changes += diff.indexes.filter { !$0.isRemoved }.map { .addIndex($0.value) }
        changes += diff.foreignKeys.filter { !$0.isRemoved }.map { .addForeignKey($0.value) }
        changes += diff.checks.filter { !$0.isRemoved }.map { .addCheck($0.value) }
        if diff.comment { changes.append(.setComment(draft.comment)) }
        return changes
    }

    var triggerTemplate: String {
        let table = schema.map { Formats.identifier($0) + "." } ?? ""
        let trigger = Formats.identifier("\(name)_trigger")
        guard engine == "postgres" else {
            return """
                CREATE TRIGGER \(trigger)
                AFTER INSERT ON \(Formats.identifier(name))
                BEGIN
                    SELECT 1;
                END;
                """
        }

        return """
            CREATE FUNCTION \(table)\(trigger)() RETURNS trigger
            LANGUAGE plpgsql AS $$
            BEGIN
                RETURN NEW;
            END;
            $$;

            CREATE TRIGGER \(trigger)
            BEFORE UPDATE ON \(table)\(Formats.identifier(name))
            FOR EACH ROW EXECUTE FUNCTION \(table)\(trigger)();
            """
    }

    private var droppedTriggers: [Structure.Trigger] {
        draft.triggers.filter(\.isRemoved).compactMap(\.origin)
    }

    private var diff: (columns: [Row<Structure.Column>], indexes: [Row<Structure.Index>], foreignKeys: [Row<Structure.ForeignKey>], checks: [Row<Structure.Check>], primaryKey: Bool, comment: Bool)? {
        guard let original else { return nil }
        func changed<Value>(_ rows: [Row<Value>], _ adjust: (Value) -> Value = { $0 }) -> [Row<Value>] {
            rows.filter { $0.isRemoved || $0.origin.map(adjust) != $0.value }
        }

        return (
            changed(draft.columns),
            changed(draft.indexes) { index in var index = index; index.columns = renamed(index.columns); return index },
            changed(draft.foreignKeys) { key in var key = key; key.columns = renamed(key.columns); return key },
            changed(draft.checks),
            draft.primaryKey != renamed(original.primaryKey),
            draft.comment != original.comment ?? ""
        )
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

    func discard() {
        stage("Discard Changes") { $0 = fresh }
    }

    func save(confirmed: Bool = false) async -> Bool {
        guard !isSaving else { return false }
        isSaving = true
        defer { isSaving = false }

        do {
            if safeMode == .confirmWrites, !confirmed {
                let statements = try await process.alter(request(preview: true)).statements
                guard confirmWrites("Save \(plural(changeCount, "change")) to \(name)?", sql: statements.map { $0 + ";" }.joined(separator: "\n\n"), action: "Save") else { return false }
            }
            _ = try await process.alter(request(preview: false))
            saved?()
            return true
        } catch {
            saveError = error.localizedDescription
            return false
        }
    }

    func commit(confirmed: Bool = false) {
        Task { if await save(confirmed: confirmed) { await load() } }
    }

    func showPreview() {
        let request = request(preview: true)
        Task {
            do {
                preview = try await process.alter(request).statements.map { $0 + ";" }.joined(separator: "\n\n")
            } catch {
                saveError = error.localizedDescription
            }
        }
    }

    func leave(then action: @escaping () -> Void) {
        guard changeCount > 0 else { return action() }
        let alert = NSAlert()
        alert.messageText = "Save \(plural(changeCount, "structure change")) to \(name)?"
        alert.addButton(withTitle: "Save")
        alert.addButton(withTitle: "Discard")
        alert.addButton(withTitle: "Cancel")

        switch alert.runModal() {
        case .alertFirstButtonReturn:
            Task { if await save() { action() } }
        case .alertSecondButtonReturn:
            draft = fresh
            saveError = nil
            undoManager?.removeAllActions(withTarget: self)
            action()
        default:
            break
        }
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

    private var fresh: Draft {
        original.map { Draft($0) } ?? Draft()
    }

    private func request(preview: Bool) -> AlterRequest {
        AlterRequest(database: database, schema: schema, object: name, preview: preview, changes: changes)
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
