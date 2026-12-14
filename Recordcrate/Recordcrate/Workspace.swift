import AppKit
import Observation
import RecordcrateKit
import os

enum Node: Hashable {
    case connection(UUID)
    case database(UUID, String)
    case schema(UUID, String, String)
    case object(UUID, String, String?, String)
    case query(UUID, UUID)
    case newTable(UUID, String, String?, UUID)
    case graph(UUID, String)
    case definition(UUID, String, String?, DatabaseObject)

    var connection: UUID {
        switch self {
        case .connection(let id), .database(let id, _), .schema(let id, _, _), .object(let id, _, _, _), .query(let id, _), .newTable(let id, _, _, _), .graph(let id, _), .definition(let id, _, _, _): id
        }
    }

    var database: String? {
        switch self {
        case .connection, .query: nil
        case .database(_, let database), .schema(_, let database, _), .object(_, let database, _, _), .newTable(_, let database, _, _), .graph(_, let database), .definition(_, let database, _, _): database
        }
    }
}

extension Node {
    var parent: Node {
        switch self {
        case .object(let id, let database, let schema?, _), .definition(let id, let database, let schema?, _): .schema(id, database, schema)
        default: .database(connection, database ?? "")
        }
    }

    var schema: String? {
        switch self {
        case .schema(_, _, let schema): schema
        case .object(_, _, let schema, _), .newTable(_, _, let schema, _), .definition(_, _, let schema, _): schema
        case .connection, .database, .query, .graph: nil
        }
    }

    func object(_ name: String) -> Node {
        switch self {
        case .schema(let id, let database, let schema): .object(id, database, schema, name)
        default: .object(connection, database ?? "", nil, name)
        }
    }
}

struct DatabaseRef: Hashable {
    let connection: UUID
    let database: String
}

struct Editing: Equatable {
    let id = UUID()
    let connection: UUID?
}

@Observable final class Workspace {
    static let helper = Bundle.main.bundleURL.appending(path: "Contents/Helpers/recordcrate-drivers")
    static let collapsedFoldersKey = "collapsedConnectionFolders"
    static let askpass = Bundle.main.url(forResource: "ssh-askpass", withExtension: nil)

    var engines: [Engine] = []
    var connections: [SavedConnection] = []
    var servers: [UUID: String] = [:]
    var databases: [UUID: [String]] = [:]
    var schemas: [Node: [String]] = [:]
    var objects: [Node: [DatabaseObject]] = [:]
    var loading: Set<Node> = []
    var errors: [Node: String] = [:]
    var expanded: Set<Node> = []
    var current: DatabaseRef?
    var tabs: [Tab] = [] { didSet { saveTabs() } }
    var active: Node? {
        didSet {
            if active != oldValue { wake() }
            saveTabs()
        }
    }
    var filter = ""
    var editing: Editing?
    var askingPassword: SavedConnection?
    var deleting: SavedConnection?
    var dropping: Node?
    var tableAction: TableAction?
    var naming: FolderNaming?
    var collapsedFolders = Set((UserDefaults.standard.string(forKey: Workspace.collapsedFoldersKey) ?? "").split(separator: "\n").map(String.init)) {
        didSet { UserDefaults.standard.set(collapsedFolders.sorted().joined(separator: "\n"), forKey: Self.collapsedFoldersKey) }
    }
    var queries = 0
    var showsInspector = false
    var textZoom = EditorSettings(.standard).zoom
    var importing: Import?
    var exporting: Export?
    var palette: Palette.Mode?
    let history = QueryHistory()
    let favorites = Favorites()
    @ObservationIgnored weak var undoManager: UndoManager?
    @ObservationIgnored var showSettings = {}

    var selection: Node? {
        didSet {
            if case .query = selection, let ref = tabs.first(where: { $0.id == selection })?.ref {
                active = selection
                current = ref
            }
            guard let selection, let database = selection.database else { return }
            current = DatabaseRef(connection: selection.connection, database: database)
            switch selection {
            case .object:
                openTab(selection)
            case .definition(_, _, _, let object):
                openDefinition(selection, object: object)
            case .newTable, .graph:
                active = selection
            case .database(let id, _) where has(id, .keys):
                openTab(selection)
            default:
                break
            }
        }
    }

    var activeTab: Tab? {
        tabs.first { $0.id == active }
    }

    var activeQuery: QueryTab? {
        if case .query(let tab)? = activeTab { tab } else { nil }
    }

    var activeBrowse: BrowseTab? {
        if case .browse(let tab)? = activeTab { tab } else { nil }
    }

