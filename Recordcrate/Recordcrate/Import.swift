import AppKit
import Observation
import RecordcrateKit
import UniformTypeIdentifiers

@Observable final class Import: Identifiable {
    enum Kind {
        case csv, json, sql
    }

    enum Atomicity: Equatable {
        case optional, always
        case never(String)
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
    let limit: Int?
    let tables: [Node]
    var table: Node? { didSet { if table != oldValue { loadColumns() } } }
    var hasHeader = true { didSet { parse() } }
    var delimiter: Character { didSet { parse() } }
    var emptyIsNull = true { didSet { check() } }
    var isAtomic = true
    var source: ImportedTable?
    var problem: String?
    var columns: [Structure.Column] = []
    var mapping: [String?] = [] { didSet { check() } }
    var statements: [String] = []
    var warnings: [String] = []
    var failure: String?
    var completed = 0
    var phase = Phase.ready

    @ObservationIgnored private var hasOwnTransactions = false
    @ObservationIgnored private var generated: Set<String> = []
    @ObservationIgnored private let text: String
    @ObservationIgnored private let process: DriverProcess
    @ObservationIgnored private let finished: (Node?) -> Void
    @ObservationIgnored private var task: Task<Void, Never>?

    init(url: URL, ref: DatabaseRef, table: Node?, tables: [Node], engine: Engine, limit: Int?, connectionName: String, process: DriverProcess, finished: @escaping (Node?) -> Void) throws {
        self.url = url
        self.ref = ref
        self.engine = engine
        self.limit = limit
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

    var unit: ImportRemains.Unit {
        kind == .sql ? .statement : .row
    }

    var canStart: Bool {
        guard problem == nil, !isRunning, total > 0 else { return false }
        return kind == .sql || table != nil && !chosen.isEmpty && Set(chosen.map(\.name)).count == chosen.count
    }

    var atomicity: Atomicity {
        if hasOwnTransactions { return .never("Not available because this file manages its own transactions. \(keeps)") }
        if kind == .sql {
            if engine.has(.scriptTransaction) { return .optional }
            let reason = engine.has(.importTransaction) ? "undoing table changes, so a SQL file cannot be all or nothing" : "undoing a SQL file"
            return .never("\(engine.name) does not support \(reason). \(keeps)")
        }
        if engine.has(.importTransaction) { return .optional }
        guard let limit, total > limit else { return total > Self.batch ? .never(beyond(Self.batch)) : .always }
        return .never(limit == 0 ? "\(engine.name) does not support undoing an import on this server. \(keeps)" : beyond(limit))
    }

    var isWhole: Bool {
        switch atomicity {
        case .always: true
        case .optional: isAtomic
        case .never: false
        }
    }

    var atomicNote: String {
        switch atomicity {
        case .always: "This file fits in a single transaction. If any row fails, no rows will be imported."
        case .optional: isAtomic ? "If the import fails, all of its changes will be undone." : keeps
        case .never(let reason): reason
        }
    }

    // A schemaless table accepts fields it doesn't have yet.
    var takesNewColumns: Bool {
        [.mongo, .partiql, .console].contains(engine.dialect)
    }

    func start() {
        guard canStart else { return }
        completed = 0
        failure = nil
        phase = .running
        task = Task {
            do {
                try await kind == .sql ? runStatements() : importRows()
                phase = .finished("\(kind == .sql ? "Executed" : "Imported") \(plural(total, unit.rawValue)).")
            } catch {
                phase = .failed(message(for: error))
                if !(error is CancellationError) { failure = message(for: error) }
            }
            if !NSApp.isActive { NSApp.requestUserAttention(failure == nil ? .informationalRequest : .criticalRequest) }
            finished(kind == .sql ? nil : table)
        }
    }

    func cancel() {
        task?.cancel()
    }

    private var chosen: [(index: Int, name: String)] {
        mapping.enumerated().compactMap { index, name in name.map { (index, $0) } }
    }

    private var keeps: String {
        kind == .sql ? "If the import fails, any changes already made will be kept." : "If the import fails, any rows already imported will be kept."
    }

    private func beyond(_ limit: Int) -> String {
        "\(engine.name) does not support undoing more than \(limit.formatted()) rows. This file has \(total.formatted()). \(keeps)"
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
        let lexer = SQLLexer(dialect: engine.dialect)
        statements = lexer.statements(in: text).map { (text as NSString).substring(with: $0) }
        hasOwnTransactions = statements.contains(where: lexer.endsTransaction)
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
                // Integer keys are usually numbered by the server, whatever the schema says.
                generated = Set(structure.primaryKey.filter { key in structure.columns.contains { $0.name == key && $0.type.lowercased().contains("int") } })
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

    // What the server is certain to refuse, told apart from what only it can judge.
    private func check() {
        warnings = []
        guard let source, table != nil, !columns.isEmpty, !takesNewColumns else { return }
        for column in columns where !column.nullable && !generated.contains(column.name) {
            guard let index = chosen.first(where: { $0.name == column.name })?.index else {
                if column.default == nil { warnings.append("No value for \(column.name), which can't be empty.") }
                continue
            }
            guard emptyIsNull || kind == .json, let first = source.rows.firstIndex(where: { $0[index] == nil }) else { continue }
            let count = source.rows.count { $0[index] == nil }
            warnings.append("\(plural(count, "row")) \(count == 1 ? "has" : "have") no value for \(column.name), which can't be empty. The first is row \((first + 1).formatted()).")
        }
    }

    private func importRows() async throws {
        guard let source, case .object(_, let database, let schema, let name)? = table else { return }
        let chosen = chosen
        let transaction = atomicity == .optional && isAtomic ? UUID().uuidString : nil
        func request(_ rows: [[String?]], finish: ImportRequest.Finish?) -> ImportRequest {
            ImportRequest(database: database, schema: schema, object: name, columns: chosen.map(\.name), rows: rows, transaction: transaction, finish: transaction == nil ? nil : finish)
        }

        do {
            for start in stride(from: 0, to: source.rows.count, by: Self.batch) {
                try Task.checkCancellation()
                let end = min(start + Self.batch, source.rows.count)
                let rows = source.rows[start..<end].map { row in chosen.map { row[$0.index] ?? (emptyIsNull || kind == .json ? nil : "") } }
                let imported = try await process.import(request(rows, finish: end == source.rows.count ? .commit : nil))
                if let error = imported.error { throw ImportStopped(errorDescription: error, inserted: imported.inserted) }
                completed = end
            }
        } catch {
            if transaction != nil, error is CancellationError { _ = try? await process.import(request([], finish: .rollback)) }
            throw error
        }
    }

    private func runStatements() async throws {
        let session = UUID().uuidString
        let isAtomic = isWhole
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
        if error is CancellationError { return "The import was cancelled. \(ImportRemains.exactly(isWhole ? 0 : completed).note(unit))" }
        let note = remains(after: error).note(unit)
        guard kind == .sql else { return "\(ImportRemains.renumber(error.localizedDescription, by: completed))\n\(note)" }
        return completed == total ? "\(error.localizedDescription)\n\(note)" : "Statement \((completed + 1).formatted()): \(error.localizedDescription)\n\(note)"
    }

    private func remains(after error: any Error) -> ImportRemains {
        let isCommitting = kind == .sql ? completed == total : completed + Self.batch >= total
        if isWhole {
            let isUnsure = (error as? ImportStopped).map { $0.inserted == nil } ?? (kind == .sql || error as? DriverError == .exited)
            return isCommitting && isUnsure ? .allOrNothing : .exactly(0)
        }
        if let stopped = error as? ImportStopped { return stopped.inserted.map { .exactly(completed + $0) } ?? .atLeast(completed) }
        return error as? DriverError == .exited || kind == .sql && limit == 0 ? .atLeast(completed) : .exactly(completed)
    }
}

private struct ImportStopped: LocalizedError {
    let errorDescription: String?
    let inserted: Int?
}

struct ImportFailure: LocalizedError {
    let errorDescription: String?

    init(_ message: String) {
        errorDescription = message
    }
}
