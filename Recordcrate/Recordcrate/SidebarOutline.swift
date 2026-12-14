import AppKit
import RecordcrateKit
import SwiftUI

// AppKit rather than a SwiftUI List: only an outline view lets a drop land on a row, limits where the insertion line shows and survives reordering.
struct SidebarOutline: NSViewRepresentable {
    @Environment(Workspace.self) private var workspace
    @Environment(Shortcuts.self) private var shortcuts
    @Environment(AppTheme.self) private var theme

    func makeCoordinator() -> Coordinator {
        Coordinator(workspace: workspace, theme: theme)
    }

    func makeNSView(context: Context) -> NSScrollView {
        let outline = OutlineView()
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("name"))
        column.resizingMask = .autoresizingMask
        outline.addTableColumn(column)
        outline.outlineTableColumn = column
        outline.headerView = nil
        outline.style = .sourceList
        outline.rowSizeStyle = .custom
        outline.usesAutomaticRowHeights = true
        outline.rowHeight = 30
        outline.indentationPerLevel = 12
        outline.autoresizesOutlineColumn = false
        outline.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        outline.allowsMultipleSelection = false
        outline.backgroundColor = .clear
        outline.dataSource = context.coordinator
        outline.delegate = context.coordinator
        outline.target = context.coordinator
        outline.action = #selector(Coordinator.click(_:))
        outline.doubleAction = #selector(Coordinator.doubleClick(_:))
        outline.menu = NSMenu()
        outline.menu?.autoenablesItems = false
        outline.menu?.delegate = context.coordinator
        outline.registerForDraggedTypes([Coordinator.connectionType, Coordinator.folderType])
        outline.setDraggingSourceOperationMask(.move, forLocal: true)
        outline.setDraggingSourceOperationMask([], forLocal: false)