    var activeGraph: GraphTab? {
        if case .graph(let tab)? = activeTab { tab } else { nil }
    }

    var activeResult: ResultSet? {
        guard let tab = activeQuery, case .result(let index) = tab.pane, tab.results.indices.contains(index) else { return nil }
        return tab.results[index]
    }

    var activeStructure: StructureEditor? {
        switch activeTab {
        case .browse(let tab) where tab.mode == .structure: tab.structure
        case .create(let editor): editor
        default: nil
        }
    }

    var inspected: (any GridSource)? {
        activeBrowse ?? activeResult
    }

    var canExport: Bool {
        activeBrowse?.page != nil || activeResult != nil
    }

    var target: DatabaseRef? {
        activeQuery?.ref ?? current
    }

    var canQuery: Bool {
        target.map { isOpen($0.connection) && has($0.connection, .execute) } == true
    }

    @ObservationIgnored private var columns: [Node: [Catalog.Column]] = [:]
    @ObservationIgnored private var reconnects: [UUID: Int] = [:]
    @ObservationIgnored private var importLimits: [UUID: Int] = [:]
    private var processes: [UUID: DriverProcess] = [:]
    private var tunnels: [UUID: SSHTunnel] = [:]
    @ObservationIgnored private let store = ConnectionStore()
    @ObservationIgnored private let savedTabs = JSONFile<SavedTabs>(SavedTabs.defaultURL)
    @ObservationIgnored private var saving: Task<Void, Never>?
    @ObservationIgnored private var hasRestored = false
    @ObservationIgnored private let logger = Logger(subsystem: Bundle.main.bundleIdentifier ?? "Recordcrate", category: "workspace")

    func start() async {
        do {
            connections = try store.load().groupedByFolder()
        } catch {
            logger.error("Loading connections failed: \(error.localizedDescription, privacy: .public)")
        }

        do {
            engines = try await DriverProcess(executable: Self.helper).describe()
        } catch {
            logger.error("Describing engines failed: \(error.localizedDescription, privacy: .public)")
        }
        restoreTabs()
    }

    func saveTabs() {
        guard hasRestored, saving == nil else { return }
        saving = Task {
            try? await Task.sleep(for: .seconds(1))
            saving = nil
            writeTabs()
        }
    }

    func writeTabs(waiting: Bool = false) {
        guard hasRestored else { return }
        let listed = tabs.compactMap { tab in tab.saved.map { (tab.id, $0) } }
        savedTabs.save(SavedTabs(tabs: listed.map(\.1), active: listed.firstIndex { $0.0 == active }))
        if waiting { savedTabs.waitForWrites() }
    }

    private func restoreTabs() {
        defer { hasRestored = true }
        guard UserDefaults.standard.object(forKey: "restoresTabs") as? Bool ?? true, let saved = savedTabs.load() else { return }
        let dormant = saved.tabs.map { connection($0.connection) == nil ? nil : DormantTab($0) }
        tabs = dormant.compactMap { $0.map(Tab.dormant) } + tabs
        for case .query(_, let number, _) in saved.tabs.map(\.content) { queries = max(queries, number) }
        if active == nil, let index = saved.active, dormant.indices.contains(index), let tab = dormant[index] { selection = tab.id }
    }

    // A restored tab connects and loads only once it is looked at.
    private func wake() {
        guard let index = tabs.firstIndex(where: { $0.id == active }), case .dormant(let tab) = tabs[index] else { return }
        let id = tab.id.connection
        guard isOpen(id), !loading.contains(.connection(id)) else {
            if errors[.connection(id)] == nil { open(id) }
            return
        }
        if let live = live(tab) { tabs[index] = live }
    }

    private func live(_ tab: DormantTab) -> Tab? {
        switch tab.saved.content {
        case .browse(let saved):
            return browseTab(tab.id, kind: saved.kind) { browse in
                browse.sorts = saved.sorts
                browse.filter = saved.filter
                browse.keyPattern = saved.keyPattern
                browse.mode = BrowseTab.Mode(rawValue: saved.mode) ?? .data
            }
            .map(Tab.browse)
        case .query(let id, let number, let text):
            return queryTab(id, number: number, text: text, ref: DatabaseRef(connection: tab.id.connection, database: tab.saved.database)).map(Tab.query)
        case .graph(let schema, let table, let tableSchema):
            guard let process = processes[tab.id.connection], let engine = engine(of: tab.id.connection) else { return nil }
            return .graph(GraphTab(id: tab.id, schema: schema, focus: table.map { TableKey(schema: tableSchema, name: $0) }, hasSchemas: engine.schemas, process: process))
        case .definition(_, let object):
            return definitionTab(tab.id, object: object).map(Tab.definition)
        }
    }

