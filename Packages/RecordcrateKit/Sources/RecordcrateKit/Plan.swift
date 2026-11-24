public nonisolated struct ExplainRequest: Encodable, Sendable {
    public var database: String
    public var session: String?
    public var queryId: String
    public var statement: String
    public var analyze: Bool

    public init(database: String, session: String?, queryId: String, statement: String, analyze: Bool) {
        self.database = database
        self.session = session
        self.queryId = queryId
        self.statement = statement
        self.analyze = analyze
    }
}

public nonisolated struct Plan: Decodable, Sendable {
    public struct Detail: Decodable, Hashable, Sendable {
        public let label: String
        public let value: String
    }

    public struct Node: Decodable, Sendable {
        public let title: String
        public let target: String?
        public let details: [Detail]
        public let cost: Double?
        public let rows: Double?
        public let actualRows: Double?
        public let time: Double?
        public let children: [Node]
    }

    // A node with its place in the tree and the share of the whole plan it accounts for itself.
    public struct Step: Identifiable, Sendable {
        public let id: Int
        public let depth: Int
        public let node: Node
        public let share: Double?

        public var estimateError: Double? {
            guard let rows = node.rows, let actual = node.actualRows else { return nil }
            let low = max(min(rows, actual), 1), high = max(rows, actual, 1)
            return high / low
        }
    }

    public let nodes: [Node]
    public let text: String

    public var isAnalyzed: Bool {
        steps.contains { $0.node.actualRows != nil || $0.node.time != nil }
    }

    public var steps: [Step] {
        let measure: (Node) -> Double? = hasTimes(nodes) ? { $0.time } : { $0.cost }
        // Some servers leave a step unmeasured, or measure it without the steps below it.
        func inclusive(_ node: Node) -> Double? {
            let below = node.children.compactMap(inclusive)
            return measure(node).map { max($0, below.reduce(0, +)) } ?? (below.isEmpty ? nil : below.reduce(0, +))
        }

        let total = nodes.compactMap(inclusive).reduce(0, +)
        var steps: [Step] = []
        func add(_ node: Node, depth: Int) {
            let own = inclusive(node).map { max($0 - node.children.compactMap(inclusive).reduce(0, +), 0) }
            steps.append(Step(id: steps.count, depth: depth, node: node, share: total > 0 ? own.map { min($0 / total, 1) } : nil))
            for child in node.children { add(child, depth: depth + 1) }
        }
        for node in nodes { add(node, depth: 0) }
        return steps
    }

    private func hasTimes(_ nodes: [Node]) -> Bool {
        nodes.contains { $0.time != nil || hasTimes($0.children) }
    }
}
