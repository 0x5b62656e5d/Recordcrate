import AppKit
import RecordcrateKit
import SwiftUI

protocol GridSource: AnyObject {
    var columns: [Page.Column] { get }
    var rows: [[String?]] { get }
    var offset: Int { get }
    var sorts: [Sort] { get }
    var dialect: Dialect { get }
    var scroll: CGPoint? { get set }
    var selection: IndexSet { get set }
    func toggleSort(_ column: String)
}

struct Grid: NSViewRepresentable {
    @Environment(Shortcuts.self) private var shortcuts
    @AppStorage(EditorSettings.Key.zoom) private var zoom = 0
    @Environment(AppTheme.self) private var theme

    let source: any GridSource
    var follow: ((Page.Column, String) -> Void)?

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> NSScrollView {
        let table = GridTable()
        table.style = .fullWidth
        table.intercellSpacing = .zero
        table.usesAlternatingRowBackgroundColors = true
        table.allowsMultipleSelection = true
        table.allowsColumnSelection = false
        table.allowsColumnReordering = true
        table.columnAutoresizingStyle = .noColumnAutoresizing
        table.dataSource = context.coordinator
        table.delegate = context.coordinator
        table.target = context.coordinator
        table.action = #selector(Coordinator.click(_:))
        table.doubleAction = #selector(Coordinator.doubleClick(_:))
        table.menu = NSMenu()
        table.menu?.delegate = context.coordinator
        table.headerView = GridHeader(frame: table.headerView?.frame ?? .zero)
        table.headerView?.menu = NSMenu()
        table.headerView?.menu?.delegate = context.coordinator
        context.coordinator.zoom(zoom, in: table)

        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = true
        scroll.autohidesScrollers = true
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        context.coordinator.follow = follow
        context.coordinator.shortcuts = shortcuts
        if let table = scroll.documentView as? NSTableView {
            context.coordinator.zoom(zoom, in: table)
        }
        context.coordinator.paint(theme, in: scroll)
        context.coordinator.show(source, in: scroll)
    }

    final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate, NSMenuDelegate {
        enum Format {
            case tsv, csv, json, markdown, `in`(Int)
        }

        private static let number = NSUserInterfaceItemIdentifier("#")
        private static let size: CGFloat = 12

        private var font = NSFont.monospacedSystemFont(ofSize: size, weight: .regular)
        private var nullFont = NSFont.monospacedSystemFont(ofSize: size, weight: .regular)
        private var characterWidth: CGFloat = 0
        private var zoom: Int?
        private var palette: EditorTheme?
        private var textColor = NSColor.labelColor
        private var mutedColor = NSColor.secondaryLabelColor
        private var stripe: NSColor?
        private var selectionColor: NSColor?
        private var accentColor = NSColor.controlAccentColor

        private var source: (any GridSource)?
        private var columns: [Page.Column] = []
        private var rows: [[String?]] = []
        private var offset = 0
        private var changes = BrowseTab.Changes()
        private var editing: (row: Int, column: Int)?
        private var focusColumn = 1
        private weak var table: NSTableView?
        var follow: ((Page.Column, String) -> Void)?
        var shortcuts: Shortcuts?

        var tab: BrowseTab? {
            source as? BrowseTab
        }

        func zoom(_ zoom: Int, in table: NSTableView) {
            guard zoom != self.zoom else { return }
            let isFirst = self.zoom == nil
            self.zoom = zoom
            let size = Self.size + CGFloat(zoom)
            font = .monospacedSystemFont(ofSize: size, weight: .regular)
            nullFont = NSFont(descriptor: font.fontDescriptor.withSymbolicTraits(.italic), size: size) ?? font
            characterWidth = "0".size(withAttributes: [.font: font]).width
            table.rowHeight = (size * 2.5).rounded()
            guard !isFirst else { return }
            rebuild(table)
            table.tableColumns.first?.width = width(String(offset + rows.count).count)
        }

        func paint(_ theme: AppTheme, in scroll: NSScrollView) {
            guard theme.theme != palette, let table = scroll.documentView as? NSTableView else { return }
            let isFirst = palette == nil
            palette = theme.theme
            textColor = theme.text ?? .labelColor
            mutedColor = theme.muted ?? .secondaryLabelColor
            stripe = theme.surface.map { $0.withAlphaComponent(0.35) }
            selectionColor = theme.accent.map { $0.withAlphaComponent(0.35) }
            accentColor = theme.accent ?? .controlAccentColor
            table.backgroundColor = theme.background ?? .controlBackgroundColor
            table.usesAlternatingRowBackgroundColors = !theme.isThemed
            (table.headerView as? GridHeader)?.paint(fill: theme.sidebar, text: theme.text, muted: theme.muted)
            guard !isFirst else { return }
            rebuild(table)
            table.tableColumns.first?.width = width(String(offset + rows.count).count)
        }

        func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
            guard stripe != nil || selectionColor != nil else { return nil }
            let view = tableView.makeView(withIdentifier: GridRow.identifier, owner: nil) as? GridRow ?? GridRow()
            view.identifier = GridRow.identifier
            view.stripe = row.isMultiple(of: 2) ? nil : stripe
            view.selection = selectionColor
            return view
        }

