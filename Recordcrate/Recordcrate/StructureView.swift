import RecordcrateKit
import SwiftUI

struct StructureView: View {
    let editor: StructureEditor

    @State private var collapsed: Set<String> = []
    @State private var selectedColumns: Set<UUID> = []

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

        return section("Columns", count: rows.count, selection: $selectedColumns) {
            let names = editor.draft.columns.map(\.value.name)
            let type = editor.engine == "sqlite" ? "TEXT" : "text"
            editor.add(\.columns, Structure.Column(name: editor.uniqueName("column", in: names), type: type), "Add Column")
        } remove: {
            editor.remove(\.columns, selectedColumns, "Remove Column")
        } content: {
            Table(rows, selection: $selectedColumns) {
                TableColumn("#") { row in
                    Text("\((editor.draft.columns.firstIndex { $0.id == row.id } ?? 0) + 1)")
                        .foregroundStyle(.secondary)
                }
                .width(28)
                TableColumn("Name") { row in
                    Cell(text: row.value.name, tint: tint(row, edited(row, \.name)), isStruck: row.isRemoved, commit: commit(row) { editor.renameColumn(row.id, to: $0) })
                }
                TableColumn("Type") { row in
                    Cell(text: row.value.type, tint: tint(row, edited(row, \.type)), isStruck: row.isRemoved, suggestions: editor.types, commit: commit(row) { type in
                        editor.update(\.columns, row.id, "Change Type") { $0.type = type }
                    })
                }
                TableColumn("Nullable") { row in
                    check(row.value.nullable, tint: tint(row, edited(row, \.nullable)), isEnabled: isEditable(row)) { isOn in
                        editor.update(\.columns, row.id, "Change Nullable") { $0.nullable = isOn }
                    }
                }
                .width(60)
                TableColumn("Default") { row in
                    Cell(text: row.value.default ?? "", prompt: "No default", tint: tint(row, edited(row, \.default)), isStruck: row.isRemoved, suggestions: StructureEditor.defaults + ["No default"], commit: commit(row) { value in
                        editor.update(\.columns, row.id, "Change Default") { $0.default = value.isEmpty || value == "No default" ? nil : value }
                    })
                }
                TableColumn("Primary Key") { row in
                    let isKey = editor.draft.primaryKey.contains(row.value.name)
                    let wasKey = row.origin.map { editor.original?.primaryKey.contains($0.name) == true } ?? false
                    check(isKey, tint: tint(row, isKey != wasKey), isEnabled: isEditable(row)) { _ in editor.togglePrimaryKey(row.value.name) }
                }
                .width(76)
                if editor.supportsComments {
                    TableColumn("Comment") { row in
                        Cell(text: row.value.comment ?? "", tint: tint(row, edited(row, \.comment)), isStruck: row.isRemoved, commit: commit(row) { comment in
                            editor.update(\.columns, row.id, "Change Comment") { $0.comment = comment.isEmpty ? nil : comment }
                        })
                    }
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

    private func isEditable<Value>(_ row: StructureEditor.Row<Value>) -> Bool {
        editor.isEditable && !row.isRemoved
    }

    private func commit<Value>(_ row: StructureEditor.Row<Value>, _ action: @escaping (String) -> Void) -> ((String) -> Void)? {
        isEditable(row) ? action : nil
    }

    private func edited<Value, Field: Equatable>(_ row: StructureEditor.Row<Value>, _ field: KeyPath<Value, Field>) -> Bool {
        row.origin.map { $0[keyPath: field] != row.value[keyPath: field] } ?? false
    }

    private func tint<Value>(_ row: StructureEditor.Row<Value>, _ isEdited: Bool) -> Color? {
        row.isRemoved ? .red : row.origin == nil ? .green : isEdited ? .accentColor : nil
    }

    private func check(_ isOn: Bool, tint: Color?, isEnabled: Bool, set: @escaping (Bool) -> Void) -> some View {
        Toggle("Value", isOn: Binding(get: { isOn }, set: set))
            .labelsHidden()
            .disabled(!isEnabled)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 2)
            .background(tint?.opacity(0.18) ?? .clear, in: .rect(cornerRadius: 4))
    }

    private func section(_ title: String, count: Int, selection: Binding<Set<UUID>>? = nil, add: (() -> Void)? = nil, remove: (() -> Void)? = nil, @ViewBuilder content: () -> some View) -> some View {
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
                if editor.isEditable, let add, let remove {
                    ControlGroup {
                        Button("Add", systemImage: "plus", action: add)
                        Button("Remove", systemImage: "minus", action: remove)
                            .disabled(selection?.wrappedValue.isEmpty != false)
                    }
                    .labelStyle(.iconOnly)
                    .controlSize(.small)
                    .fixedSize()
                }
            }
        }
    }
}

private struct Cell: View {
    let text: String
    var prompt = ""
    var tint: Color?
    var isStruck = false
    var suggestions: [String] = []
    var commit: ((String) -> Void)?

    @State private var draft = ""
    @FocusState private var isFocused: Bool

    var body: some View {
        HStack(spacing: 2) {
            if let commit {
                TextField("Value", text: $draft, prompt: Text(prompt))
                    .labelsHidden()
                    .textFieldStyle(.plain)
                    .focused($isFocused)
                    .onSubmit(save)
                    .onChange(of: isFocused) { if !isFocused { save() } }
                    .onChange(of: text, initial: true) { draft = text }
                if !suggestions.isEmpty {
                    Menu {
                        ForEach(suggestions, id: \.self) { suggestion in
                            Button(suggestion) { commit(suggestion) }
                        }
                    } label: {
                        Image(systemName: "chevron.up.chevron.down")
                    }
                    .menuStyle(.button)
                    .menuIndicator(.hidden)
                    .buttonStyle(.borderless)
                    .fixedSize()
                }
            } else {
                Text(text.isEmpty ? prompt : text)
                    .foregroundStyle(text.isEmpty ? .tertiary : .primary)
                    .strikethrough(isStruck)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help(text)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .font(.system(size: 12, design: .monospaced))
        .padding(.horizontal, 4)
        .padding(.vertical, 2)
        .background(tint?.opacity(0.18) ?? .clear, in: .rect(cornerRadius: 4))
    }

    private func save() {
        if draft != text { commit?(draft) }
    }
}

private extension View {
    func structureTable(rows: Int) -> some View {
        tableStyle(.bordered(alternatesRowBackgrounds: true))
            .scrollDisabled(true)
            .frame(height: CGFloat(rows) * 27 + 30)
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
