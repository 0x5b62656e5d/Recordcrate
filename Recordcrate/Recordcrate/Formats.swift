import AppKit
import RecordcrateKit

enum Formats {
    static func csv(_ values: [String?]) -> String {
        values.map { value in
            guard let value else { return "" }
            guard value.rangeOfCharacter(from: CharacterSet(charactersIn: ",\"\r\n")) != nil else { return value }
            return "\"" + value.replacingOccurrences(of: "\"", with: "\"\"") + "\""
        }
        .joined(separator: ",")
    }

    static func markdown(columns: [String], rows: [[String?]]) -> String {
        func line(_ cells: [String]) -> String {
            "| " + cells.map { $0.replacingOccurrences(of: "|", with: "\\|").components(separatedBy: .newlines).joined(separator: " ") }.joined(separator: " | ") + " |"
        }
        return ([line(columns), line(columns.map { _ in "---" })] + rows.map { line($0.map { $0 ?? "" }) }).joined(separator: "\n")
    }

    static func identifier(_ name: String) -> String {
        "\"" + name.replacingOccurrences(of: "\"", with: "\"\"") + "\""
    }

    static func condition(_ column: Page.Column, _ value: String?, equal: Bool) -> String {
        guard let value else { return identifier(column.name) + (equal ? " IS NULL" : " IS NOT NULL") }
        return identifier(column.name) + (equal ? " = " : " <> ") + literal(value, kind: column.kind)
    }

    static func literal(_ value: String, kind: Page.Column.Kind) -> String {
        let isNumber = [.integer, .float, .decimal].contains(kind) && value.wholeMatch(of: #/-?\d+(\.\d+)?([eE][+-]?\d+)?/#) != nil
        let isBoolean = kind == .boolean && (value == "true" || value == "false")
        return isNumber || isBoolean ? value : "'" + value.replacingOccurrences(of: "'", with: "''") + "'"
    }
}

func copyToPasteboard(_ text: String) {
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(text, forType: .string)
}
