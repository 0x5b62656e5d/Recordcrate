import Foundation
import Testing
@testable import RecordcrateKit

struct FavoritesTests {
    private let url = URL.temporaryDirectory.appending(path: "\(UUID().uuidString)/favorites.json")

    @Test func savesSortedAndReloads() {
        let favorites = Favorites(url: url)
        favorites.save(Favorite(name: "Users", statement: "select 1", dialect: .postgres, connection: nil))
        favorites.save(Favorite(name: "Orders", statement: "select 2", dialect: .postgres, connection: nil))
        var users = favorites.all[1]
        users.name = "All users"
        favorites.save(users)
        favorites.waitForWrites()

        #expect(Favorites(url: url).all.map(\.name) == ["All users", "Orders"])
        favorites.delete(users.id)
        favorites.waitForWrites()
        #expect(Favorites(url: url).all.map(\.name) == ["Orders"])
    }

    @Test func showsWhatFitsTheConnection() {
        let favorites = Favorites(url: url)
        let connection = UUID()
        favorites.save(Favorite(name: "Mine", statement: "select a", dialect: .postgres, connection: connection))
        favorites.save(Favorite(name: "Other", statement: "select b", dialect: .postgres, connection: UUID()))
        favorites.save(Favorite(name: "Shared", statement: "select c", dialect: .postgres, connection: nil))
        favorites.save(Favorite(name: "Mongo", statement: "db.c.find()", dialect: .mongo, connection: nil))

        #expect(favorites.search("", connection: connection, dialect: .postgres).map(\.name) == ["Mine", "Shared"])
        #expect(favorites.search("SELECT C", connection: connection, dialect: .postgres).map(\.name) == ["Shared"])
    }

    @Test func keepsAnUnreadableFile() throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("{".utf8).write(to: url)
        let favorites = Favorites(url: url)
        #expect(favorites.all.isEmpty)
        #expect(try Data(contentsOf: url.deletingPathExtension().appendingPathExtension("unreadable.json")) == Data("{".utf8))
    }
}
