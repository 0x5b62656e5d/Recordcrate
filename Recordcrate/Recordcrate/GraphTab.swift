import AppKit
import Observation
import RecordcrateKit
import SwiftUI

@Observable final class GraphTab: Identifiable {
    enum Mode {
        case whole, around
    }

    let id: Node
    let hasSchemas: Bool
    var schema: String?
    var focus: TableKey?
    var mode = Mode.whole
    var depth = 1
    var keysOnly = false
    var diagram = Diagram()
    var revision = 0
    var zoom: CGFloat = 1
    var isLoading = false
    var error: String?

    @ObservationIgnored weak var view: GraphContainer?
    @ObservationIgnored var fits = true
    @ObservationIgnored private var graph: Graph?
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private let process: DriverProcess

    init(id: Node, schema: String?, focus: TableKey?, hasSchemas: Bool, process: DriverProcess) {
        self.id = id
        self.schema = schema
        self.focus = focus
        self.hasSchemas = hasSchemas
        self.process = process
        mode = focus == nil ? .whole : .around
    }

    var database: String {
        id.database ?? ""
    }

    var subtitle: String {
        hasSchemas ? "\(database) · \(schema ?? "All schemas")" : database
    }

    var exportName: String {
        mode == .around ? "\(focus?.name ?? database) relationships" : "\(schema ?? database) relationships"
    }

    private var scope: String {
        guard mode == .around, let focus else { return schema ?? "all" }
        return "around:\(focus.id):\(depth)"
    }

    private var positionsKey: String {
        "\(id.connection.uuidString)/\(database)/\(scope)"
    }

    func show(schema: String?, focus: TableKey?) {
        let isNewSchema = schema != self.schema
        self.schema = schema
        if let focus { self.focus = focus }
        mode = focus == nil ? .whole : .around
        Task { isNewSchema ? await load(fit: true) : await relayout(fit: true) }
    }

    func load(fit: Bool = false) async {
        isLoading = true
        error = nil
        do {
            graph = try await process.graph(database: database, schema: schema)
        } catch {
            self.error = error.localizedDescription
            isLoading = false
            return
        }
        await relayout(fit: fit)
    }

    func relayout(fit: Bool = false) async {
        guard let graph else { return }
        generation += 1
        let current = generation
        isLoading = true
        error = nil

        do {
            let laid = try await GraphLayout.run(Diagram(graph, focus: mode == .around ? focus : nil, depth: depth, keysOnly: keysOnly), fixed: GraphPositions.shared[positionsKey])
            guard current == generation else { return }
            diagram = laid
            fits = fits || fit
            revision += 1
        } catch {
            guard current == generation else { return }
            self.error = error.localizedDescription
        }
        isLoading = false
    }

    func moved(_ card: Int, to origin: CGPoint) {
        diagram.move(card, to: origin)
        GraphPositions.shared[positionsKey][diagram.cards[card].key.id] = origin
    }

    func tidy() {
        GraphPositions.shared[positionsKey] = [:]
        Task { await relayout(fit: true) }
    }
}

struct GraphTabView: View {
    let tab: GraphTab

    @Environment(Workspace.self) private var workspace

    var body: some View {
        VStack(spacing: 0) {
            toolbar
            Divider()
            GraphView(tab: tab, action: perform)
                .overlay(alignment: .bottomLeading) { legend }
                .overlay {
                    if let error = tab.error {
                        VStack(spacing: 8) {
                            Text(error)
                                .foregroundStyle(.red)
                                .multilineTextAlignment(.center)
                                .textSelection(.enabled)
                            Button("Retry") { Task { await tab.load(fit: true) } }
                        }
                        .padding()
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(Color(nsColor: .controlBackgroundColor))
                    } else if tab.isLoading {
                        ProgressView()
                    } else if tab.diagram.cards.isEmpty {
                        Text("No tables")
                            .foregroundStyle(.secondary)
                    }
                }
        }
        .task(id: tab.id) {
            if tab.revision == 0 { await tab.load(fit: true) }
        }
    }

