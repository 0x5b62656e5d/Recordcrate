import Foundation
import Testing
@testable import RecordcrateKit

struct ConnectionStoreTests {
    private let store = ConnectionStore(url: FileManager.default.temporaryDirectory.appending(path: "\(UUID().uuidString)/connections.json"))

    @Test func loadsNothingBeforeTheFirstSave() throws {
        #expect(try store.load().isEmpty)
    }

    @Test(arguments: [("postgres", TLSMode.prefer), ("cockroachdb", .prefer), ("mysql", .prefer), ("mariadb", .prefer), ("mssql", .prefer), ("mongodb", .prefer), ("redis", .disable), ("sqlite", .disable)])
    func picksADefaultTLSMode(engine: String, mode: TLSMode) {
        #expect(SavedConnection(engine: engine).tls.mode == mode)
    }

    @Test func roundTripsConnections() throws {
        var postgres = SavedConnection(engine: "postgres")
        postgres.name = "local"
        postgres.host = "localhost"
        postgres.port = 5432
        postgres.user = "postgres"
        postgres.database = "omnivault"
        postgres.tls = TLS(mode: .verifyFull, caFile: "/etc/ca.pem")
        postgres.passwordPolicy = .ask
        postgres.safeMode = .confirmWrites
        postgres.ssh.enabled = true
        postgres.ssh.host = "bastion"
        postgres.ssh.auth = .key
        postgres.ssh.keyFile = "~/.ssh/id_ed25519"
        postgres.ssh.remotePort = 6432

        var sqlite = SavedConnection(engine: "sqlite")
        sqlite.name = "notes.db"
        sqlite.path = "/Users/me/notes.db"

        try store.save([postgres, sqlite])

        #expect(try store.load() == [postgres, sqlite])
    }

    @Test func decodesMissingSafeModeAndSSHAsOff() throws {
        let json = #"[{"id":"5E0B7C1A-1111-4E6B-9C1D-2F3A4B5C6D7E","name":"old","engine":"postgres","host":"db","user":"","database":"","path":"","tls":{"mode":"prefer"},"passwordPolicy":"keychain"}]"#
        try FileManager.default.createDirectory(at: store.url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(json.utf8).write(to: store.url)

        let connections = try store.load()

        #expect(connections.map(\.name) == ["old"])
        #expect(connections.first?.safeMode == .off)
        #expect(connections.first?.ssh == SavedConnection.SSH())
        #expect(connections.first?.ssh.enabled == false)
        #expect(connections.first?.options == [:])
        #expect(connections.first?.fields == [:])
    }

    @Test func roundTripsFieldsWithoutSecrets() throws {
        var d1 = SavedConnection(engine: "d1")
        d1.name = "cloudflare"
        d1.fields = ["account_id": "0123abcd"]
        d1.database = "shop"

        try store.save([d1])

        #expect(try store.load() == [d1])
        let saved = try String(contentsOf: store.url, encoding: .utf8)
        #expect(saved.contains("0123abcd"))
        #expect(!saved.contains("api_token"))
    }

    @Test func sendsFieldsWithSecretsOnlyWhenThereAreSome() {
        var connection = SavedConnection(engine: "d1")
        #expect(connection.connectParams(password: nil).fields == nil)

        connection.fields = ["account_id": "0123abcd", "region": ""]
        let params = connection.connectParams(password: nil, secrets: ["api_token": "secret", "unused": ""])

        #expect(params.fields == ["account_id": "0123abcd", "api_token": "secret"])
        #expect(params.password == nil)
    }

    @Test func sendsOptionsOnlyWhenThereAreSome() {
        var connection = SavedConnection(engine: "mongodb")
        #expect(connection.connectParams(password: nil).options == nil)

        connection.options = ["srv": "true"]
        #expect(connection.connectParams(password: nil).options == ["srv": "true"])
    }

    @Test func sendsReadOnlyOnlyInReadOnlySafeMode() {
        var connection = SavedConnection(engine: "postgres")
        #expect(!connection.connectParams(password: nil).readOnly)

        connection.safeMode = .confirmWrites
        #expect(!connection.connectParams(password: nil).readOnly)

        connection.safeMode = .readOnly
        #expect(connection.connectParams(password: nil).readOnly)
    }

    @Test func leavesEmptyFieldsOutOfConnectParams() {
        var sqlite = SavedConnection(engine: "sqlite")
        sqlite.path = "/tmp/a.db"

        let params = sqlite.connectParams(password: "")

        #expect(params.path == "/tmp/a.db")
        #expect(params.host == nil)
        #expect(params.password == nil)
    }
}
