import Foundation

public nonisolated struct Filter: Codable, Hashable, Sendable {
    public enum Operator: String, CaseIterable, Codable, Sendable {
        case equal, notEqual, less, lessOrEqual, greater, greaterOrEqual, between, contains, notContains, begins, ends, anyOf, isNull, isNotNull

        public var symbol: String {
            switch self {
            case .equal: "="
            case .notEqual: "≠"
            case .less: "<"
            case .lessOrEqual: "≤"
            case .greater: ">"
            case .greaterOrEqual: "≥"
            case .between: "between"
            case .contains: "contains"
            case .notContains: "doesn't contain"
            case .begins: "begins with"
            case .ends: "ends with"
            case .anyOf: "is any of"
            case .isNull: "is NULL"
            case .isNotNull: "is not NULL"
            }
        }

        public var title: String {
            switch self {
            case .equal: "= equal to"
            case .notEqual: "≠ not equal to"
            case .less: "< less than"
            case .lessOrEqual: "≤ less than or equal to"
            case .greater: "> greater than"
            case .greaterOrEqual: "≥ greater than or equal to"
            default: symbol
            }
        }

        var sql: String {
            switch self {
            case .notEqual: "<>"
            case .lessOrEqual: "<="
            case .greaterOrEqual: ">="
            default: symbol
            }
        }

        public static func available(for column: Page.Column, dialect: Dialect) -> [Operator] {
            let nulls: [Operator] = [.isNull, .isNotNull]
            let ordered: [Operator] = [.equal, .notEqual, .less, .lessOrEqual, .greater, .greaterOrEqual, .between, .anyOf]
            let matching: [Operator] = dialect == .partiql ? [.contains, .notContains, .begins] : [.contains, .notContains, .begins, .ends]

            return switch column.kind {
            case .bytes: nulls
            case .boolean: [.equal, .notEqual] + nulls
            case .json where dialect == .mongo: [.equal, .notEqual] + nulls
            case .json where dialect == .console: nulls
            case .json: [.contains, .notContains] + nulls
            case .integer, .float, .decimal, .date, .time, .timestamp: ordered + nulls
            case .text, .uuid, .other: dialect == .mongo && column.types != ["string"] ? ordered + nulls : ordered + matching + nulls
            }
        }
    }

    public struct Comparison: Codable, Hashable, Sendable {
        public var column: Page.Column
        public var op: Operator
        public var values: [String]

        public init(column: Page.Column, op: Operator, values: [String] = []) {
            self.column = column
            self.op = op
            self.values = values
        }

        public static func new(_ column: Page.Column, dialect: Dialect) -> Comparison {
            Comparison(column: column, op: Operator.available(for: column, dialect: dialect)[0])
        }

        public static func equal(_ column: Page.Column, _ value: String?) -> Comparison {
            value.map { Comparison(column: column, op: .equal, values: [$0]) } ?? Comparison(column: column, op: .isNull)
        }

        public static func notEqual(_ column: Page.Column, _ value: String?) -> Comparison {
            value.map { Comparison(column: column, op: .notEqual, values: [$0]) } ?? Comparison(column: column, op: .isNotNull)
        }

        public var isComplete: Bool {
            switch op {
            case .isNull, .isNotNull: true
            case .between: values.count == 2 && values.allSatisfy { !$0.isEmpty }
            case .anyOf: !values.isEmpty
            case .equal, .notEqual: values.count == 1 && (column.kind == .text || !values[0].isEmpty)
            default: values.count == 1 && !values[0].isEmpty
            }
        }
    }

    public enum Condition: Codable, Hashable, Sendable {
        case comparison(Comparison)
        case expression(String)
    }

    public var conditions: [Condition]
    public var matchesAny: Bool

    public init(_ conditions: [Condition] = [], matchesAny: Bool = false) {
        self.conditions = conditions
        self.matchesAny = matchesAny
    }

    public func expression(_ dialect: Dialect) -> String? {
        let terms = conditions.map { condition in
            switch condition {
            case .comparison(let comparison): comparison.expression(dialect)
            case .expression(let text) where dialect == .console: conditions.count == 1 || text.hasPrefix("{") ? text : #"{"query_string": {"query": \#(dialect.string(text))}}"#
            // The line break keeps a trailing -- comment from swallowing the parenthesis.
            case .expression(let text): dialect == .mongo || conditions.count == 1 ? text : "(\(text)\n)"
            }
        }
        guard terms.count > 1 else { return terms.first }
        if dialect == .mongo { return "{ \(matchesAny ? "$or" : "$and"): [\(terms.joined(separator: ", "))] }" }
        if dialect == .console {
            let list = terms.joined(separator: ", ")
            return matchesAny ? #"{"bool": {"should": [\#(list)], "minimum_should_match": 1}}"# : #"{"bool": {"filter": [\#(list)]}}"#
        }
        return terms.joined(separator: matchesAny ? " OR " : " AND ")
    }
}

