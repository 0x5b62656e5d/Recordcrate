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

    private static let adoHosts: Set<String> = ["server", "data source", "address", "addr", "network address"]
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
        if let ado = Self.ado(string) {
            self = ado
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
        case "sqlserver", "mssql":
            engine = "mssql"
            database = String(components.path.dropFirst())
            let items = components.queryItems ?? []
            let value = { (name: String) in items.first { $0.name.lowercased() == name.lowercased() }?.value }
            tlsMode = Self.sqlServerMode(encrypt: value("encrypt"), trust: value("trustServerCertificate"))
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
        } else if engine == "mssql" {
            components.scheme = "sqlserver"
            if !database.isEmpty { components.path = "/" + database }
            switch tlsMode {
            case .disable: components.queryItems = [URLQueryItem(name: "encrypt", value: "false")]
            case .prefer: break
            case .require, .verifyCA: components.queryItems = [URLQueryItem(name: "encrypt", value: "true")]
            case .verifyFull: components.queryItems = [URLQueryItem(name: "encrypt", value: "true"), URLQueryItem(name: "trustServerCertificate", value: "false")]
            }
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

    private static func sqlServerMode(encrypt: String?, trust: String?) -> TLSMode {
        guard let encrypt = encrypt?.lowercased() else { return .prefer }
        if ["false", "no", "optional"].contains(encrypt) { return .disable }
        guard ["true", "yes", "mandatory", "strict"].contains(encrypt) else { return .prefer }
        return ["false", "no"].contains(trust?.lowercased() ?? "") ? .verifyFull : .require
    }

    private static func ado(_ string: String) -> ConnectionURL? {
        var pairs: [String: String] = [:]
        var rest = Substring(string)
        while let equals = rest.firstIndex(of: "=") {
            if let semicolon = rest.firstIndex(of: ";"), semicolon < equals {
                rest = rest[rest.index(after: semicolon)...]
                continue
            }
            let key = rest[..<equals].trimmingCharacters(in: .whitespaces).lowercased()
            rest = rest[rest.index(after: equals)...].drop { $0.isWhitespace }
            var value = ""
            if let open = rest.first, ["'", "\"", "{"].contains(open) {
                let close: Character = open == "{" ? "}" : open
                rest = rest.dropFirst()
                while let character = rest.popFirst() {
                    if character != close {
                        value.append(character)
                    } else if rest.first == close {
                        value.append(rest.removeFirst())
                    } else {
                        break
                    }
                }
                rest = rest.drop { $0 != ";" }
            } else {
                let end = rest.firstIndex(of: ";") ?? rest.endIndex
                value = rest[..<end].trimmingCharacters(in: .whitespaces)
                rest = rest[end...]
            }
            rest = rest.drop { $0 == ";" || $0.isWhitespace }
            pairs[key] = value
        }

        guard let server = pairs.first(where: { adoHosts.contains($0.key) })?.value, !server.isEmpty else { return nil }
        var url = ConnectionURL(engine: "mssql")
        var address = server
        if address.lowercased().hasPrefix("tcp:") { address.removeFirst(4) }
        let parts = address.split(separator: ",", maxSplits: 1).map { $0.trimmingCharacters(in: .whitespaces) }
        url.host = parts[0]
        url.port = parts.count > 1 ? Int(parts[1]) : nil
        url.database = pairs["database"] ?? pairs["initial catalog"] ?? ""
        url.user = pairs["user id"] ?? pairs["uid"] ?? pairs["user"] ?? ""
        url.password = pairs["password"] ?? pairs["pwd"]
        url.tlsMode = sqlServerMode(encrypt: pairs["encrypt"], trust: pairs["trustservercertificate"])
        return url
    }

    private init(engine: String) {
        self.engine = engine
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
