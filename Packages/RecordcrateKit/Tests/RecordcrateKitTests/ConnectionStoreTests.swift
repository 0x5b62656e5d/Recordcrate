import Foundation
import Testing
@testable import RecordcrateKit

struct ConnectionStoreTests {
    private let store = ConnectionStore(url: FileManager.default.temporaryDirectory.appending(path: "\(UUID().uuidString)/connections.json"))

    @Test func loadsNothingBeforeTheFirstSave() throws {
        #expect(try store.load().isEmpty)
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

        var sqlite = SavedConnection(engine: "sqlite")
        sqlite.name = "notes.db"
        sqlite.path = "/Users/me/notes.db"

        try store.save([postgres, sqlite])

        #expect(try store.load() == [postgres, sqlite])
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
