import Foundation

public nonisolated enum Dialect: String, Codable, Sendable {
    case postgres, mysql, sqlite, tsql, clickhouse, redis, mongo, partiql, oracle, console

    public func quote(_ identifier: String) -> String {
        switch self {
        case .mysql, .clickhouse: "`" + identifier.replacingOccurrences(of: "`", with: "``") + "`"
        case .tsql: "[" + identifier.replacingOccurrences(of: "]", with: "]]") + "]"
        case .mongo where identifier.wholeMatch(of: /[A-Za-z_$][A-Za-z0-9_$]*/) != nil: identifier
        case .mongo, .console: string(identifier)
        default: "\"" + identifier.replacingOccurrences(of: "\"", with: "\"\"") + "\""
        }
    }

    public func string(_ value: String) -> String {
        if self == .mongo || self == .console {
            let encoder = JSONEncoder()
            encoder.outputFormatting = .withoutEscapingSlashes
            return String(decoding: (try? encoder.encode(value)) ?? Data(), as: UTF8.self)
        }
        let escaped = hasBackslashEscapes ? value.replacingOccurrences(of: "\\", with: "\\\\") : value
        let prefix = self == .tsql && !value.allSatisfy(\.isASCII) ? "N" : ""
        return prefix + "'" + escaped.replacingOccurrences(of: "'", with: "''") + "'"
    }

    var hasBackslashEscapes: Bool {
        [.mysql, .clickhouse, .mongo].contains(self)
    }
}

public nonisolated struct Token: Hashable, Sendable {
    public enum Kind: Sendable {
        case keyword, identifier, quotedIdentifier, string, number, comment, `operator`, punctuation, parameter
    }

    public let kind: Kind
    public let range: NSRange
}

