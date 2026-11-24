import AppKit
import Observation
import RecordcrateKit
import UniformTypeIdentifiers

@Observable final class Import: Identifiable {
    enum Kind {
        case csv, json, sql
    }

    enum Phase: Equatable {
        case ready, running
        case finished(String)
        case failed(String)
    }

    static let batch = 5_000
    static let types = ["csv", "tsv", "txt", "json", "jsonl", "ndjson", "sql"].compactMap { UTType(filenameExtension: $0) }

    let url: URL
    let kind: Kind
    let ref: DatabaseRef
    let engine: Engine
    let connectionName: String
    let tables: [Node]
    var table: Node? { didSet { if table != oldValue { loadColumns() } } }
    var hasHeader = true { didSet { parse() } }
    var delimiter: Character { didSet { parse() } }
    var emptyIsNull = true
    var isAtomic: Bool
    var source: ImportedTable?
    var problem: String?
    var columns: [Structure.Column] = []
    var mapping: [String?] = []
    var statements: [String] = []
    var completed = 0
    var phase = Phase.ready

    @ObservationIgnored private let text: String
    @ObservationIgnored private let process: DriverProcess
    @ObservationIgnored private let finished: (Node?) -> Void
    @ObservationIgnored private var task: Task<Void, Never>?

    init(url: URL, ref: DatabaseRef, table: Node?, tables: [Node], engine: Engine, connectionName: String, process: DriverProcess, finished: @escaping (Node?) -> Void) throws {
        self.url = url
        self.ref = ref
        self.engine = engine
        self.connectionName = connectionName
        self.tables = tables
        self.process = process
        self.finished = finished
        text = ImportedTable.text(of: try Data(contentsOf: url, options: .mappedIfSafe))
        kind = switch url.pathExtension.lowercased() {
        case "sql": .sql
        case "json", "jsonl", "ndjson": .json
        default: .csv
        }
        delimiter = ImportedTable.delimiter(of: text)
        isAtomic = engine.has(.importTransaction)
        self.table = table
        parse()
        loadColumns()
    }

    static func chooseFile() -> URL? {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = types
        panel.message = "Choose a CSV, JSON or SQL file to import."
        panel.prompt = "Import"
        return panel.runModal() == .OK ? panel.url : nil
    }

    var isRunning: Bool {
        phase == .running
    }

    var total: Int {
        kind == .sql ? statements.count : source?.rows.count ?? 0
    }

    var unit: String {
        kind == .sql ? "statement" : "row"
    }

    var canStart: Bool {
        guard problem == nil, !isRunning, total > 0 else { return false }
        return kind == .sql || table != nil && !chosen.isEmpty && Set(chosen.map(\.name)).count == chosen.count
    }

    var canBeAtomic: Bool {
        engine.has(.importTransaction) && !hasOwnTransactions
    }

    var atomicNote: String? {
        if hasOwnTransactions { return "The file starts or ends transactions itself." }
        if !engine.has(.importTransaction) { return "\(engine.name) can't undo a whole import, so rows stay in if a later one fails." }
        if kind == .sql, engine.dialect == .mysql { return "\(engine.name) saves earlier work whenever it creates or alters a table." }
        return nil
    }

    // A schemaless table accepts fields it doesn't have yet.
    var takesNewColumns: Bool {
        [.mongo, .partiql].contains(engine.dialect)
    }

    var missing: [String] {
        guard table != nil, !takesNewColumns else { return [] }
        return columns.filter { !$0.nullable && $0.default == nil }.map(\.name).filter { name in !chosen.contains { $0.name == name } }
    }

    func start() {
        guard canStart else { return }
        completed = 0
        phase = .running
        task = Task {
            do {
                try await kind == .sql ? runStatements() : importRows()
                phase = .finished("Imported \(plural(total, unit)).")
            } catch {
                phase = .failed(message(for: error))
            }
            finished(kind == .sql ? nil : table)
        }
    }

    func cancel() {
        task?.cancel()
    }

    private var chosen: [(index: Int, name: String)] {
        mapping.enumerated().compactMap { index, name in name.map { (index, $0) } }
    }

    private var hasOwnTransactions: Bool {
        statements.contains { statement in
            let words = statement.prefix(40).uppercased().split(whereSeparator: { !$0.isLetter })
            return ["BEGIN", "COMMIT", "ROLLBACK"].contains(words.first) || words.starts(with: ["START", "TRANSACTION"])
        }
    }

    private func parse() {
        problem = nil
        do {
            switch kind {
            case .csv: source = try ImportedTable(csv: text, delimiter: delimiter, hasHeader: hasHeader)
            case .json: source = try ImportedTable(json: text)
            case .sql: try parseStatements()
            }
        } catch {
            source = nil
            problem = error.localizedDescription
        }
        match()
    }

