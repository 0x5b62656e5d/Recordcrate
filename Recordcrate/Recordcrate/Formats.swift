import AppKit
import RecordcrateKit

enum Formats {
    static func csv(_ values: [String?]) -> String {
        values.map { value in
            guard let value else { return "" }
            guard value.isEmpty || value.rangeOfCharacter(from: CharacterSet(charactersIn: ",\"\r\n")) != nil else { return value }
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
}

func copyToPasteboard(_ text: String) {
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(text, forType: .string)
}

func truncated(_ text: String, to limit: Int) -> String {
    guard text.count > limit else { return text }
    let half: Int = (limit - 1) / 2
    return "\(text.prefix(limit - 1 - half))…\(text.suffix(half))"
}
