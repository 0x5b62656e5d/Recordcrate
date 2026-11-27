import AppKit
import Observation
import RecordcrateKit

enum Tab: Identifiable {
    case browse(BrowseTab)
    case query(QueryTab)
    case create(StructureEditor)
    case graph(GraphTab)
    case dormant(DormantTab)
    case definition(DefinitionTab)

    var id: Node {
        switch self {
        case .browse(let tab): tab.id
        case .query(let tab): tab.id
        case .create(let editor): editor.id
        case .graph(let tab): tab.id
        case .dormant(let tab): tab.id
        case .definition(let tab): tab.id
        }
    }

    var name: String {
        switch self {
        case .browse(let tab): tab.name
        case .query(let tab): tab.name
        case .create(let editor): editor.title
        case .graph: "Relationships"
        case .dormant(let tab): tab.name
        case .definition(let tab): tab.object.label
        }
    }

    var symbol: String {
        switch self {
        case .browse(let tab): tab.isKeys ? "key" : (tab.kind ?? .table).symbol
        case .create: "tablecells.badge.ellipsis"
        case .query: "apple.terminal"
        case .graph: "point.3.connected.trianglepath.dotted"
        case .dormant(let tab): tab.symbol
        case .definition(let tab): tab.object.kind.symbol
        }
    }

    var pending: Int {
        switch self {
        case .browse(let tab): tab.changeCount + tab.structure.changeCount
        case .create(let editor): editor.changeCount
        case .query, .graph, .dormant, .definition: 0
        }
    }

    var ref: DatabaseRef? {
        switch self {
        case .browse(let tab): tab.id.database.map { DatabaseRef(connection: tab.id.connection, database: $0) }
        case .query(let tab): tab.ref
        case .create(let editor): DatabaseRef(connection: editor.id.connection, database: editor.database)
        case .graph(let tab): DatabaseRef(connection: tab.id.connection, database: tab.database)
        case .dormant(let tab): DatabaseRef(connection: tab.id.connection, database: tab.saved.database)
        case .definition(let tab): DatabaseRef(connection: tab.id.connection, database: tab.database)
        }
    }
}

@Observable final class BrowseTab: Identifiable, GridSource {
    enum Mode: String {
        case data, structure, json
    }

    enum Edit: Hashable {
        case value(String?), `default`

        var text: String? {
            if case .value(let value) = self { value } else { nil }
        }
    }

    enum Status {
        case inserted, deleted
    }

    struct Changes: Equatable {
        var edits: [Int: [Int: Edit]] = [:]
        var inserted = 0
        var deleted: Set<Int> = []

        mutating func removeInserted(_ row: Int) {
            edits = Dictionary(uniqueKeysWithValues: edits.compactMap { key, value in key == row ? nil : (key > row ? key - 1 : key, value) })
            inserted -= 1
        }
    }

    static let pageSizes = [10, 25, 50, 100, 250, 500]
    static let exportPageSize = 1_000
    private static let generated = ["nextval(", "gen_random_uuid(", "uuid_generate_"]

    let id: Node
    let kind: DatabaseObject.Kind?
    let engine: Engine
    let safeMode: SavedConnection.SafeMode
    let structure: StructureEditor
    var page: Page?
    var pages: [(token: String?, offset: Int)] = [(nil, 0)]
    var sorts: [Sort] = []
    var filter = Filter()
    var newComparison: Filter.Comparison?
    var expressionText = ""
    var keyPattern = ""
    var fields: [Page.Column] = []
    private(set) var pageSize = pageSizes.first { $0 == UserDefaults.standard.integer(forKey: "pageSize") } ?? 100
    var mode = Mode.data
    var isLoading = false
    var error: String?
    var duration: Duration?
    var changes = Changes()
    var selection = IndexSet()
    var isGridFocused = false
    var isSaving = false
    var saveError: String?
    var preview: String?

    @ObservationIgnored var scroll: CGPoint?
    @ObservationIgnored weak var undoManager: UndoManager?
    @ObservationIgnored private let process: DriverProcess