    private func parseStatements() throws {
        if text.contains(#/(?im)^copy\s.+\sfrom\s+stdin;/#) { throw ImportFailure("This dump uses COPY … FROM stdin. Make it again with pg_dump --inserts.") }
        if text.contains(#/(?im)^delimiter\s/#) { throw ImportFailure("This dump uses DELIMITER, which only the mysql command understands.") }
        statements = SQLLexer(dialect: engine.dialect).statements(in: text).map { (text as NSString).substring(with: $0) }
        if statements.isEmpty { throw ImportFailure("The file has no statements.") }
    }

    private func loadColumns() {
        columns = []
        match()
        guard kind != .sql, case .object(_, let database, let schema, let name)? = table else { return }
        Task {
            do {
                let structure = try await process.structure(database: database, schema: schema, object: name)
                guard table == .object(ref.connection, database, schema, name) else { return }
                columns = structure.columns
            } catch {
                problem = error.localizedDescription
            }
            match()
        }
    }

    private func match() {
        let names = columns.map(\.name)
        mapping = (source?.columns ?? []).enumerated().map { index, column in
            let found = names.first { $0 == column } ?? names.first { $0.lowercased() == column.lowercased() }
            if kind == .csv, !hasHeader { return names.indices.contains(index) ? names[index] : nil }
            return found ?? (takesNewColumns ? column : nil)
        }
    }

    private func importRows() async throws {
        guard let source, case .object(_, let database, let schema, let name)? = table else { return }
        let chosen = chosen
        let transaction = isAtomic && canBeAtomic ? UUID().uuidString : nil
        func request(_ rows: [[String?]], finish: ImportRequest.Finish?) -> ImportRequest {
            ImportRequest(database: database, schema: schema, object: name, columns: chosen.map(\.name), rows: rows, transaction: transaction, finish: transaction == nil ? nil : finish)
        }

        do {
            for start in stride(from: 0, to: source.rows.count, by: Self.batch) {
                try Task.checkCancellation()
                let end = min(start + Self.batch, source.rows.count)
                let rows = source.rows[start..<end].map { row in chosen.map { row[$0.index] ?? (emptyIsNull || kind == .json ? nil : "") } }
                _ = try await process.import(request(rows, finish: end == source.rows.count ? .commit : nil))
                completed = end
            }
        } catch {
            if transaction != nil, error is CancellationError { _ = try? await process.import(request([], finish: .rollback)) }
            throw error
        }
    }

    private func runStatements() async throws {
        let session = UUID().uuidString
        let isAtomic = isAtomic && canBeAtomic
        func execute(_ statement: String) async throws {
            _ = try await process.execute(ExecuteRequest(database: ref.database, session: session, queryId: UUID().uuidString, statement: statement, limit: 1))
        }
        defer {
            if engine.has(.sessions) { Task { [process] in try? await process.endSession(session) } }
        }

        if isAtomic { try await execute(engine.dialect == .tsql ? "BEGIN TRANSACTION" : engine.dialect == .mysql ? "START TRANSACTION" : "BEGIN") }
        do {
            for statement in statements {
                try Task.checkCancellation()
                try await execute(statement)
                completed += 1
            }
            if isAtomic { try await execute("COMMIT") }
        } catch {
            if isAtomic { try? await execute(engine.dialect == .tsql ? "IF @@TRANCOUNT > 0 ROLLBACK" : "ROLLBACK") }
            throw error
        }
    }

    private func message(for error: any Error) -> String {
        let isUndone = isAtomic && canBeAtomic
        let kept = isUndone || completed == 0 ? "Nothing was imported." : "The first \(plural(completed, unit)) stayed in."
        if error is CancellationError { return "Cancelled. \(kept)" }
        if kind == .sql { return "Statement \((completed + 1).formatted()): \(error.localizedDescription)\n\(kept)" }

        // Drivers number rows within the batch they were sent.
        var text = error.localizedDescription
        if let match = text.firstMatch(of: #/^Rows? (\d+)(?:–(\d+))?/#), let first = Int(match.1) {
            let last = match.2.flatMap { Int($0) }.map { "–\(($0 + completed).formatted())" } ?? ""
            text.replaceSubrange(match.range, with: "\(last.isEmpty ? "Row" : "Rows") \((first + completed).formatted())\(last)")
        }
        return "\(text)\n\(kept)"
    }
}

struct ImportFailure: LocalizedError {
    let errorDescription: String?

    init(_ message: String) {
        errorDescription = message
    }
}