    func connection(_ id: UUID) -> SavedConnection? {
        connections.first { $0.id == id }
    }

    func engine(_ id: String) -> Engine? {
        engines.first { $0.id == id }
    }

    func engine(of id: UUID) -> Engine? {
        connection(id).flatMap { engine($0.engine) }
    }

    func has(_ id: UUID, _ feature: Engine.Feature) -> Bool {
        engine(of: id)?.has(feature) == true
    }

    func isOpen(_ id: UUID) -> Bool {
        processes[id] != nil
    }

    func setExpanded(_ node: Node, _ isExpanded: Bool) {
        guard isExpanded else {
            expanded.remove(node)
            return
        }

        expanded.insert(node)
        switch node {
        case .connection(let id) where processes[id] == nil:
            open(id)
        case .database where schemas[node] == nil && objects[node] == nil:
            Task { await load(node) }
        default:
            break
        }
    }

    func open(_ id: UUID, password: String? = nil) {
        let node = Node.connection(id)
        guard let connection = connection(id), !loading.contains(node) else { return }
        guard password != nil || connection.passwordPolicy == .keychain else {
            askingPassword = connection
            return
        }

        expanded.insert(node)
        errors[node] = nil
        loading.insert(node)
        Task { await connect(connection, password: password ?? Keychain.password(for: id)) }
    }

    func disconnect(_ id: UUID, then action: @escaping () -> Void = {}) {
        leave(tabs.filter { $0.id.connection == id }) { [self] in
            drop(id)
            action()
        }
    }

    private func drop(_ id: UUID, keepsTabs: Bool = false) {
        if !keepsTabs { reconnects[id] = nil }
        if keepsTabs {
            for tab in tabs where tab.id.connection == id { forget(tab) }
            tabs = tabs.map { tab in tab.id.connection == id ? tab.saved.map { .dormant(DormantTab($0)) } ?? tab : tab }
        }
        let process = processes.removeValue(forKey: id)
        Task { await process?.terminate() }
        tunnels.removeValue(forKey: id)?.close()

        servers[id] = nil
        importLimits[id] = nil
        databases[id] = nil
        schemas = schemas.filter { $0.key.connection != id }
        objects = objects.filter { $0.key.connection != id }
        errors = errors.filter { $0.key.connection != id }
        columns = columns.filter { $0.key.connection != id }
        expanded = expanded.filter { $0.connection != id }
        if current?.connection == id { current = nil }
        closeTabs { tab in
            if keepsTabs, case .dormant = tab { return false }
            return tab.id.connection == id
        }
    }

    func setTarget(_ ref: DatabaseRef) {
        activeQuery?.database = ref.database
        current = ref
    }

    func newQuery(_ text: String = "", on ref: DatabaseRef? = nil) {
        guard let ref = ref ?? target, let tab = queryTab(UUID(), number: queries + 1, text: text, ref: ref) else { return }
        queries += 1
        tabs.append(.query(tab))
        selection = tab.id
    }

    private func queryTab(_ id: UUID, number: Int, text: String, ref: DatabaseRef) -> QueryTab? {
        guard let process = processes[ref.connection], let connection = connection(ref.connection), let engine = engine(connection.engine), engine.has(.execute) else { return nil }
        let tab = QueryTab(id: id, connection: connection, engine: engine, database: ref.database, number: number, text: text, process: process, history: history)
        tab.editor.changed = { [weak self] in self?.saveTabs() }
        tab.catalog = { [weak self, weak tab] completer, context in
            guard let self, let tab else { return Catalog() }
            return catalog(tab.ref, completer, context) { tab.editor.updateCompletions() }
        }
        return tab
    }

    private func catalog(_ ref: DatabaseRef, _ completer: Completer, _ context: Completer.Context, update: @escaping () -> Void) -> Catalog {
        let root = Node.database(ref.connection, ref.database)
        guard schemas[root] != nil || objects[root] != nil else {
            if !has(ref.connection, .keys), !loading.contains(root), errors[root] == nil {
                Task {
                    await load(root)
                    update()
                }
            }
            return Catalog()
        }

        let parents = schemas[root].map { $0.map { Node.schema(ref.connection, ref.database, $0) } } ?? [root]
        var catalog = Catalog(schemas: schemas[root] ?? [])
        catalog.tables = parents.flatMap { parent in
            (objects[parent] ?? []).filter(\.kind.hasRows).map { object in
                Catalog.Table(schema: parent.schema, name: object.name, kind: object.kind, columns: columns[parent.object(object.name)] ?? [])
            }
        }
        let missing = completer.tables(for: context, in: catalog).filter { table in
            let parent = table.schema.map { Node.schema(ref.connection, ref.database, $0) } ?? root
            return columns[parent.object(table.name)] == nil
        }
        for table in missing { loadColumns(table, root: root, update: update) }
        return catalog
    }