    init(id: Node, kind: DatabaseObject.Kind?, engine: Engine, safeMode: SavedConnection.SafeMode, process: DriverProcess) {
        self.id = id
        self.kind = kind
        self.engine = engine
        self.safeMode = safeMode
        self.process = process
        structure = StructureEditor(id: id, engine: engine, safeMode: safeMode, process: process)
    }

    var name: String {
        if case .object(_, _, _, let name) = id { name } else { id.database ?? "" }
    }

    var columns: [Page.Column] {
        page?.columns ?? []
    }

    var rows: [[String?]] {
        page?.rows ?? []
    }

    var schema: String? {
        if case .object(_, _, let schema, _) = id { schema } else { nil }
    }

    var dialect: Dialect {
        engine.dialect
    }

    var isKeys: Bool {
        engine.has(.keys)
    }

    var offset: Int {
        pages.last?.offset ?? 0
    }

    var filterExpression: String? {
        isKeys ? (keyPattern.isEmpty ? nil : keyPattern) : filter.expression(dialect)
    }

    var isEditable: Bool {
        kind == .table && engine.has(.apply) && !isSaving && !isReadOnly
    }

    var hasStructure: Bool {
        kind != nil && engine.has(.structure)
    }

    var isReadOnly: Bool {
        safeMode == .readOnly
    }

    var primaryKey: [String] {
        page?.primaryKey ?? []
    }

    var changeCount: Int {
        changes.edits.keys.count { $0 < rows.count && !changes.deleted.contains($0) } + changes.inserted + changes.deleted.count
    }

    func status(_ row: Int) -> Status? {
        row >= rows.count ? .inserted : changes.deleted.contains(row) ? .deleted : nil
    }

    func edit(_ row: Int, _ column: Int) -> Edit {
        changes.edits[row]?[column] ?? .value(row < rows.count ? rows[row][column] : nil)
    }

    func values(_ row: Int) -> [String?] {
        columns.indices.map { edit(row, $0).text }
    }

    func stage(_ edit: Edit, row: Int, column: Int) {
        let action = switch edit {
        case .value(nil): "Set NULL"
        case .default: "Set DEFAULT"
        case .value: "Edit Cell"
        }
        stage(action) { changes in
            changes.edits[row, default: [:]][column] = row < rows.count && edit == .value(rows[row][column]) ? nil : edit
            if changes.edits[row]?.isEmpty == true { changes.edits[row] = nil }
        }
    }

    func addRow() {
        stage("Add Row") { changes in
            changes.edits[rows.count + changes.inserted] = Dictionary(uniqueKeysWithValues: columns.indices.filter { columns[$0].default != nil }.map { ($0, .default) })
            changes.inserted += 1
        }
    }

    func duplicate(_ indexes: IndexSet) {
        stage("Duplicate Row") { changes in
            for row in indexes {
                let values = values(row)
                changes.edits[rows.count + changes.inserted] = Dictionary(uniqueKeysWithValues: columns.indices.compactMap { index in
                    let column = columns[index]
                    let isGenerated = primaryKey.contains(column.name) || Self.generated.contains { column.default?.contains($0) == true }
                    guard isGenerated else { return (index, .value(values[index])) }
                    return column.default == nil ? nil : (index, .default)
                })
                changes.inserted += 1
            }
        }
    }

    func delete(_ indexes: IndexSet) {
        stage("Delete Row") { changes in
            for row in indexes.reversed() {
                if row < rows.count { changes.deleted.insert(row) } else { changes.removeInserted(row) }
            }
        }
    }

    func revert(_ indexes: IndexSet) {
        stage("Revert Row") { changes in
            for row in indexes.reversed() {
                guard row < rows.count else { changes.removeInserted(row); continue }
                changes.deleted.remove(row)
                changes.edits[row] = nil
            }
        }
    }

    func discard() {
        stage("Discard Changes") { $0 = Changes() }
    }

