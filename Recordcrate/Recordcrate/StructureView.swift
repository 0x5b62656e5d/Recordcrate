import RecordcrateKit
import SwiftUI

struct StructureView: View {
    let editor: StructureEditor

    @State private var collapsed: Set<String> = []

    var body: some View {
        VStack(spacing: 0) {
            filterBar
            Divider()
            definition
                .overlay {
                    if let error = editor.error {
                        VStack(spacing: 8) {
                            Text(error)
                                .foregroundStyle(.red)
                                .multilineTextAlignment(.center)
                                .textSelection(.enabled)
                            Button("Retry") { Task { await editor.load() } }
                        }
                        .padding()
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(Color(nsColor: .controlBackgroundColor))
                    } else if editor.isLoading {
                        ProgressView()
                    }
                }
        }
        .task(id: editor.id) {
            if editor.original == nil { await editor.load() }
        }
    }

    private var filterBar: some View {
        @Bindable var editor = editor

        return HStack {
            Image(systemName: "line.3.horizontal.decrease")
                .foregroundStyle(.secondary)
            TextField("Filter", text: $editor.filter, prompt: Text("Filter by name"))
                .textFieldStyle(.plain)
                .onExitCommand { editor.filter = "" }
        }
        .padding(.horizontal, 10)
        .frame(height: 30)
    }

    private var definition: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                columns
                indexes
                foreignKeys
                checks
            }
            .padding(12)
        }
        .background(Color(nsColor: .textBackgroundColor))
    }

    private var columns: some View {
        let rows = editor.draft.columns.filter { editor.matches($0.value.name) }

        return section("Columns", count: rows.count) {
            Table(rows) {
                TableColumn("#") { row in
                    Text("\((editor.draft.columns.firstIndex(of: row) ?? 0) + 1)")
                        .foregroundStyle(.secondary)
                }
                .width(28)
                TableColumn("Name") { Cell(text: $0.value.name) }
                TableColumn("Type") { Cell(text: $0.value.type) }
                TableColumn("Nullable") { row in
                    Toggle("Nullable", isOn: .constant(row.value.nullable)).labelsHidden().disabled(true)
                }
                .width(60)
                TableColumn("Default") { Cell(text: $0.value.default ?? "") }
                TableColumn("Primary Key") { row in
                    Toggle("Primary Key", isOn: .constant(editor.draft.primaryKey.contains(row.value.name))).labelsHidden().disabled(true)
                }
                .width(76)
                if editor.supportsComments {
                    TableColumn("Comment") { Cell(text: $0.value.comment ?? "") }
                }
            }
            .structureTable(rows: rows.count)
        }
    }

    private var indexes: some View {
        let rows = editor.draft.indexes.filter { editor.matches($0.value.name) }
        let methods = editor.original?.options.indexMethods ?? []

        return section("Indexes", count: rows.count) {
            Table(rows) {
                TableColumn("#") { row in
                    Text("\((editor.draft.indexes.firstIndex(of: row) ?? 0) + 1)")
                        .foregroundStyle(.secondary)
                }
                .width(28)
                TableColumn("Name") { Cell(text: $0.value.name) }
                TableColumn("Columns") { Cell(text: $0.value.columns.joined(separator: ", ")) }
                if !methods.isEmpty {
                    TableColumn("Type") { Cell(text: $0.value.method ?? "") }
                        .width(90)
                }
                TableColumn("Unique") { row in
                    Toggle("Unique", isOn: .constant(row.value.unique)).labelsHidden().disabled(true)
                }
                .width(52)
                TableColumn("Condition") { Cell(text: $0.value.condition ?? "") }
            }
            .structureTable(rows: rows.count)
        }
    }

    private var foreignKeys: some View {
        let rows = editor.draft.foreignKeys.filter { editor.matches($0.value.name) }

        return section("Foreign Keys", count: rows.count) {
            Table(rows) {
                TableColumn("Name") { Cell(text: $0.value.name) }
                TableColumn("Columns") { Cell(text: $0.value.columns.joined(separator: ", ")) }
                TableColumn("References") { row in
                    Cell(text: "\(row.value.references.table) (\(row.value.references.columns.joined(separator: ", ")))")
                }
                TableColumn("On Update") { Cell(text: $0.value.onUpdate) }
                    .width(100)
                TableColumn("On Delete") { Cell(text: $0.value.onDelete) }
                    .width(100)
            }
            .structureTable(rows: rows.count)
        }
    }

    private var checks: some View {
        let rows = editor.draft.checks.filter { editor.matches($0.value.name) }

        return section("Check Constraints", count: rows.count) {
            Table(rows) {
                TableColumn("Name") { Cell(text: $0.value.name) }
                TableColumn("Expression") { Cell(text: $0.value.expression) }
            }
            .structureTable(rows: rows.count)
        }
    }

    private func section(_ title: String, count: Int, @ViewBuilder content: () -> some View) -> some View {
        let isExpanded = !collapsed.contains(title)

        return VStack(alignment: .leading, spacing: 6) {
            Button {
                if isExpanded { collapsed.insert(title) } else { collapsed.remove(title) }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .rotationEffect(.degrees(isExpanded ? 90 : 0))
                    Text(title).bold()
                    Text("\(count)").foregroundStyle(.secondary)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            if isExpanded {
                if count == 0 {
                    Text("No \(title)")
                        .foregroundStyle(.secondary)
                        .padding(.leading, 18)
                } else {
                    content()
                }
            }
        }
    }
}

private struct Cell: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.system(size: 12, design: .monospaced))
            .lineLimit(1)
            .truncationMode(.middle)
            .help(text)
    }
}

private extension View {
    func structureTable(rows: Int) -> some View {
        tableStyle(.bordered(alternatesRowBackgrounds: true))
            .scrollDisabled(true)
            .frame(height: CGFloat(rows) * 26 + 28)
    }
}

struct StructureInspector: View {
    let editor: StructureEditor

    @Environment(Workspace.self) private var workspace

    var body: some View {
        Form {
            Section {
                LabeledContent("Name", value: editor.name)
                LabeledContent("Kind", value: editor.original?.kind == .view ? "View" : "Table")
            }
            if editor.supportsComments {
                Section("Comment") {
                    Text(editor.draft.comment.isEmpty ? "None" : editor.draft.comment)
                        .foregroundStyle(editor.draft.comment.isEmpty ? .secondary : .primary)
                }
            }
            Section("Size") {
                LabeledContent("Data", value: size(\.data))
                LabeledContent("Indexes", value: size(\.indexes))
                LabeledContent("Total", value: size(\.total))
            }
            Section("Metadata") {
                LabeledContent("Engine", value: workspace.engine(editor.engine)?.name ?? editor.engine)
            }
        }
        .formStyle(.grouped)
    }

    private func size(_ keyPath: KeyPath<Structure.Size, Int64>) -> String {
        editor.original?.size.map { ByteCountFormatter.string(fromByteCount: $0[keyPath: keyPath], countStyle: .file) } ?? "—"
    }
}
