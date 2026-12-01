import Foundation

public nonisolated struct Engine: Codable, Hashable, Identifiable, Sendable {
    public enum Connection: String, Codable, Sendable {
        case network, file, fields
    }

    public struct Field: Codable, Hashable, Identifiable, Sendable {
        public enum Kind: String, Codable, Sendable {
            case text, secret
        }

        public let id: String
        public let label: String
        public let kind: Kind
        public let placeholder: String?
        public let required: Bool
        public let `default`: String?
    }

    public enum Category: String, CaseIterable, Codable, Sendable {
        case relational, analytical, document
        case keyValue = "key_value"
        case other

        public var title: String {
            switch self {
            case .relational: "Relational"
            case .analytical: "Analytical"
            case .document: "Document"
            case .keyValue: "Key-Value"
            case .other: "Other"
            }
        }
    }

    public enum Feature: String, Codable, Sendable {
        case browse, sort, execute, cancel, sessions, apply, structure, alter, comments, graph, keys, explain, analyze, `import`, fetch, definition
        case renameTable = "rename_table"
        case copyTable = "copy_table"
        case importTransaction = "import_transaction"
        case scriptTransaction = "script_transaction"
    }

    public let id: String
    public let name: String
    public let category: Category
    public let connection: Connection
    public let fields: [Field]
    public let defaultPort: Int?
    public let tls: Bool
    public let schemas: Bool
    public let dialect: Dialect
    public let types: [String]
    public let features: Set<Feature>

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        name = try container.decode(String.self, forKey: .name)
        category = (try container.decodeIfPresent(String.self, forKey: .category)).flatMap(Category.init) ?? .other
        connection = try container.decode(Connection.self, forKey: .connection)
        fields = try container.decodeIfPresent([Field].self, forKey: .fields) ?? []
        defaultPort = try container.decodeIfPresent(Int.self, forKey: .defaultPort)
        tls = try container.decode(Bool.self, forKey: .tls)
        schemas = try container.decode(Bool.self, forKey: .schemas)
        dialect = try container.decode(Dialect.self, forKey: .dialect)
        types = try container.decodeIfPresent([String].self, forKey: .types) ?? []
        features = Set(try container.decode([String].self, forKey: .features).compactMap(Feature.init))
    }

    public var secrets: [Field] {
        fields.filter { $0.kind == .secret }
    }

    public func has(_ feature: Feature) -> Bool {
        features.contains(feature)
    }

    public static func grouped(_ engines: [Engine]) -> [(category: Category, engines: [Engine])] {
        Category.allCases.compactMap { category in
            let members = engines.filter { $0.category == category }.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
            return members.isEmpty ? nil : (category, members)
        }
    }
}

public nonisolated enum TLSMode: String, Codable, CaseIterable, Sendable {
    case disable, prefer, require
    case verifyCA = "verify-ca"
    case verifyFull = "verify-full"
}

public nonisolated struct TLS: Codable, Hashable, Sendable {
    public var mode: TLSMode
    public var caFile: String?
    public var certFile: String?
    public var keyFile: String?
    public var serverName: String?

    public init(mode: TLSMode = .disable, caFile: String? = nil, certFile: String? = nil, keyFile: String? = nil, serverName: String? = nil) {
        self.mode = mode
        self.caFile = caFile
        self.certFile = certFile
        self.keyFile = keyFile
        self.serverName = serverName
    }
}

public nonisolated struct ConnectParams: Encodable, Sendable {
    public var engine: String
    public var host: String?
    public var port: Int?
    public var user: String?
    public var password: String?
    public var database: String?
    public var path: String?
    public var tls: TLS?
    public var options: [String: String]?
    public var fields: [String: String]?
    public var readOnly = false
}

public nonisolated struct Connected: Decodable, Sendable {
    public let server: String
    public let database: String
    public let importLimit: Int?
}

