import AppKit
import RecordcrateKit
import SwiftUI

struct Inspector: View {
    @Environment(Workspace.self) private var workspace
    @State private var mode = BrowseTab.Mode.data

    var body: some View {
        if let source = workspace.inspected, let row = source.selection.first, row < source.rows.count + ((source as? BrowseTab)?.changes.inserted ?? 0) {
            let tab = source as? BrowseTab

            VStack(spacing: 0) {
                HStack {
                    Text("Row \(source.offset + row + 1)")
                        .font(.headline)
                    Spacer()
                    Picker("View", selection: $mode) {
                        Text("Fields").tag(BrowseTab.Mode.data)
                        Text("JSON").tag(BrowseTab.Mode.json)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .fixedSize()
                }
                .padding(.horizontal, 12)
                .frame(height: 38)
                Divider()
                ScrollView {
                    if mode == .json {
                        Text(JSONView.object(columns: source.columns, row: tab?.values(row) ?? source.rows[row]))
                            .font(.system(size: 12, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(12)
                    } else {
                        VStack(alignment: .leading, spacing: 12) {
                            ForEach(source.columns.indices, id: \.self) { index in
                                field(source, tab, row: row, column: index)
                            }
                        }
                        .padding(12)
                        .id(row)
                    }
                }
            }
        } else {
            Text("No Row Selected")
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func field(_ source: any GridSource, _ tab: BrowseTab?, row: Int, column: Int) -> Field {
        guard let tab else { return Field(column: source.columns[column], edit: .value(source.rows[row][column]), isStaged: false, stage: nil) }
        let isEditable = tab.isEditable && tab.status(row) != .deleted
        return Field(
            column: source.columns[column],
            edit: tab.edit(row, column),
            isStaged: tab.changes.edits[row]?[column] != nil,
            stage: isEditable ? { tab.stage($0, row: row, column: column) } : nil
        )
    }
}

private struct Field: View {
    let column: Page.Column
    let edit: BrowseTab.Edit
    let isStaged: Bool
    let stage: ((BrowseTab.Edit) -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 4) {
                Text(column.name)
                Text(column.type)
                    .foregroundStyle(.secondary)
            }
            .font(.caption)
            .lineLimit(1)
            editor
        }
        .contextMenu {
            if let stage {
                if column.nullable == true { Button("Set NULL") { stage(.value(nil)) } }
                if column.default != nil { Button("Set DEFAULT") { stage(.default) } }
            }
        }
    }

    @ViewBuilder private var editor: some View {
        if let stage, column.kind != .bytes {
            TextBox(edit: edit, isStaged: isStaged) { stage(.value($0)) }
        } else {
            Text(edit.text ?? (edit == .default ? "DEFAULT" : "NULL"))
                .font(.system(size: 12, design: .monospaced))
                .foregroundStyle(edit.text == nil ? .tertiary : .primary)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(6)
                .fieldBackground(isStaged)
        }
    }
}

private struct TextBox: View {
    let edit: BrowseTab.Edit
    let isStaged: Bool
    var axis = Axis.horizontal
    let commit: (String) -> Void

    @State private var draft = ""
    @FocusState private var isFocused: Bool

    var body: some View {
        TextField("Value", text: $draft, prompt: Text(edit == .default ? "DEFAULT" : "NULL"), axis: axis)
            .labelsHidden()
            .textFieldStyle(.plain)
            .font(.system(size: 12, design: .monospaced))
            .lineLimit(axis == .vertical ? 4 : 1, reservesSpace: axis == .vertical)
            .focused($isFocused)
            .onSubmit(save)
            .onChange(of: isFocused) { if !isFocused { save() } }
            .onChange(of: edit, initial: true) { draft = edit.text ?? "" }
            .onDisappear(perform: save)
            .padding(6)
            .fieldBackground(isStaged)
    }

    private func save() {
        if draft != edit.text ?? "" { commit(draft) }
    }
}

private extension View {
    func fieldBackground(_ isStaged: Bool) -> some View {
        background(isStaged ? Color.accentColor.opacity(0.18) : Color(nsColor: .textBackgroundColor), in: .rect(cornerRadius: 5))
            .overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(.separator))
    }
}
