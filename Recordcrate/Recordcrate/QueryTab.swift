import AppKit
import Observation
import RecordcrateKit

@Observable final class QueryTab: Identifiable {
    enum Popover {
        case favorites, history
    }

    enum Pane: Hashable {
        case result(Int), plan, messages
    }

    let id: Node
    let number: Int
    let session: String
    let connectionName: String
    let safeMode: SavedConnection.SafeMode
    let engine: Engine
    var database: String
    var results: [ResultSet] = []
    var messages: [Message] = []
    var plan: Plan?
    var pane = Pane.messages
    var mode = BrowseTab.Mode.data
    var popover: Popover?
    var started: Date?
    var status = ""

    @ObservationIgnored let editor: Editor
    @ObservationIgnored var catalog: (Completer, Completer.Context) -> Catalog = { _, _ in Catalog() }
    @ObservationIgnored private let process: DriverProcess
    @ObservationIgnored private let history: QueryHistory
    @ObservationIgnored private var running: String?
    @ObservationIgnored private var stopped = false

    init(id session: UUID, connection: SavedConnection, engine: Engine, database: String, number: Int, text: String, process: DriverProcess, history: QueryHistory) {
        id = .query(connection.id, session)
        self.session = session.uuidString
        connectionName = connection.name
        safeMode = connection.safeMode
        self.engine = engine
        self.number = number
        self.database = database
        self.process = process
        self.history = history
        editor = Editor(dialect: engine.dialect, string: text)
        editor.catalog = { [weak self] completer, context in self?.catalog(completer, context) ?? Catalog() }
        editor.run = { [weak self] range in self?.run([range]) }
    }

    var name: String {
        "Query \(number)"
    }

    var ref: DatabaseRef {
        DatabaseRef(connection: id.connection, database: database)
    }

    var isRunning: Bool {
        started != nil
    }

    func runCurrent() {
        run(current)
    }

    func runAll() {
        run(editor.lexer.statements(in: editor.text.string))
    }

    func explain(analyze: Bool = false) {
        guard !isRunning, let range = current.first else { return }
        let statement = (editor.text.string as NSString).substring(with: range)
        if analyze, editor.lexer.isWrite(statement) {
            let message = "Explain Analyze runs this statement on \(connectionName) for real."
            guard safeMode == .readOnly || confirmWrites(message, sql: statement, dialect: engine.dialect, action: "Run") else { return }
        }
        begin()

        Task {
            let start = ContinuousClock.now
            let queryId = UUID().uuidString
            running = queryId
            do {
                plan = try await process.explain(ExplainRequest(database: database, session: session, queryId: queryId, statement: statement, analyze: analyze))
                pane = .plan
            } catch {
                messages.append(Message(text: error.localizedDescription, statement: snippet(statement), isError: true))
                editor.select(range)
                pane = .messages
            }
            status = "\(analyze ? "Explain Analyze" : "Explain") · \(milliseconds(.now - start))"
            running = nil
            started = nil
        }
    }

    func stop() {
        stopped = true
        guard let running, engine.has(.cancel) else { return }
        Task {
            do {
                try await process.cancel(queryId: running)
            } catch {
                messages.append(Message(text: error.localizedDescription, isError: true))
            }
        }
    }

    func endSession() {
        guard engine.has(.sessions) else { return }
        Task { [process, session] in try? await process.endSession(session) }
    }

    private var current: [NSRange] {
        let text = editor.text.string
        let selection = editor.text.selectedRange()
        guard selection.length > 0 else { return editor.lexer.statement(at: selection.location, in: text).map { [$0] } ?? [] }

        let selected = (text as NSString).substring(with: selection)
        return editor.lexer.statements(in: selected).map { NSRange(location: $0.location + selection.location, length: $0.length) }
    }

    private func begin() {
        editor.hideCompletions()
        for result in results { result.close() }
        results = []
        messages = []
        plan = nil
        stopped = false
        started = .now
    }

