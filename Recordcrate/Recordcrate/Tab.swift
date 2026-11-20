import AppKit
import Observation
import RecordcrateKit

enum Tab: Identifiable {
    case browse(BrowseTab)
    case query(QueryTab)

    var id: Node {
        switch self {
        case .browse(let tab): tab.id
        case .query(let tab): tab.id
        }
    }

    var name: String {
        switch self {
        case .browse(let tab): tab.name
        case .query(let tab): tab.name
        }
    }

    var ref: DatabaseRef? {
        switch self {
        case .browse(let tab): tab.id.database.map { DatabaseRef(connection: tab.id.connection, database: $0) }
        case .query(let tab): tab.ref
        }
    }
}

@Observable final class BrowseTab: Identifiable, GridSource {
    enum Mode {
        case data, json
    }

    static let pageSize = 100

    let id: Node
    let kind: DatabaseObject.Kind?
    var page: Page?
    var pages: [(token: String?, offset: Int)] = [(nil, 0)]
    var sort: Sort?
    var filter = ""
    var mode = Mode.data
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

    var columns: [Page.Column] {
        page?.columns ?? []
    }

    var rows: [[String?]] {
        page?.rows ?? []
    }

    var schema: String? {
        if case .object(_, _, let schema, _) = id { schema } else { nil }
    }

    var isKeys: Bool {
        if case .database = id { true } else { false }
    }

    var offset: Int {
        pages.last?.offset ?? 0
    }

    func load() async {
        isLoading = true
        error = nil
        defer { isLoading = false }

        let request = BrowseRequest(
            database: id.database ?? "",
            schema: schema,
            object: isKeys ? nil : name,
            sort: sort.map { [$0] } ?? [],
            filter: filter.isEmpty ? nil : filter,
            limit: Self.pageSize,
            page: pages.last?.token
        )
        let start = ContinuousClock.now
        do {
            page = try await process.browse(request)
            duration = .now - start
        } catch {
            self.error = error.localizedDescription
        }
    }

    func next() {
        guard let page, let token = page.nextPage, !isLoading else { return }
        pages.append((token, offset + page.rows.count))
        Task { await load() }
    }

    func back() {
        guard pages.count > 1, !isLoading else { return }
        pages.removeLast()
        Task { await load() }
    }

    func toggleSort(_ column: String) {
        guard !isKeys, !isLoading else { return }
        sort = switch sort {
        case let sort? where sort.column == column: sort.descending ? nil : Sort(column: column, descending: true)
        default: Sort(column: column, descending: false)
        }
        reload()
    }

    func reload() {
        guard !isLoading else { return }
        pages = [(nil, 0)]
        Task { await load() }
    }

    func refetch() {
        guard !isLoading else { return }
        Task { await load() }
    }
}