    private func loadColumns(_ table: Catalog.Table, root: Node, update: @escaping () -> Void) {
        guard let process = processes[root.connection], let database = root.database, has(root.connection, .structure) else { return }
        let node = (table.schema.map { Node.schema(root.connection, database, $0) } ?? root).object(table.name)
        columns[node] = []
        Task {
            guard let structure = try? await process.structure(database: database, schema: table.schema, object: table.name) else { return }
            columns[node] = structure.columns.map { Catalog.Column(name: $0.name, type: $0.type) }
            update()
        }
    }

    func close(_ tab: Node) {
        leave(tabs.filter { $0.id == tab }) { [self] in closeTabs { $0.id == tab } }
    }

    func moveTab(_ tab: Node, to target: Node) {
        guard let from = tabs.firstIndex(where: { $0.id == tab }), let to = tabs.firstIndex(where: { $0.id == target }) else { return }
        tabs.insert(tabs.remove(at: from), at: to)
    }

    func selectTab(offset: Int) {
        guard let index = tabs.firstIndex(where: { $0.id == active }) else { return }
        selection = tabs[(index + offset + tabs.count) % tabs.count].id
    }

    func refresh(_ node: Node) {
        guard processes[node.connection] != nil else { return open(node.connection) }

        Task {
            await load(node)
            guard case .connection(let id) = node else { return }
            for database in expanded where database.connection == id {
                if case .database = database { await load(database) }
            }
        }
    }

    func reloadCurrent() {
        if let structure = activeStructure {
            structure.leave { Task { await structure.load() } }
        } else if case .browse(let tab)? = activeTab {
            tab.refetch()
        } else if let graph = activeGraph {
            Task { await graph.load() }
        }
        if let current { refresh(.database(current.connection, current.database)) }
    }

    func load(_ node: Node) async {
        guard let process = processes[node.connection], !loading.contains(node) else { return }
        loading.insert(node)
        errors[node] = nil
        columns = columns.filter { $0.key.connection != node.connection || node.database != nil && $0.key.database != node.database }
        defer { loading.remove(node) }

        do {
            switch node {
            case .connection(let id):
                databases[id] = try await process.databases()
            case .database(let id, let database) where engine(of: id)?.schemas == true:
                let names = try await process.schemas(database: database)
                try await withThrowingTaskGroup(of: (String, [DatabaseObject]).self) { group in
                    for name in names {
                        group.addTask { (name, try await process.objects(database: database, schema: name)) }
                    }
                    for try await (name, list) in group { objects[.schema(id, database, name)] = list }
                }
                schemas[node] = names
            case .database(_, let database):
                objects[node] = try await process.objects(database: database, schema: nil)
            case .schema, .object, .query, .newTable, .graph, .definition:
                break
            }
        } catch {
            if processes[node.connection] === process { errors[node] = error.localizedDescription }
        }
    }

    func test(_ connection: SavedConnection, password: String, sshPassword: String, secrets: [String: String]) async throws -> (server: String, duration: Duration) {
        let process = try DriverProcess(executable: Self.helper)
        let start = ContinuousClock.now
        let tunnel = connection.ssh.enabled ? try await openTunnel(connection, password: sshPassword) { _ in } : nil
        defer { tunnel?.close() }

        let connected = try await process.connect(connection.connectParams(password: password, secrets: secrets, tunnelPort: tunnel?.port))
        return (connected.server, .now - start)
    }

    func closeTunnels() {
        for tunnel in tunnels.values { tunnel.close() }
    }

    func newConnection() {
        editing = Editing(connection: nil)
    }

    func edit(_ id: UUID) {
        if connection(id) != nil { editing = Editing(connection: id) }
    }

    func secrets(of connection: SavedConnection) -> [String: String] {
        let fields = engine(connection.engine)?.secrets ?? []
        return Dictionary(uniqueKeysWithValues: fields.compactMap { field in Keychain.password(for: connection.id, field: field.id).map { (field.id, $0) } })
    }

