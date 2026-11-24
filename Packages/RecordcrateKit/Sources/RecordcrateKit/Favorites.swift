import Foundation
import Observation

public nonisolated struct Favorite: Codable, Hashable, Identifiable, Sendable {
    public var id = UUID()
    public var name: String
    public var statement: String
    public var dialect: Dialect
    public var connection: UUID?

    public init(name: String, statement: String, dialect: Dialect, connection: UUID?) {
        self.name = name
        self.statement = statement
        self.dialect = dialect
        self.connection = connection
    }
}

@Observable public final class Favorites {
    public static let defaultURL = URL.applicationSupportDirectory.appending(path: "Recordcrate/favorites.json")

    public private(set) var all: [Favorite]

    @ObservationIgnored private let file: JSONFile<[Favorite]>

    public init(url: URL = defaultURL) {
        file = JSONFile(url)
        all = file.load() ?? []
    }

    public func save(_ favorite: Favorite) {
        if let index = all.firstIndex(where: { $0.id == favorite.id }) { all[index] = favorite } else { all.append(favorite) }
        all.sort { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        file.save(all)
    }

    public func delete(_ id: UUID) {
        all.removeAll { $0.id == id }
        file.save(all)
    }

    public func release(_ connection: UUID) {
        for index in all.indices where all[index].connection == connection { all[index].connection = nil }
        file.save(all)
    }

    // A favorite without a connection belongs to every connection that speaks its dialect.
    public func search(_ text: String, connection: UUID, dialect: Dialect) -> [Favorite] {
        all.filter { favorite in
            guard favorite.connection.map({ $0 == connection }) ?? (favorite.dialect == dialect) else { return false }
            return text.isEmpty || favorite.name.localizedCaseInsensitiveContains(text) || favorite.statement.localizedCaseInsensitiveContains(text)
        }
    }

    func waitForWrites() {
        file.waitForWrites()
    }
}
