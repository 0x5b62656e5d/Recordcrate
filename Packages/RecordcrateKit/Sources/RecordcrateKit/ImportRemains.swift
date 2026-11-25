import Foundation

// What a failed import left behind.
public nonisolated enum ImportRemains: Equatable, Sendable {
    case exactly(Int)
    case atLeast(Int)
    case allOrNothing

    public enum Unit: String, Sendable {
        case row, statement

        fileprivate func first(_ count: Int) -> String {
            let verb = self == .row ? "imported" : "executed"
            return count == 1 ? "The first \(rawValue) was \(verb)" : "The first \(count.formatted()) \(rawValue)s were \(verb)"
        }

        fileprivate var advice: String {
            "Please check the \(self == .row ? "table" : "database") before trying again."
        }
    }

    public func note(_ unit: Unit) -> String {
        switch (self, unit) {
        case (.exactly(0), .row): "No rows were imported."
        case (.exactly(0), .statement): "No changes were saved."
        case (.exactly(let count), _): "\(unit.first(count)) successfully."
        case (.atLeast(0), .row): "Some rows may have been imported. \(unit.advice)"
        case (.atLeast(0), .statement): "Some changes may have been saved. \(unit.advice)"
        case (.atLeast(let count), _): "\(unit.first(count)) successfully, and more may have been as well. \(unit.advice)"
        case (.allOrNothing, .row): "The import could not be confirmed. Either all rows were imported or none were. \(unit.advice)"
        case (.allOrNothing, .statement): "The import could not be confirmed. Either all changes were saved or none were. \(unit.advice)"
        }
    }

    // Drivers number rows within the call they were sent in.
    public static func renumber(_ message: String, by offset: Int) -> String {
        guard let match = message.firstMatch(of: #/^Rows? (\d+)(?:–(\d+))?/#), let first = Int(match.1) else { return message }
        let last = match.2.flatMap { Int($0) }.map { "–\(($0 + offset).formatted())" } ?? ""
        return message.replacingCharacters(in: match.range, with: "\(last.isEmpty ? "Row" : "Rows") \((first + offset).formatted())\(last)")
    }
}