    func save(_ connection: SavedConnection, password: String, sshPassword: String, secrets: [String: String]) throws {
        if connection.passwordPolicy == .keychain, !password.isEmpty {
            try Keychain.setPassword(password, for: connection.id)
        } else {
            Keychain.deletePassword(for: connection.id)
        }
        if connection.ssh.auth == .password, connection.ssh.passwordPolicy == .keychain, !sshPassword.isEmpty {
            try Keychain.setPassword(sshPassword, for: connection.id, ssh: true)
        } else {
            Keychain.deletePassword(for: connection.id, ssh: true)
        }
        for field in engine(connection.engine)?.secrets ?? [] {
            if let secret = secrets[field.id], !secret.isEmpty {
                try Keychain.setPassword(secret, for: connection.id, field: field.id)
            } else {
                Keychain.deletePassword(for: connection.id, field: field.id)
            }
        }

        if let index = connections.firstIndex(where: { $0.id == connection.id }) {
            connections[index] = connection
        } else {
            connections.append(connection)
        }
        persist()
    }

    func reconnect(_ id: UUID, password: String?) {
        guard processes[id] != nil else { return }
        leave(tabs.filter { $0.id.connection == id }) { [self] in
            drop(id, keepsTabs: true)
            open(id, password: password?.isEmpty == false ? password : nil)
        }
    }

    func duplicate(_ id: UUID) {
        guard let index = connections.firstIndex(where: { $0.id == id }) else { return }
        var copy = connections[index]
        copy.id = UUID()
        copy.name += " copy"
        if let password = Keychain.password(for: id) { try? Keychain.setPassword(password, for: copy.id) }
        if let password = Keychain.password(for: id, ssh: true) { try? Keychain.setPassword(password, for: copy.id, ssh: true) }
        for (field, secret) in secrets(of: connections[index]) { try? Keychain.setPassword(secret, for: copy.id, field: field) }
        connections.insert(copy, at: index + 1)
        persist()
    }

    var folders: [String] {
        Set(connections.compactMap(\.folder)).sorted { $0.localizedStandardCompare($1) == .orderedAscending }
    }

    func move(_ ids: [UUID], to folder: String?, before anchor: UUID? = nil) {
        connections.move(ids, to: folder, before: anchor)
        persist()
    }

    func moveFolder(_ folder: String, before anchor: UUID?) {
        connections.moveFolder(folder, before: anchor)
        persist()
    }

    func removeFromFolder(_ id: UUID) {
        guard let folder = connection(id)?.folder, let last = connections.lastIndex(where: { $0.folder == folder }) else { return }
        move([id], to: nil, before: connections[(last + 1)...].first?.id)
    }

    func renameFolder(_ folder: String, to name: String?) {
        for index in connections.indices where connections[index].folder == folder {
            connections[index].folder = name
        }
        connections = connections.groupedByFolder()
        if collapsedFolders.remove(folder) != nil, let name { collapsedFolders.insert(name) }
        persist()
    }

    func delete(_ id: UUID) {
        disconnect(id) { [self] in
            if selection?.connection == id { selection = nil }
            for field in connection(id).flatMap({ engine($0.engine) })?.secrets ?? [] { Keychain.deletePassword(for: id, field: field.id) }
            connections.removeAll { $0.id == id }
            favorites.release(id)
            Keychain.deletePassword(for: id)
            Keychain.deletePassword(for: id, ssh: true)
            persist()
        }
    }

    func export() {
        if let tab = activeBrowse, tab.page != nil {
            guard let (url, format) = ExportFormat.choose(name: tab.name, from: tab.engine.has(.apply) ? ExportFormat.allCases : [.csv, .json]) else { return }
            let export = Export(name: tab.name, total: tab.page?.total.flatMap { $0.exact ? $0.count : nil })
            exporting = export
            export.task = Task {
                do {
                    try await tab.export(to: url, as: format, progress: export)
                } catch {
                    try? FileManager.default.removeItem(at: url)
                    if !(error is CancellationError) { NSAlert(error: error).runModal() }
                }
                exporting = nil
            }
        } else if let result = activeResult, let (url, format) = ExportFormat.choose(name: "Result \(result.number)", from: [.csv, .json]) {
            let export = Export(name: "Result \(result.number)", total: nil)
            exporting = export
            export.task = Task {
                do {
                    var file = try ExportFile(url: url, format: format, columns: result.columns)
                    try await result.export({ rows in try file.write(rows, columns: result.columns) }, progress: export)
                    try file.close()
                } catch {
                    try? FileManager.default.removeItem(at: url)
                    if !(error is CancellationError) { NSAlert(error: error).runModal() }
                }
                exporting = nil
            }
        }
    }