        func show(_ source: any GridSource, in scroll: NSScrollView) {
            guard let table = scroll.documentView as? NSTableView else { return }
            self.table = table
            let switched = self.source !== source
            if switched {
                self.source?.scroll = scroll.contentView.bounds.origin
                tab?.isGridFocused = false
                self.source = source
                tab?.isGridFocused = table.window?.firstResponder === table
            }

            let columnsChanged = switched || source.columns != columns
            let rowsChanged = switched || source.rows != rows
            let staged = tab?.changes ?? BrowseTab.Changes()
            let added = staged.inserted > changes.inserted
            let restaged = staged != changes
            let previous = changes
            columns = source.columns
            rows = source.rows
            changes = staged
            if columnsChanged {
                rebuild(table)
                focusColumn = 1
            }

            for column in table.tableColumns {
                let sort = source.sorts.first { $0.column == name(of: column) }
                table.setIndicatorImage(sort.flatMap { NSImage(named: $0.descending ? "NSDescendingSortIndicator" : "NSAscendingSortIndicator") }, in: column)
            }
            guard rowsChanged else {
                guard restaged else { return }
                editing = nil
                if staged.inserted == previous.inserted {
                    let edited = Set(staged.edits.keys).union(previous.edits.keys).filter { staged.edits[$0] != previous.edits[$0] }
                    let touched = IndexSet(edited.union(staged.deleted.symmetricDifference(previous.deleted)))
                    table.reloadData(forRowIndexes: touched, columnIndexes: IndexSet(integersIn: 0..<table.numberOfColumns))
                } else {
                    table.reloadData()
                }
                if added {
                    table.selectRowIndexes([table.numberOfRows - 1], byExtendingSelection: false)
                    table.scrollRowToVisible(table.numberOfRows - 1)
                }
                return
            }

            offset = source.offset
            table.reloadData()
            table.deselectAll(nil)
            source.selection = []
            table.tableColumns.first?.width = width(String(offset + rows.count).count)
            if switched, let point = source.scroll {
                scroll.contentView.scroll(to: point)
                scroll.reflectScrolledClipView(scroll.contentView)
            } else {
                table.scrollRowToVisible(0)
            }
        }

        func numberOfRows(in tableView: NSTableView) -> Int {
            rows.count + changes.inserted
        }

        func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
            guard let tableColumn else { return nil }
            let cell = tableView.makeView(withIdentifier: Cell.identifier, owner: nil) as? Cell ?? Cell()
            guard let field = cell.textField else { return cell }
            let status = tab?.status(row)
            cell.link = nil
            cell.isRowSelected = tableView.isRowSelected(row)
            cell.tint = status == .inserted ? .systemGreen : status == .deleted ? .systemRed : nil
            field.isEditable = false
            field.drawsBackground = false

