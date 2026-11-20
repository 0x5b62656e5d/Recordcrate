import AppKit
import RecordcrateKit
import SwiftUI

protocol GridSource: AnyObject {
    var columns: [Page.Column] { get }
    var rows: [[String?]] { get }
    var offset: Int { get }
    var sort: Sort? { get }
    var scroll: CGPoint? { get set }
    func toggleSort(_ column: String)
}

struct Grid: NSViewRepresentable {
    let source: any GridSource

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
        context.coordinator.show(source, in: scroll)
    }

    final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        private static let number = NSUserInterfaceItemIdentifier("#")
        private static let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        private static let nullFont = NSFont(descriptor: font.fontDescriptor.withSymbolicTraits(.italic), size: 12) ?? font
        private static let characterWidth = "0".size(withAttributes: [.font: font]).width

        private var source: (any GridSource)?
        private var columns: [Page.Column] = []
        private var rows: [[String?]] = []
        private var offset = 0

        func show(_ source: any GridSource, in scroll: NSScrollView) {
            guard let table = scroll.documentView as? NSTableView else { return }
            let switched = self.source !== source
            if switched {
                self.source?.scroll = scroll.contentView.bounds.origin
                self.source = source
            }

            let columnsChanged = switched || source.columns != columns
            let rowsChanged = switched || source.rows != rows
            columns = source.columns
            rows = source.rows
            if columnsChanged { rebuild(table) }

            let indicator = source.sort.flatMap { NSImage(named: $0.descending ? "NSDescendingSortIndicator" : "NSAscendingSortIndicator") }
            for column in table.tableColumns {
                table.setIndicatorImage(name(of: column) == source.sort?.column ? indicator : nil, in: column)
            }
            guard rowsChanged else { return }

            offset = source.offset
            table.reloadData()
            table.deselectAll(nil)
            table.tableColumns.first?.width = width(String(offset + rows.count).count)
            if switched, let point = source.scroll {
                scroll.contentView.scroll(to: point)
                scroll.reflectScrolledClipView(scroll.contentView)
            } else {
                table.scrollRowToVisible(0)
            }
        }

        func numberOfRows(in tableView: NSTableView) -> Int {
            rows.count
        }

        func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
            guard let tableColumn else { return nil }
            let cell = tableView.makeView(withIdentifier: Cell.identifier, owner: nil) as? Cell ?? Cell()
            guard let field = cell.textField else { return cell }

            if tableColumn.identifier == Self.number {
                field.stringValue = String(offset + row + 1)
                field.font = Self.font
                field.textColor = .secondaryLabelColor
                field.alignment = .right
            } else if let index = Int(tableColumn.identifier.rawValue) {
                let value = rows[row][index]
                field.stringValue = value?.components(separatedBy: .newlines).joined(separator: " ") ?? "NULL"
                field.font = value == nil ? Self.nullFont : Self.font
                field.textColor = value == nil ? .tertiaryLabelColor : .labelColor
                field.alignment = [.integer, .float, .decimal].contains(columns[index].kind) ? .right : .left
            }
            return cell
        }

        func tableView(_ tableView: NSTableView, didClick tableColumn: NSTableColumn) {
            guard let name = name(of: tableColumn) else { return }
            source?.toggleSort(name)
        }

        func tableView(_ tableView: NSTableView, shouldReorderColumn columnIndex: Int, toColumn newColumnIndex: Int) -> Bool {
            columnIndex != 0 && newColumnIndex != 0
        }

        func copy(from table: NSTableView) {
            guard !table.selectedRowIndexes.isEmpty else { return }
            let columns = table.tableColumns.compactMap { Int($0.identifier.rawValue) }
            let text = table.selectedRowIndexes.map { row in
                columns.map { Self.field(rows[row][$0]) }.joined(separator: "\t")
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

            for (index, column) in columns.enumerated() {
                let header = NSMutableAttributedString(string: column.name, attributes: [.foregroundColor: NSColor.labelColor])
                header.append(NSAttributedString(string: "  \(column.type)", attributes: [.foregroundColor: NSColor.secondaryLabelColor]))
                header.addAttribute(.font, value: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize), range: NSRange(location: 0, length: header.length))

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