    func startImport(into table: Node? = nil) {
        let active = activeBrowse.flatMap { $0.kind == .table ? $0.id : nil }
        guard let ref = table.flatMap({ node in node.database.map { DatabaseRef(connection: node.connection, database: $0) } }) ?? target else { return }
        let table = table ?? active.flatMap { $0.connection == ref.connection && $0.database == ref.database ? $0 : nil }
        guard let process = processes[ref.connection], let connection = connection(ref.connection), let engine = engine(connection.engine), let url = Import.chooseFile() else { return }

        Task {
            let root = Node.database(ref.connection, ref.database)
            if schemas[root] == nil, objects[root] == nil { await load(root) }
            let parents = schemas[root].map { $0.map { Node.schema(ref.connection, ref.database, $0) } } ?? [root]
            let tables = parents.flatMap { parent in (objects[parent] ?? []).filter { $0.kind == .table }.map { parent.object($0.name) } }
            do {
                importing = try Import(url: url, ref: ref, table: table, tables: tables, engine: engine, limit: importLimits[ref.connection], connectionName: connection.name, process: process) { table in self.imported(table, into: root) }
            } catch {
                NSAlert(error: error).runModal()
            }
        }
    }

    private func imported(_ table: Node?, into root: Node) {
        if table == nil { refresh(root) }
        for case .browse(let tab) in tabs where tab.changeCount == 0 && (tab.id == table || table == nil && tab.id.connection == root.connection) { tab.refetch() }
    }

    func copyURL(_ id: UUID) {
        guard let connection = connection(id) else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(connection.url, forType: .string)
    }

    private func connect(_ connection: SavedConnection, password: String?) async {
        let id = connection.id
        let node = Node.connection(id)
        defer { loading.remove(node) }

        let process: DriverProcess
        do {
            process = try DriverProcess(executable: Self.helper) { [weak self] process in
                guard let self else { return }
                Task { @MainActor in self.exited(process, connection: id) }
            }
        } catch {
            errors[node] = error.localizedDescription
            return
        }
        processes[id] = process

        do {
            var tunnelPort: Int?
            if connection.ssh.enabled {
                let sshPassword = connection.ssh.auth == .password && connection.ssh.passwordPolicy == .keychain ? Keychain.password(for: id, ssh: true) : nil
                let tunnel = try await openTunnel(connection, password: sshPassword) { [weak self] reason in self?.tunnelClosed(id, reason: reason) }
                guard processes[id] === process else { return tunnel.close() }
                tunnels[id] = tunnel
                tunnelPort = tunnel.port
            }

            let connected = try await process.connect(connection.connectParams(password: password, secrets: secrets(of: connection), tunnelPort: tunnelPort))
            servers[id] = connected.server
            importLimits[id] = connected.importLimit
            if current == nil { current = DatabaseRef(connection: id, database: connected.database) }
            databases[id] = try await process.databases()
            reconnects[id] = nil
            loading.remove(node)
            wake()
        } catch {
            guard processes[id] === process else { return }
            drop(id, keepsTabs: true)
            errors[node] = error.localizedDescription
        }
    }

    func follow(_ column: Page.Column, value: String, from id: Node) {
        guard let reference = column.references, let database = id.database else { return }
        let node = Node.object(id.connection, database, reference.schema, reference.table)
        let filter = Filter([.comparison(.equal(Page.Column(name: reference.column, type: column.type, kind: column.kind), value))])

        if case .browse(let tab)? = tabs.first(where: { $0.id == node }) {
            tab.reload(filter: filter)
        } else {
            openTab(node, filter: filter)
        }
        selection = node
    }

    func createTable(in node: Node) {
        guard let process = processes[node.connection], let connection = connection(node.connection), let engine = engine(connection.engine), let database = node.database else { return }
        let schema: String? = switch node {
        case .schema(_, _, let schema): schema
        default: schemas[node].flatMap { $0.contains("public") ? "public" : $0.first }
        }

        let editor = StructureEditor(id: .newTable(node.connection, database, schema, UUID()), engine: engine, safeMode: connection.safeMode, process: process)
        editor.undoManager = undoManager
        editor.saved = { [weak self, weak editor] in
            if let editor { self?.created(editor) }
        }
        tabs.append(.create(editor))
        selection = editor.id
    }

