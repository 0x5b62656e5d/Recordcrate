import Foundation
import Observation
import RecordcrateKit

@Observable final class QueryTab: Identifiable {
    let id: Node
    let number: Int
    let session: String
    var database: String

    @ObservationIgnored let editor: Editor
    @ObservationIgnored private let process: DriverProcess

    init(connection: UUID, database: String, number: Int, dialect: Dialect, process: DriverProcess) {
        let session = UUID()
        id = .query(connection, session)
        self.session = session.uuidString
        self.number = number
        self.database = database
        self.process = process
        editor = Editor(dialect: dialect)
    }

    var name: String {
        "Query \(number)"
    }

    var ref: DatabaseRef {
        DatabaseRef(connection: id.connection, database: database)
    }

    func endSession() {
        Task { [process, session] in try? await process.endSession(session) }
    }
}
