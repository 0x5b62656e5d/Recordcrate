import AppKit
import JavaScriptCore
import RecordcrateKit
import os

struct TableKey: Hashable {
    let schema: String?
    let name: String

    init(schema: String?, name: String) {
        self.schema = schema
        self.name = name
    }

    init(_ table: Graph.Table) {
        self.init(schema: table.schema, name: table.name)
    }

    init(_ end: Graph.End) {
        self.init(schema: end.schema, name: end.table)
    }

    var id: String {
        schema.map { "\($0).\(name)" } ?? name
    }
}

struct GraphCard {
    static let width: CGFloat = 200
    static let header: CGFloat = 32
    static let row: CGFloat = 24

    let key: TableKey
    let kind: DatabaseObject.Kind
    let columns: [Graph.Column]
    let foreign: Set<String>
    let referenced: Set<String>
    let isStandIn: Bool
    var frame = CGRect.zero

    var size: CGSize {
        let title = isStandIn ? ceil((key.id as NSString).size(withAttributes: [.font: NSFont.boldSystemFont(ofSize: 12)]).width) + 24 : 0
        return CGSize(width: max(Self.width, title), height: Self.header + CGFloat(columns.count) * Self.row)
    }

    func row(_ column: String?) -> Int? {
        columns.firstIndex { $0.name == column }
    }

    func anchor(_ row: Int?) -> CGFloat {
        frame.minY + (row.map { Self.header + (CGFloat($0) + 0.5) * Self.row } ?? Self.header / 2)
    }

    func isKey(_ column: Graph.Column) -> Bool {
        column.primaryKey || foreign.contains(column.name) || referenced.contains(column.name)
    }
}

struct GraphLink {
    let edge: Graph.Edge
    let from: Int
    let to: Int
    let fromRow: Int?
    let toRow: Int?
    var points: [CGPoint] = []

    var bounds: CGRect {
        let xs = points.map(\.x), ys = points.map(\.y)
        return CGRect(x: xs.min() ?? 0, y: ys.min() ?? 0, width: (xs.max() ?? 0) - (xs.min() ?? 0), height: (ys.max() ?? 0) - (ys.min() ?? 0))
    }
}

struct Diagram {
    static let padding: CGFloat = 40
    private static let gap: CGFloat = 24

    var cards: [GraphCard] = []
    var links: [GraphLink] = []

    init() {}

    init(_ graph: Graph, focus: TableKey?, depth: Int, keysOnly: Bool) {
        var tables = graph.tables
        var edges = graph.edges
        if let focus {
            let reached = Self.around(focus, depth: depth, edges: edges)
            tables = tables.filter { reached.contains(TableKey($0)) }
            edges = edges.filter { reached.contains(TableKey($0.from)) && reached.contains(TableKey($0.to)) }
        }

        let foreign = Dictionary(grouping: edges, by: { TableKey($0.from) }).mapValues { Set($0.flatMap(\.from.columns)) }
        let referenced = Dictionary(grouping: edges, by: { TableKey($0.to) }).mapValues { Set($0.flatMap(\.to.columns)) }
        cards = tables.map { table in
            let key = TableKey(table)
            var card = GraphCard(key: key, kind: table.kind, columns: table.columns, foreign: foreign[key] ?? [], referenced: referenced[key] ?? [], isStandIn: table.columns.isEmpty)
            if keysOnly { card = GraphCard(key: key, kind: table.kind, columns: table.columns.filter(card.isKey), foreign: card.foreign, referenced: card.referenced, isStandIn: card.isStandIn) }
            return card
        }

        let index = Dictionary(cards.enumerated().map { ($1.key, $0) }) { first, _ in first }
        links = edges.compactMap { edge in
            guard let from = index[TableKey(edge.from)], let to = index[TableKey(edge.to)] else { return nil }
            return GraphLink(edge: edge, from: from, to: to, fromRow: cards[from].row(edge.from.columns.first), toRow: cards[to].row(edge.to.columns.first))
        }
    }

    var size: CGSize {
        let frames = cards.map(\.frame) + links.map(\.bounds)
        return CGSize(width: (frames.map(\.maxX).max() ?? 0) + Self.padding, height: (frames.map(\.maxY).max() ?? 0) + Self.padding)
    }

    var contentBounds: CGRect {
        cards.map(\.frame).reduce(nil) { $0?.union($1) ?? $1 }?.insetBy(dx: -Self.padding, dy: -Self.padding) ?? .zero
    }

    func neighbors(of card: Int) -> Set<Int> {
        Set(links.flatMap { $0.from == card ? [$0.to] : $0.to == card ? [$0.from] : [] }).union([card])
    }

    func describe(_ link: GraphLink) -> String {
        let edge = link.edge
        let target = edge.to.schema == edge.from.schema ? edge.to.table : TableKey(edge.to).id
        let columns = edge.to.columns.count == 1 ? edge.to.columns[0] : "(\(edge.to.columns.joined(separator: ", ")))"
        let source = edge.from.columns.count == 1 ? edge.from.columns[0] : "(\(edge.from.columns.joined(separator: ", ")))"
        let cardinality = (edge.unique ? "one to one" : "many to one") + (edge.nullable ? ", optional" : "")
        let delete = edge.onDelete == "no action" ? "" : " · on delete \(edge.onDelete)"
        return "\(source) → \(target).\(columns) · \(cardinality)\(delete)"
    }

