import RecordcrateKit
import SwiftUI

struct StructureView: View {
    let editor: StructureEditor
    var total: Page.Total?

    @Environment(Workspace.self) private var workspace
    @State private var selectedTrigger: UUID?
    @State private var collapsed: Set<String> = []
    @State private var selectedColumns: Set<UUID> = []
    @State private var selectedIndexes: Set<UUID> = []
    @State private var selectedForeignKeys: Set<UUID> = []
    @State private var selectedChecks: Set<UUID> = []

    var body: some View {
        Group {
            if editor.pane == .definition || editor.isNew {
                ScrollView {
                    VStack(alignment: .leading, spacing: 28) {
                        header
                        definition
                    }
                    .padding(30)
                    .background {
                        Color.clear
                            .contentShape(.rect)
                            .onTapGesture(perform: endEditing)
                    }
                }
            } else {
                VStack(spacing: 0) {
                    header
                        .padding([.horizontal, .top], 30)
                        .padding(.bottom, 20)
                    Divider()
                    if editor.pane == .triggers { triggers } else { ddl }
                }
            }
        }
        .background(Color(nsColor: .textBackgroundColor))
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
        .task(id: editor.id) {
            if editor.original == nil, !editor.isNew { await editor.load() }
        }
    }

    private var header: some View {
        @Bindable var editor = editor

        return HStack(alignment: .top, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    if editor.isNew {
                        TextField("Name", text: $editor.name, prompt: Text("Table name"))
                            .textFieldStyle(.roundedBorder)
                            .frame(maxWidth: 320)
                    } else {
                        Text(editor.name)
                            .textSelection(.enabled)
                    }
                    Tag(editor.original?.kind == .view ? "view" : "table")
                }
                .font(.system(size: 24, weight: .semibold))
                if editor.supportsComments, editor.original?.kind == .table {
                    CommentLine(editor: editor)
                }
                Text(summary)
                    .foregroundStyle(.tertiary)
                    .monospacedDigit()
            }
            Spacer()
            if !editor.isNew {
                Picker("Pane", selection: $editor.pane) {
                    Text("Definition").tag(StructureEditor.Pane.definition)
                    Text("Triggers").tag(StructureEditor.Pane.triggers)
                    Text("DDL").tag(StructureEditor.Pane.ddl)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
            }
        }
    }

    private var summary: String {
        let indexes = editor.draft.indexes.count { !$0.isRemoved }
        var parts = [plural(editor.draft.columns.count { !$0.isRemoved }, "column")]
        if editor.original?.kind == .table { parts.append("\(indexes.formatted()) index\(indexes == 1 ? "" : "es")") }
        if let total { parts.append(total.exact ? plural(total.count, "row") : "~\(total.count.formatted(.number.notation(.compactName))) rows") }
        if let size = editor.original?.size { parts.append(ByteCountFormatter.string(fromByteCount: size.total, countStyle: .file)) }
        return parts.joined(separator: " · ")
    }

    private var ref: DatabaseRef {
        DatabaseRef(connection: editor.id.connection, database: editor.database)
    }

    private var triggers: some View {
        let rows = editor.draft.triggers
        let selected = rows.first { $0.id == selectedTrigger } ?? rows.first

        return VStack(spacing: 0) {
            VSplitView {
                Group {
                    if rows.isEmpty {
                        Text("No Triggers")
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        Table(rows, selection: Binding { selected?.id } set: { selectedTrigger = $0 }) {
                            TableColumn("Name") { cell($0.value.name, $0) }
                            TableColumn("Timing") { cell($0.value.timing.uppercased(), $0) }
                                .width(110)
                            TableColumn("Events") { cell($0.value.events.map { $0.uppercased() }.joined(separator: ", "), $0) }
                            TableColumn("Enabled") { row in
                                Toggle("Enabled", isOn: .constant(row.value.enabled))
                                    .labelsHidden()
                                    .disabled(true)
                                    .frame(maxWidth: .infinity)
                            }
                            .width(60)
                        }
                        .tableStyle(.bordered(alternatesRowBackgrounds: true))
                    }
                }
                .frame(minHeight: 100)
                SQLView(text: selected?.value.definition ?? "", dialect: Dialect(engine: editor.engine))
                    .frame(minHeight: 100)
            }
            Divider()
            HStack {
                if editor.isEditable {
                    Button("Drop Trigger", systemImage: "minus") {
                        if let selected { editor.remove(\.triggers, [selected.id], "Drop Trigger") }
                    }
                    .disabled(selected == nil)
                    .help("Drop the selected trigger")
                }
                Spacer()
                Button("New Trigger…") { workspace.newQuery(editor.triggerTemplate, on: ref) }
                    .disabled(editor.original?.kind != .table)
            }
            .labelStyle(.iconOnly)
            .padding(.horizontal, 10)
            .frame(height: 38)
        }
    }

    private var ddl: some View {
        let ddl = editor.original?.ddl ?? ""

        return VStack(spacing: 0) {
            SQLView(text: ddl, dialect: Dialect(engine: editor.engine))
            Divider()
            HStack {
                Spacer()
                Button("Copy", systemImage: "doc.on.doc") { copyToPasteboard(ddl) }
                Button("Open in Query Tab", systemImage: "apple.terminal") { workspace.newQuery(ddl, on: ref) }
            }
            .padding(.horizontal, 10)
            .frame(height: 38)
        }
    }

    private var definition: some View {
        VStack(alignment: .leading, spacing: 16) {
            columns
            if !editor.isNew {
                indexes
                foreignKeys
                checks
            }
        }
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

        return section("Indexes", count: rows.count, selection: $selectedIndexes) {
            let name = editor.uniqueName("\(editor.name)_idx", in: editor.draft.indexes.map(\.value.name))
            editor.add(\.indexes, Structure.Index(name: name, method: methods.contains("btree") ? "btree" : methods.first), "Add Index")
        } remove: {
            let primary = Set(editor.draft.indexes.filter(\.value.primary).map(\.id))
            editor.remove(\.indexes, selectedIndexes.subtracting(primary), "Remove Index")
        } content: {
            Table(rows, selection: $selectedIndexes) {
                TableColumn("#") { row in
                    Text("\((editor.draft.indexes.firstIndex { $0.id == row.id } ?? 0) + 1)")
                        .foregroundStyle(.secondary)
                }
                .width(28)
                TableColumn("Name") { row in
                    Cell(text: row.value.name, tint: tint(row, edited(row, \.name)), isStruck: row.isRemoved, commit: commit(row, isLocked: row.value.primary) { name in
                        editor.update(\.indexes, row.id, "Rename Index") { $0.name = name }
                    })
                }
                TableColumn("Columns") { row in
                    columnsMenu(row.value.columns, from: columnNames, tint: tint(row, row.origin.map { editor.renamed($0.columns) != row.value.columns } ?? false), isStruck: row.isRemoved, isEnabled: isEditable(row) && !row.value.primary) { columns in
                        editor.update(\.indexes, row.id, "Change Index Columns") { $0.columns = columns }
                    }
                }
                if !methods.isEmpty {
                    TableColumn("Type") { row in
                        popup(row.value.method ?? "", methods, tint: tint(row, edited(row, \.method)), isEnabled: isEditable(row) && !row.value.primary) { method in
                            editor.update(\.indexes, row.id, "Change Index Type") { $0.method = method }
                        }
                    }
                    .width(90)
                }
                TableColumn("Unique") { row in
                    check(row.value.unique, tint: tint(row, edited(row, \.unique)), isEnabled: isEditable(row) && !row.value.primary) { isOn in
                        editor.update(\.indexes, row.id, "Change Unique") { $0.unique = isOn }
                    }
                }
                .width(52)
                TableColumn("Condition") { row in
                    Cell(text: row.value.condition ?? "", tint: tint(row, edited(row, \.condition)), isStruck: row.isRemoved, commit: commit(row, isLocked: row.value.primary) { condition in
                        editor.update(\.indexes, row.id, "Change Condition") { $0.condition = condition.isEmpty ? nil : condition }
                    })
                }
            }
            .structureTable(rows: rows.count)
        }
    }

    private var foreignKeys: some View {
        let rows = editor.draft.foreignKeys.filter { editor.matches($0.value.name) }
        let actions = editor.original?.options.actions ?? []
        let tables = workspace.objects[editor.parent]?.filter { $0.kind == .table }.map(\.name) ?? []

        return section("Foreign Keys", count: rows.count, selection: $selectedForeignKeys) {
            let name = editor.uniqueName("\(editor.name)_fkey", in: editor.draft.foreignKeys.map(\.value.name))
            editor.add(\.foreignKeys, Structure.ForeignKey(name: name, references: .init(schema: editor.schema)), "Add Foreign Key")
        } remove: {
            editor.remove(\.foreignKeys, selectedForeignKeys, "Remove Foreign Key")
        } content: {
            Table(rows, selection: $selectedForeignKeys) {
                TableColumn("Name") { row in
                    Cell(text: row.value.name, tint: tint(row, edited(row, \.name)), isStruck: row.isRemoved, commit: commit(row) { name in
                        editor.update(\.foreignKeys, row.id, "Rename Foreign Key") { $0.name = name }
                    })
                }
                TableColumn("Columns") { row in
                    columnsMenu(row.value.columns, from: columnNames, tint: tint(row, row.origin.map { editor.renamed($0.columns) != row.value.columns } ?? false), isStruck: row.isRemoved, isEnabled: isEditable(row)) { columns in
                        editor.update(\.foreignKeys, row.id, "Change Foreign Key Columns") { $0.columns = columns }
                    }
                }
                TableColumn("References") { row in
                    let target = row.value.references
                    let rowTint = tint(row, edited(row, \.references))
                    HStack(spacing: 4) {
                        popup(target.table, tables, tint: rowTint, isEnabled: isEditable(row)) { table in
                            editor.update(\.foreignKeys, row.id, "Change Referenced Table") { $0.references = .init(schema: target.schema, table: table) }
                        }
                        columnsMenu(target.columns, from: editor.referenced[target.table] ?? [], tint: rowTint, isStruck: row.isRemoved, isEnabled: isEditable(row)) { columns in
                            editor.update(\.foreignKeys, row.id, "Change Referenced Columns") { $0.references.columns = columns }
                        }
                    }
                    .task(id: target.table) { await editor.loadReferenced(target.table) }
                }
                .width(min: 220, ideal: 280)
                TableColumn("On Update") { row in
                    popup(row.value.onUpdate, actions, tint: tint(row, edited(row, \.onUpdate)), isEnabled: isEditable(row)) { action in
                        editor.update(\.foreignKeys, row.id, "Change On Update") { $0.onUpdate = action }
                    }
                }
                .width(110)
                TableColumn("On Delete") { row in
                    popup(row.value.onDelete, actions, tint: tint(row, edited(row, \.onDelete)), isEnabled: isEditable(row)) { action in
                        editor.update(\.foreignKeys, row.id, "Change On Delete") { $0.onDelete = action }
                    }
                }
                .width(110)
            }
            .structureTable(rows: rows.count)
        }
    }

    private var checks: some View {
        let rows = editor.draft.checks.filter { editor.matches($0.value.name) }

        return section("Check Constraints", count: rows.count, selection: $selectedChecks) {
            let name = editor.uniqueName("\(editor.name)_check", in: editor.draft.checks.map(\.value.name))
            editor.add(\.checks, Structure.Check(name: name), "Add Check")
        } remove: {
            editor.remove(\.checks, selectedChecks, "Remove Check")
        } content: {
            Table(rows, selection: $selectedChecks) {
                TableColumn("Name") { row in
                    Cell(text: row.value.name, tint: tint(row, edited(row, \.name)), isStruck: row.isRemoved, commit: commit(row) { name in
                        editor.update(\.checks, row.id, "Rename Check") { $0.name = name }
                    })
                }
                TableColumn("Expression") { row in
                    Cell(text: row.value.expression, tint: tint(row, edited(row, \.expression)), isStruck: row.isRemoved, commit: commit(row) { expression in
                        editor.update(\.checks, row.id, "Change Check") { $0.expression = expression }
                    })
                }
            }
            .structureTable(rows: rows.count)
        }
    }

    private var columnNames: [String] {
        editor.draft.columns.filter { !$0.isRemoved }.map(\.value.name)
    }

    private func isEditable<Value>(_ row: StructureEditor.Row<Value>) -> Bool {
        editor.isEditable && !row.isRemoved
    }

    private func commit<Value>(_ row: StructureEditor.Row<Value>, isLocked: Bool = false, _ action: @escaping (String) -> Void) -> ((String) -> Void)? {
        isEditable(row) && !isLocked ? action : nil
    }

    private func edited<Value, Field: Equatable>(_ row: StructureEditor.Row<Value>, _ field: KeyPath<Value, Field>) -> Bool {
        row.origin.map { $0[keyPath: field] != row.value[keyPath: field] } ?? false
    }

    private func tint<Value>(_ row: StructureEditor.Row<Value>, _ isEdited: Bool) -> Color? {
        row.isRemoved ? .red : row.origin == nil ? (editor.isNew ? nil : .green) : isEdited ? .accentColor : nil
    }

    private func check(_ isOn: Bool, tint: Color?, isEnabled: Bool, set: @escaping (Bool) -> Void) -> some View {
        Toggle("Value", isOn: Binding(get: { isOn }, set: set))
            .labelsHidden()
            .disabled(!isEnabled)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 2)
            .background(tint?.opacity(0.18) ?? .clear, in: .rect(cornerRadius: 4))
    }

    private func columnsMenu(_ selected: [String], from names: [String], tint: Color?, isStruck: Bool, isEnabled: Bool, set: @escaping ([String]) -> Void) -> some View {
        Menu {
            ForEach(names, id: \.self) { name in
                Toggle(name, isOn: Binding(get: { selected.contains(name) }, set: { set($0 ? selected + [name] : selected.filter { $0 != name }) }))
            }
        } label: {
            Text(selected.isEmpty ? "Choose…" : selected.joined(separator: ", "))
                .strikethrough(isStruck)
        }
        .menuStyle(.button)
        .buttonStyle(.borderless)
        .disabled(!isEnabled || names.isEmpty)
        .font(.system(size: 12, design: .monospaced))
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 4)
        .padding(.vertical, 2)
        .background(tint?.opacity(0.18) ?? .clear, in: .rect(cornerRadius: 4))
    }

    private func popup(_ value: String, _ choices: [String], tint: Color?, isEnabled: Bool, set: @escaping (String) -> Void) -> some View {
        Picker("Value", selection: Binding(get: { value }, set: set)) {
            ForEach(choices.contains(value) ? choices : [value] + choices, id: \.self) { choice in
                Text(choice.isEmpty ? "Choose…" : choice).tag(choice)
            }
        }
        .labelsHidden()
        .pickerStyle(.menu)
        .buttonStyle(.borderless)
        .disabled(!isEnabled)
        .font(.system(size: 12, design: .monospaced))
        .frame(maxWidth: .infinity, alignment: .leading)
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
    private func cell(_ text: String, _ row: StructureEditor.Row<Structure.Trigger>) -> some View {
        Text(text)
            .font(.system(size: 12, design: .monospaced))
            .strikethrough(row.isRemoved)
            .foregroundStyle(row.isRemoved ? .red : .primary)
    }
}