            if tableColumn.identifier == Self.number {
                field.stringValue = String(offset + row + 1)
                field.font = font
                field.textColor = mutedColor
                field.alignment = .right
            } else if let index = Int(tableColumn.identifier.rawValue) {
                let edit = tab?.edit(row, index) ?? .value(rows[row][index])
                let placeholder = edit == .default ? "DEFAULT" : edit.text == nil ? "NULL" : nil
                field.stringValue = placeholder ?? edit.text?.components(separatedBy: .newlines).joined(separator: " ") ?? ""
                field.font = placeholder == nil ? font : nullFont
                field.textColor = placeholder == nil ? textColor : mutedColor.withAlphaComponent(0.7)
                field.alignment = [.integer, .float, .decimal].contains(columns[index].kind) ? .right : .left
                if status == nil, changes.edits[row]?[index] != nil { cell.tint = accentColor }
                if let follow, columns[index].references != nil, row < rows.count, let value = rows[row][index] {
                    let column = columns[index]
                    cell.link = { follow(column, value) }
                }
                if status == .deleted {
                    let paragraph = NSMutableParagraphStyle()
                    paragraph.alignment = field.alignment
                    field.attributedStringValue = NSAttributedString(string: field.stringValue, attributes: [
                        .font: field.font ?? font,
                        .foregroundColor: mutedColor,
                        .strikethroughStyle: NSUnderlineStyle.single.rawValue,
                        .paragraphStyle: paragraph,
                    ])
                }
            }
            return cell
        }

        func tableViewSelectionDidChange(_ notification: Notification) {
            guard let table = notification.object as? NSTableView else { return }
            source?.selection = table.selectedRowIndexes
            table.enumerateAvailableRowViews { rowView, _ in
                for column in 0..<rowView.numberOfColumns { (rowView.view(atColumn: column) as? Cell)?.isRowSelected = rowView.isSelected }
            }
        }

        @objc func click(_ table: NSTableView) {
            if table.clickedColumn > 0 { focusColumn = table.clickedColumn }
        }

        @objc func doubleClick(_ table: NSTableView) {
            guard table.clickedRow >= 0, table.clickedColumn > 0 else { return }
            edit(table, row: table.clickedRow, column: table.clickedColumn)
        }

        func editSelected(_ table: NSTableView) {
            guard table.selectedRow >= 0, focusColumn < table.numberOfColumns else { return }
            edit(table, row: table.selectedRow, column: focusColumn)
        }

        func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
            guard let field = control as? NSTextField else { return false }
            switch selector {
            case #selector(NSResponder.insertNewline(_:)): finish(field, commit: true)
            case #selector(NSResponder.cancelOperation(_:)): finish(field, commit: false)
            case #selector(NSResponder.insertTab(_:)): move(field, by: 1)
            case #selector(NSResponder.insertBacktab(_:)): move(field, by: -1)
            default: return false
            }
            return true
        }

        func controlTextDidEndEditing(_ notification: Notification) {
            if let field = notification.object as? NSTextField { finish(field, commit: true) }
        }

        func menuNeedsUpdate(_ menu: NSMenu) {
            menu.removeAllItems()
            guard let table else { return }
            if menu === table.headerView?.menu { return fillHeaderMenu(menu) }
            let row = table.clickedRow >= 0 ? table.clickedRow : table.selectedRow
            let column = table.clickedColumn > 0 ? table.clickedColumn : focusColumn
            guard row >= 0 else { return }
            let rows = table.selectedRowIndexes.contains(row) ? table.selectedRowIndexes : [row]
            let index = column > 0 && column < table.numberOfColumns ? Int(table.tableColumns[column].identifier.rawValue) : nil

            if let tab, !tab.isKeys, let index, row < self.rows.count {
                let column = columns[index]
                let value = self.rows[row][index]
                menu.addItem(Action.item("Filter by This Value") { tab.addCondition(.comparison(.equal(column, value))) })
                menu.addItem(Action.item("Exclude This Value") { tab.addCondition(.comparison(.notEqual(column, value))) })
                if let follow, column.references != nil, let value {
                    menu.addItem(Action.item("Open Referenced Row") { follow(column, value) })
                }
                menu.addItem(.separator())
            }
            if let tab, tab.isEditable {
                let live = rows.filter { tab.status($0) != .deleted }
                if let index, !live.isEmpty {
                    if columns[index].nullable == true {
                        menu.addItem(Action.item("Set NULL") { live.forEach { tab.stage(.value(nil), row: $0, column: index) } })
                    }
                    if columns[index].default != nil {
                        menu.addItem(Action.item("Set DEFAULT") { live.forEach { tab.stage(.default, row: $0, column: index) } })
                    }
                }
                if menu.items.last?.isSeparatorItem == false { menu.addItem(.separator()) }
                menu.addItem(Action.item("Duplicate Row", shortcut: shortcuts?[.duplicateRow]) { tab.duplicate(rows) })
                menu.addItem(Action.item("Delete Row", shortcut: shortcuts?[.deleteRow]) { tab.delete(rows) })
                if rows.contains(where: { tab.status($0) != nil || tab.changes.edits[$0] != nil }) {
                    menu.addItem(Action.item("Revert Row") { tab.revert(rows) })
                }
                menu.addItem(.separator())
            }
            menu.addItem(Action.item("Copy") { [weak self] in self?.copy(rows) })

            let formats = NSMenu()
            formats.addItem(Action.item("CSV") { [weak self] in self?.copy(rows, as: .csv) })
            formats.addItem(Action.item("JSON") { [weak self] in self?.copy(rows, as: .json) })
            formats.addItem(Action.item("Markdown Table") { [weak self] in self?.copy(rows, as: .markdown) })
            if let tab, tab.engine.has(.apply) {
                formats.addItem(.separator())
                formats.addItem(Action.item("INSERT Statements") { tab.copyStatements(.insert, rows: rows) })
                if !tab.primaryKey.isEmpty {
                    formats.addItem(Action.item("UPDATE Statements") { tab.copyStatements(.update, rows: rows) })
                }
            }
            if let index {
                formats.addItem(.separator())
                formats.addItem(Action.item("IN List") { [weak self] in self?.copy(rows, as: .in(index)) })
            }
            let copyAs = NSMenuItem(title: "Copy As", action: nil, keyEquivalent: "")
            copyAs.submenu = formats
            menu.addItem(copyAs)
        }

        private func fillHeaderMenu(_ menu: NSMenu) {
            guard let tab, !tab.isKeys, let header = table?.headerView, let event = NSApp.currentEvent else { return }
            let position = header.column(at: header.convert(event.locationInWindow, from: nil))
            guard position > 0, let table, let index = Int(table.tableColumns[position].identifier.rawValue) else { return }
            let column = columns[index]

            if tab.engine.has(.sort) {
                menu.addItem(Action.item("Sort Ascending") { tab.reload(sorts: [Sort(column: column.name, descending: false)]) })
                menu.addItem(Action.item("Sort Descending") { tab.reload(sorts: [Sort(column: column.name, descending: true)]) })
                if tab.sorts.contains(where: { $0.column != column.name }) {
                    menu.addItem(Action.item("Then Sort Ascending") { tab.sort(column.name, descending: false) })
                    menu.addItem(Action.item("Then Sort Descending") { tab.sort(column.name, descending: true) })
                }
                if tab.sorts.contains(where: { $0.column == column.name }) {
                    menu.addItem(Action.item("Remove from Sort") { tab.removeSort(column.name) })
                }
                menu.addItem(.separator())
            }
            menu.addItem(Action.item("Filter by This Column…") { tab.newComparison = .new(column, dialect: tab.dialect) })
        }

        func tableView(_ tableView: NSTableView, didClick tableColumn: NSTableColumn) {
            guard let name = name(of: tableColumn) else { return }
            source?.toggleSort(name)
        }

        func tableView(_ tableView: NSTableView, shouldReorderColumn columnIndex: Int, toColumn newColumnIndex: Int) -> Bool {
            columnIndex != 0 && newColumnIndex != 0
        }

        func copy(_ rows: IndexSet, as format: Format = .tsv) {
            guard let table, !rows.isEmpty else { return }
            let order = table.tableColumns.compactMap { Int($0.identifier.rawValue) }
            let values = rows.map { tab?.values($0) ?? self.rows[$0] }
            let shown = values.map { row in order.map { row[$0] } }
            let names: [String?] = order.map { columns[$0].name }

            let text = switch format {
            case .tsv: shown.map { $0.map { Self.field($0) }.joined(separator: "\t") }.joined(separator: "\n")
            case .csv: ([names] + shown).map { Formats.csv($0) }.joined(separator: "\r\n")
            case .json: JSONView.json(columns: order.map { columns[$0] }, rows: shown)
            case .markdown: Formats.markdown(columns: names.compactMap { $0 }, rows: shown)
            case .in(let index): values.compactMap { $0[index] }.map { (source?.dialect ?? .postgres).literal($0, kind: columns[index].kind) }.joined(separator: ", ")
            }
            copyToPasteboard(text)
        }

        func focus(_ isFocused: Bool) {
            tab?.isGridFocused = isFocused
        }

        @discardableResult private func edit(_ table: NSTableView, row: Int, column: Int) -> Bool {
            guard let tab, tab.isEditable, tab.status(row) != .deleted, let index = Int(table.tableColumns[column].identifier.rawValue), columns[index].kind != .bytes else { return false }
            table.selectRowIndexes([row], byExtendingSelection: false)
            table.scrollRowToVisible(row)
            table.scrollColumnToVisible(column)
            guard let field = (table.view(atColumn: column, row: row, makeIfNecessary: true) as? NSTableCellView)?.textField else { return false }

            editing = (row, index)
            focusColumn = column
            field.isEditable = true
            field.drawsBackground = true
            field.backgroundColor = .textBackgroundColor
            field.font = font
            field.textColor = textColor
            field.stringValue = tab.edit(row, index).text ?? ""
            field.delegate = self
            return table.window?.makeFirstResponder(field) == true
        }

        @discardableResult private func finish(_ field: NSTextField, commit: Bool) -> (row: Int, column: Int)? {
            guard let editing, let table, let tab else { return nil }
            self.editing = nil
            let text = field.stringValue
            field.delegate = nil
            if !commit { field.abortEditing() }
            if field.currentEditor() != nil || !commit { table.window?.makeFirstResponder(table) }
            field.isEditable = false

            if commit, text != tab.edit(editing.row, editing.column).text ?? "" {
                tab.stage(.value(text), row: editing.row, column: editing.column)
            }
            changes = tab.changes
            table.reloadData(forRowIndexes: [editing.row], columnIndexes: IndexSet(integersIn: 0..<table.numberOfColumns))
            return editing
        }

        private func move(_ field: NSTextField, by step: Int) {
            guard let table, let editing = finish(field, commit: true) else { return }
            var row = editing.row
            var column = table.column(withIdentifier: NSUserInterfaceItemIdentifier(String(editing.column)))
            repeat {
                column += step
                if column < 1 { (row, column) = (row - 1, table.numberOfColumns - 1) }
                if column >= table.numberOfColumns { (row, column) = (row + 1, 1) }
            } while (0..<table.numberOfRows).contains(row) && !edit(table, row: row, column: column)
        }

        private static func field(_ value: String?) -> String {
            guard let value else { return "" }
            guard value.rangeOfCharacter(from: CharacterSet(charactersIn: "\t\n\r\"")) != nil else { return value }
            return "\"" + value.replacingOccurrences(of: "\"", with: "\"\"") + "\""
        }

        private func rebuild(_ table: NSTableView) {
            let number = NSTableColumn(identifier: Self.number)
            number.title = ""
            number.resizingMask = []
            let stale: [NSTableColumn] = table.tableColumns
            table.addTableColumn(number)
            stale.forEach(table.removeTableColumn)
            table.reloadData()

            for (index, column) in columns.enumerated() {
                let header = NSMutableAttributedString(string: column.name, attributes: [.foregroundColor: textColor])
                header.append(NSAttributedString(string: "  \(column.type)", attributes: [.foregroundColor: mutedColor]))
                header.addAttribute(.font, value: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize + CGFloat(zoom ?? 0)), range: NSRange(location: 0, length: header.length))

                let tableColumn = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(String(index)))
                tableColumn.headerCell.attributedStringValue = header
                let longest = rows.prefix(50).map { $0[index]?.count ?? 4 }.max() ?? 0
                tableColumn.width = min(320, max(header.size().width + 32, width(longest)))
                table.addTableColumn(tableColumn)
            }
        }

        private func name(of column: NSTableColumn) -> String? {
            Int(column.identifier.rawValue).map { columns[$0].name }
        }

        private func width(_ characters: Int) -> CGFloat {
            CGFloat(characters) * characterWidth + 24
        }
    }
}

