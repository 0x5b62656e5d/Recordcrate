import AppKit
import RecordcrateKit
import SwiftUI

struct Palette: View {
    enum Mode {
        case commands, quickly
    }

    struct Item: Identifiable {
        enum Icon: Hashable {
            case symbol(String), engine(String)
        }

        let id: String
        let title: String
        var detail = ""
        var shortcut: String?
        let icon: Icon
        let perform: () -> Void
    }

    private struct Match: Identifiable {
        let item: Item
        let indices: [Int]

        var id: String { item.id }
    }

    private static let limit = 100

    let mode: Mode

    @Environment(Workspace.self) private var workspace
    @Environment(Shortcuts.self) private var shortcuts
    @State private var query = ""
    @State private var items: [Item] = []
    @State private var matches: [Match] = []
    @State private var selected = 0
    @State private var previous: NSResponder?
    @FocusState private var isFocused: Bool

    var body: some View {
        ZStack(alignment: .top) {
            Color.black.opacity(0.001)
                .onTapGesture { close() }
            VStack(spacing: 0) {
                HStack(spacing: 10) {
                    Image(systemName: mode == .commands ? "command" : "magnifyingglass")
                        .foregroundStyle(.secondary)
                        .frame(width: 18)
                    TextField(mode == .commands ? "Run a command" : "Open a table, database, connection or tab", text: $query)
                        .textFieldStyle(.plain)
                        .font(.title3)
                        .focused($isFocused)
                        .onSubmit { run(selected) }
                        .onKeyPress(.downArrow) { move(1) }
                        .onKeyPress(.upArrow) { move(-1) }
                        .onKeyPress(.escape) {
                            close()
                            return .handled
                        }
                }
                .padding(.horizontal, 14)
                .frame(height: 46)
                Divider()
                results
            }
            .frame(width: 560)
            .background(.regularMaterial, in: .rect(cornerRadius: 12))
            .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(.separator) }
            .clipShape(.rect(cornerRadius: 12))
            .shadow(color: .black.opacity(0.3), radius: 24, y: 10)
            .padding(.top, 60)
        }
        .onAppear {
            previous = NSApp.keyWindow?.firstResponder
            NSApp.keyWindow?.makeFirstResponder(nil)
            Task { isFocused = true }
        }
        .onChange(of: mode, initial: true) {
            query = ""
            collect()
            if mode == .quickly { Task { await loadTarget() } }
        }
        .onChange(of: query) { search() }
    }

    @ViewBuilder private var results: some View {
        if matches.isEmpty {
            Text("No matches")
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity)
                .frame(height: 60)
        } else {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(Array(matches.enumerated()), id: \.element.id) { index, match in
                            row(match, isSelected: index == selected)
                                .id(match.id)
                                .contentShape(.rect)
                                .onTapGesture { run(index) }
                        }
                    }
                    .padding(6)
                }
                .frame(height: min(CGFloat(matches.count) * 32 + 12, 364))
                .onChange(of: selected) {
                    if matches.indices.contains(selected) { proxy.scrollTo(matches[selected].id) }
                }
            }
        }
    }

    private func row(_ match: Match, isSelected: Bool) -> some View {
        HStack(spacing: 10) {
            icon(match.item.icon)
                .frame(width: 16, height: 16)
            Text(highlighted(match))
                .lineLimit(1)
                .layoutPriority(1)
            Text(match.item.detail)
                .font(.callout)
                .foregroundStyle(isSelected ? .primary : .secondary)
                .lineLimit(1)
                .truncationMode(.head)
            Spacer(minLength: 0)
            if let shortcut = match.item.shortcut {
                Text(shortcut)
                    .foregroundStyle(isSelected ? .primary : .secondary)
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 32)
        .foregroundStyle(isSelected ? AnyShapeStyle(.white) : AnyShapeStyle(.primary))
        .background(isSelected ? AnyShapeStyle(.tint) : AnyShapeStyle(.clear), in: .rect(cornerRadius: 6))
    }

    @ViewBuilder private func icon(_ icon: Item.Icon) -> some View {
        switch icon {
        case .symbol(let name): Image(systemName: name)
        case .engine(let engine): EngineIcon(engine: engine)
        }
    }

    private func highlighted(_ match: Match) -> AttributedString {
        var text = AttributedString(match.item.title)
        for index in match.indices where index < text.characters.count {
            let start = text.index(text.startIndex, offsetByCharacters: index)
            text[start..<text.index(afterCharacter: start)].font = .body.bold()
        }
        return text
    }

    private func move(_ offset: Int) -> KeyPress.Result {
        if !matches.isEmpty { selected = (selected + offset + matches.count) % matches.count }
        return .handled
    }

    private func run(_ index: Int) {
        guard matches.indices.contains(index) else { return }
        let item = matches[index].item
        close()
        item.perform()
    }

    private func close() {
        let window = NSApp.keyWindow
        workspace.palette = nil
        window?.makeFirstResponder(previous)
    }

    private func collect() {
        items = mode == .commands ? commands : destinations
        search()
    }

    // Matches on the name, and on the place it is in for queries such as "audit events".
    private func search() {
        selected = 0
        guard !query.isEmpty else {
            matches = items.prefix(Self.limit).map { Match(item: $0, indices: []) }
            return
        }
        let scored = items.enumerated().compactMap { index, item -> (match: Match, score: Int, index: Int)? in
            if let found = FuzzyMatch(query, in: item.title) { return (Match(item: item, indices: found.indices), found.score + 100, index) }
            guard let found = FuzzyMatch(query, in: "\(item.title) \(item.detail)") else { return nil }
            return (Match(item: item, indices: found.indices.filter { $0 < item.title.count }), found.score, index)
        }
        matches = scored.sorted { ($0.score, $1.index) > ($1.score, $0.index) }.prefix(Self.limit).map(\.match)
    }

    private var commands: [Item] {
        let listed = AppCommand.allCases.filter { $0 != .commandPalette && workspace.canPerform($0) }
        return listed.map { command in
            Item(id: command.rawValue, title: command.title, detail: command.group, shortcut: shortcuts[command]?.glyphs, icon: .symbol(command.symbol)) { workspace.perform(command) }
        } + [Item(id: "settings", title: "Settings…", detail: "General", shortcut: "⌘,", icon: .symbol("gearshape")) { workspace.showSettings() }]
    }

    private var destinations: [Item] {
        let open = workspace.tabs.map { tab in
            Item(id: "tab \(tab.id)", title: tab.name, detail: ["Open tab", tab.ref.map(place)].compactMap(\.self).joined(separator: " · "), icon: .symbol(tab.symbol)) { workspace.selection = tab.id }
        }
        let opened = Set(workspace.tabs.map(\.id))
        let parents = workspace.objects.keys.sorted { (isTarget($0) ? 0 : 1, "\($0)") < (isTarget($1) ? 0 : 1, "\($1)") }
        let objects = parents.flatMap { parent in
            (workspace.objects[parent] ?? []).compactMap { object -> Item? in
                let node = object.kind.hasRows ? parent.object(object.name) : Node.definition(parent.connection, parent.database ?? "", parent.schema, object)
                guard !opened.contains(node) else { return nil }
                return Item(id: "\(node)", title: object.label, detail: place(of: parent), icon: .symbol(object.kind.symbol)) { workspace.selection = node }
            }
        }
        let favorites = workspace.favorites.all.compactMap { favorite -> Item? in
            guard let ref = home(of: favorite) else { return nil }
            return Item(id: "\(favorite.id)", title: favorite.name, detail: "Favorite · \(place(ref))", icon: .symbol("star")) { workspace.newQuery(favorite.statement, on: ref) }
        }
        let databases = workspace.connections.flatMap { connection in
            (workspace.databases[connection.id] ?? []).map { database in
                let node = Node.database(connection.id, database)
                return Item(id: "\(node)", title: database, detail: connection.name, icon: .symbol("cylinder")) {
                    workspace.setExpanded(node, true)
                    workspace.selection = node
                }
            }
        }
        let connections = workspace.connections.map { connection in
            let node = Node.connection(connection.id)
            return Item(id: "\(node)", title: connection.name, detail: workspace.isOpen(connection.id) ? "Connected" : "Connect", icon: .engine(connection.engine)) {
                workspace.setExpanded(node, true)
                workspace.selection = node
            }
        }
        return open + objects + favorites + databases + connections
    }

    private func loadTarget() async {
        guard let target = workspace.target else { return }
        let node = Node.database(target.connection, target.database)
        guard workspace.isOpen(target.connection), !workspace.has(target.connection, .keys), workspace.schemas[node] == nil, workspace.objects[node] == nil else { return }
        await workspace.load(node)
        if mode == .quickly { collect() }
    }

    private func home(of favorite: Favorite) -> DatabaseRef? {
        if let target = workspace.target, favorite.connection.map({ $0 == target.connection }) ?? (workspace.engine(of: target.connection)?.dialect == favorite.dialect) { return target }
        guard let id = favorite.connection, let database = workspace.databases[id]?.first else { return nil }
        return DatabaseRef(connection: id, database: database)
    }

    private func isTarget(_ node: Node) -> Bool {
        workspace.target.map { $0.connection == node.connection && $0.database == node.database } == true
    }

    private func place(_ ref: DatabaseRef) -> String {
        [workspace.connection(ref.connection)?.name, ref.database].compactMap(\.self).joined(separator: " › ")
    }

    private func place(of node: Node) -> String {
        let schema: String? = if case .schema(_, _, let name) = node { name } else { nil }
        return [workspace.connection(node.connection)?.name, node.database, schema].compactMap(\.self).joined(separator: " › ")
    }
}

