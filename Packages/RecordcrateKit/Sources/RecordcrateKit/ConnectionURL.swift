import Foundation

public nonisolated struct ConnectionURL: Equatable, Sendable {
    public var engine: String
    public var host = ""
    public var port: Int?
    public var user = ""
    public var password: String?
    public var database = ""
    public var path = ""
    public var tlsMode = TLSMode.disable

    private static let mysqlModes: [TLSMode: String] = [.disable: "DISABLED", .prefer: "PREFERRED", .require: "REQUIRED", .verifyCA: "VERIFY_CA", .verifyFull: "VERIFY_IDENTITY"]

    public init?(_ string: String, engine selected: String? = nil) {
        let string = string.trimmingCharacters(in: .whitespacesAndNewlines)
        if string.hasPrefix("/") || string.lowercased().hasPrefix("sqlite://") {
            let path = string.hasPrefix("/") ? string : String(string.dropFirst("sqlite://".count)).removingPercentEncoding ?? ""
            guard path.hasPrefix("/") else { return nil }
            engine = "sqlite"
            self.path = path
            return
        }

        guard let components = URLComponents(string: string), let scheme = components.scheme?.lowercased() else { return nil }
        var impliedPort: Int?
        switch scheme {
        case "postgres", "postgresql", "cockroachdb":
            engine = scheme == "cockroachdb" ? scheme : "postgres"
            database = String(components.path.dropFirst())
            let sslmode = components.queryItems?.first { $0.name == "sslmode" }?.value
            tlsMode = sslmode == "allow" ? .prefer : sslmode.flatMap(TLSMode.init(rawValue:)) ?? .prefer
        case "mysql", "mariadb":
            engine = scheme
            database = String(components.path.dropFirst())
            let sslmode = components.queryItems?.first { ["ssl-mode", "sslmode"].contains($0.name.lowercased()) }?.value
            tlsMode = sslmode.flatMap(Self.mysqlMode) ?? .prefer
        case "redis", "rediss":
            engine = "redis"
            database = Int(components.path.dropFirst()).map { "db\($0)" } ?? ""
            tlsMode = scheme == "rediss" ? .require : .disable
        case "clickhouse", "clickhouses", "clickhouse+https":
            engine = "clickhouse"
            database = String(components.path.dropFirst())
            tlsMode = scheme == "clickhouse" ? .disable : .require
        case "http", "https" where selected == "clickhouse":
            engine = "clickhouse"
            database = String(components.path.dropFirst())
            tlsMode = scheme == "https" ? .require : .disable
            impliedPort = scheme == "https" ? 443 : 80
        default:
            return nil
        }
        host = components.host ?? ""
        port = components.port ?? impliedPort
        user = components.user ?? ""
        password = components.password
    }

    public init(_ connection: SavedConnection) {
        engine = connection.engine
        host = connection.host
        port = connection.port
        user = connection.user
        database = connection.database
        path = connection.path
        tlsMode = connection.tls.mode
    }

    public var string: String {
        if engine == "sqlite" {
            return "sqlite://" + (path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? path)
        }

        var components = URLComponents()
        components.user = user.nilIfEmpty
        components.password = password
        components.host = host
        components.port = port
        if engine == "redis" {
            components.scheme = [.disable, .prefer].contains(tlsMode) ? "redis" : "rediss"
            if database.hasPrefix("db"), let index = Int(database.dropFirst(2)) { components.path = "/\(index)" }
        } else if engine == "clickhouse" {
            components.scheme = tlsMode == .disable ? "clickhouse" : "clickhouses"
            if !database.isEmpty { components.path = "/" + database }
        } else if ["mysql", "mariadb"].contains(engine) {
            components.scheme = engine
            if !database.isEmpty { components.path = "/" + database }
            if tlsMode != .prefer { components.queryItems = [URLQueryItem(name: "ssl-mode", value: Self.mysqlModes[tlsMode])] }
        } else {
            components.scheme = engine
            if !database.isEmpty { components.path = "/" + database }
            if tlsMode != .prefer { components.queryItems = [URLQueryItem(name: "sslmode", value: tlsMode.rawValue)] }
        }
        return components.string ?? ""
    }

    private static func mysqlMode(_ value: String) -> TLSMode? {
        let value = value.uppercased().replacingOccurrences(of: "-", with: "_")
        if let mode = mysqlModes.first(where: { $0.value == value })?.key { return mode }
        return value == "ALLOW" ? .prefer : TLSMode(rawValue: value.lowercased().replacingOccurrences(of: "_", with: "-"))
    }
}

public extension SavedConnection {
    var url: String {
        ConnectionURL(self).string
    }

    mutating func apply(_ url: ConnectionURL) {
        engine = url.engine
        host = url.host
        port = url.port
        user = url.user
        database = url.database
        path = url.path
        tls.mode = url.tlsMode
    }
}
