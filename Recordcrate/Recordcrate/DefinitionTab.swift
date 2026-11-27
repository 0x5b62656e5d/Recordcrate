import AppKit
import Observation
import RecordcrateKit
import SwiftUI

// A function, procedure, sequence, type or view's definition, read from the driver.
@Observable final class DefinitionTab: Identifiable {
    let id: Node
    let object: DatabaseObject
    let dialect: Dialect
    var ddl: String?
    var error: String?

    @ObservationIgnored private let process: DriverProcess

    init(id: Node, object: DatabaseObject, dialect: Dialect, process: DriverProcess) {
        self.id = id
        self.object = object
        self.dialect = dialect
        self.process = process
    }

    var database: String {
        id.database ?? ""
    }

    func load() async {
        error = nil
        do {
            ddl = try await process.definition(database: database, schema: id.schema, object: object)
        } catch {
            self.error = error.localizedDescription
        }
    }
}

struct DefinitionView: View {
    let tab: DefinitionTab

    @Environment(Workspace.self) private var workspace

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Label(tab.object.kind.title, systemImage: tab.object.kind.symbol)
                    .foregroundStyle(.secondary)
                Spacer()
                Button("Copy", systemImage: "doc.on.doc") { if let ddl = tab.ddl { copyToPasteboard(ddl) } }
                    .disabled(tab.ddl == nil)
                Button("Edit in Query Tab", systemImage: "square.and.pencil") {
                    if let ddl = tab.ddl { workspace.newQuery(ddl, on: DatabaseRef(connection: tab.id.connection, database: tab.database)) }
                }
                .disabled(tab.ddl == nil || !workspace.has(tab.id.connection, .execute))
            }
            .buttonStyle(.borderless)
            .padding(.horizontal, 10)
            .frame(height: 32)
            Divider()
            if let ddl = tab.ddl {
                SQLView(text: ddl, dialect: tab.dialect)
            } else if let error = tab.error {
                VStack(spacing: 8) {
                    Text(error)
                        .foregroundStyle(.red)
                        .textSelection(.enabled)
                    Button("Retry") { Task { await tab.load() } }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ProgressView()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }
}

extension DatabaseObject.Kind {
    var title: String {
        switch self {
        case .table: "Table"
        case .view: "View"
        case .materializedView: "Materialized View"
        case .function: "Function"
        case .procedure: "Procedure"
        case .sequence: "Sequence"
        case .type: "Type"
        case .other: "Object"
        }
    }

    var plural: String {
        switch self {
        case .materializedView: "Materialized Views"
        case .function: "Functions"
        case .procedure: "Procedures"
        case .sequence: "Sequences"
        case .type: "Types"
        default: title + "s"
        }
    }

    var symbol: String {
        switch self {
        case .table: "tablecells"
        case .view: "eye"
        case .materializedView: "eye.square"
        case .function: "function"
        case .procedure: "gearshape.2"
        case .sequence: "number"
        case .type: "t.square"
        case .other: "questionmark.square"
        }
    }
}