    private var toolbar: some View {
        HStack(spacing: 10) {
            Picker("Scope", selection: Binding { tab.mode } set: { mode in
                tab.mode = mode
                Task { await tab.relayout(fit: true) }
            }) {
                Text(tab.hasSchemas ? "Whole schema" : "Whole database").tag(GraphTab.Mode.whole)
                if let focus = tab.focus { Text("Around \(truncated(focus.name, to: 20))").tag(GraphTab.Mode.around) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            .help(tab.focus.map { "Around \($0.name)" } ?? "")

            if tab.hasSchemas {
                Picker("Schema", selection: Binding { tab.schema } set: { schema in
                    tab.schema = schema
                    Task { await tab.load(fit: true) }
                }) {
                    Text("All schemas").tag(String?.none)
                    Divider()
                    ForEach(schemas, id: \.self) { Text($0).tag(String?.some($0)) }
                }
                .labelsHidden()
                .fixedSize()
            }

            if tab.mode == .around {
                Picker("Depth", selection: Binding { tab.depth } set: { depth in
                    tab.depth = depth
                    Task { await tab.relayout(fit: true) }
                }) {
                    ForEach(1...3, id: \.self) { Text(plural($0, "hop")).tag($0) }
                }
                .labelsHidden()
                .fixedSize()
            }

            Toggle("Keys only", isOn: Binding { tab.keysOnly } set: { isOn in
                tab.keysOnly = isOn
                Task { await tab.relayout() }
            })
            .toggleStyle(.checkbox)

            Spacer()

            Group {
                Button("Tidy Up") { tab.tidy() }
                    .help("Lay the graph out again, forgetting moved tables")

                Menu("Export") {
                    ForEach(GraphExport.allCases, id: \.self) { format in
                        Button("\(format.rawValue)…") { format.save(tab.diagram, name: tab.exportName, appearance: tab.view?.effectiveAppearance ?? NSApp.effectiveAppearance) }
                    }
                    Divider()
                    Button("Copy Mermaid") { copyToPasteboard(GraphExport.mermaid(tab.diagram)) }
                }
                .fixedSize()
                .disabled(tab.diagram.cards.isEmpty)

                ControlGroup {
                    Button("Zoom Out", systemImage: "minus") { tab.view?.zoom(by: 0.8) }
                    Button("\(Int((tab.zoom * 100).rounded()))%") { tab.view?.zoom(to: 1) }
                        .monospacedDigit()
                        .frame(minWidth: 44)
                    Button("Zoom In", systemImage: "plus") { tab.view?.zoom(by: 1.25) }
                }
                .fixedSize()

                Button("Fit") { tab.view?.fit() }
                    .help("Zoom to fit (⌘0)")
            }
            .buttonStyle(.bordered)
            .buttonBorderShape(.roundedRectangle(radius: 6))
        }
        .padding(.horizontal, 10)
        .frame(height: 44)
    }

    private var legend: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text("\(Text("◆").foregroundStyle(.tint)) primary key")
            Text("\(Text("→").foregroundStyle(.blue)) foreign key")
            Text("arrow points at the referenced table")
            if tab.hasSchemas { Text("dashed = other schema") }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(Color(nsColor: .windowBackgroundColor).opacity(0.92), in: .rect(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color(nsColor: .separatorColor)))
        .padding(12)
        .allowsHitTesting(false)
    }

    private var schemas: [String] {
        let names = workspace.schemas[.database(tab.id.connection, tab.database)] ?? []
        return names.isEmpty ? [tab.schema].compactMap(\.self) : names
    }

    private func perform(_ action: GraphAction, _ key: TableKey) {
        let node = Node.object(tab.id.connection, tab.database, key.schema, key.name)
        switch action {
        case .data:
            workspace.selection = node
        case .structure:
            workspace.selection = node
            if let browse = workspace.activeBrowse, browse.hasStructure { browse.mode = .structure }
        case .around:
            tab.show(schema: tab.schema, focus: key)
        }
    }
}

struct GraphView: NSViewRepresentable {
    let tab: GraphTab
    let action: (GraphAction, TableKey) -> Void

    @Environment(AppTheme.self) private var theme

    func makeNSView(context: Context) -> GraphContainer {
        let view = GraphContainer()
        view.canvas.moved = { [tab] in tab.moved($0, to: $1) }
        view.zoomed = { [tab] in tab.zoom = $0 }
        tab.view = view
        return view
    }

    func updateNSView(_ view: GraphContainer, context: Context) {
        view.canvas.action = action
        view.canvas.accent = theme.accent ?? .controlAccentColor
        tab.view = view
        if view.show(tab.diagram, revision: tab.revision, fit: tab.fits) { tab.fits = false }
    }
}
