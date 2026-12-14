import RecordcrateKit
import SwiftUI

struct Sidebar: View {
    @Environment(Workspace.self) private var workspace
    @Environment(Shortcuts.self) private var shortcuts
    @State private var openFolders: Set<String> = []
    @State private var dropFolder: String?
    @AppStorage("collapsedConnectionFolders") private var collapsedFolders = ""

    var body: some View {
        @Bindable var workspace = workspace

        List(selection: $workspace.selection) {
            Section {
                ForEach(workspace.folders, id: \.self) { folder in
                    folderNode(folder)
                }
                ForEach(workspace.connections.filter { $0.folder == nil && isVisible($0) }) { connection in
                    connectionNode(connection)
                }
            } header: {
                HStack {
                    Text("Connections")
                    Spacer()
                    Button("New Connection", systemImage: "plus") { workspace.newConnection() }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                }
                .dropDestination(for: String.self) { ids, _ in move(ids, to: nil) }
            }
        }
        .searchable(text: $workspace.filter, placement: .sidebar, prompt: "Filter")
        .navigationSplitViewColumnWidth(min: 240, ideal: 320)
    }

    @ViewBuilder private func folderNode(_ folder: String) -> some View {
        let all = matches(folder)
        let members = workspace.connections.filter { $0.folder == folder && (all || isVisible($0)) }

        if !members.isEmpty {
            DisclosureGroup(isExpanded: folderExpansion(folder)) {
                ForEach(members) { connection in
                    connectionNode(connection)
                }
            } label: {
                Label {
                    HStack {
                        Text(folder)
                        Spacer()
                        Text("\(members.count)").foregroundStyle(.secondary)
                    }
                } icon: {
                    Image(systemName: "folder")
                }
                .listItemTint(.monochrome)
                .frame(maxWidth: .infinity, alignment: .leading)
                // The drop area covers the whole row, so the list's own highlight, which skips the text, never shows.
                .padding(Self.rowInset)
                .contentShape(.rect)
                .dropDestination(for: String.self) { ids, _ in
                    move(ids, to: folder)
                    return true
                } isTargeted: { dropFolder = $0 ? folder : dropFolder == folder ? nil : dropFolder }
                .background {
                    if dropFolder == folder {
                        RoundedRectangle(cornerRadius: 6).fill(Color.accentColor)
                    }
                }
                .padding(-Self.rowInset)
                .onTapGesture(count: 2) { folderExpansion(folder).wrappedValue.toggle() }
                .contextMenu {
                    Button("Rename Folder…") { workspace.naming = FolderNaming(folder: folder) }
                    Button("Remove Folder") { workspace.renameFolder(folder, to: nil) }
                }
            }
        }
    }

    private static let rowInset = EdgeInsets(top: 7, leading: 16, bottom: 7, trailing: 7)

    private func folderExpansion(_ folder: String) -> Binding<Bool> {
        Binding {
            !workspace.filter.isEmpty || !collapsedFolders.split(separator: "\n").contains(Substring(folder))
        } set: { isOpen in
            var collapsed = Set(collapsedFolders.split(separator: "\n").map(String.init))
            if isOpen { collapsed.remove(folder) } else { collapsed.insert(folder) }
            collapsedFolders = collapsed.sorted().joined(separator: "\n")
        }
    }

    private func move(_ ids: [String], to folder: String?) {
        for id in ids.compactMap(UUID.init(uuidString:)) { workspace.move(id, to: folder) }
    }

    private func connectionNode(_ connection: SavedConnection) -> some View {
        let node = Node.connection(connection.id)
        let all = matches(connection.name)

        return DisclosureGroup(isExpanded: expansion(node)) {
            ForEach((workspace.databases[connection.id] ?? []).filter { all || isVisible(.database(connection.id, $0)) }, id: \.self) { database in
                databaseNode(connection, database, all: all)
            }
        } label: {
            row(node, retry: { workspace.open(connection.id) }) {
                Label {
                    HStack {
                        Text(connection.name).bold()
                        if workspace.databases[connection.id] != nil {
                            Circle()
                                .fill(.green)
                                .frame(width: 6, height: 6)
                                .help("Connected")
                        }
                        if connection.safeMode == .readOnly {
                            Image(systemName: "lock.fill")
                                .foregroundStyle(.secondary)
                                .help("Read-only")
                        }
                        Spacer()
                        Text(workspace.servers[connection.id] ?? workspace.engine(connection.engine)?.name ?? connection.engine)
                            .foregroundStyle(.secondary)
                    }
                } icon: {
                    EngineIcon(engine: connection.engine)
                        .frame(width: 14, height: 14)
                }
            }
            .modifier(DoubleClickToggle(node: node))
            .draggable(connection.id.uuidString)
        }
        .tag(node)
    }