public nonisolated struct DatabaseObject: Codable, Hashable, Sendable {
    public enum Kind: String, Codable, Sendable {
        case table, view
        case materializedView = "materialized_view"
        case function, procedure, sequence, type, other

        // A kind from a newer driver shows up as other instead of failing the whole list.
        public init(from decoder: any Decoder) throws {
            self = Kind(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .other
        }

        public var hasRows: Bool {
            [.table, .view, .materializedView].contains(self)
        }
    }

    public let name: String
    public let kind: Kind
    public var signature: String?

    public init(name: String, kind: Kind, signature: String? = nil) {
        self.name = name
        self.kind = kind
        self.signature = signature
    }

    public var label: String {
        signature.map { "\(name)(\($0))" } ?? name
    }
}

public nonisolated struct Sort: Codable, Hashable, Sendable {
    public var column: String
    public var descending: Bool

    public init(column: String, descending: Bool) {
        self.column = column
        self.descending = descending
    }
}

public nonisolated struct BrowseRequest: Encodable, Sendable {
    public var database: String
    public var schema: String?
    public var object: String?
    public var sort: [Sort]
    public var filter: String?
    public var limit: Int
    public var page: String?

    public init(database: String, schema: String? = nil, object: String? = nil, sort: [Sort] = [], filter: String? = nil, limit: Int, page: String? = nil) {
        self.database = database
        self.schema = schema
        self.object = object
        self.sort = sort
        self.filter = filter
        self.limit = limit
        self.page = page
    }
}

public nonisolated struct Page: Decodable, Sendable {
    public struct Column: Codable, Hashable, Sendable {
        public enum Kind: String, Codable, Sendable {
            case text, integer, float, decimal, boolean, date, time, timestamp, json, bytes, uuid, other
        }

        public struct Reference: Codable, Hashable, Sendable {
            public let schema: String?
            public let table: String
            public let column: String
        }

        public let name: String
        public let type: String
        public let kind: Kind
        public let nullable: Bool?
        public let `default`: String?
        public let values: [String]?
        public let references: Reference?

        public init(name: String, type: String, kind: Kind, nullable: Bool? = nil, default: String? = nil, values: [String]? = nil, references: Reference? = nil) {
            self.name = name
            self.type = type
            self.kind = kind
            self.nullable = nullable
            self.default = `default`
            self.values = values
            self.references = references
        }
    }

    public struct Total: Decodable, Hashable, Sendable {
        public let count: Int
        public let exact: Bool
    }

    public let columns: [Column]
    public let rows: [[String?]]
    public let nextPage: String?
    public let total: Total?
    public let primaryKey: [String]
}

public nonisolated struct Change: Encodable, Hashable, Sendable {
    public enum Op: String, Encodable, Sendable {
        case update, insert, delete
    }

    public var op: Op
    public var match: [String: String?]?
    public var values: [String: String?]
    public var defaults: [String]

    public init(op: Op, match: [String: String?]? = nil, values: [String: String?] = [:], defaults: [String] = []) {
        self.op = op
        self.match = match
        self.values = values
        self.defaults = defaults
    }
}

public nonisolated struct ApplyRequest: Encodable, Sendable {
    public var database: String
    public var schema: String?
    public var object: String
    public var preview: Bool
    public var changes: [Change]

    public init(database: String, schema: String?, object: String, preview: Bool, changes: [Change]) {
        self.database = database
        self.schema = schema
        self.object = object
        self.preview = preview
        self.changes = changes
    }
}

public nonisolated struct Applied: Decodable, Sendable {
    public let statements: [String]
    public let affected: Int?
}

public nonisolated struct ImportRequest: Encodable, Sendable {
    public enum Finish: String, Encodable, Sendable {
        case commit, rollback
    }

    public var database: String
    public var schema: String?
    public var object: String
    public var columns: [String]
    public var rows: [[String?]]
    public var transaction: String?
    public var finish: Finish?

    public init(database: String, schema: String?, object: String, columns: [String], rows: [[String?]], transaction: String? = nil, finish: Finish? = nil) {
        self.database = database
        self.schema = schema
        self.object = object
        self.columns = columns
        self.rows = rows
        self.transaction = transaction
        self.finish = finish
    }
}

public nonisolated struct Imported: Decodable, Sendable {
    public let inserted: Int?
    public let error: String?
}

public nonisolated struct ExecuteRequest: Encodable, Sendable {
    public var database: String
    public var session: String?
    public var queryId: String
    public var statement: String
    public var limit: Int
    public var keep: Bool

    public init(database: String, session: String?, queryId: String, statement: String, limit: Int, keep: Bool = false) {
        self.database = database
        self.session = session
        self.queryId = queryId
        self.statement = statement
        self.limit = limit
        self.keep = keep
    }
}

public nonisolated struct Fetched: Decodable, Sendable {
    public let rows: [[String?]]
    public let more: Bool
}

public nonisolated struct QueryResult: Decodable, Sendable {
    public let columns: [Page.Column]
    public let rows: [[String?]]
    public let affected: Int?
    public let truncated: Bool
    public var more = false

    private enum CodingKeys: CodingKey {
        case columns, rows, affected, truncated, more
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        columns = try container.decode([Page.Column].self, forKey: .columns)
        rows = try container.decode([[String?]].self, forKey: .rows)
        affected = try container.decodeIfPresent(Int.self, forKey: .affected)
        truncated = try container.decode(Bool.self, forKey: .truncated)
        more = try container.decodeIfPresent(Bool.self, forKey: .more) ?? false
    }
}

public nonisolated struct Structure: Decodable, Sendable {
    public struct Column: Codable, Hashable, Sendable {
        public var name: String
        public var type: String
        public var nullable: Bool
        public var `default`: String?
        public var comment: String?

        public init(name: String, type: String, nullable: Bool = true, default: String? = nil, comment: String? = nil) {
            self.name = name
            self.type = type
            self.nullable = nullable
            self.default = `default`
            self.comment = comment
        }
    }

    public struct Index: Codable, Hashable, Sendable {
        public var name: String
        public var columns: [String]
        public var unique: Bool
        public var primary = false
        public var method: String?
        public var condition: String?

        public init(name: String, columns: [String] = [], unique: Bool = false, method: String? = nil, condition: String? = nil) {
            self.name = name
            self.columns = columns
            self.unique = unique
            self.method = method
            self.condition = condition
        }
    }

    public struct ForeignKey: Codable, Hashable, Sendable {
        public struct Target: Codable, Hashable, Sendable {
            public var schema: String?
            public var table: String
            public var columns: [String]

            public init(schema: String? = nil, table: String = "", columns: [String] = []) {
                self.schema = schema
                self.table = table
                self.columns = columns
            }
        }

        public var name: String
        public var columns: [String]
        public var references: Target
        public var onUpdate: String
        public var onDelete: String

        public init(name: String, columns: [String] = [], references: Target = Target(), onUpdate: String = "no action", onDelete: String = "no action") {
            self.name = name
            self.columns = columns
            self.references = references
            self.onUpdate = onUpdate
            self.onDelete = onDelete
        }
    }

    public struct Check: Codable, Hashable, Sendable {
        public var name: String
        public var expression: String

        public init(name: String, expression: String = "") {
            self.name = name
            self.expression = expression
        }
    }

    public struct Reference: Decodable, Hashable, Sendable {
        public let name: String
        public let schema: String?
        public let table: String
        public let columns: [String]
        public let references: [String]
        public let onUpdate: String
        public let onDelete: String
    }

    public struct Trigger: Decodable, Hashable, Sendable {
        public let name: String
        public let timing: String
        public let events: [String]
        public let enabled: Bool
        public let definition: String
    }

    public struct Size: Decodable, Hashable, Sendable {
        public let data: Int64
        public let indexes: Int64
        public let total: Int64
    }

    public enum Section: String, Decodable, Hashable, Sendable {
        case columns
        case primaryKey = "primary_key"
        case indexes
        case foreignKeys = "foreign_keys"
        case checks
        case triggers
    }

    public struct Options: Decodable, Hashable, Sendable {
        public let types: [String]
        public let indexMethods: [String]
        public let actions: [String]
        public let comments: Bool
        public let sections: [Section]?
    }

    public let kind: DatabaseObject.Kind
    public let comment: String?
    public let columns: [Column]
    public let primaryKey: [String]
    public let indexes: [Index]
    public let foreignKeys: [ForeignKey]
    public let checks: [Check]
    public let referencedBy: [Reference]
    public let triggers: [Trigger]
    public let ddl: String
    public let size: Size?
    public let options: Options
}

public nonisolated enum AlterChange: Encodable, Hashable, Sendable {
    case addColumn(Structure.Column)
    case alterColumn(name: String, rename: String? = nil, type: String? = nil, nullable: Bool? = nil, default: String? = nil, comment: String? = nil)
    case dropColumn(String)
    case setPrimaryKey([String])
    case addIndex(Structure.Index)
    case dropIndex(String)
    case addForeignKey(Structure.ForeignKey)
    case dropForeignKey(String)
    case addCheck(Structure.Check)
    case dropCheck(String)
    case dropTrigger(String)
    case setComment(String)
    case createTable(columns: [Structure.Column], primaryKey: [String])
    case dropTable
    case truncateTable
    case renameTable(String)
    case copyTable(name: String, data: Bool)

    private enum Keys: String, CodingKey {
        case op, name, rename, type, nullable, `default`, comment, column, columns, index, foreignKey, check, primaryKey, data
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: Keys.self)
        switch self {
        case .addColumn(let column):
            try container.encode("add_column", forKey: .op)
            try container.encode(column, forKey: .column)
        case .alterColumn(let name, let rename, let type, let nullable, let `default`, let comment):
            try container.encode("alter_column", forKey: .op)
            try container.encode(name, forKey: .name)
            try container.encodeIfPresent(rename, forKey: .rename)
            try container.encodeIfPresent(type, forKey: .type)
            try container.encodeIfPresent(nullable, forKey: .nullable)
            try container.encodeIfPresent(`default`, forKey: .default)
            try container.encodeIfPresent(comment, forKey: .comment)
        case .dropColumn(let name):
            try container.encode("drop_column", forKey: .op)
            try container.encode(name, forKey: .name)
        case .setPrimaryKey(let columns):
            try container.encode("set_primary_key", forKey: .op)
            try container.encode(columns, forKey: .columns)
        case .addIndex(let index):
            try container.encode("add_index", forKey: .op)
            try container.encode(index, forKey: .index)
        case .dropIndex(let name):
            try container.encode("drop_index", forKey: .op)
            try container.encode(name, forKey: .name)
        case .addForeignKey(let key):
            try container.encode("add_foreign_key", forKey: .op)
            try container.encode(key, forKey: .foreignKey)
        case .dropForeignKey(let name):
            try container.encode("drop_foreign_key", forKey: .op)
            try container.encode(name, forKey: .name)
        case .addCheck(let check):
            try container.encode("add_check", forKey: .op)
            try container.encode(check, forKey: .check)
        case .dropCheck(let name):
            try container.encode("drop_check", forKey: .op)
            try container.encode(name, forKey: .name)
        case .dropTrigger(let name):
            try container.encode("drop_trigger", forKey: .op)
            try container.encode(name, forKey: .name)
        case .setComment(let comment):
            try container.encode("set_comment", forKey: .op)
            try container.encode(comment, forKey: .comment)
        case .createTable(let columns, let primaryKey):
            try container.encode("create_table", forKey: .op)
            try container.encode(columns, forKey: .columns)
            try container.encode(primaryKey, forKey: .primaryKey)
        case .dropTable:
            try container.encode("drop_table", forKey: .op)
        case .truncateTable:
            try container.encode("truncate_table", forKey: .op)
        case .renameTable(let name):
            try container.encode("rename_table", forKey: .op)
            try container.encode(name, forKey: .name)
        case .copyTable(let name, let data):
            try container.encode("copy_table", forKey: .op)
            try container.encode(name, forKey: .name)
            try container.encode(data, forKey: .data)
        }
    }
}

