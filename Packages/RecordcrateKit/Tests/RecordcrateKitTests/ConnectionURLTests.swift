import Foundation
import Testing
@testable import RecordcrateKit

struct ConnectionURLTests {
    @Test func parsesPostgresWithPercentEncodedCredentials() throws {
        let url = try #require(ConnectionURL("postgresql://ad%40min:p%40ss%3Aw%2F0rd@db.example.com:6543/shop?sslmode=verify-full"))

        #expect(url.engine == "postgres")
        #expect(url.user == "ad@min")
        #expect(url.password == "p@ss:w/0rd")
        #expect(url.host == "db.example.com")
        #expect(url.port == 6543)
        #expect(url.database == "shop")
        #expect(url.tlsMode == .verifyFull)
    }

    @Test(arguments: [
        ("?sslmode=disable", TLSMode.disable),
        ("?sslmode=allow", .prefer),
        ("?sslmode=prefer", .prefer),
        ("?sslmode=require", .require),
        ("?sslmode=verify-ca", .verifyCA),
        ("?sslmode=verify-full", .verifyFull),
        ("", .prefer),
    ])
    func mapsSSLMode(query: String, mode: TLSMode) throws {
        #expect(try #require(ConnectionURL("postgres://localhost/db\(query)")).tlsMode == mode)
    }

    @Test func parsesRedis() throws {
        let secure = try #require(ConnectionURL("rediss://default:s%2Fecret@cache.example.com:6380/3"))
        #expect(secure.engine == "redis")
        #expect(secure.user == "default")
        #expect(secure.password == "s/ecret")
        #expect(secure.port == 6380)
        #expect(secure.database == "db3")
        #expect(secure.tlsMode == .require)

        let plain = try #require(ConnectionURL("redis://:secret@localhost"))
        #expect(plain.user == "")
        #expect(plain.password == "secret")
        #expect(plain.port == nil)
        #expect(plain.database == "")
        #expect(plain.tlsMode == .disable)
    }

    @Test func parsesSQLite() {
        #expect(ConnectionURL("sqlite:///Users/me/notes%20book.db")?.path == "/Users/me/notes book.db")
        #expect(ConnectionURL("/tmp/notes.db")?.engine == "sqlite")
        #expect(ConnectionURL("/tmp/notes.db")?.path == "/tmp/notes.db")
    }

    @Test(arguments: ["mysql://localhost/db", "not a url", "sqlite://relative.db", ""])
    func rejectsUnsupportedURLs(string: String) {
        #expect(ConnectionURL(string) == nil)
    }

    @Test func formatsWithoutThePassword() {
        var postgres = SavedConnection(engine: "postgres")
        postgres.host = "db.example.com"
        postgres.port = 6543
        postgres.user = "me@corp"
        postgres.database = "shop"
        postgres.tls.mode = .require
        #expect(postgres.url == "postgres://me%40corp@db.example.com:6543/shop?sslmode=require")

        var redis = SavedConnection(engine: "redis")
        redis.host = "cache"
        redis.user = "default"
        redis.database = "db3"
        redis.tls.mode = .verifyFull
        #expect(redis.url == "rediss://default@cache/3")

        var sqlite = SavedConnection(engine: "sqlite")
        sqlite.path = "/Users/me/notes book.db"
        #expect(sqlite.url == "sqlite:///Users/me/notes%20book.db")
    }

    @Test func roundTripsThroughSavedConnections() throws {
        let string = "postgres://admin@db.example.com:6543/shop?sslmode=verify-ca"
        var connection = SavedConnection(engine: "sqlite")
        connection.apply(try #require(ConnectionURL(string)))

        #expect(connection.engine == "postgres")
        #expect(connection.url == string)
    }
}