    func showGraph(_ node: Node) {
        guard let process = processes[node.connection], let database = node.database, let engine = engine(of: node.connection), engine.has(.graph) else { return }
        let hasSchemas = engine.schemas
        let names = schemas[.database(node.connection, database)] ?? []
        let (schema, focus): (String?, TableKey?) = switch node {
        case .schema(_, _, let schema): (schema, nil)
        case .object(_, _, let schema, let name): (schema, TableKey(schema: schema, name: name))
        default: (hasSchemas ? (names.contains("public") || names.isEmpty ? "public" : names.first) : nil, nil)
        }

        let id = Node.graph(node.connection, database)
        if case .graph(let tab)? = tabs.first(where: { $0.id == id }) {
            tab.show(schema: schema, focus: focus)
        } else {
            tabs.append(.graph(GraphTab(id: id, schema: schema, focus: focus, hasSchemas: hasSchemas, process: process)))
        }
        selection = id
    }

    func truncateTable(_ node: Node) {
        guard case .object(let id, let database, let schema, let name) = node, let process = processes[id] else { return }
        let alert = NSAlert()
        alert.messageText = "Truncate \(name)?"
        alert.informativeText = "Every row in the table is deleted. This can't be undone."
        alert.addButton(withTitle: "Truncate").hasDestructiveAction = true
        alert.addButton(withTitle: "Cancel")
        guard alert.runModal() == .alertFirstButtonReturn else { return }

        Task {
            do {
                _ = try await process.alter(AlterRequest(database: database, schema: schema, object: name, preview: false, changes: [.truncateTable]))
                if case .browse(let tab)? = tabs.first(where: { $0.id == node }) { tab.refetch() }
            } catch {
                NSAlert(error: error).runModal()
            }
        }
    }

    func dropTable(_ node: Node) {
        guard case .object(let id, let database, let schema, let name) = node, let process = processes[id] else { return }
        Task {
            do {
                _ = try await process.alter(AlterRequest(database: database, schema: schema, object: name, preview: false, changes: [.dropTable]))
                closeTabs { $0.id == node }
                await load(.database(id, database))
            } catch {
                NSAlert(error: error).runModal()
            }
        }
    }

    private func created(_ editor: StructureEditor) {
        guard case .newTable(let id, let database, let schema, _) = editor.id else { return }
        let node = Node.object(id, database, schema, editor.name)
        undoManager?.removeAllActions(withTarget: editor)

        Task {
            await load(.database(id, database))
            guard let index = tabs.firstIndex(where: { $0.id == editor.id }), let tab = browseTab(node) else { return }
            tabs[index] = .browse(tab)
            selection = node
        }
    }

    private func openTab(_ node: Node, filter: Filter = Filter()) {
        let index = tabs.firstIndex { $0.id == node }
        if let index, case .dormant = tabs[index], !filter.conditions.isEmpty, let tab = browseTab(node, configure: { $0.filter = filter }) {
            tabs[index] = .browse(tab)
        } else if index == nil {
            guard let tab = browseTab(node, configure: { $0.filter = filter }) else { return }
            tabs.append(.browse(tab))
        }
        active = node
    }

    private func browseTab(_ node: Node, kind: DatabaseObject.Kind? = nil, configure: (BrowseTab) -> Void = { _ in }) -> BrowseTab? {
        guard let process = processes[node.connection], let connection = connection(node.connection), let engine = engine(connection.engine) else { return nil }
        let tab = BrowseTab(id: node, kind: kind ?? self.kind(of: node), engine: engine, safeMode: connection.safeMode, process: process)
        configure(tab)
        tab.undoManager = undoManager
        tab.structure.undoManager = undoManager
        tab.structure.saved = { [weak self, weak tab] in
            tab?.refetch()
            self?.refresh(.database(node.connection, node.database ?? ""))
        }
        Task { await tab.load() }
        return tab
    }

    private func leave(_ tabs: [Tab], then action: @escaping () -> Void) {
        guard let tab = tabs.first else { return action() }
        let rest = Array(tabs.dropFirst())
        switch tab {
        case .browse(let tab): tab.leave { tab.structure.leave { self.leave(rest, then: action) } }
        case .create(let editor): editor.leave { self.leave(rest, then: action) }
        case .query, .graph, .dormant, .definition: leave(rest, then: action)
        }
    }

    private func closeTabs(where shouldClose: (Tab) -> Bool) {
        let index = tabs.firstIndex { $0.id == active } ?? 0
        for tab in tabs.filter(shouldClose) { forget(tab) }
        tabs.removeAll(where: shouldClose)
        guard !tabs.contains(where: { $0.id == active }) else { return }

        active = nil
        selection = tabs.isEmpty ? nil : tabs[min(index, tabs.count - 1)].id
    }

