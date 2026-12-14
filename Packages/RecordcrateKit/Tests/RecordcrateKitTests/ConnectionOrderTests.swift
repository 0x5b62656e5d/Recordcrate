import Foundation
import Testing
@testable import RecordcrateKit

struct ConnectionOrderTests {
    private func connections(_ spec: String) -> [SavedConnection] {
        spec.split(separator: " ").map { word in
            let parts = word.split(separator: "/")
            var connection = SavedConnection(engine: "sqlite")
            connection.name = String(parts.last ?? "")
            connection.folder = parts.count == 2 ? String(parts[0]) : nil
            return connection
        }
    }

    private func spec(_ connections: [SavedConnection]) -> String {
        connections.map { connection in connection.folder.map { "\($0)/\(connection.name)" } ?? connection.name }.joined(separator: " ")
    }

    private func id(_ name: String, in connections: [SavedConnection]) -> UUID {
        connections.first { $0.name == name }?.id ?? UUID()
    }

    @Test func groupsAFolderAtItsFirstConnection() {
        #expect(spec(connections("a x/b c x/d y/e f y/g").groupedByFolder()) == "a x/b x/d c y/e y/g f")
    }

    @Test func reordersOutsideFolders() {
        var all = connections("a b c d")
        all.move([id("d", in: all)], to: nil, before: id("b", in: all))
        #expect(spec(all) == "a d b c")

        all.move([id("a", in: all)], to: nil)
        #expect(spec(all) == "d b c a")
    }

    @Test func movesIntoAFolder() {
        var all = connections("a x/b x/c d")
        all.move([id("d", in: all)], to: "x", before: id("c", in: all))
        #expect(spec(all) == "a x/b x/d x/c")

        all.move([id("a", in: all)], to: "x")
        #expect(spec(all) == "x/b x/d x/c x/a")
    }

    @Test func movesOutOfAFolder() {
        var all = connections("x/a x/b c")
        all.move([id("b", in: all)], to: nil, before: id("a", in: all))
        #expect(spec(all) == "b x/a c")

        all.move([id("a", in: all)], to: nil)
        #expect(spec(all) == "b c a")
    }

    @Test func startsANewFolderInPlace() {
        var all = connections("a b c")
        all.move([id("b", in: all)], to: "x")
        #expect(spec(all) == "a x/b c")
    }

    @Test func keepsItsPlaceWhenDroppedOnItself() {
        var all = connections("a x/b x/c d")
        all.move([id("b", in: all)], to: "x", before: id("c", in: all))
        #expect(spec(all) == "a x/b x/c d")
    }

    @Test func movesAWholeFolder() {
        var all = connections("a x/b x/c d y/e")
        all.moveFolder("x", before: id("e", in: all))
        #expect(spec(all) == "a d x/b x/c y/e")

        all.moveFolder("y", before: id("a", in: all))
        #expect(spec(all) == "y/e a d x/b x/c")

        all.moveFolder("y")
        #expect(spec(all) == "a d x/b x/c y/e")
    }

    @Test func ignoresWhatIsNotThere() {
        var all = connections("a x/b")
        all.move([UUID()], to: "x")
        all.moveFolder("z")
        #expect(spec(all) == "a x/b")
    }
}