public nonisolated struct AlterRequest: Encodable, Sendable {
    public var database: String
    public var schema: String?
    public var object: String
    public var preview: Bool
    public var changes: [AlterChange]

    public init(database: String, schema: String?, object: String, preview: Bool, changes: [AlterChange]) {
        self.database = database
        self.schema = schema
        self.object = object
        self.preview = preview
        self.changes = changes
    }
}

public nonisolated struct Altered: Decodable, Sendable {
    public let statements: [String]
}

public nonisolated struct Graph: Decodable, Sendable {
    public struct Column: Decodable, Hashable, Sendable {
        public let name: String
        public let type: String
        public let primaryKey: Bool
        public let nullable: Bool
    }

    public struct Table: Decodable, Hashable, Sendable {
        public let schema: String?
        public let name: String
        public let kind: DatabaseObject.Kind
        public let columns: [Column]
    }

    public struct End: Decodable, Hashable, Sendable {
        public let schema: String?
        public let table: String
        public let columns: [String]
    }

    public struct Edge: Decodable, Hashable, Sendable {
        public let name: String
        public let from: End
        public let to: End
        public let nullable: Bool
        public let unique: Bool
        public let onDelete: String
    }

    public let tables: [Table]
    public let edges: [Edge]
}

public extension DriverProcess {
    nonisolated func describe() async throws -> [Engine] {
        let description: Description = try await request("describe")
        return description.engines
    }

