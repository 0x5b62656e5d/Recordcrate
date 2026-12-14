import Foundation

public nonisolated struct SavedConnection: Codable, Hashable, Identifiable, Sendable {
    public enum PasswordPolicy: String, Codable, Sendable {
        case keychain, ask
    }

    public enum SafeMode: String, Codable, CaseIterable, Sendable {
        case off, confirmWrites, readOnly
    }

    public struct SSH: Codable, Hashable, Sendable {
        public enum Auth: String, Codable, CaseIterable, Sendable {
            case agent, key, password
        }

        public var enabled = false
        public var host = ""
        public var port: Int?
        public var user = ""
        public var auth = Auth.agent
        public var keyFile = ""
        public var jumpHost = ""
        public var passwordPolicy = PasswordPolicy.keychain
        public var remoteHost = ""
        public var remotePort: Int?

        public init() {}
    }

    public var id = UUID()
    public var name = ""
    public var folder: String?
    public var engine: String
    public var host = ""
    public var port: Int?
    public var user = ""
    public var database = ""
    public var path = ""
    public var tls: TLS
    public var options: [String: String] = [:]
    public var fields: [String: String] = [:]
    public var passwordPolicy = PasswordPolicy.keychain
    public var safeMode = SafeMode.off
    public var ssh = SSH()

    public init(engine: String) {
        self.engine = engine
        tls = TLS(mode: ["postgres", "cockroachdb", "yugabytedb", "mysql", "mariadb", "tidb", "mssql", "mongodb"].contains(engine) ? .prefer : .disable)
    }

    public func connectParams(password: String?, secrets: [String: String] = [:], tunnelPort: Int? = nil) -> ConnectParams {
        let fields = self.fields.merging(secrets) { $1 }.filter { !$0.value.isEmpty }
        var params = ConnectParams(
            engine: engine,
            host: host.nilIfEmpty,
            port: port,
            user: user.nilIfEmpty,
            password: password?.nilIfEmpty,
            database: database.nilIfEmpty,
            path: path.nilIfEmpty,
            tls: tls,
            options: options.isEmpty ? nil : options,
            fields: fields.isEmpty ? nil : fields,
            readOnly: safeMode == .readOnly
        )
        if let tunnelPort {
            params.host = "127.0.0.1"
            params.port = tunnelPort
            if tls.mode != .disable { params.tls?.serverName = host.nilIfEmpty ?? ssh.remoteHost.nilIfEmpty }
        }
        return params
    }

    public func tunnelArguments(localPort: Int, defaultPort: Int?) -> [String] {
        let destination = ssh.remoteHost.nilIfEmpty ?? host.nilIfEmpty ?? "localhost"
        let destinationPort = ssh.remotePort ?? port ?? defaultPort ?? 0
        var arguments = [
            "-N", "-L", "127.0.0.1:\(localPort):\(destination.contains(":") ? "[\(destination)]" : destination):\(destinationPort)",
            "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=3",
        ]
        if let port = ssh.port { arguments += ["-p", String(port)] }
        if let user = ssh.user.nilIfEmpty { arguments += ["-l", user] }
        if ssh.auth == .key, let keyFile = ssh.keyFile.nilIfEmpty { arguments += ["-i", keyFile] }
        if let jumpHost = ssh.jumpHost.nilIfEmpty { arguments += ["-J", jumpHost] }
        return arguments + ["--", ssh.host]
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

// Lets connections saved before safe mode, SSH, options and fields existed decode, as off or empty.
extension KeyedDecodingContainer {
    nonisolated func decode(_ type: [String: String].Type, forKey key: Key) throws -> [String: String] {
        try decodeIfPresent(type, forKey: key) ?? [:]
    }

    nonisolated func decode(_ type: SavedConnection.SafeMode.Type, forKey key: Key) throws -> SavedConnection.SafeMode {
        try decodeIfPresent(type, forKey: key) ?? .off
    }

    nonisolated func decode(_ type: SavedConnection.SSH.Type, forKey key: Key) throws -> SavedConnection.SSH {
        try decodeIfPresent(type, forKey: key) ?? SavedConnection.SSH()
    }
}

extension String {
    nonisolated var nilIfEmpty: String? {
        isEmpty ? nil : self
    }
}