// A theme's own stripes and selection, which NSTableView only draws in system colours.
private final class GridRow: NSTableRowView {
    static let identifier = NSUserInterfaceItemIdentifier("row")

    var stripe: NSColor?
    var selection: NSColor?

    override func drawBackground(in dirtyRect: NSRect) {
        super.drawBackground(in: dirtyRect)
        guard let stripe else { return }
        stripe.setFill()
        bounds.fill()
    }

    override func drawSelection(in dirtyRect: NSRect) {
        guard let selection else { return super.drawSelection(in: dirtyRect) }
        (isEmphasized ? selection : selection.withAlphaComponent(0.2)).setFill()
        bounds.fill()
    }
}

// NSTableHeaderView only draws the system's header; a theme draws its own titles over its own fill.
private final class GridHeader: NSTableHeaderView {
    private var fill: NSColor?
    private var muted: NSColor?

    func paint(fill: NSColor?, text: NSColor?, muted: NSColor?) {
        self.fill = fill
        self.muted = muted
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let fill, let tableView else { return super.draw(dirtyRect) }
        fill.setFill()
        bounds.fill()
        let line = (muted ?? .separatorColor).withAlphaComponent(0.3)
        for (index, column) in tableView.tableColumns.enumerated() {
            let rect = headerRect(ofColumn: index)
            guard rect.intersects(dirtyRect) else { continue }
            let title = column.headerCell.attributedStringValue
            let size = title.size()
            title.draw(in: NSRect(x: rect.minX + 6, y: rect.midY - size.height / 2, width: rect.width - 22, height: size.height))
            if let indicator = tableView.indicatorImage(in: column) {
                indicator.draw(in: NSRect(x: rect.maxX - 16, y: rect.midY - 5, width: 9, height: 10))
            }
            line.setFill()
            NSRect(x: rect.maxX - 1, y: rect.minY + 4, width: 1, height: rect.height - 8).fill()
        }
        line.setFill()
        NSRect(x: bounds.minX, y: bounds.maxY - 1, width: bounds.width, height: 1).fill()
    }
}

