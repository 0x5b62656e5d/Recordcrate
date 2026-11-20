import Foundation

public nonisolated struct Engine: Codable, Hashable, Identifiable, Sendable {
    public enum Connection: String, Codable, Sendable {
        case network, file
    }

    public let id: String
    public let name: String
    public let connection: Connection
    public let defaultPort: Int?
    public let tls: Bool
    public let schemas: Bool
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

    public init(mode: TLSMode = .disable, caFile: String? = nil, certFile: String? = nil, keyFile: String? = nil) {
        self.mode = mode
        self.caFile = caFile
        self.certFile = certFile
        self.keyFile = keyFile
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
    public var readOnly = false
}

public nonisolated struct Connected: Decodable, Sendable {
    public let server: String
    public let database: String
}

public nonisolated struct DatabaseObject: Decodable, Hashable, Sendable {
    public enum Kind: String, Decodable, Sendable {
        case table, view
    }

    public let name: String
    public let kind: Kind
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
    public struct Column: Decodable, Hashable, Sendable {
        public enum Kind: String, Decodable, Sendable {
            case text, integer, float, decimal, boolean, date, time, timestamp, json, bytes, uuid, other
        }

        public struct Reference: Decodable, Hashable, Sendable {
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

public nonisolated struct ExecuteRequest: Encodable, Sendable {
    public var database: String
    public var session: String?
    public var queryId: String
    public var statement: String
    public var limit: Int

    public init(database: String, session: String?, queryId: String, statement: String, limit: Int) {
        self.database = database
        self.session = session
        self.queryId = queryId
        self.statement = statement
        self.limit = limit
    }
}

public nonisolated struct QueryResult: Decodable, Sendable {
    public let columns: [Page.Column]
    public let rows: [[String?]]
    public let affected: Int?
    public let truncated: Bool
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

    nonisolated func cancel(queryId: String) async throws {
        let _: Empty = try await request("cancel", params: ["query_id": queryId])
    }

    nonisolated func endSession(_ session: String) async throws {
        let _: Empty = try await request("end_session", params: ["session": session])
    }
}

private nonisolated struct Empty: Decodable {}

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
