import RecordcrateKit
import SwiftUI

struct StructureColumns: View {
    typealias Row = StructureEditor.Row<Structure.Column>

    let editor: StructureEditor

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
                line(row)
            }
            if editor.isEditable {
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

    private func add() {
        let type = editor.engine == "sqlite" ? "TEXT" : "text"
        let name = editor.uniqueName("column", in: editor.draft.columns.map(\.value.name))
        editor.filter = ""
        editor.add(\.columns, Structure.Column(name: name, type: type), "Add Column")
    }
}
