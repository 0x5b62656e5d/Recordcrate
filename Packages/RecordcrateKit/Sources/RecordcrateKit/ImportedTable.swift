import Foundation

public nonisolated struct ImportedTable: Equatable, Sendable {
    public struct Failure: LocalizedError, Equatable {
        public let errorDescription: String?

        init(_ message: String) {
            errorDescription = message
        }
    }

    public var columns: [String]
    public var rows: [[String?]]

    // Text in UTF-8 or UTF-16, or Windows-1252 when it is neither.
    public static func text(of data: Data) -> String {
        if data.starts(with: [0xFF, 0xFE]) || data.starts(with: [0xFE, 0xFF]) { return String(data: data, encoding: .utf16) ?? "" }
        let body = data.starts(with: [0xEF, 0xBB, 0xBF]) ? data.dropFirst(3) : data
        return String(data: body, encoding: .utf8) ?? String(data: body, encoding: .windowsCP1252) ?? String(decoding: body, as: UTF8.self)
    }

    // An empty value is NULL, and "" an empty string.
    public init(csv text: String, delimiter: Character? = nil, hasHeader: Bool) throws {
        let units = Array(text.utf8)
        let delimiter = delimiter ?? Self.delimiter(of: units)
        var records = Self.records(units, delimiter: delimiter.asciiValue ?? 0x2C)
        guard let first = records.first else { throw Failure("The file has no rows.") }

        if hasHeader {
            columns = first.enumerated().map { $1?.isEmpty == false ? $1! : "Column \($0 + 1)" }
            records.removeFirst()
        } else {
            columns = first.indices.map { "Column \($0 + 1)" }
        }
        let width = columns.count
        for (index, record) in records.enumerated() where record.count > width {
            throw Failure("Row \(index + 1) has \(record.count) values, but there are \(width) columns.")
        }
        rows = records.map { $0.count == width ? $0 : $0 + Array(repeating: nil, count: width - $0.count) }
    }

    // An array of objects, or one object per line.
    public init(json text: String) throws {
        var scanner = JSONScanner(text)
        var positions: [String: Int] = [:]
        var names: [String] = []
        var objects: [[(Int, String?)]] = []
        try scanner.objects { members in
            objects.append(members.map { name, value in
                if let position = positions[name] { return (position, value) }
                positions[name] = names.count
                names.append(name)
                return (names.count - 1, value)
            })
        }
        guard !objects.isEmpty else { throw Failure("The file has no objects.") }
        columns = names
        rows = objects.map { members in
            var row = [String?](repeating: nil, count: names.count)
            for (position, value) in members { row[position] = value }
            return row
        }
    }

    public static func delimiter(of text: String) -> Character {
        delimiter(of: Array(text.utf8.prefix(4_096)))
    }

    // The candidate that appears most often in the first line, outside quotes.
    private static func delimiter(of units: [UInt8]) -> Character {
        var counts: [UInt8: Int] = [:]
        var isQuoted = false
        for unit in units {
            if unit == 0x22 { isQuoted.toggle() }
            if !isQuoted, unit == 0x0A || unit == 0x0D { break }
            if !isQuoted { counts[unit, default: 0] += 1 }
        }
        let candidates: [Character] = [",", "\t", ";", "|"]
        let best = candidates.max { counts[$0.asciiValue!, default: 0] < counts[$1.asciiValue!, default: 0] }
        return best.flatMap { counts[$0.asciiValue!] == nil ? nil : $0 } ?? ","
    }

    private static func records(_ s: [UInt8], delimiter: UInt8) -> [[String?]] {
        var records: [[String?]] = []
        var record: [String?] = []
        var i = 0
        let n = s.count
        while i < n {
            var value: [UInt8] = []
            var isQuoted = false
            if s[i] == 0x22 {
                isQuoted = true
                i += 1
                while i < n {
                    if s[i] == 0x22 {
                        i += 1
                        guard i < n, s[i] == 0x22 else { break }
                    }
                    value.append(s[i])
                    i += 1
                }
            }
            let start = i
            while i < n, s[i] != delimiter, s[i] != 0x0A, s[i] != 0x0D { i += 1 }
            value += s[start..<i]
            record.append(value.isEmpty && !isQuoted ? nil : String(decoding: value, as: UTF8.self))

            if i < n, s[i] == delimiter {
                i += 1
                if i < n { continue }
                record.append(nil)
            }
            if i < n, s[i] == 0x0D { i += 1 }
            if i < n, s[i] == 0x0A { i += 1 }
            // A blank line is not a row.
            if record != [nil] { records.append(record) }
            record = []
        }
        return records
    }
}

