import AppKit
import RecordcrateKit
import SwiftUI

struct QueryView: View {
    let tab: QueryTab

    @Environment(Workspace.self) private var workspace

    var body: some View {
        VStack(spacing: 0) {
            toolbar
            Divider()
            VSplitView {
                EditorView(editor: tab.editor)
                    .id(tab.id)
                    .frame(minHeight: 80, maxHeight: .infinity)
                    .layoutPriority(1)
                results
                    .frame(minHeight: 200, maxHeight: .infinity)
            }
        }
    }

    private var toolbar: some View {
        HStack(spacing: 12) {
            Button("Run", systemImage: "play.fill") { tab.runCurrent() }
                .disabled(tab.isRunning)
                .help("Run the selection or the statement at the cursor (⌘↩)")
            Button("Run All", systemImage: "forward.fill") { tab.runAll() }
                .disabled(tab.isRunning)
                .help("Run every statement (⌘⇧↩)")
            Button("Stop", systemImage: "stop.fill") { tab.stop() }
                .disabled(!tab.isRunning)
                .help("Stop (⌘.)")
            if tab.engine.has(.explain) {
                explain
            }
            Spacer()
            if let started = tab.started {
                ProgressView().controlSize(.small)
                TimelineView(.periodic(from: started, by: 0.1)) { context in
                    Text("\(context.date.timeIntervalSince(started), format: .number.precision(.fractionLength(1))) s")
                }
                .foregroundStyle(.secondary)
                .monospacedDigit()
            } else {
                Text(tab.status)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            Button("Format", systemImage: "text.alignleft") { workspace.perform(.formatQuery) }
                .labelStyle(.iconOnly)
                .disabled(!workspace.canPerform(.formatQuery))
                .help("Format the selection or the whole query")
            Button("Favorites", systemImage: "star") { tab.popover = .favorites }
                .labelStyle(.iconOnly)
                .help("Favorites")
                .popover(isPresented: shows(.favorites), arrowEdge: .bottom) {
                    FavoritesView(tab: tab) { tab.popover = nil }
                }
            Button("History", systemImage: "clock.arrow.circlepath") { tab.popover = .history }
                .labelStyle(.iconOnly)
                .help("History")
                .popover(isPresented: shows(.history), arrowEdge: .bottom) {
                    HistoryView(tab: tab) { tab.popover = nil }
                }
        }
        .labelStyle(.titleAndIcon)
        .buttonStyle(.borderless)
        .padding(.horizontal, 10)
        .frame(height: 32)
    }

    @ViewBuilder private var explain: some View {
        if tab.engine.has(.analyze) {
            Menu("Explain", systemImage: "list.bullet.indent") {
                Button("Explain") { tab.explain() }
                Button("Explain Analyze") { tab.explain(analyze: true) }
            } primaryAction: {
                tab.explain()
            }
            .menuStyle(.button)
            .fixedSize()
            .disabled(tab.isRunning)
            .help("Show the plan of the statement at the cursor. Analyze runs it and measures each step.")
        } else {
            Button("Explain", systemImage: "list.bullet.indent") { tab.explain() }
                .disabled(tab.isRunning)
                .help("Show the plan of the statement at the cursor")
        }
    }

    private func shows(_ popover: QueryTab.Popover) -> Binding<Bool> {
        Binding { tab.popover == popover } set: { if !$0 { tab.popover = nil } }
    }

    private var results: some View {
        VStack(spacing: 0) {
            if tab.results.isEmpty, tab.messages.isEmpty, tab.plan == nil {
                Text(tab.isRunning ? "Running…" : "Run a statement with ⌘↩")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                panes
                Divider()
                if case .result(let index) = tab.pane, tab.results.indices.contains(index) {
                    result(tab.results[index])
                } else if tab.pane == .plan, let plan = tab.plan {
                    PlanView(plan: plan)
                } else {
                    messages
                }
            }
        }
    }

    private var panes: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 2) {
                ForEach(tab.results) { result in
                    paneButton(.result(result.number - 1), result.title)
                }
                if tab.plan != nil {
                    paneButton(.plan, "Plan")
                }
                if !tab.messages.isEmpty {
                    paneButton(.messages, "Messages", isError: tab.messages.contains(where: \.isError))
                }
            }
            .padding(.horizontal, 6)
        }
        .scrollIndicators(.never)
        .frame(height: 30)
    }

    private func paneButton(_ pane: QueryTab.Pane, _ title: String, isError: Bool = false) -> some View {
        let isActive = tab.pane == pane

        return Button { tab.pane = pane } label: {
            Text(title)
                .fontWeight(isActive ? .semibold : nil)
                .foregroundStyle(isError ? AnyShapeStyle(.red) : isActive ? AnyShapeStyle(.primary) : AnyShapeStyle(.secondary))
                .monospacedDigit()
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(isActive ? AnyShapeStyle(.quaternary) : AnyShapeStyle(.clear), in: .rect(cornerRadius: 5))
        }
        .buttonStyle(.plain)
    }

    private func result(_ result: ResultSet) -> some View {
        @Bindable var tab = tab

        return VStack(spacing: 0) {
            Grid(source: result)
                .overlay {
                    if tab.mode == .json { JSONView(columns: result.columns, rows: result.rows) }
                }
            Divider()
            HStack {
                Picker("View", selection: $tab.mode) {
                    Text("Data").tag(BrowseTab.Mode.data)
                    Text("JSON").tag(BrowseTab.Mode.json)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                if tab.mode == .json {
                    Button("Copy", systemImage: "doc.on.doc") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(JSONView.json(columns: result.columns, rows: result.rows), forType: .string)
                    }
                    .buttonStyle(.borderless)
                }
                Button("Export", systemImage: "square.and.arrow.up") { workspace.export() }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.borderless)
                    .help("Export every row (⇧⌘E)")
                Spacer()
                if let error = result.error {
                    Text(error)
                        .foregroundStyle(.red)
                        .lineLimit(1)
                        .help(error)
                }
                if result.isLoading {
                    ProgressView().controlSize(.small)
                } else if result.canLoadMore {
                    Button("Load \(ResultSet.page.formatted()) More") { result.loadMore() }
                    Button("Load All") { result.loadAll() }
                        .help("Load every row, up to \(ResultSet.gridLimit.formatted()). Export writes all of them to a file instead.")
                } else if result.truncated {
                    Text("Export gets every row")
                        .foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 38)
        }
    }

    private var messages: some View {
        List(tab.messages) { message in
            VStack(alignment: .leading, spacing: 2) {
                Text(message.text)
                    .foregroundStyle(message.isError ? .red : .primary)
                if let statement = message.statement {
                    Text(statement)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
            }
            .textSelection(.enabled)
        }
        .monospacedDigit()
    }
}