public nonisolated struct SQLLexer: Sendable {
    public let dialect: Dialect

    public init(dialect: Dialect) {
        self.dialect = dialect
    }

    public func tokens(in text: String) -> [Token] {
        let units = Array(text.utf16)
        return switch dialect {
        case .redis: redisTokens(units)
        case .console: consoleTokens(units)
        default: sqlTokens(units)
        }
    }

    public func statements(in text: String) -> [NSRange] {
        segments(Array(text.utf16)).compactMap(\.statement)
    }

    public func statement(at location: Int, in text: String) -> NSRange? {
        let segments = segments(Array(text.utf16))
        guard let index = segments.firstIndex(where: { location <= $0.end }) else { return nil }
        return segments[index].statement ?? segments[..<index].last { $0.statement != nil }?.statement
    }

    public func isWrite(_ statement: String) -> Bool {
        let words = tokens(in: statement).filter { $0.kind != .comment }.map { (statement as NSString).substring(with: $0.range).uppercased() }
        guard let first = words.first else { return false }
        guard dialect != .redis else { return !Self.redisReads.contains(first) }
        guard dialect != .mongo else { return isMongoWrite(statement) }
        guard dialect != .console else {
            let path = words.dropFirst().first?.split(separator: "?", omittingEmptySubsequences: false).first?.split(separator: "/").last ?? ""
            return !["GET", "HEAD"].contains(first) && (first != "POST" || !Self.consoleReads.contains(String(path)))
        }
        guard Self.reads[dialect]?.contains(first) == true else { return true }

        switch first {
        case "EXPLAIN", "DESCRIBE", "DESC": return words.contains("ANALYZE")
        case "WITH": return words.contains { ["INSERT", "UPDATE", "DELETE", "MERGE"].contains($0) }
        case "SELECT": return dialect == .tsql && words.contains("INTO")
        default: return false
        }
    }

    // A T-SQL batch can hold a transaction anywhere in it, so there a COMMIT or ROLLBACK counts wherever it is.
    public func endsTransaction(_ statement: String) -> Bool {
        guard dialect != .console else { return false }
        let words = tokens(in: statement).filter { $0.kind != .comment }.map { $0.kind == .keyword || $0.kind == .identifier ? (statement as NSString).substring(with: $0.range).uppercased() : "" }
        guard let first = words.first else { return false }
        if dialect == .tsql { return !["CREATE", "ALTER"].contains(first) && !Set(words).isDisjoint(with: ["COMMIT", "ROLLBACK"]) || words.starts(with: ["BEGIN", "TRAN"]) || words.starts(with: ["BEGIN", "TRANSACTION"]) }
        if dialect == .oracle { return ["COMMIT", "ROLLBACK"].contains(first) || words.starts(with: ["SET", "TRANSACTION"]) }
        return ["BEGIN", "COMMIT", "ROLLBACK", "END", "ABORT"].contains(first) || words.starts(with: ["START", "TRANSACTION"])
    }

    private func isMongoWrite(_ statement: String) -> Bool {
        let tokens = tokens(in: statement).filter { $0.kind != .comment }
        let texts = tokens.map { (statement as NSString).substring(with: $0.range) }
        guard texts.first != "show" else { return false }
        let call = texts.indices.first { $0 + 1 < texts.count && texts[$0 + 1] == "(" && tokens[$0].kind == .identifier && texts[$0] != "getCollection" }
        guard let call else { return true }

        switch texts[call] {
        case "aggregate":
            return texts.contains("$out") || texts.contains("$merge")
        case "runCommand":
            let name = texts.dropFirst(call + 3).first?.trimmingCharacters(in: CharacterSet(charactersIn: "'\"")).lowercased()
            return !Self.mongoReadCommands.contains(name ?? "")
        default:
            return !Self.mongoReads.contains(texts[call])
        }
    }

    private struct Segment {
        let end: Int
        let statement: NSRange?
    }

    private func segments(_ s: [UInt16]) -> [Segment] {
        var segments: [Segment] = []

        if dialect == .mongo {
            return mongoSegments(s)
        }

        if dialect == .console {
            return consoleSegments(s)
        }

        if dialect == .redis {
            var start = 0
            while start <= s.count {
                let end = s[start...].firstIndex(of: .newline) ?? s.count
                segments.append(Segment(end: end, statement: trimmed(s, start, end)))
                start = end + 1
            }
            return segments
        }

        var first: Token?, last: Token?
        var isTrigger = false, isRoutine = false, depth = 0
        var lead: [String] = []
        for token in sqlTokens(s) {
            let isBatchEnd = dialect == .tsql && isBatchSeparator(s, token) || dialect == .oracle && isSlashLine(s, token)
            if isBatchEnd || (token.kind == .punctuation && s[token.range.location] == .semicolon && depth == 0 && !isRoutine) {
                segments.append(Segment(end: NSMaxRange(token.range), statement: span(first, last)))
                first = nil
                last = nil
                isTrigger = false
                isRoutine = false
                lead = []
            } else if token.kind != .comment {
                // A SQLite trigger body is BEGIN … END with semicolons inside, so it stays one statement.
                if dialect == .sqlite, token.kind == .keyword {
                    switch text(s, token).uppercased() {
                    case "TRIGGER": isTrigger = true
                    case "BEGIN" where isTrigger, "CASE" where isTrigger: depth += 1
                    case "END" where depth > 0: depth -= 1
                    default: break
                    }
                }
                // T-SQL makes a procedure, function or trigger the whole batch, so its body runs to the next GO.
                if dialect == .tsql, let first, ["CREATE", "ALTER"].contains(text(s, first).uppercased()), Self.routines.contains(text(s, token).uppercased()) {
                    isRoutine = true
                }
                // A PL/SQL unit has semicolons inside, so like SQL*Plus it runs to a line holding only a slash.
                if dialect == .oracle, lead.count < 8 {
                    lead.append(text(s, token).uppercased())
                    isRoutine = isRoutine || Self.isUnit(lead)
                }
                first = first ?? token
                last = token
            }
        }
        segments.append(Segment(end: s.count, statement: span(first, last)))
        return segments
    }

    // A statement ends at a semicolon, or at a line break outside brackets unless the next line continues a chain with a dot.
    private func mongoSegments(_ s: [UInt16]) -> [Segment] {
        var segments: [Segment] = []
        var first: Token?, last: Token?, depth = 0
        for token in sqlTokens(s) where token.kind != .comment {
            let c = s[token.range.location]
            if let previous = last, depth == 0, c != .dot, s[previous.range.location] != .dot,
               let newline = s[NSMaxRange(previous.range)..<token.range.location].firstIndex(of: .newline) {
                segments.append(Segment(end: newline, statement: span(first, previous)))
                first = nil
            }
            if token.kind == .punctuation, c == .semicolon, depth == 0 {
                segments.append(Segment(end: NSMaxRange(token.range), statement: span(first, last)))
                first = nil
                last = nil
                continue
            }
            if token.kind == .punctuation {
                if Self.openers.contains(c) { depth += 1 } else if Self.closers.contains(c) { depth = max(depth - 1, 0) }
            }
            first = first ?? token
            last = token
        }
        segments.append(Segment(end: s.count, statement: span(first, last)))
        return segments
    }

    // A request runs from its method line to the next one, less the blank and comment lines that follow it.
    private func consoleSegments(_ s: [UInt16]) -> [Segment] {
        var segments: [Segment] = []
        var first: Token?, last: Token?
        for token in consoleTokens(s) where token.kind != .comment {
            if first != nil, token.kind == .keyword, Self.httpMethods.contains(text(s, token).uppercased()) {
                segments.append(Segment(end: s[..<token.range.location].lastIndex(of: .newline) ?? 0, statement: span(first, last)))
                first = nil
            }
            first = first ?? token
            last = token
        }
        segments.append(Segment(end: s.count, statement: span(first, last)))
        return segments
    }

    private func trimmed(_ s: [UInt16], _ start: Int, _ end: Int) -> NSRange? {
        var first = start, last = end
        while first < last, isSpace(s[first]) { first += 1 }
        while last > first, isSpace(s[last - 1]) { last -= 1 }
        return first < last ? NSRange(location: first, length: last - first) : nil
    }

    private func text(_ s: [UInt16], _ token: Token) -> String {
        String(decoding: s[token.range.location..<NSMaxRange(token.range)], as: UTF16.self)
    }

    private func isBatchSeparator(_ s: [UInt16], _ token: Token) -> Bool {
        isGo(s[token.range.location..<NSMaxRange(token.range)]) && isAlone(s, token)
    }

    private func isSlashLine(_ s: [UInt16], _ token: Token) -> Bool {
        token.range.length == 1 && s[token.range.location] == .slash && isAlone(s, token)
    }

    private func isAlone(_ s: [UInt16], _ token: Token) -> Bool {
        let before = s[..<token.range.location].lastIndex { !isSpace($0) || $0 == .newline }
        let after = s[NSMaxRange(token.range)...].firstIndex { !isSpace($0) || $0 == .newline }
        return before.map { s[$0] == .newline } != false && after.map { s[$0] == .newline } != false
    }

    private static func isUnit(_ words: [String]) -> Bool {
        guard let first = words.first else { return false }
        guard first == "CREATE" else { return ["DECLARE", "BEGIN"].contains(first) }
        return words.dropFirst().first { !unitModifiers.contains($0) }.map(units.contains) == true
    }

    private func isGo(_ word: ArraySlice<UInt16>) -> Bool {
        word.count == 2 && word.first! | 0x20 == 0x67 && word.last! | 0x20 == 0x6F
    }

    private func span(_ first: Token?, _ last: Token?) -> NSRange? {
        guard let first, let last else { return nil }
        return NSRange(location: first.range.location, length: NSMaxRange(last.range) - first.range.location)
    }

    private func sqlTokens(_ s: [UInt16]) -> [Token] {
        let n = s.count
        var tokens: [Token] = []
        tokens.reserveCapacity(n / 4)
        var i = 0

        func at(_ j: Int) -> UInt16 {
            j < n ? s[j] : 0
        }

        func skip(_ predicate: (UInt16) -> Bool) {
            while i < n, predicate(s[i]) { i += 1 }
        }

        func isLineComment(_ j: Int) -> Bool {
            switch (s[j], at(j + 1)) {
            case (.minus, .minus): dialect != .mongo && (dialect != .mysql || at(j + 2) <= .space)
            case (.slash, .slash): dialect == .mongo
            case (.hash, _): dialect == .mysql
            default: false
            }
        }

        func quoted(close: UInt16, backslashes: Bool = false) {
            while i < n {
                if backslashes, s[i] == .backslash {
                    i += 2
                } else if s[i] == close {
                    i += 1
                    guard at(i) == close else { return }
                    i += 1
                } else {
                    i += 1
                }
            }
            i = n
        }

        while i < n {
            let c = s[i]
            let start = i
            let kind: Token.Kind

            if isSpace(c) {
                i += 1
                continue
            } else if isLineComment(i) {
                skip { $0 != .newline && $0 != .carriageReturn }
                kind = .comment
            } else if c == .slash, at(i + 1) == .star {
                i += 2
                var depth = 1
                while i < n, depth > 0 {
                    if s[i] == .star, at(i + 1) == .slash {
                        depth -= 1
                        i += 2
                    } else if dialect == .postgres, s[i] == .slash, at(i + 1) == .star {
                        depth += 1
                        i += 2
                    } else {
                        i += 1
                    }
                }
                i = min(i, n)
                kind = .comment
            } else if c == .apostrophe || (c == .doubleQuote && [.mysql, .mongo].contains(dialect)) {
                i += 1
                quoted(close: c, backslashes: dialect.hasBackslashEscapes)
                kind = .string
            } else if c == .doubleQuote || (c == .backtick && [.sqlite, .mysql, .clickhouse].contains(dialect)) {
                i += 1
                quoted(close: c)
                kind = .quotedIdentifier
            } else if c == .openBracket, dialect == .sqlite {
                i = s[i...].firstIndex(of: .closeBracket).map { $0 + 1 } ?? n
                kind = .quotedIdentifier
            } else if c == .openBracket, dialect == .tsql {
                i += 1
                quoted(close: .closeBracket)
                kind = .quotedIdentifier
            } else if c == .dollar, dialect == .postgres, isDigit(at(i + 1)) {
                i += 1
                skip(isDigit)
                kind = .parameter
            } else if c == .dollar, dialect == .postgres, let tag = dollarTag(s, at: i) {
                i = closingTag(s, tag, from: i + tag.count)
                kind = .string
            } else if c == .colon, at(i + 1) == .colon {
                i += 2
                kind = .operator
            } else if ((c == .colon && dialect != .mongo) || (c == .at && [.sqlite, .mysql, .tsql].contains(dialect)) || (c == .dollar && dialect == .sqlite)) && isIdentifierStart(at(i + 1)) {
                i += 1
                skip(isIdentifier)
                kind = .parameter
            } else if c == .dollar, dialect == .mongo, isIdentifierStart(at(i + 1)) {
                i += 1
                skip(isIdentifier)
                kind = .keyword
            } else if c == .slash, dialect == .mongo, isRegexStart(tokens.last, s) {
                i += 1
                var isInClass = false
                while i < n, s[i] != .newline, isInClass || s[i] != .slash {
                    if s[i] == .openBracket { isInClass = true } else if s[i] == .closeBracket { isInClass = false }
                    i += s[i] == .backslash ? 2 : 1
                }
                i = min(i + 1, n)
                skip(isIdentifierStart)
                kind = .string
            } else if c == .question, dialect == .sqlite {
                i += 1
                skip(isDigit)
                kind = .parameter
            } else if isDigit(c) || (c == .dot && isDigit(at(i + 1))) {
                number(s, &i)
                kind = .number
            } else if isIdentifierStart(c) {
                skip(isIdentifier)
                if dialect == .oracle, at(i) == .apostrophe, isQuotePrefix(s[start..<i]) {
                    let close = Self.closingDelimiters[at(i + 1)] ?? at(i + 1)
                    i += 2
                    while i < n, !(s[i] == close && at(i + 1) == .apostrophe) { i += 1 }
                    i = min(i + 2, n)
                    kind = .string
                } else if i - start == 1, at(i) == .apostrophe, Self.stringPrefixes.contains(c) {
                    i += 1
                    quoted(close: .apostrophe, backslashes: dialect.hasBackslashEscapes || (dialect == .postgres && c | 0x20 == 0x65))
                    kind = .string
                } else if dialect == .mongo {
                    kind = s[i...].first { !isSpace($0) } == .colon ? .quotedIdentifier : .identifier
                } else {
                    kind = isKeyword(s[start..<i]) || (dialect == .tsql && isGo(s[start..<i])) ? .keyword : .identifier
                }
            } else if isOperator(c) {
                i += 1
                while i < n, isOperator(s[i]), !isLineComment(i), !(s[i] == .slash && at(i + 1) == .star) { i += 1 }
                kind = .operator
            } else {
                i += 1
                kind = .punctuation
            }

            tokens.append(Token(kind: kind, range: NSRange(location: start, length: i - start)))
        }
        return tokens
    }

    private func redisTokens(_ s: [UInt16]) -> [Token] {
        let n = s.count
        var tokens: [Token] = []
        var i = 0
        var isFirst = true

        while i < n {
            let c = s[i]
            let start = i
            if c == .newline {
                isFirst = true
                i += 1
                continue
            } else if isSpace(c) {
                i += 1
                continue
            }

            let kind: Token.Kind
            if c == .apostrophe || c == .doubleQuote {
                i += 1
                while i < n, s[i] != c, s[i] != .newline { i += s[i] == .backslash && c == .doubleQuote && i + 1 < n && s[i + 1] != .newline ? 2 : 1 }
                if i < n, s[i] == c { i += 1 }
                kind = isFirst ? .keyword : .string
            } else {
                while i < n, !isSpace(s[i]) { i += 1 }
                kind = isFirst ? .keyword : s[start..<i].allSatisfy { isDigit($0) || $0 == .minus || $0 == .dot } && s[start..<i].contains(where: isDigit) ? .number : .identifier
            }
            isFirst = false
            tokens.append(Token(kind: kind, range: NSRange(location: start, length: i - start)))
        }
        return tokens
    }

    private func consoleTokens(_ s: [UInt16]) -> [Token] {
        let n = s.count
        var tokens: [Token] = []
        var i = 0
        var isLineStart = true

        func at(_ j: Int) -> UInt16 {
            j < n ? s[j] : 0
        }

        func isTriple(_ j: Int) -> Bool {
            at(j) == .doubleQuote && at(j + 1) == .doubleQuote && at(j + 2) == .doubleQuote
        }

        func add(_ kind: Token.Kind, from start: Int) {
            tokens.append(Token(kind: kind, range: NSRange(location: start, length: i - start)))
        }

        while i < n {
            let c = s[i]
            let start = i
            if isSpace(c) {
                isLineStart = isLineStart || c == .newline
                i += 1
                continue
            }

            let isFirst = isLineStart
            isLineStart = false
            if isFirst, c == .hash || (c == .slash && at(i + 1) == .slash) {
                while i < n, s[i] != .newline, s[i] != .carriageReturn { i += 1 }
                add(.comment, from: start)
            } else if isFirst, let end = methodEnd(s, from: i) {
                i = end
                add(.keyword, from: start)
                while i < n, s[i] == .space || s[i] == .tab { i += 1 }
                let path = i
                while i < n, !isSpace(s[i]) { i += 1 }
                add(.identifier, from: path)
            } else if isTriple(i) {
                i += 3
                while i < n, !isTriple(i) { i += 1 }
                i = min(i + 3, n)
                add(.string, from: start)
            } else if c == .doubleQuote {
                i += 1
                while i < n, s[i] != .doubleQuote, s[i] != .newline { i += s[i] == .backslash && i + 1 < n && s[i + 1] != .newline ? 2 : 1 }
                if i < n, s[i] == .doubleQuote { i += 1 }
                add(s[i...].first { !isSpace($0) } == .colon ? .quotedIdentifier : .string, from: start)
            } else if isDigit(c) || (c == .minus && isDigit(at(i + 1))) {
                if c == .minus { i += 1 }
                number(s, &i)
                add(.number, from: start)
            } else if isIdentifierStart(c) {
                while i < n, isIdentifier(s[i]) { i += 1 }
                add(Self.jsonLiterals.contains(String(decoding: s[start..<i], as: UTF16.self)) ? .keyword : .identifier, from: start)
            } else {
                i += 1
                add(.punctuation, from: start)
            }
        }
        return tokens
    }

    // A request line is a method, then a path on the same line.
    private func methodEnd(_ s: [UInt16], from start: Int) -> Int? {
        let end = s[start...].firstIndex { !isIdentifierStart($0) } ?? s.count
        guard end - start <= 6, Self.httpMethods.contains(String(decoding: s[start..<end], as: UTF16.self).uppercased()) else { return nil }
        guard end < s.count, s[end] == .space || s[end] == .tab, let path = s[end...].firstIndex(where: { $0 != .space && $0 != .tab }) else { return nil }
        return isSpace(s[path]) ? nil : end
    }

    private func isRegexStart(_ previous: Token?, _ s: [UInt16]) -> Bool {
        guard let previous else { return true }
        return previous.kind == .operator || (previous.kind == .punctuation && Self.regexPrefixes.contains(s[previous.range.location]))
    }

    private func number(_ s: [UInt16], _ i: inout Int) {
        let n = s.count
        func at(_ j: Int) -> UInt16 { j < n ? s[j] : 0 }

        if s[i] == .zero, at(i + 1) | 0x20 == 0x78, isHex(at(i + 2)) {
            i += 2
            while i < n, isHex(s[i]) { i += 1 }
            return
        }

        while i < n, isDigit(s[i]) { i += 1 }
        if at(i) == .dot {
            i += 1
            while i < n, isDigit(s[i]) { i += 1 }
        }
        if at(i) | 0x20 == 0x65, isDigit(at(i + 1)) || ((at(i + 1) == .plus || at(i + 1) == .minus) && isDigit(at(i + 2))) {
            i += 2
            while i < n, isDigit(s[i]) { i += 1 }
        }
    }

    private func dollarTag(_ s: [UInt16], at start: Int) -> ArraySlice<UInt16>? {
        var j = start + 1
        while j < s.count, isIdentifierStart(s[j]) || (j > start + 1 && isDigit(s[j])) { j += 1 }
        return j < s.count && s[j] == .dollar ? s[start...j] : nil
    }

    private func closingTag(_ s: [UInt16], _ tag: ArraySlice<UInt16>, from start: Int) -> Int {
        var j = start
        while let dollar = s[j...].firstIndex(of: .dollar) {
            if s[dollar...].starts(with: tag) { return dollar + tag.count }
            j = dollar + 1
        }
        return s.count
    }

    func isKeyword(_ word: String) -> Bool {
        isKeyword(ArraySlice(word.utf16))
    }

    private func isKeyword(_ word: ArraySlice<UInt16>) -> Bool {
        word.count <= Self.longestKeyword && Self.key(word).map(Self.keywordKeys.contains) == true
    }

    // Packs a word of letters and underscores into five bits per character, so lookups don't build strings.
    private static func key(_ word: some Sequence<UInt16>) -> UInt128? {
        var key: UInt128 = 0
        for c in word {
            guard c == .underscore || (c | 0x20 >= 0x61 && c | 0x20 <= 0x7A) else { return nil }
            key = key << 5 | UInt128(c & 0x1F)
        }
        return key
    }

    private func isSpace(_ c: UInt16) -> Bool {
        c == .space || c == .tab || c == .newline || c == .carriageReturn || c == 0x0C
    }

    private func isDigit(_ c: UInt16) -> Bool {
        c >= .zero && c <= .zero + 9
    }

    private func isHex(_ c: UInt16) -> Bool {
        isDigit(c) || (c | 0x20 >= 0x61 && c | 0x20 <= 0x66)
    }

    private func isIdentifierStart(_ c: UInt16) -> Bool {
        (c | 0x20 >= 0x61 && c | 0x20 <= 0x7A) || c == .underscore || c >= 0x80
    }

    private func isIdentifier(_ c: UInt16) -> Bool {
        isIdentifierStart(c) || isDigit(c) || c == .dollar || (c == .hash && dialect == .oracle)
    }

    private func isQuotePrefix(_ word: ArraySlice<UInt16>) -> Bool {
        let lower = word.map { $0 | 0x20 }
        return lower == [0x71] || lower == [0x6E, 0x71]
    }

    private func isOperator(_ c: UInt16) -> Bool {
        Self.operators.contains(c) || (dialect == .postgres && c == .question)
    }

    private static let operators = Set("+-*/<>=~!@#%^&|".utf16)
    private static let openers = Set("([{".utf16)
    private static let closers = Set(")]}".utf16)
    private static let regexPrefixes = Set("([{,:".utf16)
    private static let stringPrefixes = Set("eEbBxXnN".utf16)
    private static let closingDelimiters: [UInt16: UInt16] = [0x5B: 0x5D, 0x7B: 0x7D, 0x28: 0x29, 0x3C: 0x3E]

    private static let keywords = """
        ABORT ACTION ADD AFTER ALL ALTER ALWAYS ANALYZE AND ANY ARRAY AS ASC ATTACH AUTOINCREMENT BEFORE BEGIN BETWEEN BIGINT BIGSERIAL \
        BLOB BOOL BOOLEAN BOTH BY BYTEA CALL CASCADE CASE CAST CHAR CHARACTER CHECK COLLATE COLUMN COMMENT COMMIT CONCURRENTLY CONFLICT \
        CONSTRAINT COPY CREATE CROSS CURRENT_DATE CURRENT_TIME CURRENT_TIMESTAMP CURRENT_USER DATABASE DATE DEALLOCATE DECIMAL DECLARE \
        DEFAULT DEFERRABLE DEFERRED DELETE DESC DETACH DISTINCT DO DOUBLE DROP EACH ELSE END ENUM ESCAPE EXCEPT EXCLUSIVE EXECUTE EXISTS \
        EXPLAIN EXTENSION FALSE FETCH FILTER FIRST FLOAT FOLLOWING FOR FOREIGN FROM FULL FUNCTION GENERATED GLOB GRANT GROUP GROUPS \
        HAVING IDENTITY IF ILIKE IMMEDIATE IN INDEX INHERITS INITIALLY INNER INSERT INSTEAD INT INTEGER INTERSECT INTERVAL INTO IS ISNULL \
        JOIN JSON JSONB KEY LANGUAGE LAST LATERAL LEFT LIKE LIMIT LISTEN LOCAL LOCK MATCH MATERIALIZED NATURAL NEXT NO NOT NOTHING NOTIFY \
        NOTNULL NULL NULLS NUMERIC OF OFFSET ON ONLY OR ORDER OTHERS OUTER OVER OWNER PARTITION PLAN PRAGMA PRECEDING PRECISION PREPARE \
        PRIMARY PROCEDURE RAISE RANGE REAL RECURSIVE REFERENCES REFRESH REGEXP REINDEX RELEASE RENAME REPLACE RESTRICT RETURN RETURNING \
        RETURNS REVOKE RIGHT ROLE ROLLBACK ROW ROWID ROWS SAVEPOINT SCHEMA SELECT SEQUENCE SERIAL SESSION SET SHOW SIMILAR SMALLINT \
        STRICT TABLE TEMP TEMPORARY TEXT THEN TIES TIME TIMESTAMP TIMESTAMPTZ TO TRANSACTION TRIGGER TRUE TRUNCATE TYPE UNBOUNDED UNION \
        UNIQUE UNLOGGED UPDATE USER USING UUID VACUUM VALUES VARCHAR VARYING VIEW VIRTUAL WHEN WHERE WINDOW WITH WITHOUT ZONE
        """.split(separator: " ")

    private static let reads: [Dialect: Set<String>] = [
        .postgres: ["SELECT", "SHOW", "VALUES", "TABLE", "EXPLAIN", "WITH"],
        .sqlite: ["SELECT", "SHOW", "VALUES", "TABLE", "EXPLAIN", "WITH"],
        .mysql: ["SELECT", "SHOW", "VALUES", "TABLE", "EXPLAIN", "DESCRIBE", "DESC", "WITH"],
        .tsql: ["SELECT", "WITH"],
        .clickhouse: ["SELECT", "SHOW", "EXPLAIN", "DESCRIBE", "DESC", "EXISTS", "WITH"],
        .partiql: ["SELECT"],
        .oracle: ["SELECT", "EXPLAIN", "WITH"],
    ]

    private static let routines: Set = ["PROCEDURE", "PROC", "FUNCTION", "TRIGGER"]

    private static let units: Set = ["FUNCTION", "PROCEDURE", "PACKAGE", "TRIGGER", "TYPE", "LIBRARY", "JAVA"]

    private static let unitModifiers: Set = ["OR", "REPLACE", "EDITIONABLE", "NONEDITIONABLE", "EDITIONING", "AND", "RESOLVE", "COMPILE", "NOFORCE"]

    private static let httpMethods: Set = ["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"]

    private static let consoleReads: Set = ["_SEARCH", "_COUNT", "_MSEARCH", "_MGET", "_SQL"]

    private static let jsonLiterals: Set = ["true", "false", "null"]

    private static let mongoReads: Set = ["find", "findOne", "countDocuments", "distinct", "getCollectionNames"]

    private static let mongoReadCommands: Set = [
        "buildinfo", "collstats", "connectionstatus", "count", "currentop", "datasize", "dbstats", "distinct", "explain", "find", "getparameter",
        "hello", "hostinfo", "ismaster", "listcollections", "listdatabases", "listindexes", "ping",
    ]

    private static let redisReads: Set = [
        "GET", "MGET", "HGET", "HGETALL", "HMGET", "HKEYS", "HVALS", "HLEN", "LRANGE", "LLEN", "LINDEX", "SMEMBERS", "SISMEMBER", "SCARD",
        "ZRANGE", "ZRANGEBYSCORE", "ZSCORE", "ZCARD", "SCAN", "HSCAN", "SSCAN", "ZSCAN", "KEYS", "EXISTS", "TYPE", "TTL", "PTTL", "STRLEN",
        "DBSIZE", "INFO", "PING", "TIME",
    ]

    private static let longestKeyword = keywords.map(\.count).max() ?? 0

    private static let keywordKeys = Set(keywords.compactMap { key($0.utf16) })
}

private nonisolated extension UInt16 {
    static let tab: UInt16 = 0x09
    static let newline: UInt16 = 0x0A
    static let carriageReturn: UInt16 = 0x0D
    static let space: UInt16 = 0x20
    static let doubleQuote: UInt16 = 0x22
    static let hash: UInt16 = 0x23
    static let dollar: UInt16 = 0x24
    static let apostrophe: UInt16 = 0x27
    static let star: UInt16 = 0x2A
    static let plus: UInt16 = 0x2B
    static let minus: UInt16 = 0x2D
    static let dot: UInt16 = 0x2E
    static let slash: UInt16 = 0x2F
    static let zero: UInt16 = 0x30
    static let colon: UInt16 = 0x3A
    static let semicolon: UInt16 = 0x3B
    static let question: UInt16 = 0x3F
    static let at: UInt16 = 0x40
    static let openBracket: UInt16 = 0x5B
    static let backslash: UInt16 = 0x5C
    static let closeBracket: UInt16 = 0x5D
    static let underscore: UInt16 = 0x5F
    static let backtick: UInt16 = 0x60
}