    @ViewBuilder private func databaseNode(_ connection: SavedConnection, _ database: String, all: Bool) -> some View {
        let node = Node.database(connection.id, database)
        let all = all || matches(database)
        let label = row(node, retry: { Task { await workspace.load(node) } }) {
            Label {
                HStack(spacing: 6) {
                    Text(database).fontWeight(isCurrent(node) ? .bold : nil)
                    if isCurrent(node) {
                        Circle().fill(.tint).frame(width: 6, height: 6)
                    }
                }
            } icon: {
                Image(systemName: "cylinder")
            }
        }

        if workspace.has(connection.id, .keys) {
            label.tag(node)
        } else {
            DisclosureGroup(isExpanded: expansion(node)) {
                if let schemas = workspace.schemas[node], schemas.count != 1 {
                    ForEach(schemas.filter { all || isVisible(.schema(connection.id, database, $0)) }, id: \.self) { schema in
                        schemaNode(.schema(connection.id, database, schema), schema, all: all || matches(schema))
                    }
                } else if let schema = workspace.schemas[node]?.first {
                    objectNodes(.schema(connection.id, database, schema), all: all)
                } else {
                    objectNodes(node, all: all)
                }
            } label: {
                label.modifier(DoubleClickToggle(node: node))
            }
            .tag(node)
        }
    }

    private func schemaNode(_ node: Node, _ schema: String, all: Bool) -> some View {
        DisclosureGroup(isExpanded: expansion(node)) {
            objectNodes(node, all: all)
        } label: {
            Label {
                HStack {
                    Text(schema)
                    Spacer()
                    Text("\(workspace.objects[node]?.count { $0.kind.hasRows } ?? 0)").foregroundStyle(.secondary)
                }
            } icon: {
                Image(systemName: "folder")
            }
            .listItemTint(.monochrome)
            .modifier(DoubleClickToggle(node: node))
            .contextMenu {
                createTable(node)
                showGraph(node)
            }
        }
        .tag(node)
    }

    private func objectNodes(_ parent: Node, all: Bool) -> some View {
        let objects = (workspace.objects[parent] ?? []).filter { all || matches($0.name) }
        let groups = Self.folders.compactMap { kind in
            let members = objects.filter { $0.kind == kind }
            return members.isEmpty ? nil : (kind, members)
        }

        return Group {
            ForEach(objects.filter(\.kind.hasRows), id: \.self) { object in
                relation(parent, object)
            }
            ForEach(groups, id: \.0) { kind, members in
                DisclosureGroup(isExpanded: folder("\(parent)\(kind)")) {
                    ForEach(members, id: \.self) { object in
                        let node = Node.definition(parent.connection, parent.database ?? "", parent.schema, object)
                        Label(object.label, systemImage: kind.symbol)
                            .listItemTint(.monochrome)
                            .contextMenu { editDefinition(node) }
                            .tag(node)
                    }
                } label: {
                    Label {
                        HStack {
                            Text(kind.plural)
                            Spacer()
                            Text("\(members.count)").foregroundStyle(.secondary)
                        }
                    } icon: {
                        Image(systemName: "folder")
                    }
                    .listItemTint(.monochrome)
                }
            }
        }
    }