    func save(confirmed: Bool = false) async -> Bool {
        guard !isSaving else { return false }
        isSaving = true
        defer { isSaving = false }

        do {
            if safeMode == .confirmWrites, !confirmed {
                let statements = try await process.apply(request(preview: true)).statements
                guard confirmWrites("Save \(plural(changeCount, "change")) to \(name)?", sql: statements.map { $0 + ";" }.joined(separator: "\n\n"), dialect: dialect, action: "Save") else { return false }
            }
            _ = try await process.apply(request(preview: false))
            reset()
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
                preview = try await process.apply(request).statements.map { $0 + ";" }.joined(separator: "\n\n")
            } catch {
                saveError = error.localizedDescription
            }
        }
    }

    func copyStatements(_ op: Change.Op, rows indexes: IndexSet) {
        let changes = indexes.filter { op == .insert || $0 < rows.count }.map { row in
            var change = Change(op: op, match: op == .update ? match(row) : nil)
            for (index, column) in columns.enumerated() where op == .insert || !primaryKey.contains(column.name) {
                switch edit(row, index) {
                case .value(let value): change.values[column.name] = .some(value)
                case .default: change.defaults.append(column.name)
                }
            }
            return change
        }
        Task {
            do {
                copyToPasteboard(try await statements(changes).map { $0 + ";" }.joined(separator: "\n"))
            } catch {
                saveError = error.localizedDescription
            }
        }
    }

    func statements(_ changes: [Change]) async throws -> [String] {
        try await process.apply(ApplyRequest(database: id.database ?? "", schema: schema, object: name, preview: true, changes: changes)).statements
    }

    func export(to url: URL, as format: ExportFormat, progress: Export) async throws {
        var file: ExportFile?
        var token: String?
        repeat {
            let page = try await process.browse(BrowseRequest(
                database: id.database ?? "",
                schema: schema,
                object: isKeys ? nil : name,
                sort: sorts.isEmpty && engine.has(.sort) ? primaryKey.map { Sort(column: $0, descending: false) } : sorts,
                filter: filterExpression,
                limit: Self.exportPageSize,
                page: token
            ))
            try Task.checkCancellation()
            let names = page.columns.map(\.name)
            let inserts = format == .sql && !page.rows.isEmpty ? page.rows.map { Change(op: .insert, values: Dictionary(uniqueKeysWithValues: zip(names, $0))) } : []
            let statements = inserts.isEmpty ? [] : try await statements(inserts)
            try Task.checkCancellation()

            if file == nil { file = try ExportFile(url: url, format: format, columns: page.columns) }
            try file?.write(page.rows, columns: page.columns, statements: statements)
            progress.rows += page.rows.count
            token = page.nextPage
        } while token != nil
        try file?.close()
    }

    func leave(then action: @escaping () -> Void) {
        guard changeCount > 0 else { return action() }
        let alert = NSAlert()
        alert.messageText = "Save \(plural(changeCount, "change")) to \(name)?"
        alert.addButton(withTitle: "Save")
        alert.addButton(withTitle: "Discard")
        alert.addButton(withTitle: "Cancel")

        switch alert.runModal() {
        case .alertFirstButtonReturn:
            Task { if await save() { action() } }
        case .alertSecondButtonReturn:
            reset()
            action()
        default:
            break
        }
    }

    func load() async {
        isLoading = true
        error = nil
        defer { isLoading = false }

        let request = BrowseRequest(
            database: id.database ?? "",
            schema: schema,
            object: isKeys ? nil : name,
            sort: sorts,
            filter: filterExpression,
            limit: pageSize,
            page: pages.last?.token
        )
        let start = ContinuousClock.now
        do {
            let page = try await process.browse(request)
            self.page = page
            duration = .now - start
            // A filtered or later page of a schemaless engine can lack fields the first page had.
            fields = request.filter == nil && request.page == nil ? page.columns : fields.map { field in page.columns.first { $0.name == field.name } ?? field } + page.columns.filter { column in !fields.contains { $0.name == column.name } }
            reset()
        } catch {
            self.error = error.localizedDescription
        }
    }

    func next() {
        guard let page, let token = page.nextPage, !isLoading else { return }
        leave { [self] in
            pages.append((token, offset + page.rows.count))
            Task { await load() }
        }
    }

    func back() {
        guard pages.count > 1, !isLoading else { return }
        leave { [self] in
            pages.removeLast()
            Task { await load() }
        }
    }

    func toggleSort(_ column: String) {
        guard engine.has(.sort) else { return }
        if sorts == [Sort(column: column, descending: false)] {
            reload(sorts: [Sort(column: column, descending: true)])
        } else if sorts == [Sort(column: column, descending: true)] {
            reload(sorts: [])
        } else {
            reload(sorts: [Sort(column: column, descending: false)])
        }
    }

    func sort(_ column: String, descending: Bool) {
        let sort = Sort(column: column, descending: descending)
        var next = sorts
        if let index = next.firstIndex(where: { $0.column == column }) { next[index] = sort } else { next.append(sort) }
        reload(sorts: next)
    }

    func removeSort(_ column: String) {
        reload(sorts: sorts.filter { $0.column != column })
    }

    func setPageSize(_ size: Int) {
        guard !isLoading else { return }
        leave { [self] in
            pageSize = size
            UserDefaults.standard.set(size, forKey: "pageSize")
            reload()
        }
    }

    func reload(filter: Filter? = nil, sorts: [Sort]? = nil) {
        guard !isLoading else { return }
        leave { [self] in
            if let filter { self.filter = filter }
            if let sorts { self.sorts = sorts }
            pages = [(nil, 0)]
            Task { await load() }
        }
    }

    func addCondition(_ condition: Filter.Condition) {
        var next = filter
        next.conditions.append(condition)
        reload(filter: next)
    }

    func replaceCondition(_ index: Int, with condition: Filter.Condition?) {
        guard filter.conditions.indices.contains(index) else { return }
        var next = filter
        if let condition { next.conditions[index] = condition } else { next.conditions.remove(at: index) }
        reload(filter: next)
    }

    func refetch() {
        guard !isLoading else { return }
        leave { [self] in Task { await load() } }
    }

    private func stage(_ action: String, _ change: (inout Changes) -> Void) {
        var next = changes
        change(&next)
        replace(with: next, action: action)
    }

    private func replace(with next: Changes, action: String) {
        guard next != changes else { return }
        let previous = changes
        changes = next
        saveError = nil
        undoManager?.registerUndo(withTarget: self) { $0.replace(with: previous, action: action) }
        undoManager?.setActionName(action)
    }

    private func reset() {
        changes = Changes()
        saveError = nil
        undoManager?.removeAllActions(withTarget: self)
    }

    private func request(preview: Bool) -> ApplyRequest {
        let updates = changes.edits.keys.filter { $0 < rows.count && !changes.deleted.contains($0) }.sorted().map { change(.update, $0) }
        let inserts = (rows.count..<rows.count + changes.inserted).map { change(.insert, $0) }
        let deletes = changes.deleted.sorted().map { change(.delete, $0) }
        return ApplyRequest(database: id.database ?? "", schema: schema, object: name, preview: preview, changes: updates + inserts + deletes)
    }

    private func change(_ op: Change.Op, _ row: Int) -> Change {
        var change = Change(op: op, match: op == .insert ? nil : match(row))
        guard op != .delete else { return change }

        for (column, edit) in (changes.edits[row] ?? [:]).sorted(by: { $0.key < $1.key }) {
            switch edit {
            case .value(let value): change.values[columns[column].name] = .some(value)
            case .default: change.defaults.append(columns[column].name)
            }
        }
        return change
    }

    private func match(_ row: Int) -> [String: String?] {
        let keys = primaryKey.isEmpty ? Array(columns.indices) : primaryKey.compactMap { name in columns.firstIndex { $0.name == name } }
        return Dictionary(uniqueKeysWithValues: keys.map { (columns[$0].name, rows[row][$0]) })
    }
}
