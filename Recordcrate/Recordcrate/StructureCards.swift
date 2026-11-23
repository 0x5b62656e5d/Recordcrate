import RecordcrateKit
import SwiftUI

struct StructureCards: View {
    let editor: StructureEditor
    @Binding var expanded: UUID?
    @Binding var selectedTrigger: UUID?

    @Environment(Workspace.self) private var workspace
    @State private var isChoosingKey = false

    var body: some View {
        VStack(spacing: 16) {
            if shows(.primaryKey, isEmpty: editor.draft.primaryKey.isEmpty) { primaryKey }
            if !editor.isNew {
                if shows(.indexes, isEmpty: editor.draft.indexes.isEmpty) { indexes }
                if shows(.foreignKeys, isEmpty: editor.draft.foreignKeys.isEmpty && (editor.original?.referencedBy ?? []).isEmpty) { relations }
                if shows(.checks, isEmpty: editor.draft.checks.isEmpty) { checks }
                if shows(.triggers, isEmpty: editor.draft.triggers.isEmpty) { triggers }
            }
        }
    }

    private var primaryKey: some View {
        let key = editor.draft.primaryKey
        let isEdited = !editor.isNew && key != editor.renamed(editor.original?.primaryKey ?? [])
        let name = editor.draft.indexes.first { $0.value.primary }?.value.name ?? ""

        return card("Primary key", section: .primaryKey) {
            plus { isChoosingKey = true }
                .popover(isPresented: $isChoosingKey, arrowEdge: .bottom) {
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(columnNames, id: \.self) { column in
                            Toggle(column, isOn: Binding { editor.draft.primaryKey.contains(column) } set: { _ in editor.togglePrimaryKey(column) })
                                .font(.system(size: 12, design: .monospaced))
                        }
                    }
                    .toggleStyle(.checkbox)
                    .padding(12)
                }
        } content: {
            if key.isEmpty {
                empty("No primary key")
            } else {
                entry(tint: isEdited ? .accentColor : nil, detail: name) {
                    Text(key.joined(separator: ", ")).font(.system(size: 12, weight: .medium, design: .monospaced))
                }
            }
        }
    }

    private var indexes: some View {
        card("Indexes", section: .indexes) {
            plus {
                let methods = editor.original?.options.indexMethods ?? []
                let name = editor.uniqueName("\(editor.name)_idx", in: editor.draft.indexes.map(\.value.name))
                editor.add(\.indexes, Structure.Index(name: name, method: methods.contains("btree") ? "btree" : methods.first), "Add Index")
                expanded = editor.draft.indexes.last?.id
            }
        } content: {
            if editor.draft.indexes.isEmpty { empty("No indexes") }
            ForEach(editor.draft.indexes) { row in
                let index = row.value
                if expanded == row.id, isEditable(row, in: .indexes) {
                    indexEditor(row)
                } else {
                    let condition = index.condition.map { [.mongo, .partiql].contains(editor.engine.dialect) ? " \($0)" : " where \($0)" } ?? ""
                    entry(row, in: \.indexes, isEdited: edited(row) { var index = $0; index.columns = editor.renamed(index.columns); return index }, detail: index.columns.joined(separator: ", ") + condition, note: index.primary && editor.canEdit(.primaryKey) ? "change via Primary key" : nil, canEdit: !index.primary && editor.canEdit(.indexes)) {
                        name(index.name, row)
                        if index.unique { Tag("unique") }
                        if let method = index.method { Tag(method) }
                        if index.condition != nil { Tag("partial") }
                    }
                }
            }
        }
    }

    private var relations: some View {
        let incoming = editor.original?.referencedBy ?? []

        return card("Relations", section: .foreignKeys, accessory: {
            if editor.engine.has(.graph) {
                Button("Show in Graph", systemImage: "point.3.connected.trianglepath.dotted") { workspace.showGraph(editor.id) }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.borderless)
                    .help("Show in Graph")
            }
        }) {
            plus {
                let name = editor.uniqueName("\(editor.name)_fkey", in: editor.draft.foreignKeys.map(\.value.name))
                editor.add(\.foreignKeys, Structure.ForeignKey(name: name, references: .init(schema: editor.schema)), "Add Foreign Key")
                expanded = editor.draft.foreignKeys.last?.id
            }
        } content: {
            if editor.draft.foreignKeys.isEmpty, incoming.isEmpty { empty("No relations") }
            ForEach(editor.draft.foreignKeys) { row in
                let key = row.value
                if expanded == row.id, isEditable(row, in: .foreignKeys) {
                    foreignKeyEditor(row)
                } else {
                    entry(row, in: \.foreignKeys, isEdited: edited(row) { var key = $0; key.columns = editor.renamed(key.columns); return key }, detail: "\(list(key.columns)) → \(key.references.table).\(list(key.references.columns))", canEdit: editor.canEdit(.foreignKeys)) {
                        name("→ \(key.references.table)", row)
                        if key.onDelete != "no action" { Tag("on delete \(key.onDelete)") }
                    }
                }
            }
            ForEach(incoming, id: \.self) { reference in
                let table = reference.schema == editor.schema ? reference.table : "\(reference.schema ?? "").\(reference.table)"
                entry(tint: nil, detail: "\(reference.table).\(list(reference.columns)) → \(list(reference.references))") {
                    Text("← \(table)").font(.system(size: 12, weight: .medium, design: .monospaced))
                    Tag("points here")
                }
                .tappable(true) { workspace.selection = .object(editor.id.connection, editor.database, reference.schema, reference.table) }
                .help("Open \(reference.table)")
            }
        }
    }

    private var checks: some View {
        card("Checks", section: .checks) {
            plus {
                let name = editor.uniqueName("\(editor.name)_check", in: editor.draft.checks.map(\.value.name))
                editor.add(\.checks, Structure.Check(name: name), "Add Check")
                expanded = editor.draft.checks.last?.id
            }
        } content: {
            if editor.draft.checks.isEmpty { empty("No checks") }
            ForEach(editor.draft.checks) { row in
                if expanded == row.id, isEditable(row, in: .checks) {
                    editorCard(row, section: \.checks, noun: "Check") {
                        Labeled("Name") {
                            CommitField(text: row.value.name) { name in editor.update(\.checks, row.id, "Rename Check") { $0.name = name } }
                        }
                        Labeled("Expression") {
                            CommitField(text: row.value.expression) { expression in editor.update(\.checks, row.id, "Change Check") { $0.expression = expression } }
                        }
                    }
                } else {
                    entry(row, in: \.checks, isEdited: edited(row) { $0 }, detail: row.value.expression, canEdit: editor.canEdit(.checks)) {
                        name(row.value.name, row)
                    }
                }
            }
        }
    }

    private var triggers: some View {
        card("Triggers", section: .triggers) {
            plus { workspace.newQuery(editor.triggerTemplate, on: DatabaseRef(connection: editor.id.connection, database: editor.database)) }
                .help("New Trigger…")
        } content: {
            if editor.draft.triggers.isEmpty { empty("No triggers") }
            ForEach(editor.draft.triggers) { row in
                let trigger = row.value
                let firstLine = trigger.definition.split(separator: "\n").first.map(String.init) ?? ""
                entry(row, in: \.triggers, isEdited: false, detail: firstLine, tap: {
                    selectedTrigger = row.id
                    editor.pane = .triggers
                }) {
                    name(trigger.name, row)
                    Tag("\(trigger.timing) \(trigger.events.joined(separator: " or "))")
                }
            }
        }
    }

    private func indexEditor(_ row: StructureEditor.Row<Structure.Index>) -> some View {
        let index = row.value
        let methods = editor.original?.options.indexMethods ?? []

        return editorCard(row, section: \.indexes, noun: "Index") {
            Labeled("Name") {
                CommitField(text: index.name) { name in editor.update(\.indexes, row.id, "Rename Index") { $0.name = name } }
            }
            Labeled("Columns") {
                columnsMenu(index.columns, from: columnNames) { columns in editor.update(\.indexes, row.id, "Change Index Columns") { $0.columns = columns } }
            }
            if !methods.isEmpty {
                Labeled("Method") {
                    popup(index.method ?? "", methods) { method in editor.update(\.indexes, row.id, "Change Index Method") { $0.method = method } }
                }
            }
            Labeled(editor.engine.dialect == .mongo ? "Options" : "Condition") {
                CommitField(text: index.condition ?? "", prompt: "None") { condition in
                    editor.update(\.indexes, row.id, "Change Condition") { $0.condition = condition.isEmpty ? nil : condition }
                }
            }
            Toggle("Unique", isOn: Binding { index.unique } set: { isOn in editor.update(\.indexes, row.id, "Change Unique") { $0.unique = isOn } })
                .toggleStyle(.checkbox)
        }
    }

    private func foreignKeyEditor(_ row: StructureEditor.Row<Structure.ForeignKey>) -> some View {
        let key = row.value
        let target = key.references
        let actions = editor.original?.options.actions ?? []
        let tables = workspace.objects[editor.parent]?.filter { $0.kind == .table }.map(\.name) ?? []

        return editorCard(row, section: \.foreignKeys, noun: "Foreign Key") {
            Labeled("Name") {
                CommitField(text: key.name) { name in editor.update(\.foreignKeys, row.id, "Rename Foreign Key") { $0.name = name } }
            }
            Labeled("Columns") {
                columnsMenu(key.columns, from: columnNames) { columns in editor.update(\.foreignKeys, row.id, "Change Foreign Key Columns") { $0.columns = columns } }
            }
            HStack(alignment: .top, spacing: 8) {
                Labeled("References") {
                    popup(target.table, tables) { table in editor.update(\.foreignKeys, row.id, "Change Referenced Table") { $0.references = .init(schema: target.schema, table: table) } }
                }
                Labeled("Columns") {
                    columnsMenu(target.columns, from: editor.referenced[target.table] ?? []) { columns in
                        editor.update(\.foreignKeys, row.id, "Change Referenced Columns") { $0.references.columns = columns }
                    }
                }
            }
            .task(id: target.table) { await editor.loadReferenced(target.table) }
            HStack(alignment: .top, spacing: 8) {
                Labeled("On update") {
                    popup(key.onUpdate, actions) { action in editor.update(\.foreignKeys, row.id, "Change On Update") { $0.onUpdate = action } }
                }
                Labeled("On delete") {
                    popup(key.onDelete, actions) { action in editor.update(\.foreignKeys, row.id, "Change On Delete") { $0.onDelete = action } }
                }
            }
        }
    }

    private var columnNames: [String] {
        editor.draft.columns.filter { !$0.isRemoved }.map(\.value.name)
    }

    private func isEditable<Value>(_ row: StructureEditor.Row<Value>, in section: Structure.Section) -> Bool {
        editor.canEdit(section) && !row.isRemoved
    }

    private func shows(_ section: Structure.Section, isEmpty: Bool) -> Bool {
        !isEmpty || editor.allows(section)
    }

    private func edited<Value: Equatable>(_ row: StructureEditor.Row<Value>, _ adjust: (Value) -> Value) -> Bool {
        row.origin.map { adjust($0) != row.value } ?? false
    }

    private func list(_ names: [String]) -> String {
        names.count == 1 ? names[0] : "(\(names.joined(separator: ", ")))"
    }

    private func name<Value>(_ text: String, _ row: StructureEditor.Row<Value>) -> some View {
        Text(text)
            .font(.system(size: 12, weight: .medium, design: .monospaced))
            .strikethrough(row.isRemoved)
    }

    private func empty(_ text: String) -> some View {
        Text(text)
            .foregroundStyle(.secondary)
    }

    private func plus(_ action: @escaping () -> Void) -> some View {
        Button("Add", systemImage: "plus", action: action)
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
    }

    private func card(_ title: String, section: Structure.Section, @ViewBuilder accessory: () -> some View = { EmptyView() }, @ViewBuilder trailing: () -> some View, @ViewBuilder content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionLabel(title)
                Spacer()
                accessory()
                if editor.canEdit(section) { trailing() }
            }
            .frame(height: 18)
            content()
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .container(nil)
    }

    private func entry<Value>(_ row: StructureEditor.Row<Value>, in section: WritableKeyPath<StructureEditor.Draft, [StructureEditor.Row<Value>]>, isEdited: Bool, detail: String, note: String? = nil, canEdit: Bool = true, tap: (() -> Void)? = nil, @ViewBuilder title: () -> some View) -> some View {
        entry(tint: editor.tint(row, isEdited: isEdited), detail: detail, note: note, isDimmed: row.isRemoved, undo: row.isRemoved ? { editor.remove(section, [row.id], "Restore") } : nil, title: title)
            .tappable(!row.isRemoved && (tap != nil || canEdit && editor.isEditable)) {
                if let tap { return tap() }
                endEditing()
                expanded = row.id
            }
    }

    private func entry(tint: Color?, detail: String, note: String? = nil, isDimmed: Bool = false, undo: (() -> Void)? = nil, @ViewBuilder title: () -> some View) -> some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 3) {
                Flow(spacing: 6) { title() }
                if !detail.isEmpty {
                    Text(detail)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.tertiary)
                        .lineLimit(2)
                }
                if let note {
                    Text(note)
                        .font(.caption)
                        .foregroundStyle(.tertiary)
                }
            }
            .opacity(isDimmed ? 0.5 : 1)
            Spacer(minLength: 0)
            if let undo {
                Button("Undo", action: undo)
                    .buttonStyle(.link)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(tint?.opacity(0.1) ?? .clear, in: .rect(cornerRadius: 6))
    }

    private func editorCard<Value>(_ row: StructureEditor.Row<Value>, section: WritableKeyPath<StructureEditor.Draft, [StructureEditor.Row<Value>]>, noun: String, @ViewBuilder content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            content()
            HStack {
                Button("Remove") {
                    expanded = nil
                    editor.remove(section, [row.id], "Remove \(noun)")
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.red)
                Spacer()
                Button("Done") { expanded = nil }
                    .buttonStyle(.bordered)
                    .keyboardShortcut(.cancelAction)
            }
        }
        .padding(10)
        .editingCard()
    }

    private func columnsMenu(_ selected: [String], from names: [String], set: @escaping ([String]) -> Void) -> some View {
        Menu(selected.isEmpty ? "Choose…" : selected.joined(separator: ", ")) {
            ForEach(names, id: \.self) { name in
                Toggle(name, isOn: Binding { selected.contains(name) } set: { set($0 ? selected + [name] : selected.filter { $0 != name }) })
            }
        }
        .disabled(names.isEmpty)
        .font(.system(size: 12, design: .monospaced))
    }

    private func popup(_ value: String, _ choices: [String], set: @escaping (String) -> Void) -> some View {
        Picker("Value", selection: Binding(get: { value }, set: set)) {
            ForEach(choices.contains(value) ? choices : [value] + choices, id: \.self) { choice in
                Text(choice.isEmpty ? "Choose…" : choice).tag(choice)
            }
        }
        .labelsHidden()
        .pickerStyle(.menu)
        .font(.system(size: 12, design: .monospaced))
    }
}