private struct CommentLine: View {
    let editor: StructureEditor

    @State private var draft: String?
    @FocusState private var isFocused: Bool

    var body: some View {
        let comment = editor.draft.comment
        let isEdited = comment != editor.original?.comment ?? ""

        if let draft {
            TextField("Comment", text: Binding { draft } set: { self.draft = $0 }, prompt: Text("Add a comment"))
                .textFieldStyle(.roundedBorder)
                .font(.system(size: 14))
                .frame(maxWidth: 520)
                .focused($isFocused)
                .onAppear { Task { isFocused = true } }
                .onSubmit(commit)
                .onExitCommand { self.draft = nil }
                .onChange(of: isFocused) { if !isFocused { commit() } }
        } else if !comment.isEmpty || editor.isEditable {
            HStack(spacing: 6) {
                Text(comment.isEmpty ? "Add a comment" : comment)
                    .font(.system(size: 14))
                    .foregroundStyle(comment.isEmpty ? .tertiary : .secondary)
                    .padding(.horizontal, isEdited ? 4 : 0)
                    .background(isEdited ? Color.accentColor.opacity(0.15) : .clear, in: .rect(cornerRadius: 4))
                if isEdited { Tag("edited", tint: .accentColor) }
            }
            .tappable(editor.isEditable) { draft = comment }
        }
    }

    private func commit() {
        guard let draft else { return }
        self.draft = nil
        editor.setComment(draft)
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
            .frame(height: CGFloat(rows) * 29 + 30)
    }
}

struct StructureInspector: View {
    let editor: StructureEditor

    @Environment(Workspace.self) private var workspace

    var body: some View {
        Form {
            Section {
                LabeledContent("Name", value: editor.title)
                LabeledContent("Kind", value: editor.original?.kind == .view ? "View" : "Table")
            }
            if editor.supportsComments, !editor.isNew {
                Section("Comment") {
                    let isEdited = editor.draft.comment != editor.original?.comment ?? ""
                    Cell(text: editor.draft.comment, prompt: "Optional", tint: isEdited ? .accentColor : nil, commit: editor.isEditable ? { editor.setComment($0) } : nil)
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