private final class GridTable: NSTableView {
    private var coordinator: Grid.Coordinator? {
        delegate as? Grid.Coordinator
    }

    @objc func copy(_ sender: Any?) {
        coordinator?.copy(selectedRowIndexes)
    }

    override func keyDown(with event: NSEvent) {
        guard [36, 76].contains(event.keyCode), coordinator?.tab?.isEditable == true else { return super.keyDown(with: event) }
        coordinator?.editSelected(self)
    }

    override func becomeFirstResponder() -> Bool {
        coordinator?.focus(true)
        return super.becomeFirstResponder()
    }

    override func resignFirstResponder() -> Bool {
        coordinator?.focus(false)
        return super.resignFirstResponder()
    }
}

private final class Action: NSObject {
    private let handler: () -> Void

    private init(_ handler: @escaping () -> Void) {
        self.handler = handler
    }

    static func item(_ title: String, shortcut: Shortcut? = nil, handler: @escaping () -> Void) -> NSMenuItem {
        let action = Action(handler)
        let item = NSMenuItem(title: title, action: #selector(run), keyEquivalent: shortcut?.key ?? "")
        item.keyEquivalentModifierMask = shortcut?.modifierFlags ?? []
        item.target = action
        item.representedObject = action
        return item
    }

    @objc private func run() {
        handler()
    }
}

private final class Cell: NSTableCellView {
    static let identifier = NSUserInterfaceItemIdentifier("cell")