    private func run(_ ranges: [NSRange]) {
        guard !isRunning, !ranges.isEmpty else { return }
        let text = editor.text.string as NSString
        if safeMode == .confirmWrites {
            let writes = ranges.map { text.substring(with: $0) }.filter { editor.lexer.isWrite($0) }
            let sql = switch engine.dialect {
            case .redis, .mongo: writes.joined(separator: "\n")
            case .console: writes.joined(separator: "\n\n")
            default: writes.map { $0 + ";" }.joined(separator: "\n\n")
            }
            let message = "Run \(plural(writes.count, "statement")) that \(writes.count == 1 ? "changes" : "change") data on \(connectionName)?"
            guard writes.isEmpty || confirmWrites(message, sql: sql, dialect: engine.dialect, action: "Run") else { return }
        }
        begin()
        pane = .result(0)

        Task {
            let start = ContinuousClock.now
            var count = 0
            for range in ranges where !stopped {
                guard await execute(text.substring(with: range)) else {
                    editor.select(range)
                    pane = .messages
                    break
                }
                count += 1
            }

            let time = milliseconds(.now - start)
            status = count == ranges.count ? "\(plural(count, "statement")) · \(time)" : "Stopped after \(count) of \(ranges.count) · \(time)"
            running = nil
            started = nil
        }
    }

    private func execute(_ statement: String) async -> Bool {
        let queryId = UUID().uuidString
        running = queryId
        let database = database
        let start = ContinuousClock.now
        func record(_ outcome: HistoryEntry.Outcome) {
            history.record(HistoryEntry(connection: id.connection, database: database, statement: statement, duration: .now - start, outcome: outcome))
        }

        do {
            let request = ExecuteRequest(database: database, session: session, queryId: queryId, statement: statement, limit: ResultSet.page, keep: engine.has(.fetch))
            let result = try await process.execute(request)
            let duration = ContinuousClock.now - start
            if !result.columns.isEmpty {
                let source = ResultSet.Source(process: process, request: request, canRerun: !editor.lexer.isWrite(statement))
                results.append(ResultSet(result, number: results.count + 1, duration: duration, dialect: engine.dialect, source: source))
                record(.rows(count: result.rows.count, truncated: result.truncated))
            } else if let affected = result.affected {
                messages.append(Message(text: "\(plural(affected, "row")) affected · \(milliseconds(duration))"))
                record(.affected(affected))
            } else {
                messages.append(Message(text: "\(summary(statement)) · \(milliseconds(duration))"))
                record(.done)
            }
            return true
        } catch {
            messages.append(Message(text: error.localizedDescription, statement: snippet(statement), isError: true))
            record(.error(error.localizedDescription))
            return false
        }
    }

    private func summary(_ statement: String) -> String {
        let words = editor.lexer.tokens(in: statement).prefix { $0.kind == .keyword }.map { (statement as NSString).substring(with: $0.range).uppercased() }
        guard let first = words.first else { return "Done" }
        guard ["CREATE", "DROP", "ALTER"].contains(first) else { return first }

        let modifiers: Set = ["OR", "REPLACE", "TEMP", "TEMPORARY", "UNIQUE", "UNLOGGED", "MATERIALIZED", "IF", "NOT", "EXISTS"]
        return ([first] + words.dropFirst().filter { !modifiers.contains($0) }.prefix(1)).joined(separator: " ")
    }

    private func snippet(_ statement: String) -> String {
        let line = statement.split(whereSeparator: \.isNewline).first.map(String.init) ?? statement
        return line.count > 80 || line.count < statement.count ? line.prefix(80) + "…" : line
    }
}

@Observable final class ResultSet: GridSource, Identifiable {
    // Where more rows come from: the driver's open result, or running a read again with a higher limit.
    struct Source {
        let process: DriverProcess
        let request: ExecuteRequest
        let canRerun: Bool
    }

    static let page = 1_000
    static let gridLimit = 100_000
    private static let batch = 5_000

