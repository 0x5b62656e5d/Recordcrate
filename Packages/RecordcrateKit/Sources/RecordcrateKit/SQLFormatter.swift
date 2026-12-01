import Foundation

public nonisolated struct SQLFormatter: Sendable {
    public struct Options: Sendable {
        public var width = 80
        public var indent = 4
        public var tabs = false
        public var keywordCase = EditorSettings.KeywordCase.upper

        public init(width: Int = 80, indent: Int = 4, tabs: Bool = false, keywordCase: EditorSettings.KeywordCase = .upper) {
            self.width = width
            self.indent = indent
            self.tabs = tabs
            self.keywordCase = keywordCase
        }
    }

    public let lexer: SQLLexer
    public let options: Options

    public init(lexer: SQLLexer, options: Options = Options()) {
        self.lexer = lexer
        self.options = options
    }

    public var isAvailable: Bool {
        ![.redis, .mongo, .console].contains(lexer.dialect)
    }

    public func format(_ text: String) -> String {
        guard isAvailable else { return text }
        let source = text as NSString
        var result = ""
        var end = 0
        for range in lexer.statements(in: text) {
            let gap = source.substring(with: NSRange(location: end, length: range.location - end))
            result += end > 0 && !gap.contains(where: \.isNewline) ? gap.trimmingCharacters(in: .whitespaces) + "\n\n" : gap
            result += statement(source.substring(with: range))
            end = NSMaxRange(range)
        }
        return result + source.substring(from: end)
    }

    // Anything that isn't a plain query or table definition, such as a procedure body, keeps its own layout.
    private func statement(_ text: String) -> String {
        var words: [Word] = []
        for token in lexer.tokens(in: text) { words.append(Word(token, in: text as NSString, after: words.last)) }
        let names = words.filter { $0.kind != .comment }.prefix(5).map(\.name)
        guard let first = names.first else { return text }
        let isTable = first == "CREATE" && names.contains("TABLE")
        let isView = first == "CREATE" && names.contains("VIEW")
        guard Self.formatted.contains(first) || isTable || isView else { return text }

        var writer = Writer(dialect: lexer.dialect, options: options, expandsFirstGroup: isTable && !words.contains { $0.name == "SELECT" })
        writer.query(Node.tree(words), indent: 0)
        return options.tabs ? tabbed(writer.text) : writer.text
    }

    // Each indent level becomes a tab, which keeps the layout as long as a tab is as wide as a level.
    private func tabbed(_ text: String) -> String {
        text.components(separatedBy: "\n").map { line in
            let spaces = line.prefix { $0 == " " }.count
            return String(repeating: "\t", count: spaces / options.indent) + String(repeating: " ", count: spaces % options.indent) + line.dropFirst(spaces)
        }
        .joined(separator: "\n")
    }

    private static let formatted: Set = ["SELECT", "WITH", "INSERT", "REPLACE", "UPDATE", "DELETE", "VALUES", "EXPLAIN"]
}

private nonisolated struct Word {
    let kind: Token.Kind
    let text: String
    let start: Int
    let end: Int
    let isMember: Bool
    let startsLine: Bool

    init(_ token: Token, in text: NSString, after previous: Word?) {
        kind = token.kind
        self.text = text.substring(with: token.range)
        start = token.range.location
        end = NSMaxRange(token.range)
        isMember = previous?.text == "."
        startsLine = previous.map { text.substring(with: NSRange(location: $0.end, length: token.range.location - $0.end)).contains(where: \.isNewline) } ?? true
    }

    var name: String {
        !isMember && (kind == .keyword || kind == .identifier) ? text.uppercased() : ""
    }

    var isLineComment: Bool {
        kind == .comment && !text.hasPrefix("/*")
    }

    var isOperand: Bool {
        switch kind {
        case .identifier, .quotedIdentifier, .string, .number, .parameter: true
        case .punctuation: text == ")" || text == "]"
        case .keyword: isMember
        default: false
        }
    }
}