    mutating func move(_ card: Int, to origin: CGPoint) {
        cards[card].frame.origin = origin
        for index in links.indices where links[index].from == card || links[index].to == card { route(index) }
    }

    mutating func route(_ index: Int) {
        let link = links[index]
        let a = cards[link.from].frame, b = cards[link.to].frame
        let start = cards[link.from].anchor(link.fromRow), end = cards[link.to].anchor(link.toRow)

        if link.from == link.to {
            let x = a.maxX + Self.gap
            links[index].points = [CGPoint(x: a.maxX, y: start), CGPoint(x: x, y: start), CGPoint(x: x, y: end), CGPoint(x: a.maxX, y: end)]
        } else if b.minX - a.maxX >= Self.gap {
            let x = (a.maxX + b.minX) / 2
            links[index].points = [CGPoint(x: a.maxX, y: start), CGPoint(x: x, y: start), CGPoint(x: x, y: end), CGPoint(x: b.minX, y: end)]
        } else if a.minX - b.maxX >= Self.gap {
            let x = (b.maxX + a.minX) / 2
            links[index].points = [CGPoint(x: a.minX, y: start), CGPoint(x: x, y: start), CGPoint(x: x, y: end), CGPoint(x: b.maxX, y: end)]
        } else {
            let x = max(a.maxX, b.maxX) + Self.gap
            links[index].points = [CGPoint(x: a.maxX, y: start), CGPoint(x: x, y: start), CGPoint(x: x, y: end), CGPoint(x: b.maxX, y: end)]
        }
    }

    private static func around(_ focus: TableKey, depth: Int, edges: [Graph.Edge]) -> Set<TableKey> {
        var reached: Set<TableKey> = [focus]
        var frontier = reached
        for _ in 0..<depth {
            frontier = Set(edges.flatMap { edge -> [TableKey] in
                let from = TableKey(edge.from), to = TableKey(edge.to)
                return frontier.contains(from) ? [to] : frontier.contains(to) ? [from] : []
            }).subtracting(reached)
            reached.formUnion(frontier)
        }
        return reached
    }
}

enum GraphLayout {
    private static let simplePlacement = 150
    private static let options = [
        "elk.algorithm": "layered",
        "elk.direction": "RIGHT",
        "elk.edgeRouting": "ORTHOGONAL",
        "elk.layered.spacing.nodeNodeBetweenLayers": "72",
        "elk.spacing.nodeNode": "40",
        "elk.layered.spacing.edgeNodeBetweenLayers": "24",
        "elk.spacing.edgeEdge": "12",
        "elk.separateConnectedComponents": "true",
        "elk.spacing.componentComponent": "60",
        "elk.padding": "[top=\(Diagram.padding),left=\(Diagram.padding),bottom=\(Diagram.padding),right=\(Diagram.padding)]",
    ]

    static func run(_ diagram: Diagram, fixed: [String: CGPoint]) async throws -> Diagram {
        var diagram = diagram
        guard !diagram.cards.isEmpty else { return diagram }

        let edges = diagram.links.enumerated().compactMap(edge)
        let used = Set(edges.flatMap { $0.sources + $0.targets })
        // Network simplex places nodes best but takes seconds past a hundred or so tables.
        let placement = diagram.cards.count > simplePlacement ? "SIMPLE" : "NETWORK_SIMPLEX"
        let input = ElkNode(id: "root", layoutOptions: options.merging(["elk.layered.nodePlacement.strategy": placement]) { $1 }, children: diagram.cards.enumerated().map { node($0, $1, used: used) }, edges: edges)
        let output = try await ElkEngine.shared.layout(String(decoding: JSONEncoder().encode(input), as: UTF8.self))
        let result = try JSONDecoder().decode(ElkNode.self, from: Data(output.utf8))

        for child in result.children ?? [] {
            guard let index = Int(child.id.dropFirst()) else { continue }
            diagram.cards[index].frame = CGRect(origin: CGPoint(x: child.x ?? 0, y: child.y ?? 0), size: diagram.cards[index].size)
        }
        for edge in result.edges ?? [] {
            guard let index = Int(edge.id.dropFirst()), let section = edge.sections?.first else { continue }
            diagram.links[index].points = ([section.startPoint] + (section.bendPoints ?? []) + [section.endPoint]).map { CGPoint(x: $0.x, y: $0.y) }
        }
        for index in diagram.links.indices where diagram.links[index].from == diagram.links[index].to { diagram.route(index) }
        for (index, card) in diagram.cards.enumerated() {
            if let origin = fixed[card.key.id] { diagram.move(index, to: origin) }
        }
        return diagram
    }

