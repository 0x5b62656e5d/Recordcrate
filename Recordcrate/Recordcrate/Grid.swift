import AppKit
import RecordcrateKit
import SwiftUI

struct Grid: NSViewRepresentable {
    let tab: BrowseTab

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> NSScrollView {
        let table = GridTable()
        table.style = .fullWidth
        table.rowHeight = 30
        table.intercellSpacing = .zero
        table.usesAlternatingRowBackgroundColors = true
        table.allowsMultipleSelection = true
        table.allowsColumnSelection = false
        table.allowsColumnReordering = true
        table.columnAutoresizingStyle = .noColumnAutoresizing
        table.dataSource = context.coordinator
        table.delegate = context.coordinator

        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = true
        scroll.autohidesScrollers = true
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        context.coordinator.show(tab, in: scroll)
    }

    final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        private static let number = NSUserInterfaceItemIdentifier("#")
        private static let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        private static let nullFont = NSFont(descriptor: font.fontDescriptor.withSymbolicTraits(.italic), size: 12) ?? font
        private static let characterWidth = "0".size(withAttributes: [.font: font]).width

        private var tab: BrowseTab?
        private var page: Page?
        private var offset = 0

        func show(_ tab: BrowseTab, in scroll: NSScrollView) {
            guard let table = scroll.documentView as? NSTableView else { return }
            let switched = self.tab !== tab
            if switched {
                self.tab?.scroll = scroll.contentView.bounds.origin
                self.tab = tab
            }

            let columnsChanged = switched || tab.page?.columns != page?.columns
            let rowsChanged = switched || tab.page?.rows != page?.rows
            page = tab.page
            if columnsChanged { rebuild(table) }

            let indicator = tab.sort.flatMap { NSImage(named: $0.descending ? "NSDescendingSortIndicator" : "NSAscendingSortIndicator") }
            for column in table.tableColumns {
                table.setIndicatorImage(name(of: column) == tab.sort?.column ? indicator : nil, in: column)
            }
            guard rowsChanged else { return }

            offset = tab.offset
            table.reloadData()
            table.deselectAll(nil)
            table.tableColumns.first?.width = width(String(offset + (page?.rows.count ?? 0)).count)
            if switched {
                scroll.contentView.scroll(to: tab.scroll)
                scroll.reflectScrolledClipView(scroll.contentView)
            } else {
                table.scrollRowToVisible(0)
            }
        }

        func numberOfRows(in tableView: NSTableView) -> Int {
            page?.rows.count ?? 0
        }

        func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
            guard let tableColumn, let page else { return nil }
            let cell = tableView.makeView(withIdentifier: Cell.identifier, owner: nil) as? Cell ?? Cell()
            guard let field = cell.textField else { return cell }

            if tableColumn.identifier == Self.number {
                field.stringValue = String(offset + row + 1)
                field.font = Self.font
                field.textColor = .secondaryLabelColor
                field.alignment = .right
            } else if let index = Int(tableColumn.identifier.rawValue) {
                let value = page.rows[row][index]
                field.stringValue = value?.components(separatedBy: .newlines).joined(separator: " ") ?? "NULL"
                field.font = value == nil ? Self.nullFont : Self.font
                field.textColor = value == nil ? .tertiaryLabelColor : .labelColor
                field.alignment = [.integer, .float, .decimal].contains(page.columns[index].kind) ? .right : .left
            }
            return cell
        }

        func tableView(_ tableView: NSTableView, didClick tableColumn: NSTableColumn) {
            guard let name = name(of: tableColumn) else { return }
            tab?.toggleSort(name)
        }

        func tableView(_ tableView: NSTableView, shouldReorderColumn columnIndex: Int, toColumn newColumnIndex: Int) -> Bool {
            columnIndex != 0 && newColumnIndex != 0
        }

        func copy(from table: NSTableView) {
            guard let page, !table.selectedRowIndexes.isEmpty else { return }
            let columns = table.tableColumns.compactMap { Int($0.identifier.rawValue) }
            let text = table.selectedRowIndexes.map { row in
                columns.map { Self.field(page.rows[row][$0]) }.joined(separator: "\t")
            }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(text.joined(separator: "\n"), forType: .string)
        }

        private static func field(_ value: String?) -> String {
            guard let value else { return "" }
            guard value.rangeOfCharacter(from: CharacterSet(charactersIn: "\t\n\r\"")) != nil else { return value }
            return "\"" + value.replacingOccurrences(of: "\"", with: "\"\"") + "\""
        }

        private func rebuild(_ table: NSTableView) {
            table.tableColumns.forEach(table.removeTableColumn)
            table.reloadData()

            let number = NSTableColumn(identifier: Self.number)
            number.title = ""
            number.resizingMask = []
            table.addTableColumn(number)

            for (index, column) in (page?.columns ?? []).enumerated() {
                let header = NSMutableAttributedString(string: column.name, attributes: [.foregroundColor: NSColor.labelColor])
                header.append(NSAttributedString(string: "  \(column.type)", attributes: [.foregroundColor: NSColor.secondaryLabelColor]))
                header.addAttribute(.font, value: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize), range: NSRange(location: 0, length: header.length))

                let tableColumn = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(String(index)))
                tableColumn.headerCell.attributedStringValue = header
                let longest = page?.rows.prefix(50).map { $0[index]?.count ?? 4 }.max() ?? 0
                tableColumn.width = min(320, max(header.size().width + 32, width(longest)))
                table.addTableColumn(tableColumn)
            }
        }

        private func name(of column: NSTableColumn) -> String? {
            Int(column.identifier.rawValue).flatMap { page?.columns[$0].name }
        }

        private func width(_ characters: Int) -> CGFloat {
            CGFloat(characters) * Self.characterWidth + 24
        }
    }
}

private final class GridTable: NSTableView {
    @objc func copy(_ sender: Any?) {
        (delegate as? Grid.Coordinator)?.copy(from: self)
    }
}

private final class Cell: NSTableCellView {
    static let identifier = NSUserInterfaceItemIdentifier("cell")

    init() {
        super.init(frame: .zero)
        identifier = Self.identifier

        let field = NSTextField(labelWithString: "")
        field.lineBreakMode = .byTruncatingTail
        field.maximumNumberOfLines = 1
        field.translatesAutoresizingMaskIntoConstraints = false
        addSubview(field)
        textField = field

        NSLayoutConstraint.activate([
            field.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            field.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            field.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not supported")
    }
}
