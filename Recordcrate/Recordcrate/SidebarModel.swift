import Foundation
import RecordcrateKit

enum SidebarRow: Hashable {
    case folder(String)
    case node(Node)
    case group(Node, DatabaseObject.Kind)

    var node: Node? {
        if case .node(let node) = self { node } else { nil }
    }
}

// What the sidebar shows, copied out of the workspace so one refresh sees one consistent state.
struct SidebarModel {
    struct Display: Equatable {
        enum Icon: Equatable {
            case engine(String), symbol(String)
        }

        var title: String
        var icon: Icon
        var isBold = false
        var detail: String?
        var isConnected = false
        var isReadOnly = false
        var isCurrent = false
        var isLoading = false
        var error: String?
    }

    private static let groups: [DatabaseObject.Kind] = [.function, .procedure, .sequence, .type]

    let filter: String
    let connections: [SavedConnection]
    private let databases: [UUID: [String]]
    private let schemas: [Node: [String]]
    private let objects: [Node: [DatabaseObject]]
    private let loading: Set<Node>
    private let errors: [Node: String]
    private let servers: [UUID: String]
    private let current: Node?
    private let engines: [String: Engine]

    init(_ workspace: Workspace) {
        filter = workspace.filter
        connections = workspace.connections
        databases = workspace.databases
        schemas = workspace.schemas
        objects = workspace.objects
        loading = workspace.loading
        errors = workspace.errors
        servers = workspace.servers
        current = workspace.current.map { .database($0.connection, $0.database) }
        engines = Dictionary(workspace.engines.map { ($0.id, $0) }) { first, _ in first }
    }

    func children(of row: SidebarRow?) -> [SidebarRow] {
        switch row {
        case nil:
            var seen: Set<String> = []
            return connections.compactMap { connection in
                guard let folder = connection.folder else { return isVisible(connection) ? .node(.connection(connection.id)) : nil }
                return seen.insert(folder).inserted && !members(of: folder).isEmpty ? .folder(folder) : nil
            }
        case .folder(let folder):
            return members(of: folder).map { .node(.connection($0.id)) }
        case .group(let parent, let kind):
            return shownObjects(in: parent).filter { $0.kind == kind }.map { .node(.definition(parent.connection, parent.database ?? "", parent.schema, $0)) }
        case .node(let node):
            return children(of: node)
        }
    }

    func isExpandable(_ row: SidebarRow) -> Bool {
        switch row {
        case .folder, .group, .node(.connection), .node(.schema): true
        case .node(.database(let id, _)): !isKeyed(id)
        default: false
        }
    }

    func display(_ row: SidebarRow) -> Display {
        switch row {
        case .folder(let folder):
            return Display(title: folder, icon: .symbol("folder"), detail: String(members(of: folder).count))
        case .group(let parent, let kind):
            return Display(title: kind.plural, icon: .symbol("folder"), detail: String(shownObjects(in: parent).count { $0.kind == kind }))
        case .node(let node):
            switch node {
            case .connection(let id):
                guard let connection = connection(id) else { break }
                return Display(
                    title: connection.name,
                    icon: .engine(connection.engine),
                    isBold: true,
                    detail: servers[id] ?? engines[connection.engine]?.name ?? connection.engine,
                    isConnected: databases[id] != nil,
                    isReadOnly: connection.safeMode == .readOnly,
                    isLoading: loading.contains(node),
                    error: errors[node]
                )
            case .database(_, let database):
                return Display(title: database, icon: .symbol("cylinder"), isBold: node == current, isCurrent: node == current, isLoading: loading.contains(node), error: errors[node])
            case .schema(_, _, let schema):
                return Display(title: schema, icon: .symbol("folder"), detail: String(objects[node]?.count { $0.kind.hasRows } ?? 0))
            case .object(_, _, _, let name):
                return Display(title: name, icon: .symbol((object(node)?.kind ?? .table).symbol))
            case .definition(_, _, _, let object):
                return Display(title: object.label, icon: .symbol(object.kind.symbol))
            default:
                break
            }
        }
        return Display(title: "", icon: .symbol("questionmark.square"))
    }

    func connection(_ id: UUID) -> SavedConnection? {
        connections.first { $0.id == id }
    }

    func object(_ node: Node) -> DatabaseObject? {
        guard case .object(_, _, _, let name) = node else { return nil }
        return objects[node.parent]?.first { $0.name == name }
    }

    func has(_ id: UUID, _ feature: Engine.Feature) -> Bool {
        connection(id).flatMap { engines[$0.engine] }?.has(feature) == true
    }

    func engine(of id: UUID) -> Engine? {
        connection(id).flatMap { engines[$0.engine] }
    }

    private func children(of node: Node) -> [SidebarRow] {
        switch node {
        case .connection(let id):
            let all = showsAll(under: node)
            return (databases[id] ?? []).filter { all || isVisible(.database(id, $0)) }.map { .node(.database(id, $0)) }
        case .database(let id, let database):
            guard !isKeyed(id) else { return [] }
            if let schemas = schemas[node], schemas.count != 1 {
                let all = showsAll(under: node)
                return schemas.filter { all || isVisible(.schema(id, database, $0)) }.map { .node(.schema(id, database, $0)) }
            }
            return relations(in: schemas[node]?.first.map { .schema(id, database, $0) } ?? node)
        case .schema:
            return relations(in: node)
        default:
            return []
        }
    }

    private func relations(in parent: Node) -> [SidebarRow] {
        let objects = shownObjects(in: parent)
        return objects.filter(\.kind.hasRows).map { .node(parent.object($0.name)) }
            + Self.groups.filter { kind in objects.contains { $0.kind == kind } }.map { .group(parent, $0) }
    }

    private func shownObjects(in parent: Node) -> [DatabaseObject] {
        let all = showsAll(under: parent)
        return (objects[parent] ?? []).filter { all || matches($0.name) }
    }

    private func members(of folder: String) -> [SavedConnection] {
        let all = matches(folder)
        return connections.filter { $0.folder == folder && (all || isVisible($0)) }
    }

    private func isKeyed(_ id: UUID) -> Bool {
        has(id, .keys)
    }

    private func matches(_ name: String) -> Bool {
        filter.isEmpty || name.localizedCaseInsensitiveContains(filter)
    }

    // A match on a name shows everything under it. A lone schema has no row of its own, so its name doesn't count.
    private func showsAll(under node: Node) -> Bool {
        switch node {
        case .connection(let id):
            return connection(id).map { matches($0.name) } ?? false
        case .database(let id, let database):
            return showsAll(under: .connection(id)) || matches(database)
        case .schema(let id, let database, let schema):
            let parent = Node.database(id, database)
            return showsAll(under: parent) || (schemas[parent]?.count != 1 && matches(schema))
        default:
            return false
        }
    }

    private func isVisible(_ connection: SavedConnection) -> Bool {
        matches(connection.name) || (databases[connection.id] ?? []).contains { isVisible(.database(connection.id, $0)) }
    }

    private func isVisible(_ node: Node) -> Bool {
        switch node {
        case .database(let id, let database):
            matches(database) || (objects[node] ?? []).contains { matches($0.name) }
                || (schemas[node] ?? []).contains { isVisible(.schema(id, database, $0)) }
        case .schema(_, _, let schema):
            matches(schema) || (objects[node] ?? []).contains { matches($0.name) }
        default:
            true
        }
    }
}