    private static func node(_ index: Int, _ card: GraphCard, used: Set<String>) -> ElkNode {
        let ports = (-1..<card.columns.count).flatMap { row in
            let y = card.anchor(row) - card.frame.minY
            return [
                ElkPort(id: "p\(index)_\(row)w", x: 0, y: y, layoutOptions: ["elk.port.side": "WEST"]),
                ElkPort(id: "p\(index)_\(row)e", x: card.size.width, y: y, layoutOptions: ["elk.port.side": "EAST"]),
            ].filter { used.contains($0.id) }
        }
        return ElkNode(id: "n\(index)", width: card.size.width, height: card.size.height, layoutOptions: ["elk.portConstraints": "FIXED_POS"], ports: ports)
    }

    private static func edge(_ index: Int, _ link: GraphLink) -> ElkEdge? {
        guard link.from != link.to else { return nil }
        return ElkEdge(id: "e\(index)", sources: ["p\(link.from)_\(link.fromRow ?? -1)e"], targets: ["p\(link.to)_\(link.toRow ?? -1)w"])
    }
}

private nonisolated struct ElkNode: Codable {
    var id: String
    var x: Double?
    var y: Double?
    var width: Double?
    var height: Double?
    var layoutOptions: [String: String]?
    var ports: [ElkPort]?
    var children: [ElkNode]?
    var edges: [ElkEdge]?
}

private nonisolated struct ElkPort: Codable {
    var id: String
    var x: Double
    var y: Double
    var width = 0.0
    var height = 0.0
    var layoutOptions: [String: String]?
}

private nonisolated struct ElkEdge: Codable {
    var id: String
    var sources: [String]
    var targets: [String]
    var sections: [ElkSection]?
}

private nonisolated struct ElkSection: Codable {
    var startPoint: ElkPoint
    var endPoint: ElkPoint
    var bendPoints: [ElkPoint]?
}

private nonisolated struct ElkPoint: Codable {
    var x: Double
    var y: Double
}

private nonisolated struct LayoutError: LocalizedError {
    let errorDescription: String?
}

private nonisolated final class ElkEngine: @unchecked Sendable {
    static let shared = ElkEngine()

    private let queue = DispatchQueue(label: "com.benkou.Recordcrate.elk", qos: .userInitiated)
    private var context: JSContext?
    private var exception: String?

    func layout(_ input: String) async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { continuation.resume(with: Result { try self.run(input) }) }
        }
    }

    private func run(_ input: String) throws -> String {
        let context = try context ?? load()
        exception = nil
        context.setObject(input, forKeyedSubscript: "input" as NSString)
        context.evaluateScript("result = null; failure = null; elk.layout(JSON.parse(input)).then(function (graph) { result = JSON.stringify(graph) }, function (error) { failure = String(error) })")
        while exception == nil, context.evaluateScript("timers.length").toInt32() > 0 {
            context.evaluateScript("timers.shift()()")
        }

        if let exception { throw LayoutError(errorDescription: exception) }
        guard let result = context.objectForKeyedSubscript("result"), result.isString else {
            throw LayoutError(errorDescription: context.objectForKeyedSubscript("failure")?.toString() ?? "Layout failed")
        }
        return result.toString()
    }

    private func load() throws -> JSContext {
        guard let url = Bundle.main.url(forResource: "elk.bundled", withExtension: "js"), let context = JSContext() else {
            throw LayoutError(errorDescription: "The layout engine is missing")
        }

        context.exceptionHandler = { [weak self] _, value in self?.exception = value?.toString() ?? "Layout failed" }
        // elkjs looks for a browser or Node global object and runs its built-in worker through setTimeout; JavaScriptCore has neither.
        context.evaluateScript("var self = globalThis, timers = [], result = null, failure = null; function setTimeout(callback) { timers.push(callback); return 0 }")
        context.evaluateScript(try String(contentsOf: url, encoding: .utf8))
        context.evaluateScript("var elk = new ELK()")
        if let exception { throw LayoutError(errorDescription: exception) }

        self.context = context
        return context
    }
}

final class GraphPositions {
    static let shared = GraphPositions()

    private let url = URL.applicationSupportDirectory.appending(path: "Recordcrate/graphs.json")
    private let logger = Logger(subsystem: Bundle.main.bundleIdentifier ?? "Recordcrate", category: "graph")
    private var saved: [String: [String: CGPoint]] = [:]

    private init() {
        guard let data = try? Data(contentsOf: url) else { return }
        do {
            saved = try JSONDecoder().decode([String: [String: CGPoint]].self, from: data)
        } catch {
            logger.error("Loading graph positions failed: \(error.localizedDescription, privacy: .public)")
        }
    }

    subscript(key: String) -> [String: CGPoint] {
        get { saved[key] ?? [:] }
        set {
            saved[key] = newValue.isEmpty ? nil : newValue
            do {
                try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                try JSONEncoder().encode(saved).write(to: url, options: .atomic)
            } catch {
                logger.error("Saving graph positions failed: \(error.localizedDescription, privacy: .public)")
            }
        }
    }
}