    var tint: NSColor? {
        didSet { layer?.backgroundColor = tint?.withAlphaComponent(0.18).cgColor }
    }

    var link: (() -> Void)? {
        didSet {
            if (oldValue == nil) != (link == nil) { needsLayout = true }
            update()
        }
    }

    var isRowSelected = false {
        didSet { update() }
    }

    private var isHovering = false {
        didSet { update() }
    }

    private var arrow: NSButton?

    init() {
        super.init(frame: .zero)
        identifier = Self.identifier
        wantsLayer = true

        let field = NSTextField(labelWithString: "")
        field.lineBreakMode = .byTruncatingTail
        field.maximumNumberOfLines = 1
        addSubview(field)
        textField = field
    }

    // Frames instead of constraints: a grid builds hundreds of cells at once and the solver dominated that.
    override func layout() {
        super.layout()
        guard let field = textField, let font = field.font else { return }
        let height = ceil(font.ascender - font.descender + font.leading)
        let trailing: CGFloat = link == nil ? 8 : 26
        field.frame = NSRect(x: 8, y: ((bounds.height - height) / 2).rounded(), width: max(0, bounds.width - 8 - trailing), height: height)
        if let arrow {
            let size = arrow.intrinsicContentSize
            arrow.frame = NSRect(x: bounds.width - 6 - size.width, y: ((bounds.height - size.height) / 2).rounded(), width: size.width, height: size.height)
        }
    }

    override func mouseEntered(with event: NSEvent) {
        isHovering = true
    }

    override func mouseExited(with event: NSEvent) {
        isHovering = false
    }

    private func update() {
        if link != nil, arrow == nil {
            let arrow = NSButton()
            arrow.image = NSImage(systemSymbolName: "arrow.right.circle", accessibilityDescription: "Open Referenced Row")
            arrow.isBordered = false
            arrow.contentTintColor = .secondaryLabelColor
            arrow.toolTip = "Open Referenced Row"
            arrow.target = self
            arrow.action = #selector(open)
            addSubview(arrow)
            addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self))
            self.arrow = arrow
        }
        arrow?.isHidden = link == nil || !(isHovering || isRowSelected)
    }

    @objc private func open() {
        link?()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not supported")
    }
}
