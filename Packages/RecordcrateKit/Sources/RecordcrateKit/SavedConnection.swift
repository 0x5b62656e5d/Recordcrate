import Foundation

public nonisolated struct SavedConnection: Codable, Hashable, Identifiable, Sendable {
    public enum PasswordPolicy: String, Codable, Sendable {
        case keychain, ask
    }

    public enum SafeMode: String, Codable, CaseIterable, Sendable {
        case off, confirmWrites, readOnly
    }

    public var id = UUID()
    public var name = ""
    public var engine: String
    public var host = ""
    public var port: Int?
    public var user = ""
    public var database = ""
    public var path = ""
    public var tls: TLS
    public var passwordPolicy = PasswordPolicy.keychain
    public var safeMode = SafeMode.off

    public init(engine: String) {
        self.engine = engine
        tls = TLS(mode: engine == "postgres" ? .prefer : .disable)
    }

    public func connectParams(password: String?) -> ConnectParams {
        ConnectParams(
            engine: engine,
            host: host.nilIfEmpty,
            port: port,
            user: user.nilIfEmpty,
            password: password?.nilIfEmpty,
            database: database.nilIfEmpty,
            path: path.nilIfEmpty,
            tls: tls,
            readOnly: safeMode == .readOnly
        )
    }
}

public nonisolated struct ConnectionStore: Sendable {
    public static let defaultURL = URL.applicationSupportDirectory.appending(path: "Recordcrate/connections.json")

    public let url: URL

    public init(url: URL = defaultURL) {
        self.url = url
    }

    public func load() throws -> [SavedConnection] {
        guard FileManager.default.fileExists(atPath: url.path) else { return [] }
        return try JSONDecoder().decode([SavedConnection].self, from: Data(contentsOf: url))
    }

    public func save(_ connections: [SavedConnection]) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try encoder.encode(connections).write(to: url, options: .atomic)
    }
}

// Lets connections saved before safe mode existed decode, as off.
extension KeyedDecodingContainer {
    nonisolated func decode(_ type: SavedConnection.SafeMode.Type, forKey key: Key) throws -> SavedConnection.SafeMode {
        try decodeIfPresent(type, forKey: key) ?? .off
    }
}

extension String {
    nonisolated var nilIfEmpty: String? {
        isEmpty ? nil : self
    }
}
