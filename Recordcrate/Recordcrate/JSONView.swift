import AppKit
import RecordcrateKit
import SwiftUI

struct JSONView: NSViewRepresentable {
    let columns: [Page.Column]
    let rows: [[String?]]

    @AppStorage(EditorSettings.Key.zoom) private var zoom = 0
    @Environment(AppTheme.self) private var theme

    private static let encoder = {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        return encoder
    }()

    static func json(columns: [Page.Column], rows: [[String?]]) -> String {
        let objects = rows.map { object(columns: columns, row: $0, indent: "  ") }
        return objects.isEmpty ? "[]" : "[\n" + objects.joined(separator: ",\n") + "\n]"
    }

    static func object(columns: [Page.Column], row: [String?], indent: String = "") -> String {
        let fields = zip(columns, row).map { column, value in
            "\(indent)  \(string(column.name)): \(literal(value, kind: column.kind))"
        }
        return "\(indent){\n" + fields.joined(separator: ",\n") + "\n\(indent)}"
    }

    private static func literal(_ value: String?, kind: Page.Column.Kind) -> String {
        guard let value else { return "null" }
        if kind == .json, (try? JSONSerialization.jsonObject(with: Data(value.utf8), options: .fragmentsAllowed)) != nil { return value }
        let isNumber = [.integer, .float, .decimal].contains(kind) && value.wholeMatch(of: #/-?(0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?/#) != nil
        let isBoolean = kind == .boolean && (value == "true" || value == "false")
        return isNumber || isBoolean ? value : string(value)
    }

    private static func string(_ value: String) -> String {
        (try? encoder.encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? "null"
    }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        scroll.drawsBackground = true
        scroll.backgroundColor = .textBackgroundColor
        guard let text = scroll.documentView as? NSTextView else { return scroll }
        text.isEditable = false
        text.isRichText = false
        text.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        text.textContainerInset = NSSize(width: 8, height: 8)
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let text = scroll.documentView as? NSTextView else { return }
        text.font = .monospacedSystemFont(ofSize: 12 + CGFloat(zoom), weight: .regular)
        scroll.backgroundColor = theme.background ?? .textBackgroundColor
        text.backgroundColor = theme.background ?? .textBackgroundColor
        text.textColor = theme.text ?? .textColor
        let json = Self.json(columns: columns, rows: rows)
        if text.string != json { text.string = json }
    }
}