private nonisolated indirect enum Node {
    case word(Word)
    case group(open: Word, body: [Node], close: Word)

    var first: Word {
        switch self {
        case .word(let word): word
        case .group(let open, _, _): open
        }
    }

    var name: String {
        if case .word(let word) = self { word.name } else { "" }
    }

    var hasLineComment: Bool {
        switch self {
        case .word(let word): word.isLineComment
        case .group(_, let body, _): body.contains(where: \.hasLineComment)
        }
    }

    static func tree(_ words: [Word]) -> [Node] {
        var index = 0
        return nodes(words, &index, until: nil)
    }

    private static func nodes(_ words: [Word], _ index: inout Int, until close: String?) -> [Node] {
        var nodes: [Node] = []
        while index < words.count {
            let word = words[index]
            let name = word.kind == .punctuation ? word.text : word.name
            if name == close { return nodes }
            if let closer = name == "(" ? ")" : name == "CASE" ? "END" : nil {
                index += 1
                let body = self.nodes(words, &index, until: closer)
                if index < words.count {
                    nodes.append(.group(open: word, body: body, close: words[index]))
                } else {
                    nodes += [.word(word)] + body
                }
            } else {
                nodes.append(.word(word))
            }
            index += 1
        }
        return nodes
    }
}

private nonisolated struct Clause {
    var head: [Node]
    var body: [Node]

    var name: String {
        head.map(\.name).joined(separator: " ")
    }
}

