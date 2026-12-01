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

    @Test(arguments: [
        "postgresql://postgresql://u:p@db.example.com:5432/shop",
        "postgresql://localhost:5432/postgresql://u:p@db.example.com:5432/shop",
        "  postgresql://u:p@db.example.com:5432/shop",
    ])
    func keepsOnlyTheLastPastedURL(text: String) {
        #expect(ConnectionURL.lastURL(in: text) == "postgresql://u:p@db.example.com:5432/shop")
    }

    @Test func leavesTextWithoutAURLAlone() {
        #expect(ConnectionURL.lastURL(in: "/tmp/scratch.db") == "/tmp/scratch.db")
    }

    @Test func parsesCockroachDB() throws {
        let url = try #require(ConnectionURL("cockroachdb://root@db.example.com:26257/defaultdb?sslmode=disable"))

        #expect(url.engine == "cockroachdb")
        #expect(url.user == "root")
        #expect(url.password == nil)
        #expect(url.host == "db.example.com")
        #expect(url.port == 26257)
        #expect(url.database == "defaultdb")
        #expect(url.tlsMode == .disable)
        #expect(try #require(ConnectionURL("cockroachdb://localhost")).tlsMode == .prefer)
    }

    @Test func keepsPostgresSchemesOnTheCockroachDBPort() throws {
        #expect(try #require(ConnectionURL("postgresql://root@db.example.com:26257/defaultdb")).engine == "postgres")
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

    @Test(arguments: [("clickhouse", TLSMode.disable), ("clickhouses", .require), ("clickhouse+https", .require)])
    func parsesClickHouse(scheme: String, mode: TLSMode) throws {
        let url = try #require(ConnectionURL("\(scheme)://default:p%40ss@ch.example.com:8443/analytics"))

        #expect(url.engine == "clickhouse")
        #expect(url.user == "default")
        #expect(url.password == "p@ss")
        #expect(url.host == "ch.example.com")
        #expect(url.port == 8443)
        #expect(url.database == "analytics")
        #expect(url.tlsMode == mode)
        #expect(try #require(ConnectionURL("\(scheme)://localhost")).port == nil)
    }

    @Test func parsesWebURLsForClickHouse() throws {
        let railway = try #require(ConnectionURL("https://user:pass@ch.up.railway.app:443/railway", engine: "clickhouse"))
        #expect(railway.engine == "clickhouse")
        #expect(railway.user == "user")
        #expect(railway.password == "pass")
        #expect(railway.host == "ch.up.railway.app")
        #expect(railway.port == 443)
        #expect(railway.database == "railway")
        #expect(railway.tlsMode == .require)

        let plain = try #require(ConnectionURL("http://ch.example.com", engine: "clickhouse"))
        #expect(plain.port == 80)
        #expect(plain.database == "")
        #expect(plain.tlsMode == .disable)
        #expect(try #require(ConnectionURL("https://ch.example.com/db", engine: "clickhouse")).port == 443)

        #expect(ConnectionURL("https://user:pass@ch.up.railway.app:443/railway") == nil)
        #expect(ConnectionURL("https://user:pass@ch.up.railway.app:443/railway", engine: "postgres") == nil)
        #expect(ConnectionURL("http://ch.example.com", engine: "postgres") == nil)
    }

    @Test func parsesSearchEngines() throws {
        let url = try #require(ConnectionURL("elasticsearch://elastic:pa%40ss@localhost:9200"))
        #expect(url.engine == "elasticsearch")
        #expect(url.user == "elastic")
        #expect(url.password == "pa@ss")
        #expect(url.host == "localhost")
        #expect(url.port == 9200)
        #expect(url.tlsMode == .disable)
        #expect(try #require(ConnectionURL("opensearch://search.example.com?sslmode=require")).tlsMode == .require)
        #expect(try #require(ConnectionURL("opensearch://search.example.com")).port == nil)
    }

    @Test func parsesWebURLsForSearchEngines() throws {
        let cloud = try #require(ConnectionURL("https://elastic:secret@abc.es.example.io", engine: "opensearch"))
        #expect(cloud.engine == "opensearch")
        #expect(cloud.user == "elastic")
        #expect(cloud.password == "secret")
        #expect(cloud.port == 443)
        #expect(cloud.tlsMode == .require)

        let local = try #require(ConnectionURL("http://localhost:9200"))
        #expect(local.engine == "elasticsearch")
        #expect(local.port == 9200)
        #expect(local.tlsMode == .disable)
        #expect(try #require(ConnectionURL("http://localhost:9200", engine: "postgres")).engine == "elasticsearch")
        #expect(try #require(ConnectionURL("https://localhost:9200", engine: "clickhouse")).engine == "clickhouse")
        #expect(ConnectionURL("http://localhost:8080") == nil)
    }

    @Test(arguments: ["mysql", "mariadb"])
    func parsesMySQL(scheme: String) throws {
        let url = try #require(ConnectionURL("\(scheme)://ro%40ot:p%40ss%3Aw%2F0rd@db.example.com:59118/railway?ssl-mode=REQUIRED"))

        #expect(url.engine == scheme)
        #expect(url.user == "ro@ot")
        #expect(url.password == "p@ss:w/0rd")
        #expect(url.host == "db.example.com")
        #expect(url.port == 59118)
        #expect(url.database == "railway")
        #expect(url.tlsMode == .require)

        let bare = try #require(ConnectionURL("\(scheme)://localhost"))
        #expect(bare.port == nil)
        #expect(bare.database == "")
        #expect(bare.tlsMode == .prefer)
    }

    @Test(arguments: [
        ("?ssl-mode=DISABLED", TLSMode.disable),
        ("?ssl-mode=PREFERRED", .prefer),
        ("?ssl-mode=required", .require),
        ("?ssl-mode=VERIFY_CA", .verifyCA),
        ("?ssl-mode=VERIFY_IDENTITY", .verifyFull),
        ("?sslmode=disable", .disable),
        ("?sslmode=allow", .prefer),
        ("?sslmode=require", .require),
        ("?sslmode=verify-ca", .verifyCA),
        ("?sslmode=verify-full", .verifyFull),
        ("?ssl-mode=bogus", .prefer),
        ("", .prefer),
    ])
    func mapsMySQLSSLMode(query: String, mode: TLSMode) throws {
        #expect(try #require(ConnectionURL("mysql://localhost/db\(query)")).tlsMode == mode)
    }

    @Test(arguments: ["sqlserver", "mssql"])
    func parsesSQLServer(scheme: String) throws {
        let url = try #require(ConnectionURL("\(scheme)://sa:p%23ss%21@db.example.com:14330/shop?encrypt=true"))

        #expect(url.engine == "mssql")
        #expect(url.user == "sa")
        #expect(url.password == "p#ss!")
        #expect(url.host == "db.example.com")
        #expect(url.port == 14330)
        #expect(url.database == "shop")
        #expect(url.tlsMode == .require)

        let bare = try #require(ConnectionURL("\(scheme)://localhost"))
        #expect(bare.port == nil)
        #expect(bare.database == "")
        #expect(bare.tlsMode == .prefer)
    }

    @Test func parsesOracle() throws {
        let url = try #require(ConnectionURL("oracle://scott:t%40ger@db.example.com:1521/FREEPDB1"))

        #expect(url.engine == "oracle")
        #expect(url.user == "scott")
        #expect(url.password == "t@ger")
        #expect(url.host == "db.example.com")
        #expect(url.port == 1521)
        #expect(url.database == "FREEPDB1")
        #expect(url.tlsMode == .disable)
        #expect(try #require(ConnectionURL("oracle://db.example.com/x?sslmode=require")).tlsMode == .require)
    }

    @Test(arguments: [
        ("?encrypt=false", TLSMode.disable),
        ("?encrypt=true", .require),
        ("?Encrypt=True", .require),
        ("?encrypt=true&trustServerCertificate=false", .verifyFull),
        ("?encrypt=true&trustServerCertificate=true", .require),
        ("?encrypt=maybe", .prefer),
        ("", .prefer),
    ])
    func mapsSQLServerEncrypt(query: String, mode: TLSMode) throws {
        #expect(try #require(ConnectionURL("sqlserver://localhost/db\(query)")).tlsMode == mode)
    }

    @Test func parsesADOConnectionStrings() throws {
        let url = try #require(ConnectionURL("Server=tcp:db.example.com,14330;Database=shop;User Id=sa;Password=\"p;a\"\"ss\";Encrypt=True;TrustServerCertificate=True;"))
        #expect(url.engine == "mssql")
        #expect(url.host == "db.example.com")
        #expect(url.port == 14330)
        #expect(url.database == "shop")
        #expect(url.user == "sa")
        #expect(url.password == "p;a\"ss")
        #expect(url.tlsMode == .require)

        let classic = try #require(ConnectionURL("Data Source=sql01\\prod; Initial Catalog = billing ; UID=app; PWD={x}}y}; Encrypt=no"))
        #expect(classic.host == "sql01\\prod")
        #expect(classic.port == nil)
        #expect(classic.database == "billing")
        #expect(classic.user == "app")
        #expect(classic.password == "x}y")
        #expect(classic.tlsMode == .disable)

        #expect(ConnectionURL("Database=shop;User Id=sa") == nil)
    }

    @Test func parsesMongoDBSRV() throws {
        let url = try #require(ConnectionURL("mongodb+srv://ad%40min:p%40ss@cluster0.abc.mongodb.net/shop?retryWrites=true&w=majority&appName=Cluster0"))

        #expect(url.engine == "mongodb")
        #expect(url.user == "ad@min")
        #expect(url.password == "p@ss")
        #expect(url.host == "cluster0.abc.mongodb.net")
        #expect(url.port == nil)
        #expect(url.database == "shop")
        #expect(url.tlsMode == .require)
        #expect(url.options == ["srv": "true", "retryWrites": "true", "w": "majority", "appName": "Cluster0"])
    }

    @Test func parsesMongoDBSeedLists() throws {
        let url = try #require(ConnectionURL("mongodb://root:pw@h1:27017,h2:27018/?replicaSet=rs0&authSource=other&tls=true&tlsCAFile=%2Fca.pem"))

        #expect(url.host == "h1:27017,h2:27018")
        #expect(url.port == nil)
        #expect(url.database == "")
        #expect(url.tlsMode == .require)
        #expect(url.options == ["replicaSet": "rs0", "authSource": "other"])
    }

    @Test(arguments: [
        ("mongodb://railway@db.example.com:27017", TLSMode.prefer),
        ("mongodb://db.example.com/app?ssl=false", .disable),
        ("mongodb://db.example.com/app?tls=true", .require),
        ("mongodb+srv://cluster0.abc.mongodb.net/?tls=false", .disable),
    ])
    func mapsMongoDBTLS(string: String, mode: TLSMode) throws {
        #expect(try #require(ConnectionURL(string)).tlsMode == mode)
    }

    @Test func parsesSQLite() {
        #expect(ConnectionURL("sqlite:///Users/me/notes%20book.db")?.path == "/Users/me/notes book.db")
        #expect(ConnectionURL("/tmp/notes.db")?.engine == "sqlite")
        #expect(ConnectionURL("/tmp/notes.db")?.path == "/tmp/notes.db")
    }

    @Test func parsesDuckDB() {
        #expect(ConnectionURL("duckdb:///Users/me/sales%202026.duckdb")?.path == "/Users/me/sales 2026.duckdb")
        #expect(ConnectionURL("duckdb:///Users/me/sales.db")?.engine == "duckdb")
        #expect(ConnectionURL("/tmp/sales.duckdb")?.engine == "duckdb")
        #expect(ConnectionURL("/tmp/sales.DDB")?.engine == "duckdb")
        #expect(ConnectionURL("/tmp/notes.sqlite")?.engine == "sqlite")
        #expect(ConnectionURL("duckdb://relative.duckdb") == nil)

        var duckdb = SavedConnection(engine: "duckdb")
        duckdb.path = "/Users/me/sales 2026.duckdb"
        #expect(duckdb.url == "duckdb:///Users/me/sales%202026.duckdb")
    }

    @Test(arguments: ["db2://localhost/db", "not a url", "sqlite://relative.db", ""])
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

        var mysql = SavedConnection(engine: "mysql")
        mysql.host = "db.example.com"
        mysql.port = 3307
        mysql.user = "root"
        mysql.database = "shop"
        mysql.tls.mode = .verifyFull
        #expect(mysql.url == "mysql://root@db.example.com:3307/shop?ssl-mode=VERIFY_IDENTITY")

        var mariadb = SavedConnection(engine: "mariadb")
        mariadb.host = "maria"
        mariadb.user = "railway"
        mariadb.tls.mode = .prefer
        #expect(mariadb.url == "mariadb://railway@maria")

        var clickhouse = SavedConnection(engine: "clickhouse")
        clickhouse.host = "ch.example.com"
        clickhouse.port = 443
        clickhouse.user = "default"
        clickhouse.database = "railway"
        clickhouse.tls.mode = .verifyFull
        #expect(clickhouse.url == "clickhouses://default@ch.example.com:443/railway")
        clickhouse.tls.mode = .disable
        #expect(clickhouse.url == "clickhouse://default@ch.example.com:443/railway")

        var mssql = SavedConnection(engine: "mssql")
        mssql.host = "sql.example.com"
        mssql.port = 1433
        mssql.user = "sa"
        mssql.database = "master"
        mssql.tls.mode = .require
        #expect(mssql.url == "sqlserver://sa@sql.example.com:1433/master?encrypt=true")
        mssql.tls.mode = .disable
        #expect(mssql.url == "sqlserver://sa@sql.example.com:1433/master?encrypt=false")

        var mongo = SavedConnection(engine: "mongodb")
        mongo.host = "db.example.com"
        mongo.port = 27017
        mongo.user = "root"
        mongo.database = "app"
        mongo.tls.mode = .prefer
        mongo.options = ["authSource": "admin"]
        #expect(mongo.url == "mongodb://root@db.example.com:27017/app?authSource=admin")
        mongo.options = ["srv": "true"]
        mongo.port = nil
        mongo.tls.mode = .require
        #expect(mongo.url == "mongodb+srv://root@db.example.com/app")
        mongo.options = [:]
        mongo.database = ""
        mongo.tls.mode = .disable
        #expect(mongo.url == "mongodb://root@db.example.com/?tls=false")

        var sqlite = SavedConnection(engine: "sqlite")
        sqlite.path = "/Users/me/notes book.db"
        #expect(sqlite.url == "sqlite:///Users/me/notes%20book.db")
    }

    @Test(arguments: [
        ("postgres://admin@db.example.com:6543/shop?sslmode=verify-ca", "postgres"),
        ("mysql://root@db.example.com:3306/shop?ssl-mode=VERIFY_CA", "mysql"),
        ("mariadb://railway@db.example.com/railway?ssl-mode=DISABLED", "mariadb"),
        ("cockroachdb://root@db.example.com:26257/defaultdb?sslmode=disable", "cockroachdb"),
        ("yugabytedb://yugabyte@db.example.com:5433/yugabyte?sslmode=require", "yugabytedb"),
        ("tidb://root@db.example.com:4000/test", "tidb"),
        ("clickhouse://default@ch.example.com:8123/analytics", "clickhouse"),
        ("clickhouses://default@ch.example.com:8443/analytics", "clickhouse"),
        ("sqlserver://sa@sql.example.com:1433/master?encrypt=true", "mssql"),
        ("sqlserver://sa@sql.example.com/master?encrypt=true&trustServerCertificate=false", "mssql"),
        ("mongodb://root@db.example.com:27017/app?authSource=admin", "mongodb"),
        ("mongodb+srv://ada@cluster0.abc.mongodb.net/shop?appName=Cluster0&retryWrites=true", "mongodb"),
        ("mongodb://root@h1:27017,h2:27018/?replicaSet=rs0&tls=true", "mongodb"),
        ("mongodb://root@db.example.com/app?tls=false", "mongodb"),
        ("oracle://recordcrate@db.example.com:1521/FREEPDB1", "oracle"),
        ("oracle://system@db.example.com:2484/ORCLPDB1?sslmode=verify-full", "oracle"),
        ("elasticsearch://elastic@localhost:9200", "elasticsearch"),
        ("opensearch://admin@search.example.com:9200?sslmode=verify-full", "opensearch"),
    ])
    func roundTripsThroughSavedConnections(string: String, engine: String) throws {
        var connection = SavedConnection(engine: "sqlite")
        connection.apply(try #require(ConnectionURL(string)))

        #expect(connection.engine == engine)
        #expect(connection.url == string)
    }
}