        let scroll = NSScrollView()
        scroll.documentView = outline
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        // Room for the insertion line above the first row and below the last.
        scroll.automaticallyAdjustsContentInsets = false
        scroll.contentInsets = NSEdgeInsets(top: 3, left: 0, bottom: 8, right: 0)
        context.coordinator.attach(outline)
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        context.coordinator.shortcuts = shortcuts
    }

    final class Coordinator: NSObject, NSOutlineViewDataSource, NSOutlineViewDelegate, NSMenuDelegate {
        static let connectionType = NSPasteboard.PasteboardType("com.benkou.Recordcrate.sidebar.connection")
        static let folderType = NSPasteboard.PasteboardType("com.benkou.Recordcrate.sidebar.folder")
        // Past this many rows a diff costs more than the animation is worth.
        private static let diffLimit = 400

        var shortcuts: Shortcuts?

        private let workspace: Workspace
        private let theme: AppTheme
        private var model: SidebarModel
        private weak var outline: NSOutlineView?
        private var items: [SidebarRow: Item] = [:]
        private var shown: [SidebarRow?: [SidebarRow]] = [:]
        private var openGroups: Set<SidebarRow> = []
        private var filterCollapsed: Set<String> = []
        private var isSyncing = false
        private var isDragging = false

        init(workspace: Workspace, theme: AppTheme) {
            self.workspace = workspace
            self.theme = theme
            model = SidebarModel(workspace)
        }

        func attach(_ outline: NSOutlineView) {
            self.outline = outline
            observe()
            outline.reloadData()
            settle()
        }

        // MARK: Keeping up with the workspace

        private func observe() {
            withObservationTracking {
                model = SidebarModel(workspace)
                _ = (workspace.selection, workspace.expanded, workspace.collapsedFolders, theme.theme)
            } onChange: { [weak self] in
                Task { @MainActor [weak self] in self?.refresh() }
            }
        }

        private func refresh() {
            guard let outline else { return }
            let filter = model.filter
            observe()
            if model.filter != filter { filterCollapsed = [] }

            isSyncing = true
            outline.beginUpdates()
            update(nil)
            outline.endUpdates()
            isSyncing = false
            prune()
            settle()
            repaint()
        }

        private func update(_ parent: SidebarRow?) {
            guard let outline, let before = shown[parent] else { return }
            let after = model.children(of: parent)

            if before != after {
                shown[parent] = after
                let item = parent.map(item(for:))
                let isShowing = parent == nil || (outline.row(forItem: item) >= 0 && outline.isItemExpanded(item))

                if isShowing, before.count + after.count <= Self.diffLimit {
                    var removed = IndexSet()
                    var inserted = IndexSet()
                    for change in after.difference(from: before) {
                        switch change {
                        case .remove(let offset, _, _): removed.insert(offset)
                        case .insert(let offset, _, _): inserted.insert(offset)
                        }
                    }
                    outline.removeItems(at: removed, inParent: item, withAnimation: .effectFade)
                    outline.insertItems(at: inserted, inParent: item, withAnimation: .effectFade)
                } else {
                    outline.reloadItem(item, reloadChildren: true)
                }
            }
            for row in after where shown[row] != nil { update(row) }
        }

        // Forgets rows the outline no longer has, so a table list that went away doesn't stay in memory.
        private func prune() {
            var reachable: Set<SidebarRow> = []
            var queue = shown[nil] ?? []
            while let row = queue.popLast() {
                reachable.insert(row)
                queue += shown[row] ?? []
            }
            shown = shown.filter { $0.key.map(reachable.contains) ?? true }
            items = items.filter { reachable.contains($0.key) }
        }

        private func settle() {
            guard let outline else { return }
            isSyncing = true
            defer { isSyncing = false }

            var row = 0
            while row < outline.numberOfRows {
                if let item = outline.item(atRow: row) as? Item, model.isExpandable(item.row), isExpanded(item.row) != outline.isItemExpanded(item) {
                    if outline.isItemExpanded(item) { outline.collapseItem(item) } else { outline.expandItem(item) }
                }
                row += 1
            }

            let selected = workspace.selection.flatMap { items[.node($0)] }.map { outline.row(forItem: $0) } ?? -1
            guard selected != outline.selectedRow else { return }
            if selected >= 0 { outline.selectRowIndexes([selected], byExtendingSelection: false) } else { outline.deselectAll(nil) }
        }

        private func repaint() {
            guard let outline else { return }
            var resized = IndexSet()
            outline.enumerateAvailableRowViews { view, row in
                guard let cell = view.view(atColumn: 0) as? SidebarCell, let item = outline.item(atRow: row) as? Item else { return }
                if cell.configure(model.display(item.row), colors: colors) { resized.insert(row) }
            }
            if !resized.isEmpty { outline.noteHeightOfRows(withIndexesChanged: resized) }
        }

        private var colors: SidebarCell.Colors {
            SidebarCell.Colors(
                text: theme.text ?? .labelColor,
                secondary: theme.text?.withAlphaComponent(0.55) ?? .secondaryLabelColor,
                accent: theme.accent ?? .controlAccentColor,
                icon: theme.text ?? .secondaryLabelColor
            )
        }

        private func isExpanded(_ row: SidebarRow) -> Bool {
            switch row {
            case .folder(let folder): model.filter.isEmpty ? !workspace.collapsedFolders.contains(folder) : !filterCollapsed.contains(folder)
            case .node(let node): workspace.expanded.contains(node)
            case .group: openGroups.contains(row)
            }
        }

        private func item(for row: SidebarRow) -> Item {
            if let item = items[row] { return item }
            let item = Item(row)
            items[row] = item
            return item
        }

        // MARK: Rows

        func outlineView(_ outlineView: NSOutlineView, numberOfChildrenOfItem item: Any?) -> Int {
            let row = (item as? Item)?.row
            let children = model.children(of: row)
            shown[row] = children
            return children.count
        }

        func outlineView(_ outlineView: NSOutlineView, child index: Int, ofItem item: Any?) -> Any {
            let row = (item as? Item)?.row
            return self.item(for: (shown[row] ?? model.children(of: row))[index])
        }

        func outlineView(_ outlineView: NSOutlineView, isItemExpandable item: Any) -> Bool {
            (item as? Item).map { model.isExpandable($0.row) } ?? false
        }

        func outlineView(_ outlineView: NSOutlineView, viewFor tableColumn: NSTableColumn?, item: Any) -> NSView? {
            guard let row = (item as? Item)?.row else { return nil }
            let cell = outlineView.makeView(withIdentifier: SidebarCell.identifier, owner: nil) as? SidebarCell ?? SidebarCell()
            cell.configure(model.display(row), colors: colors)
            cell.retry = { [weak self] in self?.retry(row) }
            return cell
        }

        func outlineView(_ outlineView: NSOutlineView, tintConfigurationForItem item: Any) -> NSTintConfiguration? {
            .monochrome
        }

        func outlineView(_ outlineView: NSOutlineView, typeSelectStringFor tableColumn: NSTableColumn?, item: Any) -> String? {
            (item as? Item).map { model.display($0.row).title }
        }

        private func retry(_ row: SidebarRow) {
            switch row {
            case .node(.connection(let id)): workspace.open(id)
            case .node(let node): Task { await workspace.load(node) }
            default: break
            }
        }

        // MARK: Selection and expansion

        func outlineView(_ outlineView: NSOutlineView, shouldSelectItem item: Any) -> Bool {
            (item as? Item)?.row.node != nil
        }

        func outlineViewSelectionDidChange(_ notification: Notification) {
            guard !isSyncing, let outline else { return }
            let node = (outline.item(atRow: outline.selectedRow) as? Item)?.row.node
            // Collapsing a row deselects what was inside it. That row's tab is still open, so the workspace keeps it selected.
            if node == nil, let hidden = workspace.selection, outline.row(forItem: items[.node(hidden)]) < 0 { return }
            if node != workspace.selection { workspace.selection = node }
        }

        // Clicking the row that's already selected brings its tab back to the front.
        @objc func click(_ sender: NSOutlineView) {
            guard let node = (sender.item(atRow: sender.clickedRow) as? Item)?.row.node, node == workspace.selection else { return }
            workspace.selection = node
        }

        @objc func doubleClick(_ sender: NSOutlineView) {
            guard let item = sender.item(atRow: sender.clickedRow), sender.isExpandable(item) else { return }
            if sender.isItemExpanded(item) { sender.animator().collapseItem(item) } else { sender.animator().expandItem(item) }
        }

        // Hovering a drag over a closed connection would otherwise expand it, and expanding one connects to it.
        // Reopening a row that was open before it moved is the sidebar's own doing and goes through.
        func outlineView(_ outlineView: NSOutlineView, shouldExpandItem item: Any) -> Bool {
            guard isDragging, !isSyncing, let row = (item as? Item)?.row else { return true }
            if case .folder = row { return true }
            return false
        }

        func outlineViewItemDidExpand(_ notification: Notification) {
            toggled(notification, isOpen: true)
        }

        func outlineViewItemDidCollapse(_ notification: Notification) {
            toggled(notification, isOpen: false)
        }

        private func toggled(_ notification: Notification, isOpen: Bool) {
            guard !isSyncing, let row = (notification.userInfo?["NSObject"] as? Item)?.row else { return }

            switch row {
            case .folder(let folder) where model.filter.isEmpty:
                if isOpen { workspace.collapsedFolders.remove(folder) } else { workspace.collapsedFolders.insert(folder) }
            case .folder(let folder):
                if isOpen { filterCollapsed.remove(folder) } else { filterCollapsed.insert(folder) }
            case .node(let node):
                workspace.setExpanded(node, isOpen)
            case .group:
                if isOpen { openGroups.insert(row) } else { openGroups.remove(row) }
            }
            // Expanding can be refused, as when a connection first asks for its password, and the row then has to close again.
            DispatchQueue.main.async { [weak self] in self?.settle() }
        }

        // MARK: Drag and drop

        func outlineView(_ outlineView: NSOutlineView, pasteboardWriterForItem item: Any) -> NSPasteboardWriting? {
            let pasteboard = NSPasteboardItem()
            switch (item as? Item)?.row {
            case .node(.connection(let id)): pasteboard.setString(id.uuidString, forType: Self.connectionType)
            case .folder(let folder): pasteboard.setString(folder, forType: Self.folderType)
            default: return nil
            }
            return pasteboard
        }

        func outlineView(_ outlineView: NSOutlineView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forItems draggedItems: [Any]) {
            isDragging = true
        }

        func outlineView(_ outlineView: NSOutlineView, draggingSession session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
            isDragging = false
        }

        func outlineView(_ outlineView: NSOutlineView, validateDrop info: NSDraggingInfo, proposedItem item: Any?, proposedChildIndex index: Int) -> NSDragOperation {
            guard info.draggingSource as? NSOutlineView === outlineView, let dragged = dragged(info) else { return [] }
            let target = target(for: dragged, proposed: item as? Item, index: index, at: outlineView.convert(info.draggingLocation, from: nil))
            outlineView.setDropItem(target.parent, dropChildIndex: target.index)
            return .move
        }

        func outlineView(_ outlineView: NSOutlineView, acceptDrop info: NSDraggingInfo, item: Any?, childIndex index: Int) -> Bool {
            guard let dragged = dragged(info) else { return false }
            isDragging = false
            let parent = (item as? Item)?.row
            let anchor = index < 0 ? nil : model.children(of: parent).dropFirst(index).lazy.filter { $0 != dragged }.compactMap { self.anchor($0, moving: dragged) }.first

            switch dragged {
            case .node(.connection(let id)):
                if case .folder(let folder) = parent { workspace.move([id], to: folder, before: anchor) } else { workspace.move([id], to: nil, before: anchor) }
            case .folder(let folder):
                workspace.moveFolder(folder, before: anchor)
            default:
                return false
            }
            return true
        }

        private func dragged(_ info: NSDraggingInfo) -> SidebarRow? {
            let pasteboard = info.draggingPasteboard
            if let id = pasteboard.string(forType: Self.connectionType).flatMap(UUID.init(uuidString:)) { return .node(.connection(id)) }
            return pasteboard.string(forType: Self.folderType).map { .folder($0) }
        }

        // A connection may land between rows at the top level, or in or on a folder. A folder only moves between top-level rows.
        // Anything else the outline proposes, such as a gap between tables, snaps to the nearest gap that is allowed.
        private func target(for dragged: SidebarRow, proposed: Item?, index: Int, at point: NSPoint) -> (parent: Item?, index: Int) {
            guard let outline, var enclosing = proposed else {
                return (nil, index < 0 ? model.children(of: nil).count : index)
            }
            let isConnection = dragged.node != nil
            if isConnection, case .folder = enclosing.row { return (enclosing, index) }

            while let parent = outline.parent(forItem: enclosing) as? Item {
                if isConnection, case .node(.connection) = enclosing.row { break }
                enclosing = parent
            }

            let first = outline.row(forItem: enclosing)
            var last = first
            while last + 1 < outline.numberOfRows, outline.level(forRow: last + 1) > outline.level(forRow: first) { last += 1 }
            let isAfter = point.y >= outline.rect(ofRow: first).union(outline.rect(ofRow: last)).midY
            return (outline.parent(forItem: enclosing) as? Item, outline.childIndex(forItem: enclosing) + (isAfter ? 1 : 0))
        }

        // The connection a moved row goes in front of. A folder stands for its first connection.
        private func anchor(_ row: SidebarRow, moving dragged: SidebarRow) -> UUID? {
            switch row {
            case .node(.connection(let id)): id
            case .folder(let folder): model.connections.first { $0.folder == folder && SidebarRow.node(.connection($0.id)) != dragged }?.id
            default: nil
            }
        }

        // MARK: Menus

        func menuNeedsUpdate(_ menu: NSMenu) {
            menu.removeAllItems()
            guard let outline, let row = (outline.item(atRow: outline.clickedRow) as? Item)?.row else { return }

            switch row {
            case .folder(let folder):
                menu.addItem(MenuAction.item("Rename Folder…") { [workspace] in workspace.naming = FolderNaming(folder: folder) })
                menu.addItem(MenuAction.item("Remove Folder") { [workspace] in workspace.renameFolder(folder, to: nil) })
            case .group:
                break
            case .node(let node):
                switch node {
                case .connection, .database: fillConnectionMenu(menu, node)
                case .schema: add([createTable(node), showGraph(node)], to: menu)
                case .object: fillTableMenu(menu, node)
                case .definition: add([editDefinition(node)], to: menu)
                default: break
                }
            }
        }

        private func fillConnectionMenu(_ menu: NSMenu, _ node: Node) {
            let id = node.connection
            if case .database = node {
                add([createTable(node), showGraph(node)], to: menu)
                separate(menu)
            }

            menu.addItem(MenuAction.item("Edit Connection…", shortcut: shortcuts?[.editConnection]) { [workspace] in workspace.edit(id) })
            menu.addItem(MenuAction.item("Duplicate") { [workspace] in workspace.duplicate(id) })
            if model.engine(of: id)?.connection != .fields {
                menu.addItem(MenuAction.item("Copy Connection URL") { [workspace] in workspace.copyURL(id) })
            }
            if case .connection = node { menu.addItem(moveMenu(id)) }

            menu.addItem(.separator())
            menu.addItem(MenuAction.item("Refresh") { [workspace] in workspace.refresh(node) })
            menu.addItem(enabled(workspace.isOpen(id), MenuAction.item("Disconnect") { [workspace] in workspace.disconnect(id) }))
            menu.addItem(.separator())

            let delete = MenuAction.item("Delete Connection…") { [workspace] in workspace.deleting = workspace.connection(id) }
            delete.attributedTitle = NSAttributedString(string: delete.title, attributes: [.foregroundColor: NSColor.systemRed, .font: NSFont.menuFont(ofSize: 0)])
            menu.addItem(delete)
        }

        private func moveMenu(_ id: UUID) -> NSMenuItem {
            let current = model.connection(id)?.folder
            let submenu = NSMenu()
            submenu.autoenablesItems = false

            for folder in workspace.folders {
                submenu.addItem(enabled(folder != current, MenuAction.item(folder) { [workspace] in workspace.move([id], to: folder) }))
            }
            separate(submenu)
            submenu.addItem(MenuAction.item("New Folder…") { [workspace] in workspace.naming = FolderNaming(connection: id) })
            if current != nil {
                submenu.addItem(MenuAction.item("Remove from Folder") { [workspace] in workspace.removeFromFolder(id) })
            }

            let item = NSMenuItem(title: "Move to Folder", action: nil, keyEquivalent: "")
            item.submenu = submenu
            return item
        }

        private func fillTableMenu(_ menu: NSMenu, _ node: Node) {
            let id = node.connection
            let object = model.object(node)
            let isReadOnly = model.connection(id)?.safeMode == .readOnly
            add([showGraph(node)], to: menu)

            guard object?.kind == .table else {
                if let object { add([editDefinition(.definition(id, node.database ?? "", node.schema, object))], to: menu) }
                return
            }
            if model.has(id, .import) {
                menu.addItem(enabled(!isReadOnly, MenuAction.item("Import…") { [workspace] in workspace.startImport(into: node) }))
            }
            if model.has(id, .renameTable) || model.has(id, .copyTable) {
                separate(menu)
                if model.has(id, .renameTable) {
                    menu.addItem(enabled(!isReadOnly, MenuAction.item("Rename Table…") { [workspace] in workspace.tableAction = TableAction(node: node, isCopy: false) }))
                }
                if model.has(id, .copyTable) {
                    menu.addItem(enabled(!isReadOnly, MenuAction.item("Duplicate Table…") { [workspace] in workspace.tableAction = TableAction(node: node, isCopy: true) }))
                }
            }
            if model.has(id, .alter) {
                separate(menu)
                menu.addItem(enabled(!isReadOnly, MenuAction.item("Truncate Table…") { [workspace] in workspace.truncateTable(node) }))
                menu.addItem(enabled(!isReadOnly, MenuAction.item("Drop Table…") { [workspace] in workspace.dropping = node }))
            }
        }

        private func createTable(_ node: Node) -> NSMenuItem? {
            guard model.has(node.connection, .alter) else { return nil }
            let isReadOnly = model.connection(node.connection)?.safeMode == .readOnly
            return enabled(workspace.isOpen(node.connection) && !isReadOnly, MenuAction.item("Create Table…") { [workspace] in workspace.createTable(in: node) })
        }

        private func showGraph(_ node: Node) -> NSMenuItem? {
            guard model.has(node.connection, .graph) else { return nil }
            return enabled(workspace.isOpen(node.connection), MenuAction.item("Show Relationships") { [workspace] in workspace.showGraph(node) })
        }

        private func editDefinition(_ node: Node) -> NSMenuItem? {
            guard model.has(node.connection, .definition), model.has(node.connection, .execute) else { return nil }
            return MenuAction.item("Edit Definition in Query Tab") { [workspace] in workspace.editDefinition(node) }
        }

        private func add(_ items: [NSMenuItem?], to menu: NSMenu) {
            for item in items.compactMap({ $0 }) { menu.addItem(item) }
        }

        private func separate(_ menu: NSMenu) {
            if let last = menu.items.last, !last.isSeparatorItem { menu.addItem(.separator()) }
        }

        private func enabled(_ isEnabled: Bool, _ item: NSMenuItem) -> NSMenuItem {
            item.isEnabled = isEnabled
            return item
        }
    }
}

private final class Item: NSObject {
    let row: SidebarRow

    init(_ row: SidebarRow) {
        self.row = row
    }

    override func isEqual(_ object: Any?) -> Bool {
        (object as? Item)?.row == row
    }

    override var hash: Int {
        row.hashValue
    }
}

private final class OutlineView: NSOutlineView {
    // Option-clicking a folder would otherwise expand every connection in it, and expanding one connects to it.
    override func expandItem(_ item: Any?, expandChildren: Bool) {
        super.expandItem(item, expandChildren: false)
    }
}