// Keeps each value as the text it was written as, so large numbers lose nothing.
private nonisolated struct JSONScanner {
    private let s: [UInt8]
    private var i = 0

    init(_ text: String) {
        s = Array(text.utf8)
    }

    mutating func objects(_ body: ([(String, String?)]) -> Void) throws {
        skip()
        let isArray = peek == UInt8(ascii: "[")
        if isArray { i += 1 }
        skip()
        while i < s.count, s[i] != UInt8(ascii: "]") {
            guard s[i] == UInt8(ascii: "{") else { throw failure("Expected an object") }
            body(try object())
            skip()
            if peek == UInt8(ascii: ",") { i += 1 }
            skip()
        }
        if isArray, peek != UInt8(ascii: "]") { throw failure("The array isn't closed") }
        if !isArray, i < s.count { throw failure("Unexpected text") }
    }

    private mutating func object() throws -> [(String, String?)] {
        var members: [(String, String?)] = []
        i += 1
        skip()
        while peek != UInt8(ascii: "}") {
            guard peek == UInt8(ascii: "\"") else { throw failure("Expected a name") }
            let name = try string()
            skip()
            guard peek == UInt8(ascii: ":") else { throw failure("Expected a colon") }
            i += 1
            skip()
            members.append((name, try value()))
            skip()
            if peek == UInt8(ascii: ",") { i += 1 } else if peek != UInt8(ascii: "}") { throw failure("Expected a comma") }
            skip()
        }
        i += 1
        return members
    }

    private mutating func value() throws -> String? {
        if peek == UInt8(ascii: "\"") { return try string() }
        let start = i
        var depth = 0
        while i < s.count {
            switch s[i] {
            case UInt8(ascii: "\""):
                try skipString()
                continue
            case UInt8(ascii: "{"), UInt8(ascii: "["):
                depth += 1
            case UInt8(ascii: "}"), UInt8(ascii: "]"):
                if depth == 0 { return try scalar(start) }
                depth -= 1
                if depth == 0 {
                    i += 1
                    return String(decoding: s[start..<i], as: UTF8.self)
                }
            case UInt8(ascii: ",") where depth == 0:
                return try scalar(start)
            default:
                break
            }
            i += 1
        }
        throw failure("The object isn't closed")
    }

    private func scalar(_ start: Int) throws -> String? {
        let text = String(decoding: s[start..<i], as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard text != "null" else { return nil }
        guard !text.isEmpty else { throw failure("Missing value") }
        guard text == "true" || text == "false" || Double(text) != nil else { throw failure("Unexpected value \(text.prefix(20))") }
        return text
    }

    private mutating func string() throws -> String {
        let start = i
        try skipString()
        guard let text = try? JSONDecoder().decode(String.self, from: Data(s[start..<i])) else { throw failure("Unreadable text") }
        return text
    }

    private mutating func skipString() throws {
        i += 1
        while i < s.count, s[i] != UInt8(ascii: "\"") { i += s[i] == UInt8(ascii: "\\") ? 2 : 1 }
        guard i < s.count else { throw failure("Text isn't closed") }
        i += 1
    }

    private var peek: UInt8? {
        i < s.count ? s[i] : nil
    }

    private mutating func skip() {
        while i < s.count, [0x20, 0x0A, 0x0D, 0x09].contains(s[i]) { i += 1 }
    }

    private func failure(_ message: String) -> ImportedTable.Failure {
        ImportedTable.Failure("\(message) on line \(s.prefix(min(i, s.count)).count { $0 == 0x0A } + 1).")
    }
}
