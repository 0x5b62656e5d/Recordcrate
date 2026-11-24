import Testing
@testable import RecordcrateKit

struct FuzzyMatchTests {
    private func rank(_ query: String, _ texts: [String]) -> [String] {
        texts.compactMap { text in FuzzyMatch(query, in: text).map { (text, $0.score) } }.sorted { $0.1 > $1.1 }.map(\.0)
    }

    @Test func ranksPrefixesThenWordsThenInnerMatches() {
        #expect(rank("user", ["superuser", "app_users", "users", "user", "orders"]) == ["user", "users", "app_users", "superuser"])
    }

    @Test func matchesInitials() {
        #expect(FuzzyMatch("oi", in: "order_items")?.indices == [0, 6])
        #expect(FuzzyMatch("rs", in: "Run Statement")?.indices == [0, 4])
        #expect(FuzzyMatch("pU", in: "parentUser")?.indices == [0, 6])
    }

    @Test func fallsBackToAnyOrderedLetters() {
        #expect(FuzzyMatch("odr", in: "orders")?.indices == [0, 2, 4])
        #expect(FuzzyMatch("ab", in: "ac_b_a") != nil)
        #expect(FuzzyMatch("ba", in: "ab") == nil)
    }

    @Test func matchesEveryTerm() {
        #expect(FuzzyMatch("audit ev", in: "audit.events")?.indices == [0, 1, 2, 3, 4, 6, 7])
        #expect(FuzzyMatch("audit x", in: "audit.events") == nil)
        #expect(FuzzyMatch("", in: "anything") != nil)
    }
}