nonisolated extension Filter.Comparison {
    func expression(_ dialect: Dialect) -> String {
        switch dialect {
        case .mongo: document
        case .console: query
        default: sql(dialect)
        }
    }

    private func sql(_ dialect: Dialect) -> String {
        let name = dialect.quote(column.name)
        let literals = values.map { dialect.literal($0, kind: column.kind) }
        let first = literals.first ?? "NULL"

        return switch op {
        case .isNull where dialect == .partiql: "(\(name) IS MISSING OR \(name) IS NULL)"
        case .isNotNull where dialect == .partiql: "(\(name) IS NOT MISSING AND \(name) IS NOT NULL)"
        case .isNull: "\(name) IS NULL"
        case .isNotNull: "\(name) IS NOT NULL"
        case .between: "\(name) BETWEEN \(first) AND \(literals.last ?? first)"
        case .anyOf where dialect == .partiql: "\(name) IN [\(literals.joined(separator: ", "))]"
        case .anyOf: "\(name) IN (\(literals.joined(separator: ", ")))"
        case .contains where dialect == .partiql: "contains(\(name), \(first))"
        case .notContains where dialect == .partiql: "NOT contains(\(name), \(first))"
        case .begins where dialect == .partiql: "begins_with(\(name), \(first))"
        case .contains, .notContains, .begins, .ends: like(dialect)
        default: "\(name) \(op.sql) \(first)"
        }
    }

    private func like(_ dialect: Dialect) -> String {
        let value = values.first ?? ""
        let special = dialect == .tsql ? "\\%_[" : "\\%_"
        let escaped = value.reduce(into: "") { $0 += special.contains($1) ? "\\\($1)" : String($1) }
        let pattern = switch op {
        case .begins: "\(escaped)%"
        case .ends: "%\(escaped)"
        default: "%\(escaped)%"
        }
        let keyword = [.postgres, .clickhouse].contains(dialect) ? "ILIKE" : "LIKE"
        let escape = escaped != value && [.sqlite, .tsql, .oracle].contains(dialect) ? " ESCAPE '\\'" : ""
        // Oracle's LIKE matches case, so both sides are lowered to match the way the other engines do.
        let (subject, literal) = dialect == .oracle ? ("LOWER(\(text(dialect)))", "LOWER(\(dialect.string(pattern)))") : (text(dialect), dialect.string(pattern))

        return "\(subject) \(op == .notContains ? "NOT " : "")\(keyword) \(literal)\(escape)"
    }

    private func text(_ dialect: Dialect) -> String {
        let name = dialect.quote(column.name)
        return switch dialect {
        case .postgres where !column.type.hasPrefix("text") && !column.type.hasPrefix("character"): "\(name)::text"
        case .clickhouse where column.type != "String": "toString(\(name))"
        case .tsql where column.kind != .text: "CAST(\(name) AS nvarchar(max))"
        case .oracle where column.kind == .json: "JSON_SERIALIZE(\(name))"
        case .oracle where column.kind != .text: "TO_CHAR(\(name))"
        default: name
        }
    }

    private var document: String {
        let literals = values.map { literal($0) }
        let first = literals.first ?? "null"
        let test = switch op {
        case .equal: first
        case .isNull: "null"
        case .isNotNull: "{ $ne: null }"
        case .notEqual: "{ $ne: \(first) }"
        case .less: "{ $lt: \(first) }"
        case .lessOrEqual: "{ $lte: \(first) }"
        case .greater: "{ $gt: \(first) }"
        case .greaterOrEqual: "{ $gte: \(first) }"
        case .between: "{ $gte: \(first), $lte: \(literals.last ?? first) }"
        case .anyOf: "{ $in: [\(literals.joined(separator: ", "))] }"
        case .contains: pattern("", "")
        case .notContains: "{ $not: \(pattern("", "")) }"
        case .begins: pattern("^", "")
        case .ends: pattern("", "$")
        }
        return "{ \(Dialect.mongo.quote(column.name)): \(test) }"
    }

    private var query: String {
        let field = Dialect.console.string(column.name)
        let literals = values.map { Dialect.console.literal($0, kind: column.kind) }
        let first = literals.first ?? "null"
        let isText = ["text", "match_only_text"].contains(column.type)
        let exists = #"{"exists": {"field": \#(field)}}"#
        func equal(_ literal: String) -> String { #"{"\#(isText ? "match_phrase" : "term")": {\#(field): \#(literal)}}"# }
        func not(_ clause: String) -> String { #"{"bool": {"must_not": [\#(clause)]}}"# }
        func range(_ bounds: KeyValuePairs<String, String>) -> String { #"{"range": {\#(field): {\#(bounds.map { "\"\($0)\": \($1)" }.joined(separator: ", "))}}}"# }

        return switch op {
        case .equal: equal(first)
        case .notEqual: not(equal(first))
        case .less: range(["lt": first])
        case .lessOrEqual: range(["lte": first])
        case .greater: range(["gt": first])
        case .greaterOrEqual: range(["gte": first])
        case .between: range(["gte": first, "lte": literals.last ?? first])
        case .anyOf where isText: #"{"bool": {"should": [\#(literals.map(equal).joined(separator: ", "))], "minimum_should_match": 1}}"#
        case .anyOf: #"{"terms": {\#(field): [\#(literals.joined(separator: ", "))]}}"#
        case .contains: wildcard("*", "*")
        case .notContains: not(wildcard("*", "*"))
        case .begins: wildcard("", "*")
        case .ends: wildcard("*", "")
        case .isNull: not(exists)
        case .isNotNull: exists
        }
    }

    private func wildcard(_ prefix: String, _ suffix: String) -> String {
        let escaped = (values.first ?? "").reduce(into: "") { $0 += "*?\\".contains($1) ? "\\\($1)" : String($1) }
        return #"{"wildcard": {\#(Dialect.console.string(column.name)): {"value": \#(Dialect.console.string(prefix + escaped + suffix)), "case_insensitive": true}}}"#
    }

    private func pattern(_ prefix: String, _ suffix: String) -> String {
        let escaped = NSRegularExpression.escapedPattern(for: values.first ?? "")
        return "{ $regex: \(Dialect.mongo.string(prefix + escaped + suffix)), $options: \"i\" }"
    }

    private func literal(_ value: String) -> String {
        let string = Dialect.mongo.string(value)
        return switch column.types {
        case ["objectId"]: "ObjectId(\(string))"
        case ["date"]: "ISODate(\(string))"
        case _ where column.kind == .json: (try? JSONSerialization.jsonObject(with: Data(value.utf8), options: .fragmentsAllowed)) == nil ? string : value
        default: Dialect.mongo.literal(value, kind: column.kind)
        }
    }
}

nonisolated extension Page.Column {
    var types: [String] {
        type.components(separatedBy: " | ").filter { $0 != "null" }
    }
}

nonisolated extension Dialect {
    public func literal(_ value: String, kind: Page.Column.Kind) -> String {
        if kind == .boolean, value == "true" || value == "false" {
            return self == .tsql ? (value == "true" ? "1" : "0") : value
        }
        let isNumber = [.integer, .float, .decimal].contains(kind) && value.wholeMatch(of: #/-?\d+(\.\d+)?([eE][+-]?\d+)?/#) != nil
        return isNumber ? value : string(value)
    }
}
