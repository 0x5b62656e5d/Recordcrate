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

    static func condition(_ column: Page.Column, _ value: String?, equal: Bool, dialect: Dialect) -> String {
        let name = dialect.quote(column.name)
        if dialect == .mongo {
            let literal = value.map { mongoLiteral($0, column: column) } ?? "null"
            return equal ? "{ \(name): \(literal) }" : "{ \(name): { $ne: \(literal) } }"
        }
        guard let value else { return name + (equal ? " IS NULL" : " IS NOT NULL") }
        return name + (equal ? " = " : " <> ") + literal(value, kind: column.kind, dialect: dialect)
    }

    private static func mongoLiteral(_ value: String, column: Page.Column) -> String {
        switch column.type {
        case "objectId": "ObjectId(\(Dialect.mongo.string(value)))"
        case "date": "ISODate(\(Dialect.mongo.string(value)))"
        case _ where column.kind == .json: value
        default: literal(value, kind: column.kind, dialect: .mongo)
        }
    }

    static func literal(_ value: String, kind: Page.Column.Kind, dialect: Dialect) -> String {
        let isNumber = [.integer, .float, .decimal].contains(kind) && value.wholeMatch(of: #/-?\d+(\.\d+)?([eE][+-]?\d+)?/#) != nil
        let isBoolean = kind == .boolean && (value == "true" || value == "false")
        return isNumber || isBoolean ? value : dialect.string(value)
    }
}

func copyToPasteboard(_ text: String) {
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(text, forType: .string)
}
