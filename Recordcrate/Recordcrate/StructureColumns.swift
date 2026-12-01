import RecordcrateKit
import SwiftUI

struct StructureColumns: View {
    typealias Row = StructureEditor.Row<Structure.Column>

    let editor: StructureEditor
    @Binding var expanded: UUID?

    var body: some View {
        @Bindable var editor = editor

        VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionLabel("Columns")
                Spacer()
                TextField("Find a column", text: $editor.filter, prompt: Text("Find a column"))
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 200)
                    .onExitCommand { editor.filter = "" }
            }
            ForEach(editor.draft.columns.filter { editor.matches($0.value.name) }) { row in
                if expanded == row.id, editor.canEdit(.columns), !row.isRemoved {
                    card(row)
                } else {
                    line(row)
                }
            }
            if editor.canEdit(.columns) {
                Button(action: add) {
                    Label("Add column", systemImage: "plus")
                        .frame(maxWidth: .infinity, minHeight: 40)
                        .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(.separator, style: StrokeStyle(lineWidth: 1, dash: [4, 3])))
            }
        }
    }

    private func line(_ row: Row) -> some View {
        let column = row.value
        let isKey = editor.draft.primaryKey.contains(column.name)
        let isEdited = isEdited(row)
        let reference = reference(column.name)

        return HStack(spacing: 12) {
            ZStack {
                if isKey {
                    Image(systemName: "key.fill").foregroundStyle(.tint)
                } else if reference != nil {
                    Image(systemName: "link").foregroundStyle(.blue)
                }
            }
            .frame(width: 16)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(column.name)
                        .font(.system(size: 13, weight: .semibold, design: .monospaced))
                        .strikethrough(row.isRemoved)
                    editor.status(row, isEdited: isEdited)
                }
                Text(column.type)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
            }
            .lineLimit(1)
            .frame(width: 200, alignment: .leading)
            .opacity(row.isRemoved ? 0.5 : 1)
            Flow {
                if isKey { Tag("primary key", tint: .accentColor) }
                if !column.nullable { Tag("required") }
                if isUnique(column.name) { Tag("unique") }
                if let value = column.default { Tag("default \(value)") }
                if let reference {
                    Tag("→ \(reference.key.references.table).\(reference.column)", tint: .blue)
                    if reference.key.onDelete != "no action" { Tag("on delete \(reference.key.onDelete)") }
                }
            }
            .opacity(row.isRemoved ? 0.5 : 1)
            Spacer(minLength: 0)
            if let comment = column.comment, !comment.isEmpty {
                Text(comment)
                    .italic()
                    .foregroundStyle(.tertiary)
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            if row.isRemoved {
                Button("Undo") { editor.remove(\.columns, [row.id], "Restore Column") }
                    .buttonStyle(.link)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(minHeight: 52)
        .container(editor.tint(row, isEdited: isEdited))
        .tappable(editor.canEdit(.columns) && !row.isRemoved) {
            endEditing()
            expanded = row.id
        }
    }

    private func card(_ row: Row) -> some View {
        let column = row.value
        let unique = uniqueIndex(column.name)

        return VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                Image(systemName: "chevron.left.forwardslash.chevron.right")
                    .foregroundStyle(.secondary)
                Text(column.name)
                    .font(.system(size: 13, weight: .semibold, design: .monospaced))
                editor.status(row, isEdited: isEdited(row))
                Spacer()
                Button("Remove column") {
                    expanded = nil
                    editor.remove(\.columns, [row.id], "Remove Column")
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.red)
                Button("Done") { expanded = nil }
                    .buttonStyle(.bordered)
                    .keyboardShortcut(.cancelAction)
            }
            HStack(alignment: .top, spacing: 12) {
                Labeled("Name") {
                    CommitField(text: column.name) { editor.renameColumn(row.id, to: $0) }
                }
                Labeled("Type") {
                    CommitField(text: column.type, groups: editor.typeGroups) { type in
                        editor.update(\.columns, row.id, "Change Type") { $0.type = type }
                    }
                }
            }
            HStack(alignment: .top, spacing: 12) {
                Labeled("Default") {
                    CommitField(text: column.default ?? "", prompt: "No default", suggestions: editor.defaults + ["No default"]) { value in
                        editor.update(\.columns, row.id, "Change Default") { $0.default = value.isEmpty || value == "No default" ? nil : value }
                    }
                }
                if editor.supportsComments {
                    Labeled("Comment") {
                        CommitField(text: column.comment ?? "") { comment in
                            editor.update(\.columns, row.id, "Change Comment") { $0.comment = comment.isEmpty ? nil : comment }
                        }
                    }
                } else {
                    Color.clear.frame(maxWidth: .infinity, maxHeight: 0)
                }
            }
            HStack(spacing: 20) {
                Toggle("Required", isOn: Binding { !column.nullable } set: { isOn in
                    editor.update(\.columns, row.id, "Change Required") { $0.nullable = !isOn }
                })
                if editor.canEdit(.primaryKey) {
                    Toggle("Primary key", isOn: Binding { editor.draft.primaryKey.contains(column.name) } set: { _ in
                        editor.togglePrimaryKey(column.name)
                    })
                }
                if !editor.isNew, editor.canEdit(.indexes) {
                    Toggle("Unique", isOn: Binding { unique.map { !$0.isRemoved } ?? false } set: { setUnique(column.name, $0) })
                }
            }
            .toggleStyle(.checkbox)
        }
        .padding(14)
        .editingCard()
    }

    private func isEdited(_ row: Row) -> Bool {
        guard let origin = row.origin else { return false }
        let wasKey = editor.original?.primaryKey.contains(origin.name) == true
        return origin != row.value || wasKey != editor.draft.primaryKey.contains(row.value.name)
    }

    private func reference(_ name: String) -> (key: Structure.ForeignKey, column: String)? {
        for row in editor.draft.foreignKeys where !row.isRemoved {
            guard let index = row.value.columns.firstIndex(of: name) else { continue }
            let columns = row.value.references.columns
            return (row.value, columns.indices.contains(index) ? columns[index] : "")
        }
        return nil
    }

    private func uniqueIndex(_ name: String) -> StructureEditor.Row<Structure.Index>? {
        editor.draft.indexes.first { $0.value.unique && !$0.value.primary && $0.value.columns == [name] }
    }

    private func isUnique(_ name: String) -> Bool {
        uniqueIndex(name).map { !$0.isRemoved } ?? false
    }

    private func setUnique(_ name: String, _ isOn: Bool) {
        if let index = uniqueIndex(name) {
            if index.isRemoved == isOn { editor.remove(\.indexes, [index.id], isOn ? "Add Unique" : "Remove Unique") }
        } else if isOn {
            let methods = editor.original?.options.indexMethods ?? []
            let index = Structure.Index(
                name: editor.uniqueName("\(editor.name)_\(name)_key", in: editor.draft.indexes.map(\.value.name)),
                columns: [name],
                unique: true,
                method: methods.contains("btree") ? "btree" : methods.first
            )
            editor.add(\.indexes, index, "Add Unique")
        }
    }

    private func add() {
        let type = switch editor.engine.dialect {
        case .sqlite: "TEXT"
        case .tsql: "nvarchar(255)"
        case .mongo: "string"
        case .console: "keyword"
        case .oracle: "VARCHAR2(255)"
        default: "text"
        }
        let name = editor.uniqueName("column", in: editor.draft.columns.map(\.value.name))
        editor.filter = ""
        editor.add(\.columns, Structure.Column(name: name, type: type), "Add Column")
        expanded = editor.draft.columns.last?.id
    }
}