    private func relation(_ parent: Node, _ object: DatabaseObject) -> some View {
        let node = parent.object(object.name)
        let id = node.connection
        let canChange = object.kind == .table && !isReadOnly(id)

        return Label(object.name, systemImage: object.kind.symbol)
            .listItemTint(.monochrome)
            .contextMenu {
                showGraph(node)
                if object.kind != .table { editDefinition(Node.definition(id, parent.database ?? "", parent.schema, object)) }
                if object.kind == .table, workspace.has(id, .import) {
                    Button("Import…") { workspace.startImport(into: node) }
                        .disabled(isReadOnly(id))
                }
                if object.kind == .table, workspace.has(id, .renameTable) || workspace.has(id, .copyTable) {
                    Divider()
                    if workspace.has(id, .renameTable) {
                        Button("Rename Table…") { workspace.tableAction = TableAction(node: node, isCopy: false) }
                            .disabled(!canChange)
                    }
                    if workspace.has(id, .copyTable) {
                        Button("Duplicate Table…") { workspace.tableAction = TableAction(node: node, isCopy: true) }
                            .disabled(!canChange)
                    }
                }
                if object.kind == .table, workspace.has(id, .alter) {
                    Divider()
                    Button("Truncate Table…") { workspace.truncateTable(node) }
                        .disabled(isReadOnly(id))
                    Button("Drop Table…") { workspace.dropping = node }
                        .disabled(isReadOnly(id))
                }
            }
            .tag(node)
    }

    @ViewBuilder private func editDefinition(_ node: Node) -> some View {
        if workspace.has(node.connection, .definition), workspace.has(node.connection, .execute) {
            Button("Edit Definition in Query Tab") { workspace.editDefinition(node) }
        }
    }

    private func folder(_ key: String) -> Binding<Bool> {
        Binding { openFolders.contains(key) } set: { if $0 { openFolders.insert(key) } else { openFolders.remove(key) } }
    }

    private static let folders: [DatabaseObject.Kind] = [.function, .procedure, .sequence, .type]

    private func row(_ node: Node, retry: @escaping () -> Void, @ViewBuilder content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                content()
                if workspace.loading.contains(node) {
                    ProgressView().controlSize(.mini)
                }
            }
            if let error = workspace.errors[node] {
                HStack(alignment: .firstTextBaseline) {
                    Text(error)
                        .foregroundStyle(.red)
                        .lineLimit(3)
                    Button("Retry", action: retry)
                        .buttonStyle(.link)
                }
                .font(.caption)
            }
        }
        .listItemTint(.monochrome)
        .contextMenu {
            connectionMenu(node)
        }
    }

    @ViewBuilder private func connectionMenu(_ node: Node) -> some View {
        let id = node.connection
        if case .database = node {
            createTable(node)
            showGraph(node)
            Divider()
        }
        Button("Edit Connection…") { workspace.edit(id) }
            .keyboardShortcut(shortcuts[.editConnection]?.keyboardShortcut)
        Button("Duplicate") { workspace.duplicate(id) }
        if workspace.engine(of: id)?.connection != .fields {
            Button("Copy Connection URL") { workspace.copyURL(id) }
        }
        if case .connection = node {
            moveMenu(id)
        }
        Divider()
        Button("Refresh") { workspace.refresh(node) }
        Button("Disconnect") { workspace.disconnect(id) }
            .disabled(!workspace.isOpen(id))
        Divider()
        Button(role: .destructive) {
            workspace.deleting = workspace.connection(id)
        } label: {
            Text("Delete Connection…").foregroundStyle(.red)
        }
    }

    private func moveMenu(_ id: UUID) -> some View {
        let current = workspace.connection(id)?.folder

        return Menu("Move to Folder") {
            ForEach(workspace.folders, id: \.self) { folder in
                Button(folder) { workspace.move(id, to: folder) }
                    .disabled(folder == current)
            }
            if !workspace.folders.isEmpty { Divider() }
            Button("New Folder…") { workspace.naming = FolderNaming(connection: id) }
            if current != nil {
                Button("Remove from Folder") { workspace.move(id, to: nil) }
            }
        }
    }

    @ViewBuilder private func createTable(_ node: Node) -> some View {
        if workspace.has(node.connection, .alter) {
            Button("Create Table…") { workspace.createTable(in: node) }
                .disabled(!workspace.isOpen(node.connection) || isReadOnly(node.connection))
        }
    }

    @ViewBuilder private func showGraph(_ node: Node) -> some View {
        if workspace.has(node.connection, .graph) {
            Button("Show Relationships") { workspace.showGraph(node) }
                .disabled(!workspace.isOpen(node.connection))
        }
    }

    private func isReadOnly(_ id: UUID) -> Bool {
        workspace.connection(id)?.safeMode == .readOnly
    }

    private func expansion(_ node: Node) -> Binding<Bool> {
        Binding { workspace.expanded.contains(node) } set: { workspace.setExpanded(node, $0) }
    }

    private func isCurrent(_ node: Node) -> Bool {
        workspace.current.map { Node.database($0.connection, $0.database) } == node
    }

    private func matches(_ name: String) -> Bool {
        workspace.filter.isEmpty || name.localizedCaseInsensitiveContains(workspace.filter)
    }

    private func isVisible(_ connection: SavedConnection) -> Bool {
        matches(connection.name) || (workspace.databases[connection.id] ?? []).contains { isVisible(.database(connection.id, $0)) }
    }

    private func isVisible(_ node: Node) -> Bool {
        switch node {
        case .database(let id, let database):
            matches(database) || (workspace.objects[node] ?? []).contains { matches($0.name) }
                || (workspace.schemas[node] ?? []).contains { isVisible(.schema(id, database, $0)) }
        case .schema(_, _, let schema):
            matches(schema) || (workspace.objects[node] ?? []).contains { matches($0.name) }
        default:
            true
        }
    }
}