    let number: Int
    let columns: [Page.Column]
    private(set) var rows: [[String?]]
    private(set) var truncated: Bool
    private(set) var isLoading = false
    var error: String?
    let duration: Duration
    let offset = 0
    let sorts: [Sort] = []
    let dialect: Dialect
    @ObservationIgnored var scroll: CGPoint?
    var selection = IndexSet()

    @ObservationIgnored private var isOpen: Bool
    @ObservationIgnored private let source: Source

    init(_ result: QueryResult, number: Int, duration: Duration, dialect: Dialect, source: Source) {
        self.number = number
        self.dialect = dialect
        self.source = source
        columns = result.columns
        rows = result.rows
        truncated = result.truncated
        isOpen = result.more
        self.duration = duration
    }

    var title: String {
        let rows = truncated ? "\(rows.count.formatted())+ rows" : plural(rows.count, "row")
        return "Result \(number) · \(rows) · \(milliseconds(duration))"
    }

    var canLoadMore: Bool {
        truncated && (isOpen || source.canRerun) && rows.count < Self.gridLimit
    }

    func toggleSort(_ column: String) {}

    func loadMore() {
        load { [self] in try await more(Self.page) }
    }

    func loadAll() {
        load { [self] in
            while truncated, rows.count < Self.gridLimit {
                try await more(Self.batch)
            }
        }
    }

    // Every row reaches the file; the grid keeps only what it can hold.
    func export(_ write: ([[String?]]) throws -> Void, progress: Export) async throws {
        try write(rows)
        progress.rows = rows.count
        if !isOpen, truncated, source.canRerun {
            var request = source.request
            request.limit = Self.gridLimit
            let result = try await source.process.execute(request)
            try write(Array(result.rows.dropFirst(rows.count)))
            progress.rows = result.rows.count
            return
        }
        while isOpen {
            try Task.checkCancellation()
            let fetched = try await fetch(Self.batch)
            try write(fetched)
            progress.rows += fetched.count
        }
    }

    func close() {
        guard isOpen else { return }
        isOpen = false
        Task { [source] in try? await source.process.closeResult(source.request.queryId) }
    }

    private func load(_ work: @escaping () async throws -> Void) {
        guard !isLoading else { return }
        isLoading = true
        error = nil
        Task {
            do {
                try await work()
            } catch {
                self.error = error.localizedDescription
            }
            isLoading = false
        }
    }

    private func more(_ count: Int) async throws {
        if isOpen {
            _ = try await fetch(count)
            return
        }
        var request = source.request
        request.limit = min(rows.count + count, Self.gridLimit)
        request.keep = false
        let result = try await source.process.execute(request)
        rows = result.rows
        truncated = result.truncated
    }

    private func fetch(_ count: Int) async throws -> [[String?]] {
        let fetched = try await source.process.fetch(queryId: source.request.queryId, limit: count)
        isOpen = fetched.more
        truncated = fetched.more
        if rows.count < Self.gridLimit { rows += fetched.rows.prefix(Self.gridLimit - rows.count) }
        return fetched.rows
    }
}

struct Message: Identifiable {
    let id = UUID()
    let text: String
    var statement: String?
    var isError = false
}

func confirmWrites(_ message: String, sql: String, dialect: Dialect, action: String) -> Bool {
    let editor = Editor(dialect: dialect, string: sql, isEditable: false)
    editor.scroll.frame = NSRect(x: 0, y: 0, width: 520, height: 180)
    editor.scroll.borderType = .bezelBorder

    let alert = NSAlert()
    alert.messageText = message
    alert.accessoryView = editor.scroll
    alert.addButton(withTitle: action)
    alert.addButton(withTitle: "Cancel")
    return alert.runModal() == .alertFirstButtonReturn
}

func plural(_ count: Int, _ word: String) -> String {
    "\(count.formatted()) \(word)\(count == 1 ? "" : "s")"
}

func milliseconds(_ duration: Duration) -> String {
    duration.formatted(.units(allowed: [.milliseconds], width: .abbreviated))
}