private extension AppCommand {
    var symbol: String {
        switch self {
        case .openQuickly, .commandPalette: "magnifyingglass"
        case .newConnection: "plus"
        case .editConnection: "pencil"
        case .disconnect: "bolt.slash"
        case .reload: "arrow.clockwise"
        case .newQueryTab: "apple.terminal"
        case .closeTab: "xmark"
        case .previousTab: "chevron.left"
        case .nextTab: "chevron.right"
        case .runStatement: "play"
        case .runAll: "forward"
        case .stop: "stop"
        case .explain: "list.bullet.indent"
        case .analyze: "stopwatch"
        case .formatQuery: "text.alignleft"
        case .showFavorites: "star"
        case .showHistory: "clock.arrow.circlepath"
        case .saveChanges: "checkmark"
        case .previewSQL: "eye"
        case .discardChanges: "arrow.uturn.backward"
        case .duplicateRow: "plus.square.on.square"
        case .deleteRow: "trash"
        case .toggleInspector: "sidebar.right"
        case .import: "square.and.arrow.down"
        case .export: "square.and.arrow.up"
        case .createTable: "tablecells.badge.ellipsis"
        case .showRelationships: "point.3.connected.trianglepath.dotted"
        case .zoomIn: "plus.magnifyingglass"
        case .zoomOut: "minus.magnifyingglass"
        case .zoomToFit: "arrow.up.left.and.down.right.magnifyingglass"
        }
    }
}
