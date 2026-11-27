import Foundation

public nonisolated struct SavedTab: Codable, Equatable, Sendable {
    public struct Browse: Codable, Equatable, Sendable {
        public var schema: String?
        public var object: String?
        public var kind: DatabaseObject.Kind?
        public var mode: String
        public var sorts: [Sort]
        public var filter: Filter
        public var keyPattern: String

        public init(schema: String?, object: String?, kind: DatabaseObject.Kind?, mode: String, sorts: [Sort], filter: Filter, keyPattern: String) {
            self.schema = schema
            self.object = object
            self.kind = kind
            self.mode = mode
            self.sorts = sorts
            self.filter = filter
            self.keyPattern = keyPattern
        }
    }

    public enum Content: Codable, Equatable, Sendable {
        case browse(Browse)
        case query(id: UUID, number: Int, text: String)
        case graph(schema: String?, table: String?, tableSchema: String?)
        case definition(schema: String?, object: DatabaseObject)
    }

    public var connection: UUID
    public var database: String
    public var content: Content

    public init(connection: UUID, database: String, content: Content) {
        self.connection = connection
        self.database = database
        self.content = content
    }
}

public nonisolated struct SavedTabs: Codable, Equatable, Sendable {
    public static let defaultURL = URL.applicationSupportDirectory.appending(path: "Recordcrate/tabs.json")

    public var tabs: [SavedTab]
    public var active: Int?

    public init(tabs: [SavedTab], active: Int?) {
        self.tabs = tabs
        self.active = active
    }
}
