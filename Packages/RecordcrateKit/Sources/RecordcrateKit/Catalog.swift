public nonisolated struct Catalog: Sendable {
    public struct Column: Hashable, Sendable {
        public let name: String
        public let type: String

        public init(name: String, type: String) {
            self.name = name
            self.type = type
        }
    }

    public struct Table: Hashable, Sendable {
        public let schema: String?
        public let name: String
        public let kind: DatabaseObject.Kind
        public var columns: [Column]

        public init(schema: String?, name: String, kind: DatabaseObject.Kind, columns: [Column] = []) {
            self.schema = schema
            self.name = name
            self.kind = kind
            self.columns = columns
        }
    }

    public var schemas: [String]
    public var tables: [Table]

    public init(schemas: [String] = [], tables: [Table] = []) {
        self.schemas = schemas
        self.tables = tables
    }

    public var defaultSchema: String? {
        ["public", "dbo"].first(where: schemas.contains) ?? schemas.first
    }

    public func table(schema: String?, _ name: String) -> Table? {
        func find(_ isEqual: (String, String) -> Bool) -> Table? {
            let matches = tables.filter { isEqual($0.name, name) && (schema == nil || $0.schema.map { isEqual($0, schema!) } == true) }
            return matches.first { $0.schema == defaultSchema } ?? matches.first
        }
        return find(==) ?? find { $0.lowercased() == $1.lowercased() }
    }
}
