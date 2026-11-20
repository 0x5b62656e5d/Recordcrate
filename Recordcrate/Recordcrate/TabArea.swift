import RecordcrateKit
import SwiftUI

struct TabArea: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        if let tab = workspace.activeTab {
            VStack(spacing: 0) {
                TabBar()
                switch tab {
                case .browse(let tab):
                    browse(tab)
                case .query(let tab):
                    QueryView(tab: tab)
                }
            }
            .navigationTitle(tab.name)
            .navigationSubtitle(subtitle(tab))
        } else {
            Text("Select a table")
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    @ViewBuilder private func browse(_ tab: BrowseTab) -> some View {
        if tab.isKeys {
            filterField(tab)
            Divider()
        }
        content(tab)
        Divider()
        bottomBar(tab)
    }

    private func subtitle(_ tab: Tab) -> String {
        switch tab {
        case .browse(let tab): tab.schema ?? ""
        case .query(let tab): tab.database
        }
    }

    private func filterField(_ tab: BrowseTab) -> some View {
        @Bindable var tab = tab

        return HStack {
            Image(systemName: "line.3.horizontal.decrease")
                .foregroundStyle(.secondary)
            TextField("Key pattern, e.g. sessions:*", text: $tab.filter)
                .textFieldStyle(.plain)
                .font(.system(size: 12, design: .monospaced))
                .onSubmit { tab.reload() }
        }
        .padding(.horizontal, 10)
        .frame(height: 30)
    }

    private func content(_ tab: BrowseTab) -> some View {
        Grid(source: tab)
            .overlay {
                if tab.mode == .json, tab.page != nil { JSONView(columns: tab.columns, rows: tab.rows) }
            }
            .overlay {
                if let error = tab.error {
                    VStack(spacing: 8) {
                        Text(error)
                            .foregroundStyle(.red)
                            .multilineTextAlignment(.center)
                            .textSelection(.enabled)
                        Button("Retry") { Task { await tab.load() } }
                    }
                    .padding()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Color(nsColor: .controlBackgroundColor))
                } else if tab.isLoading {
                    ProgressView()
                }
            }
    }

    private func bottomBar(_ tab: BrowseTab) -> some View {
        @Bindable var tab = tab

        return HStack {
            Picker("View", selection: $tab.mode) {
                Text("Data").tag(BrowseTab.Mode.data)
                Text("JSON").tag(BrowseTab.Mode.json)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            if tab.mode == .json, tab.page != nil {
                Button("Copy", systemImage: "doc.on.doc") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(JSONView.json(columns: tab.columns, rows: tab.rows), forType: .string)
                }
                .labelStyle(.titleAndIcon)
            }
            if tab.kind == .table {
                Button("Row", systemImage: "plus") { tab.addRow() }
                    .labelStyle(.titleAndIcon)
                    .disabled(!tab.isEditable || tab.page == nil)
                    .help("Add a row")
                if tab.page != nil, tab.primaryKey.isEmpty {
                    Text("No primary key: rows are matched on every column")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            Spacer()
            if let page = tab.page, tab.error == nil {
                Text(status(tab, page))
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            Button("Previous Page", systemImage: "chevron.left") { tab.back() }
                .disabled(tab.pages.count < 2 || tab.isLoading)
            Button("Next Page", systemImage: "chevron.right") { tab.next() }
                .disabled(tab.page?.nextPage == nil || tab.isLoading)
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.borderless)
        .padding(.horizontal, 10)
        .frame(height: 38)
    }

    private func status(_ tab: BrowseTab, _ page: Page) -> String {
        let time = tab.duration.map { " · \($0.formatted(.units(allowed: [.milliseconds], width: .abbreviated)))" } ?? ""
        guard !page.rows.isEmpty else { return "No rows" + time }

        let rows = "Rows \((tab.offset + 1).formatted())–\((tab.offset + page.rows.count).formatted())"
        let total = page.total.map { $0.exact ? " of \($0.count.formatted())" : " of ~\($0.count.formatted(.number.notation(.compactName)))" } ?? ""
        return rows + total + time
    }
}
