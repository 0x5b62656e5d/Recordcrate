public nonisolated struct FuzzyMatch: Equatable, Sendable {
    public let score: Int
    public let indices: [Int]

    // Every space-separated term of the query has to match somewhere in the text.
    public init?(_ query: String, in text: String) {
        let characters = Array(text)
        let lowered = characters.map { Character($0.lowercased().first.map(String.init) ?? String($0)) }
        var score = 0
        var indices: Set<Int> = []
        for term in query.lowercased().split(separator: " ") {
            guard let match = Self.match(Array(term), characters, lowered) else { return nil }
            score += match.score
            indices.formUnion(match.indices)
        }
        self.score = score - characters.count
        self.indices = indices.sorted()
    }

    private static func match(_ term: [Character], _ text: [Character], _ lowered: [Character]) -> (score: Int, indices: [Int])? {
        let starts = lowered.indices.filter { lowered[$0...].starts(with: term) }
        if let start = starts.first(where: { isWordStart($0, text) }) ?? starts.first {
            let score = start == 0 ? 1_000 : isWordStart(start, text) ? 800 : 600
            return (score + (term.count == text.count ? 200 : 0), Array(start..<(start + term.count)))
        }

        var indices: [Int] = []
        var from = 0
        for character in term {
            let rest = lowered[from...].indices.filter { lowered[$0] == character }
            let next = rest.first { $0 == indices.last.map { $0 + 1 } } ?? rest.first { isWordStart($0, text) && term.count - indices.count <= text.count - $0 } ?? rest.first
            guard let index = next else { return subsequence(term, lowered) }
            indices.append(index)
            from = index + 1
        }
        return (300 + 20 * indices.count { isWordStart($0, text) }, indices)
    }

    private static func subsequence(_ term: [Character], _ lowered: [Character]) -> (score: Int, indices: [Int])? {
        var indices: [Int] = []
        for character in term {
            guard let index = lowered[(indices.last.map { $0 + 1 } ?? 0)...].firstIndex(of: character) else { return nil }
            indices.append(index)
        }
        return (200, indices)
    }

    private static func isWordStart(_ index: Int, _ text: [Character]) -> Bool {
        guard index > 0 else { return true }
        let previous = text[index - 1], current = text[index]
        return !previous.isLetter && !previous.isNumber || previous.isLowercase && current.isUppercase
    }
}
