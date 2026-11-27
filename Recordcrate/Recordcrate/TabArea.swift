import RecordcrateKit
import SwiftUI

struct TabArea: View {
    @Environment(Workspace.self) private var workspace
    @Environment(AppTheme.self) private var theme

    var body: some View {
        if let tab = workspace.activeTab {
            VStack(spacing: 0) {
                TabBar()
                switch tab {
                case .browse(let tab):
                    browse(tab)
                case .query(let tab):
                    QueryView(tab: tab)
                case .create(let editor):
                    structure(editor)
                    Divider()
                    HStack {
                        Spacer()
                        pending(editor.changeCount, error: editor.saveError, isSaving: editor.isSaving, discard: editor.discard, preview: editor.showPreview) { editor.commit() }
                    }
                    .padding(.horizontal, 10)
                    .frame(height: 38)
                case .graph(let tab):
                    GraphTabView(tab: tab)
                        .id(tab.id)
                case .dormant(let tab):
                    dormant(tab)
                case .definition(let tab):
                    DefinitionView(tab: tab)
                        .id(tab.id)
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
        if tab.mode == .structure {
            structure(tab.structure, total: tab.page?.total)
        } else {
            if tab.isKeys {
                filterField(tab)
            } else {
                FilterBar(tab: tab)
                    .id(tab.id)
            }
            Divider()
            content(tab)
                .sheet(isPresented: Binding { tab.preview != nil } set: { if !$0 { tab.preview = nil } }) {
                    preview(tab.preview ?? "", dialect: tab.dialect, dismiss: { tab.preview = nil }) { tab.commit(confirmed: true) }
                }
        }
        Divider()
        bottomBar(tab)
    }

    private func structure(_ editor: StructureEditor, total: Page.Total? = nil) -> some View {
        StructureView(editor: editor, total: total)
            .id(editor.id)
            .sheet(isPresented: Binding { editor.preview != nil } set: { if !$0 { editor.preview = nil } }) {
                preview(editor.preview ?? "", dialect: editor.engine.dialect, dismiss: { editor.preview = nil }) { editor.commit(confirmed: true) }
            }
    }

    private func dormant(_ tab: DormantTab) -> some View {
        let node = Node.connection(tab.id.connection)
        let name = workspace.connection(tab.id.connection)?.name ?? ""

        return VStack(spacing: 10) {
            if workspace.loading.contains(node) {
                ProgressView()
                Text("Connecting to \(name)…")
                    .foregroundStyle(.secondary)
            } else {
                if let error = workspace.errors[node] {
                    Text(error)
                        .foregroundStyle(.red)
                        .multilineTextAlignment(.center)
                        .textSelection(.enabled)
                }
                Button("Connect to \(name)") { workspace.open(tab.id.connection) }
            }
        }
        .padding()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func subtitle(_ tab: Tab) -> String {
        switch tab {
        case .browse(let tab): tab.schema ?? ""
        case .query(let tab): tab.database
        case .create(let editor): editor.schema ?? editor.database
        case .graph(let tab): tab.subtitle
        case .dormant(let tab): tab.saved.database
        case .definition(let tab): tab.id.schema ?? tab.database
        }
    }

    private func filterField(_ tab: BrowseTab) -> some View {
        @Bindable var tab = tab

        return HStack {
            Image(systemName: "line.3.horizontal.decrease")
                .foregroundStyle(.secondary)
            TextField("Key pattern, e.g. sessions:*", text: $tab.keyPattern)
                .textFieldStyle(.plain)
                .font(.system(size: 12, design: .monospaced))
                .onSubmit { tab.reload() }
        }
        .padding(.horizontal, 10)
        .frame(height: 30)
    }

    private func content(_ tab: BrowseTab) -> some View {
        Grid(source: tab) { workspace.follow($0, value: $1, from: tab.id) }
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
                    .background(Color(nsColor: theme.background ?? .controlBackgroundColor))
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
                if tab.hasStructure { Text("Structure").tag(BrowseTab.Mode.structure) }
                Text("JSON").tag(BrowseTab.Mode.json)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            if tab.mode == .structure {
                let editor = tab.structure
                Spacer()
                pending(editor.changeCount, error: editor.saveError, isSaving: editor.isSaving, discard: editor.discard, preview: editor.showPreview) { editor.commit() }
            } else {
                dataBar(tab)
            }
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.borderless)
        .padding(.horizontal, 10)
        .frame(height: 38)
    }

    @ViewBuilder private func dataBar(_ tab: BrowseTab) -> some View {
        if tab.mode == .json, tab.page != nil {
            Button("Copy", systemImage: "doc.on.doc") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(JSONView.json(columns: tab.columns, rows: tab.rows), forType: .string)
            }
            .labelStyle(.titleAndIcon)
        }
        Button("Export", systemImage: "square.and.arrow.up") { workspace.export() }
            .disabled(tab.page == nil)
            .help("Export (⇧⌘E)")
        if tab.kind == .table, tab.mode == .data, tab.engine.has(.apply) {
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
        pending(tab.changeCount, error: tab.saveError, isSaving: tab.isSaving, discard: tab.discard, preview: tab.showPreview) { tab.commit() }
        if let page = tab.page, tab.error == nil {
            Text(status(tab, page))
                .foregroundStyle(.secondary)
                .monospacedDigit()
        }
        Picker("Rows per Page", selection: Binding { tab.pageSize } set: { tab.setPageSize($0) }) {
            ForEach(BrowseTab.pageSizes, id: \.self) { Text("\($0) rows").tag($0) }
        }
        .labelsHidden()
        .fixedSize()
        .controlSize(.small)
        .disabled(tab.isLoading)
        .help("Rows per page")
        Button("Previous Page", systemImage: "chevron.left") { tab.back() }
            .disabled(tab.pages.count < 2 || tab.isLoading)
        Button("Next Page", systemImage: "chevron.right") { tab.next() }
            .disabled(tab.page?.nextPage == nil || tab.isLoading)
    }

    @ViewBuilder private func pending(_ count: Int, error: String?, isSaving: Bool, discard: @escaping () -> Void, preview: @escaping () -> Void, save: @escaping () -> Void) -> some View {
        if let error {
            Text(error)
                .foregroundStyle(.red)
                .lineLimit(1)
                .truncationMode(.middle)
                .help(error)
        }
        if count > 0 {
            Text(plural(count, "change"))
                .foregroundStyle(.secondary)
                .monospacedDigit()
            Group {
                Button("Discard", action: discard)
                Button("Preview", action: preview)
                Button("Save", action: save)
                    .buttonStyle(.borderedProminent)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .disabled(isSaving)
        }
    }

    private func preview(_ sql: String, dialect: Dialect, dismiss: @escaping () -> Void, save: @escaping () -> Void) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Preview Changes")
                .font(.headline)
            SQLView(text: sql, dialect: dialect)
                .clipShape(.rect(cornerRadius: 6))
            HStack {
                Button("Copy", systemImage: "doc.on.doc") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(sql, forType: .string)
                }
                Spacer()
                Button("Cancel", role: .cancel, action: dismiss)
                    .keyboardShortcut(.cancelAction)
                Button("Save") {
                    dismiss()
                    save()
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding()
        .frame(width: 640, height: 420)
    }

    private func status(_ tab: BrowseTab, _ page: Page) -> String {
        let time = tab.duration.map { " · \($0.formatted(.units(allowed: [.milliseconds], width: .abbreviated)))" } ?? ""
        guard !page.rows.isEmpty else { return "No rows" + time }

        let rows = "Rows \((tab.offset + 1).formatted())–\((tab.offset + page.rows.count).formatted())"
        let total = page.total.map { $0.exact ? " of \($0.count.formatted())" : " of ~\($0.count.formatted(.number.notation(.compactName)))" } ?? ""
        return rows + total + time
    }
}
