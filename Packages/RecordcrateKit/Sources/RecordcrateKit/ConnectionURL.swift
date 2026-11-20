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

    public init?(_ string: String) {
        let string = string.trimmingCharacters(in: .whitespacesAndNewlines)
        if string.hasPrefix("/") || string.lowercased().hasPrefix("sqlite://") {
            let path = string.hasPrefix("/") ? string : String(string.dropFirst("sqlite://".count)).removingPercentEncoding ?? ""
            guard path.hasPrefix("/") else { return nil }
            engine = "sqlite"
            self.path = path
            return
        }

        guard let components = URLComponents(string: string), let scheme = components.scheme?.lowercased() else { return nil }
        switch scheme {
        case "postgres", "postgresql":
            engine = "postgres"
            database = String(components.path.dropFirst())
            let sslmode = components.queryItems?.first { $0.name == "sslmode" }?.value
            tlsMode = sslmode == "allow" ? .prefer : sslmode.flatMap(TLSMode.init(rawValue:)) ?? .prefer
        case "redis", "rediss":
            engine = "redis"
            database = Int(components.path.dropFirst()).map { "db\($0)" } ?? ""
            tlsMode = scheme == "rediss" ? .require : .disable
        default:
            return nil
        }
        host = components.host ?? ""
        port = components.port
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
        } else {
            components.scheme = engine
            if !database.isEmpty { components.path = "/" + database }
            if tlsMode != .prefer { components.queryItems = [URLQueryItem(name: "sslmode", value: tlsMode.rawValue)] }
        }
        return components.string ?? ""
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
