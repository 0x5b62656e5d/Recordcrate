import AppKit
import RecordcrateKit
import SwiftUI

struct JSONView: NSViewRepresentable {
    let page: Page

    private static let encoder = {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        return encoder
    }()

    static func json(_ page: Page) -> String {
        let objects = page.rows.map { row in
            let fields = zip(page.columns, row).map { column, value in
                "    \(string(column.name)): \(literal(value, kind: column.kind))"
            }
            return "  {\n" + fields.joined(separator: ",\n") + "\n  }"
        }
        return objects.isEmpty ? "[]" : "[\n" + objects.joined(separator: ",\n") + "\n]"
    }

    private static func literal(_ value: String?, kind: Page.Column.Kind) -> String {
        guard let value else { return "null" }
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
        let json = Self.json(page)
        if text.string != json { text.string = json }
    }
}
