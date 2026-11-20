import AppKit
import Observation
import RecordcrateKit

@Observable final class Tab: Identifiable {
    static let pageSize = 100

    let id: Node
    let kind: DatabaseObject.Kind?
    var page: Page?
    var isLoading = false
    var error: String?
    var duration: Duration?

    @ObservationIgnored var scroll = CGPoint.zero
    @ObservationIgnored private let process: DriverProcess

    init(id: Node, kind: DatabaseObject.Kind?, process: DriverProcess) {
        self.id = id
        self.kind = kind
        self.process = process
    }

    var name: String {
        if case .object(_, _, _, let name) = id { name } else { id.database ?? "" }
    }

    var schema: String? {
        if case .object(_, _, let schema, _) = id { schema } else { nil }
    }

    var isKeys: Bool {
        if case .database = id { true } else { false }
    }

    func load() async {
        isLoading = true
        error = nil
        defer { isLoading = false }

        let request = BrowseRequest(database: id.database ?? "", schema: schema, object: isKeys ? nil : name, limit: Self.pageSize)
        let start = ContinuousClock.now
        do {
            page = try await process.browse(request)
            duration = .now - start
        } catch {
            self.error = error.localizedDescription
        }
    }
}
