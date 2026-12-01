import Foundation

public nonisolated struct Completion: Hashable, Sendable {
    public enum Kind: Sendable {
        case column, table, view, schema, keyword, function, command
    }

    public let label: String
    public let insertion: String
    public let kind: Kind
    public var detail = ""
}

public nonisolated struct Completer: Sendable {
    public struct Source: Hashable, Sendable {
        public let schema: String?
        public let name: String
        let alias: String?
        let columns: [String]

        var label: String { alias ?? name }
    }

    public struct Context: Sendable {
        public let range: NSRange
        public let prefix: String
        public let sources: [Source]
        let place: Place
        let isQuoted: Bool

        public var expectsTable: Bool {
            [.tables, .paths(indices: true)].contains(place)
        }
    }

    enum Place: Equatable, Sendable {
        case tables, columns, anything, insertColumns
        case members([String])
        case commands, collections, methods, cursor, fields, operators
        case verbs, queryKeys, fieldNames
        case paths(indices: Bool)
    }

    public let lexer: SQLLexer
    public let keywordCase: EditorSettings.KeywordCase

    public init(lexer: SQLLexer, keywordCase: EditorSettings.KeywordCase = .typed) {
        self.lexer = lexer
        self.keywordCase = keywordCase
    }

    public func context(in text: String, at location: Int) -> Context? {
        let text = text as NSString
        guard lexer.dialect != .console else { return consoleContext(text, at: location) }
        guard let words = words(in: text, at: location) else { return nil }
        let current = words.last { $0.range.location < location && location <= NSMaxRange($0.range) }
        let word: Word?
        switch current?.kind {
        case .comment, .number: return nil
        case .string where location < NSMaxRange(current!.range) || !current!.isClosed: return nil
        case .keyword, .identifier, .quotedIdentifier: word = current
        case .parameter where lexer.dialect != .mongo: return nil
        default: word = nil
        }

        let range = word?.range ?? NSRange(location: location, length: 0)
        let prefix = word.map { text.substring(with: NSRange(location: $0.range.location, length: location - $0.range.location)) } ?? ""
        let significant = words.filter { $0.kind != .comment }
        let before = significant.filter { NSMaxRange($0.range) <= range.location }
        let isQuoted = word?.kind == .quotedIdentifier && lexer.dialect != .mongo

        let place: Place
        var sources: [Source] = []
        switch lexer.dialect {
        case .redis:
            guard word.map({ $0 == words.first }) ?? words.isEmpty else { return nil }
            place = .commands
        case .mongo:
            guard let found = mongoPlace(before) else { return nil }
            place = found
            sources = mongoSource(significant).map { [$0] } ?? []
        default:
            sources = self.sources(in: significant, at: location)
            guard let found = sqlPlace(before) else { return nil }
            place = found
        }
        return Context(range: range, prefix: isQuoted ? String(prefix.dropFirst()) : prefix, sources: sources, place: place, isQuoted: isQuoted)
    }

    // The tables whose columns the completions need.
    public func tables(for context: Context, in catalog: Catalog) -> [Catalog.Table] {
        var tables = context.sources.compactMap { catalog.table(schema: $0.schema, $0.name) }
        if case .members(let path) = context.place, !tables.contains(where: { $0.name == path.last }), let name = path.last {
            tables += [catalog.table(schema: path.dropLast().last, name)].compactMap(\.self)
        }
        return tables
    }

    public func completions(for context: Context, in catalog: Catalog) -> [Completion] {
        var all: [Completion] = []
        switch context.place {
        case .commands:
            all = Self.redisCommands.map { Completion(label: $0, insertion: cased($0, like: context.prefix), kind: .command) }
        case .collections:
            all = catalog.tables.map { Completion(label: $0.name, insertion: collection($0.name), kind: .table) }
                + Self.mongoDatabaseMethods.map { Completion(label: $0, insertion: $0 + "()", kind: .function) }
        case .methods:
            all = Self.mongoMethods.map { Completion(label: $0, insertion: $0 + "()", kind: .function) }
        case .cursor:
            all = Self.mongoCursorMethods.map { Completion(label: $0, insertion: $0 + "()", kind: .function) }
        case .operators:
            all = Self.mongoOperators.map { Completion(label: $0, insertion: $0, kind: .keyword) }
        case .fields:
            all = columns(of: context.sources, in: catalog, context) + Self.mongoOperators.map { Completion(label: $0, insertion: $0, kind: .keyword) }
        case .members(let path):
            all = members(path, context, catalog)
        case .tables:
            all = tables(context, catalog)
        case .insertColumns:
            all = columns(of: Array(context.sources.suffix(1)), in: catalog, context)
        case .columns:
            all = columns(of: context.sources, in: catalog, context) + labels(context) + functions(context) + keywords(context)
        case .anything:
            all = keywords(context) + columns(of: context.sources, in: catalog, context) + labels(context) + functions(context)
        case .verbs:
            all = Self.consoleMethods.map { Completion(label: $0, insertion: cased($0, like: context.prefix), kind: .keyword) }
        case .paths(let indices):
            all = (indices ? catalog.tables.map { Completion(label: $0.name, insertion: $0.name, kind: $0.kind == .view ? .view : .table) } : [])
                + Self.consoleEndpoints.map { Completion(label: $0, insertion: $0, kind: .command) }
        case .queryKeys:
            all = Self.queryKeys.map { Completion(label: $0, insertion: lexer.dialect.string($0), kind: .keyword) } + columns(of: context.sources, in: catalog, context)
        case .fieldNames:
            all = columns(of: context.sources, in: catalog, context)
        }
        return ranked(all, context)
    }

    private func ranked(_ all: [Completion], _ context: Context) -> [Completion] {
        var seen: Set<String> = []
        let unique = all.filter { seen.insert("\($0.kind)\($0.label)").inserted }
        let prefix = context.prefix.lowercased()
        guard !prefix.isEmpty else { return Array(unique.filter { $0.kind != .keyword && $0.kind != .function || [.methods, .cursor, .collections, .operators, .verbs, .queryKeys].contains(context.place) }.prefix(Self.limit)) }

        let matches = unique.filter { $0.label.lowercased().hasPrefix(prefix) }
        let inner = prefix.count < 2 ? [] : unique.filter { !$0.label.lowercased().hasPrefix(prefix) && $0.kind != .keyword && $0.label.lowercased().contains(prefix) }
        let result = matches + inner
        return result.allSatisfy { $0.insertion == context.prefix } ? [] : Array(result.prefix(Self.limit))
    }

    private func columns(of sources: [Source], in catalog: Catalog, _ context: Context) -> [Completion] {
        sources.flatMap { source in
            let detail = sources.count > 1 ? source.label : nil
            let known = catalog.table(schema: source.schema, source.name)?.columns ?? []
            return known.map { Completion(label: $0.name, insertion: name($0.name, context), kind: .column, detail: [detail, $0.type].compactMap(\.self).joined(separator: " · ")) }
                + source.columns.map { Completion(label: $0, insertion: name($0, context), kind: .column, detail: source.label) }
        }
    }

    private func labels(_ context: Context) -> [Completion] {
        context.sources.map { Completion(label: $0.label, insertion: name($0.label, context), kind: .table, detail: $0.alias == nil ? "" : $0.name) }
    }

    private func members(_ path: [String], _ context: Context, _ catalog: Catalog) -> [Completion] {
        if path.count == 1 {
            let sources = context.sources.filter { $0.label.lowercased() == path[0].lowercased() }
            if !sources.isEmpty { return columns(of: Array(sources.prefix(1)), in: catalog, context) }
            let tables = catalog.tables.filter { $0.schema?.lowercased() == path[0].lowercased() }
            if !tables.isEmpty { return tables.map { table($0, isQualified: false, context) } }
        }
        let schema = path.count > 1 ? path[path.count - 2] : nil
        return columns(of: [Source(schema: schema, name: path[path.count - 1], alias: nil, columns: [])], in: catalog, context)
    }

    private func tables(_ context: Context, _ catalog: Catalog) -> [Completion] {
        let commons = context.sources.filter { $0.schema == nil && !$0.columns.isEmpty && $0.alias == nil }.map { Completion(label: $0.name, insertion: name($0.name, context), kind: .table, detail: "WITH") }
        let sorted = catalog.tables.filter { $0.schema == catalog.defaultSchema } + catalog.tables.filter { $0.schema != catalog.defaultSchema }
        return commons + sorted.map { table($0, isQualified: $0.schema != catalog.defaultSchema, context) }
            + (catalog.schemas.count > 1 ? catalog.schemas.map { Completion(label: $0, insertion: name($0, context), kind: .schema) } : [])
    }

    private func table(_ table: Catalog.Table, isQualified: Bool, _ context: Context) -> Completion {
        let schema = isQualified && !context.isQuoted ? table.schema : nil
        let insertion = (schema.map { name($0, context) + "." } ?? "") + name(table.name, context)
        return Completion(label: table.name, insertion: insertion, kind: table.kind == .view ? .view : .table, detail: isQualified ? table.schema ?? "" : "")
    }

    private func keywords(_ context: Context) -> [Completion] {
        (Self.keywords + (Self.dialectKeywords[lexer.dialect] ?? [])).map { Completion(label: $0, insertion: cased($0, like: context.prefix), kind: .keyword) }
    }

    private func functions(_ context: Context) -> [Completion] {
        (Self.functions + (Self.dialectFunctions[lexer.dialect] ?? [])).map { Completion(label: $0, insertion: cased($0, like: context.prefix) + "()", kind: .function) }
    }

    private func name(_ name: String, _ context: Context) -> String {
        guard lexer.dialect != .mongo else { return name.wholeMatch(of: /[A-Za-z_$][A-Za-z0-9_$]*/) == nil ? lexer.dialect.string(name) : name }
        guard lexer.dialect != .console else { return lexer.dialect.string(name) }
        let isPlain = switch lexer.dialect {
        case .postgres: name.wholeMatch(of: /[a-z_][a-z0-9_$]*/) != nil
        case .oracle: name.wholeMatch(of: /[A-Z][A-Z0-9_$#]*/) != nil
        default: name.wholeMatch(of: /[A-Za-z_][A-Za-z0-9_]*/) != nil
        }
        return context.isQuoted || !isPlain || lexer.isKeyword(name) ? lexer.dialect.quote(name) : name
    }

    private func collection(_ name: String) -> String {
        name.wholeMatch(of: /[A-Za-z_][A-Za-z0-9_]*/) == nil ? "getCollection(\(lexer.dialect.string(name)))" : name
    }

    private func cased(_ text: String, like prefix: String) -> String {
        guard lexer.dialect != .clickhouse || Self.keywords.contains(text) else { return text }
        switch keywordCase {
        case .upper: return text.uppercased()
        case .lower: return text.lowercased()
        case .typed: return prefix == prefix.lowercased() && !prefix.isEmpty ? text.lowercased() : text
        }
    }

    private static let limit = 200
}

private nonisolated struct Word: Equatable {
    let kind: Token.Kind
    let text: String
    let range: NSRange

    var name: String {
        kind == .keyword || kind == .identifier ? text.uppercased() : ""
    }

    var isIdentifier: Bool {
        kind == .identifier || kind == .quotedIdentifier
    }

    var isClosed: Bool {
        text.count > 1 && text.first == text.last
    }

    var unquoted: String {
        guard kind == .quotedIdentifier, let first = text.first else { return text }
        let close: Character = first == "[" ? "]" : first
        return String(text.dropFirst().last == close ? text.dropFirst().dropLast() : text.dropFirst()).replacingOccurrences(of: "\(close)\(close)", with: "\(close)")
    }

    func `is`(_ symbol: String) -> Bool {
        kind != .string && kind != .quotedIdentifier && text == symbol
    }
}

private nonisolated extension Completer {
    // The words of the statement at the cursor, or none when the cursor is past its end.
    func words(in text: NSString, at location: Int) -> [Word]? {
        let string = text as String
        guard let range = lexer.statement(at: location, in: string) else { return [] }
        let isPast = location > NSMaxRange(range)
        let gap = isPast ? text.substring(with: NSRange(location: NSMaxRange(range), length: location - NSMaxRange(range))) : ""
        let isBlank = gap.contains(";") || (lexer.dialect == .redis || lexer.dialect == .mongo) && gap.contains(where: \.isNewline)
        guard !isBlank, range.location <= location else { return isPast && gap.contains("--") ? nil : [] }

        let end = max(NSMaxRange(range), location)
        let part = text.substring(with: NSRange(location: range.location, length: end - range.location))
        return lexer.tokens(in: part).map { token in
            Word(kind: token.kind, text: (part as NSString).substring(with: token.range), range: NSRange(location: token.range.location + range.location, length: token.range.length))
        }
    }

    func sqlPlace(_ before: [Word]) -> Place? {
        guard let last = before.last else { return .anything }
        if last.is(".") {
            var path: [String] = []
            var index = before.count - 1
            while index >= 1, before[index].is("."), before[index - 1].isIdentifier || before[index - 1].kind == .keyword {
                path.insert(before[index - 1].unquoted, at: 0)
                index -= 2
            }
            return path.isEmpty ? nil : .members(path)
        }
        if last.name == "AS" { return before.contains { $0.name == "CAST" } ? .anything : nil }

        var depth = 0
        for index in before.indices.reversed() {
            let word = before[index]
            if word.is(")") {
                depth += 1
            } else if word.is("(") {
                depth -= 1
                guard depth < 0 else { continue }
                return isInsert(before[..<index]) ? .insertColumns : .columns
            } else if depth == 0 {
                switch word.name {
                case "FROM", "JOIN", "INTO", "UPDATE", "TABLE", "DESCRIBE", "TRUNCATE":
                    let isList = word.name == "FROM" && last.is(",")
                    let isStart = index == before.count - 1 || (["EXISTS", "ONLY"].contains(last.name))
                    return isList || isStart ? .tables : .anything
                case "SELECT", "WHERE", "ON", "BY", "HAVING", "SET", "RETURNING", "PREWHERE", "DISTINCT":
                    return isOperand(last) ? .anything : .columns
                case "VALUES", "LIMIT", "OFFSET":
                    return .anything
                default:
                    break
                }
            }
        }
        return .anything
    }

    func isOperand(_ word: Word) -> Bool {
        word.isIdentifier || word.kind == .number || word.kind == .string || word.is(")") || word.is("*")
    }

    func isInsert(_ words: ArraySlice<Word>) -> Bool {
        var index = words.endIndex - 1
        while index > words.startIndex, words[index].isIdentifier || words[index].is(".") { index -= 1 }
        return words.indices.contains(index) && words[index].name == "INTO"
    }

    // Tables named in the query around the cursor, including the queries it is nested in.
    func sources(in words: [Word], at location: Int) -> [Source] {
        var sources: [Source] = []
        var open: [(start: Int, isFrom: Bool)] = [(0, false)]
        var ends: [Int: Int] = [:]
        var stack: [Int] = []
        for (index, word) in words.enumerated() {
            if word.is("(") { stack.append(index) } else if word.is(")"), let start = stack.popLast() { ends[start] = index }
        }
        func isVisible() -> Bool {
            open.dropFirst().allSatisfy { group in
                words[group.start].range.location < location && ends[group.start].map { location <= words[$0].range.location } != false
            }
        }

        var index = 0
        while index < words.count {
            let word = words[index]
            var startsTable = false
            switch word.name {
            case "FROM" where index == 0 || words[index - 1].name != "DISTINCT":
                open[open.count - 1].isFrom = true
                startsTable = true
            case "JOIN", "INTO", "UPDATE", "TABLE":
                startsTable = true
            case "WHERE", "GROUP", "ORDER", "SET", "HAVING", "UNION", "LIMIT", "SELECT", "VALUES", "ON":
                open[open.count - 1].isFrom = word.name == "ON" ? open[open.count - 1].isFrom : false
            default:
                break
            }
            if word.is(",") , open[open.count - 1].isFrom { startsTable = true }

            if word.is("(") {
                if index > 1, words[index - 1].name == "AS", words[index - 2].isIdentifier, let end = ends[index], isVisible() {
                    sources.append(Source(schema: nil, name: words[index - 2].unquoted, alias: nil, columns: outputs(words[(index + 1)..<end])))
                }
                open.append((index, false))
            } else if word.is(")"), open.count > 1 {
                let start = open.removeLast().start
                if start > 0, ["FROM", "JOIN", "LATERAL"].contains(words[start - 1].name) || words[start - 1].is(","), let alias = alias(words, after: index), isVisible() {
                    let columns = outputs(words[(start + 1)..<index])
                    if !columns.isEmpty { sources.append(Source(schema: nil, name: alias, alias: alias, columns: columns)) }
                }
            }

            index += 1
            guard startsTable else { continue }
            while index < words.count, ["LATERAL", "ONLY", "IF", "NOT", "EXISTS", "TABLE"].contains(words[index].name) { index += 1 }
            var path: [String] = []
            while index < words.count, words[index].isIdentifier || (words[index].kind == .keyword && !path.isEmpty) {
                path.append(words[index].unquoted)
                index += 1
                guard index < words.count, words[index].is(".") else { break }
                index += 1
            }
            guard let name = path.last, isVisible() else { continue }
            let isTyping = words[index - 1].range.location < location && location <= NSMaxRange(words[index - 1].range)
            if !isTyping { sources.append(Source(schema: path.count > 1 ? path[path.count - 2] : nil, name: name, alias: alias(words, after: index - 1), columns: [])) }
        }
        return merged(sources)
    }

    // A table named in FROM that was defined by WITH takes its columns from there.
    func merged(_ sources: [Source]) -> [Source] {
        let commons = sources.filter { !$0.columns.isEmpty && $0.alias == nil }
        let used = sources.filter { $0.columns.isEmpty || $0.alias != nil }.map { source in
            guard source.schema == nil, let common = commons.first(where: { $0.name.lowercased() == source.name.lowercased() }) else { return source }
            return Source(schema: nil, name: source.name, alias: source.alias ?? source.name, columns: common.columns)
        }
        return used + commons.filter { common in !used.contains { $0.name.lowercased() == common.name.lowercased() } }
    }

    func alias(_ words: [Word], after index: Int) -> String? {
        var next = index + 1
        if next < words.count, words[next].name == "AS" { next += 1 }
        guard next < words.count, words[next].isIdentifier else { return nil }
        return words[next].unquoted
    }

    // The names a query returns, read off the end of each item in its SELECT list.
    func outputs(_ words: ArraySlice<Word>) -> [String] {
        guard let select = words.firstIndex(where: { $0.name == "SELECT" }) else { return [] }
        var names: [String] = []
        var depth = 0
        var last: Word?
        for word in words[(select + 1)...] {
            if word.is("(") { depth += 1 } else if word.is(")") { depth -= 1 }
            let isEnd = depth == 0 && (word.is(",") || ["FROM", "UNION", "WHERE"].contains(word.name))
            if isEnd {
                if let last, last.isIdentifier { names.append(last.unquoted) }
                if !word.is(",") { return names }
            }
            last = word
        }
        if let last, last.isIdentifier { names.append(last.unquoted) }
        return names
    }

    // A request line takes a method and then a path, and the JSON body under it takes query keys and the fields of the index in the path.
    func consoleContext(_ text: NSString, at location: Int) -> Context? {
        let tokens = lexer.tokens(in: text as String).prefix { $0.range.location < location }
        let start = tokens.lastIndex { $0.kind == .keyword && Self.consoleMethods.contains(text.substring(with: $0.range).uppercased()) } ?? tokens.startIndex
        let words = tokens[start...].map { Word(kind: $0.kind, text: text.substring(with: $0.range), range: $0.range) }
        let current = words.last.flatMap { location <= NSMaxRange($0.range) && $0.kind != .punctuation ? $0 : nil }
        guard current.map({ ![.comment, .number].contains($0.kind) && !$0.text.hasPrefix("\"\"\"") }) != false else { return nil }
        let isQuoted = current.map { $0.kind == .string || $0.kind == .quotedIdentifier } == true

        let newline = text.rangeOfCharacter(from: .newlines, options: .backwards, range: NSRange(location: 0, length: location))
        let lineStart = newline.location == NSNotFound ? 0 : NSMaxRange(newline)
        let line = text.substring(with: NSRange(location: lineStart, length: location - lineStart))
        let before = words.filter { NSMaxRange($0.range) <= (current?.range.location ?? location) && $0.kind != .comment }
        var stack: [Int] = []
        for (index, word) in before.enumerated() {
            if word.is("{") || word.is("[") { stack.append(index) } else if word.is("}") || word.is("]") { _ = stack.popLast() }
        }

        if !isQuoted, let request = line.wholeMatch(of: /\s*([A-Za-z]+)(?:[ \t]+(\S*))?/) {
            if let path = request.2, Self.consoleMethods.contains(request.1.uppercased()) {
                guard !path.contains("?") else { return nil }
                let trimmed = path.drop { $0 == "/" }
                let segment = trimmed.hasPrefix("_") ? trimmed : trimmed[(trimmed.lastIndex { "/,".contains($0) }.map(trimmed.index(after:)) ?? trimmed.startIndex)...]
                let range = NSRange(location: location - segment.utf16.count, length: segment.utf16.count)
                return Context(range: range, prefix: String(segment), sources: [], place: .paths(indices: !trimmed.hasPrefix("_") && !trimmed.contains("/")), isQuoted: false)
            }
            if request.2 == nil, stack.isEmpty {
                return Context(range: NSRange(location: location - request.1.utf16.count, length: request.1.utf16.count), prefix: String(request.1), sources: [], place: .verbs, isQuoted: false)
            }
        }

        guard let open = stack.last, let last = before.last, last.is(before[open].text) || last.is(",") else { return nil }
        let parent = open > 1 && before[open - 1].is(":") && before[open - 2].kind == .quotedIdentifier ? String(before[open - 2].text.dropFirst().dropLast()) : nil
        let place: Place
        if before[open].is("{") {
            place = parent.map(Self.fieldQueries.contains) == true ? .fieldNames : .queryKeys
        } else {
            guard let parent, Self.fieldLists.contains(parent) else { return nil }
            place = .fieldNames
        }

        let path = words.first.flatMap { $0.kind == .keyword && words.count > 1 && words[1].kind == .identifier ? words[1].text : nil }
        let index = path?.drop { $0 == "/" }.prefix { $0 != "/" && $0 != "?" }
        let sources = index.flatMap { $0.isEmpty || $0.hasPrefix("_") || $0.contains(where: { "*,".contains($0) }) ? nil : Source(schema: nil, name: String($0), alias: nil, columns: []) }
        guard let current else { return Context(range: NSRange(location: location, length: 0), prefix: "", sources: sources.map { [$0] } ?? [], place: place, isQuoted: false) }
        guard !isQuoted || !current.isClosed || location < NSMaxRange(current.range) else { return nil }
        let end = isQuoted && !current.isClosed ? location : NSMaxRange(current.range)
        let prefix = text.substring(with: NSRange(location: current.range.location + (isQuoted ? 1 : 0), length: location - current.range.location - (isQuoted ? 1 : 0)))
        return Context(range: NSRange(location: current.range.location, length: end - current.range.location), prefix: prefix, sources: sources.map { [$0] } ?? [], place: place, isQuoted: isQuoted)
    }

    func mongoPlace(_ before: [Word]) -> Place? {
        guard let last = before.last else { return .collections }
        if last.is(".") {
            let owner = before.dropLast().last
            if owner?.text == "db" { return .collections }
            if owner?.is(")") == true { return isCollectionCall(before.dropLast()) ? .methods : .cursor }
            return before.count >= 4 && before[before.count - 4].text == "db" ? .methods : nil
        }
        return last.is("{") || last.is(",") || last.is("[") ? .fields : nil
    }

    func isCollectionCall(_ words: ArraySlice<Word>) -> Bool {
        words.count >= 4 && words[words.endIndex - 4].text == "getCollection"
    }

    func mongoSource(_ words: [Word]) -> Source? {
        guard words.count > 2, words[0].text == "db", words[1].is(".") else { return nil }
        if words[2].text == "getCollection", words.count > 4, words[4].kind == .string {
            return Source(schema: nil, name: String(words[4].text.dropFirst().dropLast()), alias: nil, columns: [])
        }
        return Source(schema: nil, name: words[2].text, alias: nil, columns: [])
    }
}

private nonisolated extension Completer {
    static let keywords = [
        "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "JOIN", "LEFT JOIN", "RIGHT JOIN", "INNER JOIN", "FULL JOIN", "CROSS JOIN", "ON", "USING",
        "GROUP BY", "ORDER BY", "HAVING", "LIMIT", "OFFSET", "AS", "DISTINCT", "IN", "IS NULL", "IS NOT NULL", "LIKE", "BETWEEN", "EXISTS", "NULL",
        "TRUE", "FALSE", "CASE", "WHEN", "THEN", "ELSE", "END", "ASC", "DESC", "UNION", "UNION ALL", "INTERSECT", "EXCEPT", "WITH", "RECURSIVE",
        "INSERT INTO", "VALUES", "UPDATE", "SET", "DELETE FROM", "RETURNING", "DEFAULT", "CREATE TABLE", "CREATE VIEW", "CREATE INDEX", "ALTER TABLE",
        "ADD COLUMN", "DROP TABLE", "DROP COLUMN", "DROP VIEW", "DROP INDEX", "TRUNCATE TABLE", "PRIMARY KEY", "FOREIGN KEY", "REFERENCES", "UNIQUE",
        "CHECK", "CONSTRAINT", "OVER", "PARTITION BY", "BEGIN", "COMMIT", "ROLLBACK", "EXPLAIN",
    ]

    static let functions = [
        "COUNT", "SUM", "AVG", "MIN", "MAX", "COALESCE", "NULLIF", "CAST", "LOWER", "UPPER", "TRIM", "REPLACE", "ROUND", "ABS", "FLOOR", "ROW_NUMBER", "RANK",
        "DENSE_RANK", "LAG", "LEAD", "FIRST_VALUE", "LAST_VALUE",
    ]

    static let dialectFunctions: [Dialect: [String]] = [
        .postgres: ["NOW", "DATE_TRUNC", "EXTRACT", "AGE", "TO_CHAR", "CONCAT", "LENGTH", "SUBSTRING", "STRING_AGG", "ARRAY_AGG", "JSONB_AGG", "JSONB_BUILD_OBJECT", "UNNEST", "GENERATE_SERIES", "GREATEST", "LEAST", "GEN_RANDOM_UUID"],
        .mysql: ["NOW", "DATE_FORMAT", "DATE_ADD", "DATE_SUB", "DATEDIFF", "CONCAT", "CONCAT_WS", "GROUP_CONCAT", "IFNULL", "IF", "LENGTH", "CHAR_LENGTH", "SUBSTRING", "JSON_EXTRACT", "GREATEST", "LEAST", "UUID"],
        .sqlite: ["DATE", "TIME", "DATETIME", "STRFTIME", "JULIANDAY", "IFNULL", "IIF", "LENGTH", "SUBSTR", "INSTR", "PRINTF", "GROUP_CONCAT", "JSON_EXTRACT", "TOTAL"],
        .tsql: ["GETDATE", "SYSUTCDATETIME", "DATEADD", "DATEDIFF", "DATEPART", "FORMAT", "CONVERT", "TRY_CAST", "ISNULL", "IIF", "LEN", "SUBSTRING", "CHARINDEX", "CONCAT", "STRING_AGG", "NEWID", "JSON_VALUE"],
        .clickhouse: ["now", "today", "toDate", "toDateTime", "toStartOfDay", "toStartOfHour", "toStartOfMonth", "toString", "toInt64", "toFloat64", "uniq", "uniqExact", "countIf", "sumIf", "quantile", "groupArray", "arrayJoin", "argMax", "argMin", "if", "multiIf", "ifNull", "length", "substring", "position", "formatDateTime"],
        .partiql: ["begins_with", "contains", "attribute_type", "size"],
        .oracle: [
            "NVL", "NVL2", "DECODE", "TO_CHAR", "TO_DATE", "TO_NUMBER", "TO_TIMESTAMP", "TO_TIMESTAMP_TZ", "TRUNC", "ADD_MONTHS", "MONTHS_BETWEEN", "LAST_DAY", "EXTRACT",
            "LISTAGG", "REGEXP_LIKE", "REGEXP_SUBSTR", "REGEXP_REPLACE", "REGEXP_INSTR", "INSTR", "SUBSTR", "LENGTH", "INITCAP", "LPAD", "RPAD", "CONCAT", "GREATEST", "LEAST",
            "JSON_VALUE", "JSON_QUERY", "JSON_OBJECT", "JSON_ARRAYAGG", "JSON_SERIALIZE", "SYS_GUID", "TO_CLOB",
        ],
    ]

    // Oracle's date functions and pseudocolumns take no parentheses, so they complete as keywords.
    static let dialectKeywords: [Dialect: [String]] = [
        .oracle: [
            "FETCH FIRST", "ROWS ONLY", "CONNECT BY", "START WITH", "PRIOR", "MINUS", "MERGE INTO", "DUAL", "ROWNUM", "ROWID", "SYSDATE", "SYSTIMESTAMP", "CURRENT_DATE", "USER",
            "DECLARE", "EXCEPTION",
        ],
    ]

    static let consoleMethods = ["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"]
    static let consoleEndpoints = [
        "_search", "_count", "_doc", "_bulk", "_mapping", "_settings", "_mget", "_msearch", "_update", "_create", "_update_by_query", "_delete_by_query", "_reindex", "_refresh",
        "_stats", "_aliases", "_analyze", "_sql", "_cat/indices", "_cat/aliases", "_cat/health", "_cluster/health", "_nodes", "_tasks",
    ]
    static let queryKeys = [
        "query", "bool", "must", "filter", "should", "must_not", "match", "match_all", "match_phrase", "multi_match", "term", "terms", "range", "exists", "prefix", "wildcard",
        "query_string", "aggs", "size", "from", "sort", "_source", "track_total_hits",
    ]
    // Keys that take a field name as their own key, or a list of field names.
    static let fieldQueries: Set = ["match", "match_phrase", "match_phrase_prefix", "term", "terms", "range", "prefix", "wildcard", "regexp", "fuzzy"]
    static let fieldLists: Set = ["_source", "fields", "sort", "docvalue_fields", "stored_fields"]

    static let mongoDatabaseMethods = ["getCollection", "getCollectionNames", "runCommand"]
    static let mongoMethods = [
        "find", "findOne", "aggregate", "countDocuments", "distinct", "insertOne", "insertMany", "updateOne", "updateMany", "replaceOne", "deleteOne", "deleteMany", "createIndex", "dropIndex", "drop",
    ]
    static let mongoCursorMethods = ["sort", "limit", "skip"]
    static let mongoOperators = [
        "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$not", "$exists", "$regex", "$elemMatch", "$size", "$set", "$unset", "$inc", "$push", "$pull", "$addToSet",
        "$match", "$group", "$project", "$sort", "$limit", "$skip", "$lookup", "$unwind", "$count", "$sum", "$avg", "$min", "$max", "$first", "$last", "$addFields", "$facet",
    ]

    static let redisCommands = [
        "GET", "SET", "MGET", "MSET", "DEL", "EXISTS", "EXPIRE", "PEXPIRE", "PERSIST", "TTL", "PTTL", "TYPE", "RENAME", "KEYS", "SCAN", "INCR", "INCRBY", "DECR", "DECRBY", "APPEND", "STRLEN", "GETRANGE",
        "SETEX", "SETNX", "GETDEL", "GETEX", "HGET", "HSET", "HGETALL", "HMGET", "HDEL", "HEXISTS", "HINCRBY", "HKEYS", "HVALS", "HLEN", "HSCAN", "LPUSH", "RPUSH", "LPOP", "RPOP", "LRANGE", "LLEN", "LINDEX",
        "LSET", "LREM", "LTRIM", "SADD", "SREM", "SMEMBERS", "SISMEMBER", "SCARD", "SUNION", "SINTER", "SDIFF", "SSCAN", "ZADD", "ZREM", "ZRANGE", "ZRANGEBYSCORE", "ZREVRANGE", "ZSCORE", "ZRANK", "ZCARD",
        "ZINCRBY", "ZCOUNT", "ZSCAN", "XADD", "XRANGE", "XREVRANGE", "XLEN", "PFADD", "PFCOUNT", "SETBIT", "GETBIT", "BITCOUNT", "GEOADD", "GEOSEARCH", "PUBLISH", "INFO", "DBSIZE", "PING", "TIME", "MEMORY USAGE",
        "OBJECT ENCODING", "CONFIG GET", "CLIENT LIST", "FLUSHDB",
    ]
}