    nonisolated func connect(_ params: ConnectParams) async throws -> Connected {
        try await request("connect", params: params)
    }

    nonisolated func databases() async throws -> [String] {
        let databases: [Named] = try await request("databases")
        return databases.map(\.name)
    }

    nonisolated func schemas(database: String) async throws -> [String] {
        let schemas: [Named] = try await request("schemas", params: Location(database: database, schema: nil))
        return schemas.map(\.name)
    }

    nonisolated func explain(_ params: ExplainRequest) async throws -> Plan {
        try await request("explain", params: params)
    }

    nonisolated func `import`(_ params: ImportRequest) async throws -> Imported {
        try await request("import", params: params)
    }

    nonisolated func objects(database: String, schema: String?) async throws -> [DatabaseObject] {
        try await request("objects", params: Location(database: database, schema: schema))
    }

    nonisolated func browse(_ params: BrowseRequest) async throws -> Page {
        try await request("browse", params: params)
    }

    nonisolated func apply(_ params: ApplyRequest) async throws -> Applied {
        try await request("apply", params: params)
    }

    nonisolated func execute(_ params: ExecuteRequest) async throws -> QueryResult {
        try await request("execute", params: params)
    }

    nonisolated func structure(database: String, schema: String?, object: String) async throws -> Structure {
        try await request("structure", params: ObjectLocation(database: database, schema: schema, object: object))
    }