    private func forget(_ tab: Tab) {
        switch tab {
        case .query(let tab):
            for result in tab.results { result.close() }
            tab.endSession()
        case .browse(let tab):
            undoManager?.removeAllActions(withTarget: tab)
            undoManager?.removeAllActions(withTarget: tab.structure)
        case .create(let editor):
            undoManager?.removeAllActions(withTarget: editor)
        case .graph, .dormant, .definition:
            break
        }
    }

    private func openDefinition(_ node: Node, object: DatabaseObject) {
        if !tabs.contains(where: { $0.id == node }) {
            guard let tab = definitionTab(node, object: object) else { return }
            tabs.append(.definition(tab))
        }
        active = node
    }

    private func definitionTab(_ node: Node, object: DatabaseObject) -> DefinitionTab? {
        guard let process = processes[node.connection], let engine = engine(of: node.connection) else { return nil }
        let tab = DefinitionTab(id: node, object: object, dialect: engine.dialect, process: process)
        Task { await tab.load() }
        return tab
    }

    // Opens a view's or routine's definition straight in a query tab, ready to change and run.
    func editDefinition(_ node: Node) {
        guard case .definition(let id, let database, let schema, let object) = node, let process = processes[id] else { return }
        Task {
            do {
                let ddl = try await process.definition(database: database, schema: schema, object: object)
                newQuery(ddl, on: DatabaseRef(connection: id, database: database))
            } catch {
                NSAlert(error: error).runModal()
            }
        }
    }

    func renameTable(_ node: Node, to name: String) {
        changeTable(node, .renameTable(name), action: "Rename") { [self] in
            closeTabs { $0.id == node }
            selection = node.parent.object(name)
        }
    }

    func copyTable(_ node: Node, as name: String, data: Bool) {
        changeTable(node, .copyTable(name: name, data: data), action: "Copy") { [self] in selection = node.parent.object(name) }
    }

    private func changeTable(_ node: Node, _ change: AlterChange, action: String, then done: @escaping () -> Void) {
        guard case .object(let id, let database, let schema, let name) = node, let process = processes[id], let connection = connection(id) else { return }
        Task {
            do {
                if connection.safeMode == .confirmWrites {
                    let preview = try await process.alter(AlterRequest(database: database, schema: schema, object: name, preview: true, changes: [change]))
                    guard confirmWrites("\(action) \(name)?", sql: preview.statements.map { $0 + ";" }.joined(separator: "\n\n"), dialect: engine(of: id)?.dialect ?? .postgres, action: action) else { return }
                }
                _ = try await process.alter(AlterRequest(database: database, schema: schema, object: name, preview: false, changes: [change]))
                await load(.database(id, database))
                done()
            } catch {
                NSAlert(error: error).runModal()
            }
        }
    }

    private func kind(of node: Node) -> DatabaseObject.Kind? {
        guard case .object(let id, let database, let schema, let name) = node else { return nil }
        return objects[schema.map { .schema(id, database, $0) } ?? .database(id, database)]?.first { $0.name == name && $0.kind.hasRows }?.kind
    }

    private func openTunnel(_ connection: SavedConnection, password: String?, onExit: @escaping (String) -> Void) async throws -> SSHTunnel {
        try await SSHTunnel(connection, defaultPort: engine(connection.engine)?.defaultPort, askpass: Self.askpass, password: password, onExit: onExit)
    }

    private func tunnelClosed(_ id: UUID, reason: String) {
        drop(id, keepsTabs: true)
        reconnect(id, after: "SSH tunnel closed: \(reason)")
    }

    private func exited(_ process: DriverProcess, connection id: UUID) {
        guard processes[id] === process else { return }
        drop(id, keepsTabs: true)
        reconnect(id, after: DriverError.exited.localizedDescription)
    }

    // A tunnel that died with sleep or a crashed driver comes back on its own a few times, when it needs no password typed.
    private func reconnect(_ id: UUID, after reason: String) {
        let node = Node.connection(id)
        let attempt = reconnects[id, default: 0]
        guard let connection = connection(id), attempt < 3, connection.passwordPolicy == .keychain,
              !connection.ssh.enabled || connection.ssh.auth != .password || connection.ssh.passwordPolicy == .keychain else {
            errors[node] = reason
            return
        }
        reconnects[id] = attempt + 1
        errors[node] = "\(reason) Reconnecting…"
        Task {
            try? await Task.sleep(for: .seconds(1 << attempt))
            guard !isOpen(id), errors[node]?.hasSuffix("Reconnecting…") == true else { return }
            open(id)
        }
    }

    private func persist() {
        do {
            try store.save(connections)
        } catch {
            logger.error("Saving connections failed: \(error.localizedDescription, privacy: .public)")
        }
    }
}