private nonisolated struct Writer {
    let dialect: Dialect
    let options: SQLFormatter.Options
    let expandsFirstGroup: Bool
    var text = ""
    private var column = 0
    private var isLineStart = true
    private var isAfterBinary = false
    private var previous: Word?

    init(dialect: Dialect, options: SQLFormatter.Options, expandsFirstGroup: Bool) {
        self.dialect = dialect
        self.options = options
        self.expandsFirstGroup = expandsFirstGroup
    }

    mutating func query(_ nodes: [Node], indent: Int) {
        for (index, clause) in clauses(nodes).enumerated() {
            if index > 0 { newline(indent) }
            write(clause, indent: indent)
        }
    }

    private mutating func write(_ clause: Clause, indent: Int) {
        let name = clause.name
        for node in clause.head { word(node.first, indent: indent, isHead: true) }
        guard !clause.body.isEmpty else { return }

        let isWith = name.hasPrefix("WITH")
        let isExpanded = isWith && clause.body.contains { if case .group(_, let body, _) = $0 { isQuery(body) } else { false } }
        if !isExpanded, let line = inline(clause.body), column + 1 + line.count <= options.width, !(expandsFirstGroup && indent == 0) {
            return flow(clause.body, indent: indent)
        }

        switch name {
        case _ where isWith:
            list(clause.body, indent: indent, expandsQueries: true, startsOnNewLine: false)
        case _ where name.hasPrefix("SELECT") || ["GROUP BY", "ORDER BY", "SET", "VALUES", "RETURNING"].contains(name):
            list(clause.body, indent: indent + options.indent)
        case "WHERE", "PREWHERE", "HAVING":
            newline(indent + options.indent)
            conditions(clause.body, indent: indent + options.indent)
        case "FROM":
            list(clause.body, indent: indent + options.indent, startsOnNewLine: split(clause.body).count > 1)
        default:
            if name.hasSuffix("JOIN"), let on = clause.body.firstIndex(where: { $0.name == "ON" }) {
                flow(Array(clause.body[...on]), indent: indent)
                conditions(Array(clause.body[(on + 1)...]), indent: indent + options.indent)
            } else {
                flow(clause.body, indent: indent)
            }
        }
    }

    private mutating func list(_ nodes: [Node], indent: Int, expandsQueries: Bool = false, startsOnNewLine: Bool = true) {
        for (index, item) in split(nodes).enumerated() {
            if index > 0 || startsOnNewLine { newline(indent) }
            flow(item, indent: indent, expandsQueries: expandsQueries)
        }
    }

    private mutating func conditions(_ nodes: [Node], indent: Int) {
        var isBetween = false
        for node in nodes {
            switch node.name {
            case "BETWEEN":
                isBetween = true
            case "AND" where isBetween:
                isBetween = false
            case "AND", "OR":
                newline(indent)
            default:
                break
            }
            self.node(node, indent: indent)
        }
    }

    private mutating func flow(_ nodes: [Node], indent: Int, expandsQueries: Bool = false) {
        for node in nodes { self.node(node, indent: indent, expandsQueries: expandsQueries) }
    }

    private mutating func node(_ node: Node, indent: Int, expandsQueries: Bool = false) {
        guard case .group(let open, let body, let close) = node else {
            if case .word(let word) = node { self.word(word, indent: indent) }
            return
        }

        let isQuery = isQuery(body)
        let isTable = expandsFirstGroup && indent == 0 && open.text == "(" && !text.contains("(")
        let line = isTable || (isQuery && expandsQueries) ? nil : inline([node])
        let limit = isQuery ? min(options.width, column + 60) : options.width
        if body.isEmpty || line.map({ column + 1 + $0.count <= limit }) == true {
            word(open, indent: indent)
            flow(body, indent: indent)
            return word(close, indent: indent)
        }

        let inner = indent + options.indent
        word(open, indent: indent)
        if open.name == "CASE" {
            for node in body {
                if ["WHEN", "ELSE"].contains(node.name) { newline(inner) }
                self.node(node, indent: inner)
            }
        } else if isQuery {
            newline(inner)
            query(body, indent: inner)
        } else if split(body).count > 1 {
            list(body, indent: inner)
        } else {
            newline(inner)
            conditions(body, indent: inner)
        }
        newline(indent)
        word(close, indent: indent)
    }

    private mutating func word(_ word: Word, indent: Int, isHead: Bool = false) {
        let isBinary = word.kind == .operator && Self.binary.contains(word.text) && previous?.isOperand == true
        if let previous, !isLineStart {
            if previous.isLineComment || (word.kind == .comment && word.startsLine) {
                newline(indent)
            } else if isBinary || isAfterBinary || hasSpace(previous, word) {
                append(" ")
            }
        }
        append(isHead || isReserved(word) ? keyword(word.text) : word.text)
        isAfterBinary = isBinary
        previous = word
    }

    private mutating func newline(_ indent: Int) {
        text += "\n" + String(repeating: " ", count: indent)
        column = indent
        isLineStart = true
    }

    private mutating func append(_ string: String) {
        text += string
        isLineStart = false
        if let line = string.lastIndex(of: "\n") { column = string.distance(from: line, to: string.endIndex) - 1 } else { column += string.count }
    }

    private func inline(_ nodes: [Node]) -> String? {
        guard !nodes.contains(where: \.hasLineComment) else { return nil }
        var writer = Writer(dialect: dialect, options: options, expandsFirstGroup: false)
        func write(_ nodes: [Node], _ writer: inout Writer) {
            for node in nodes {
                switch node {
                case .word(let word): writer.word(word, indent: 0)
                case .group(let open, let body, let close):
                    writer.word(open, indent: 0)
                    write(body, &writer)
                    writer.word(close, indent: 0)
                }
            }
        }
        write(nodes, &writer)
        return writer.text.contains("\n") ? nil : writer.text
    }

    private func clauses(_ nodes: [Node]) -> [Clause] {
        let statement = nodes.first { $0.first.kind != .comment }?.name ?? ""
        var clauses: [Clause] = []
        var start = 0
        var index = 0
        var head: [Node] = []
        func close(at end: Int) {
            if !head.isEmpty || start < end { clauses.append(Clause(head: head, body: Array(nodes[start..<end]))) }
        }

        while index < nodes.count {
            guard let count = headLength(at: index, in: nodes, statement: statement) else {
                index += 1
                continue
            }
            let begin = index - modifiers(before: index, in: nodes, from: start)
            close(at: begin)
            head = Array(nodes[begin..<(index + count)])
            index += count
            start = index
        }
        close(at: nodes.count)
        return clauses
    }

    private func modifiers(before index: Int, in nodes: [Node], from start: Int) -> Int {
        guard ["JOIN", "APPLY"].contains(nodes[index].name) else { return 0 }
        return nodes[start..<index].reversed().prefix { Self.joins.contains($0.name) }.count
    }

    private func headLength(at index: Int, in nodes: [Node], statement: String) -> Int? {
        let isFirst = nodes[..<index].allSatisfy { $0.first.kind == .comment }
        func name(_ offset: Int) -> String {
            nodes.indices.contains(index + offset) ? nodes[index + offset].name : ""
        }
        func kind(_ offset: Int) -> Token.Kind? {
            nodes.indices.contains(index + offset) ? nodes[index + offset].first.kind : nil
        }

        switch name(0) {
        case "SELECT":
            return ["DISTINCT", "ALL"].contains(name(1)) && !(name(1) == "DISTINCT" && name(2) == "ON") ? 2 : 1
        case "FROM":
            return ["DISTINCT", "DELETE"].contains(index > 0 ? nodes[index - 1].name : "") ? nil : 1
        case "WHERE", "PREWHERE", "HAVING", "RETURNING":
            return 1
        case "GROUP", "ORDER":
            return name(1) == "BY" ? 2 : nil
        case "UNION", "INTERSECT", "EXCEPT":
            return ["ALL", "DISTINCT"].contains(name(1)) ? 2 : 1
        case "LIMIT", "OFFSET":
            return [.number, .parameter].contains(kind(1)) ? 1 : nil
        case "WITH":
            return isFirst ? (name(1) == "RECURSIVE" ? 2 : 1) : nil
        case "INSERT", "REPLACE":
            return isFirst ? (name(1) == "INTO" ? 2 : 1) : nil
        case "UPDATE":
            return isFirst ? 1 : nil
        case "DELETE":
            return isFirst ? (name(1) == "FROM" ? 2 : 1) : nil
        case "SET":
            return statement == "UPDATE" ? 1 : nil
        case "VALUES":
            return isFirst || ["INSERT", "REPLACE"].contains(statement) ? 1 : nil
        case "ON":
            return (name(1) == "CONFLICT" || (name(1) == "DUPLICATE" && name(2) == "KEY")) && !isFirst ? 2 : nil
        case "JOIN":
            return 1
        case "APPLY":
            return index > 0 && ["CROSS", "OUTER"].contains(nodes[index - 1].name) ? 1 : nil
        default:
            return nil
        }
    }

    private func isQuery(_ nodes: [Node]) -> Bool {
        ["SELECT", "WITH", "VALUES"].contains(nodes.first { $0.first.kind != .comment }?.name)
    }

    // A comment on the same line as a comma belongs to the item before it.
    private func split(_ nodes: [Node]) -> [[Node]] {
        var items: [[Node]] = [[]]
        var isClosed = false
        for node in nodes {
            let isTrailing = node.first.kind == .comment && !node.first.startsLine
            if isClosed, !isTrailing {
                items.append([])
                isClosed = false
            }
            items[items.count - 1].append(node)
            if node.first.kind == .punctuation, node.first.text == "," { isClosed = true }
        }
        return items
    }

    private func hasSpace(_ left: Word, _ right: Word) -> Bool {
        if left.kind == .comment || right.kind == .comment || left.text == "," { return true }
        if [",", ";", ")", "."].contains(right.text) || ["(", "."].contains(left.text) { return false }
        return left.end < right.start
    }

    private func keyword(_ text: String) -> String {
        switch options.keywordCase {
        case .upper: text.uppercased()
        case .lower: text.lowercased()
        case .typed: text
        }
    }

    // KEY is a common column name, so it only counts as a keyword after the word that makes it one.
    private func isReserved(_ word: Word) -> Bool {
        guard dialect != .clickhouse else { return false }
        return word.name == "KEY" ? ["PRIMARY", "FOREIGN", "DUPLICATE"].contains(previous?.name) : Self.reserved.contains(word.name)
    }

    private static let joins: Set = ["LEFT", "RIGHT", "INNER", "OUTER", "FULL", "CROSS", "NATURAL", "ANTI", "SEMI", "ASOF", "ANY", "ALL", "GLOBAL", "ARRAY"]
    private static let binary: Set = ["=", "<", ">", "<=", ">=", "<>", "!=", "+", "-", "*", "/", "%", "||"]
    private static let reserved: Set = [
        "ALTER", "AND", "AS", "ASC", "BETWEEN", "CASE", "CHECK", "CONSTRAINT", "CREATE", "DEFAULT", "DESC", "DISTINCT", "DO", "DROP", "ELSE", "END",
        "EXISTS", "FOREIGN", "IN", "IS", "LIKE", "NOT", "NULL", "ON", "OR", "PRIMARY", "REFERENCES", "RETURNING", "SET", "TABLE", "THEN",
        "UNIQUE", "UPDATE", "USING", "VALUES", "WHEN",
    ]
}