    nonisolated func alter(_ params: AlterRequest) async throws -> Altered {
        try await request("alter", params: params)
    }

    nonisolated func graph(database: String, schema: String?) async throws -> Graph {
        try await request("graph", params: Location(database: database, schema: schema))
    }

    nonisolated func fetch(queryId: String, limit: Int) async throws -> Fetched {
        try await request("fetch", params: FetchParams(queryId: queryId, limit: limit))
    }

    nonisolated func closeResult(_ queryId: String) async throws {
        let _: Empty = try await request("close_result", params: ["query_id": queryId])
    }

    nonisolated func definition(database: String, schema: String?, object: DatabaseObject) async throws -> String {
        let definition: Definition = try await request("definition", params: DefinitionParams(database: database, schema: schema, object: object.name, kind: object.kind.rawValue, signature: object.signature))
        return definition.ddl
    }

    nonisolated func cancel(queryId: String) async throws {
        let _: Empty = try await request("cancel", params: ["query_id": queryId])
    }

    nonisolated func endSession(_ session: String) async throws {
        let _: Empty = try await request("end_session", params: ["session": session])
    }
}

private nonisolated struct Empty: Decodable {}

private nonisolated struct FetchParams: Encodable {
    let queryId: String
    let limit: Int
}

private nonisolated struct DefinitionParams: Encodable {
    let database: String
    let schema: String?
    let object: String
    let kind: String
    let signature: String?
}

private nonisolated struct Definition: Decodable {
    let ddl: String
}

private nonisolated struct Description: Decodable {
    let engines: [Engine]
}

private nonisolated struct Named: Decodable {
    let name: String
}

private nonisolated struct Location: Encodable {
    let database: String
    let schema: String?
}

private nonisolated struct ObjectLocation: Encodable {
    let database: String
    let schema: String?
    let object: String
}