private struct DoubleClickToggle: ViewModifier {
    let node: Node

    @Environment(Workspace.self) private var workspace

    func body(content: Content) -> some View {
        content
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(.rect)
            .simultaneousGesture(TapGesture(count: 2).onEnded {
                workspace.setExpanded(node, !workspace.expanded.contains(node))
            })
            // The tap gestures keep the click from reaching the list, so a single click selects here.
            .simultaneousGesture(TapGesture().onEnded {
                workspace.selection = node
            })
    }
}

struct DropTableSheet: View {
    let name: String
    let drop: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var typed = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Drop \(name)?")
                .font(.headline)
            Text("The table and all of its rows are deleted. This can't be undone. Type the table's name to confirm.")
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            TextField("Table name", text: $typed, prompt: Text(name))
                .textFieldStyle(.roundedBorder)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Drop Table", role: .destructive) {
                    dismiss()
                    drop()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(typed != name)
            }
        }
        .padding()
        .frame(width: 380)
    }
}

struct TableAction: Identifiable {
    let id = UUID()
    let node: Node
    let isCopy: Bool
}

struct TableActionSheet: View {
    let action: TableAction

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var includesRows = true

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(action.isCopy ? "Duplicate \(current)" : "Rename \(current)")
                .font(.headline)
            TextField("Name", text: $name, prompt: Text("New name"))
                .textFieldStyle(.roundedBorder)
                .onSubmit(run)
            if action.isCopy {
                Toggle("Copy its rows too", isOn: $includesRows)
            }
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(action.isCopy ? "Duplicate" : "Rename", action: run)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!isValid)
            }
        }
        .padding()
        .frame(width: 380)
        .onAppear { name = action.isCopy ? "\(current)_copy" : current }
    }

    private var current: String {
        if case .object(_, _, _, let name) = action.node { name } else { "" }
    }

    private var isValid: Bool {
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        return !trimmed.isEmpty && trimmed != current
    }

    private func run() {
        guard isValid else { return }
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        dismiss()
        if action.isCopy { workspace.copyTable(action.node, as: trimmed, data: includesRows) } else { workspace.renameTable(action.node, to: trimmed) }
    }
}

struct FolderNaming: Identifiable {
    let id = UUID()
    var connection: UUID?
    var folder: String?
}

struct FolderSheet: View {
    let naming: FolderNaming

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(naming.folder.map { "Rename \($0)" } ?? "New Folder")
                .font(.headline)
            TextField("Name", text: $name, prompt: Text("Folder name"))
                .textFieldStyle(.roundedBorder)
                .onSubmit(run)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(naming.folder == nil ? "Create" : "Rename", action: run)
                    .keyboardShortcut(.defaultAction)
                    .disabled(trimmed.isEmpty || trimmed == naming.folder)
            }
        }
        .padding()
        .frame(width: 380)
        .onAppear { name = naming.folder ?? "" }
    }

    private var trimmed: String {
        name.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func run() {
        guard !trimmed.isEmpty, trimmed != naming.folder else { return }
        dismiss()
        if let folder = naming.folder { workspace.renameFolder(folder, to: trimmed) }
        if let connection = naming.connection { workspace.move(connection, to: trimmed) }
    }
}
