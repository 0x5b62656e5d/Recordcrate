import RecordcrateKit
import SwiftUI

struct StructureView: View {
    @Environment(AppTheme.self) private var theme
    let editor: StructureEditor
    var total: Page.Total?

    @Environment(Workspace.self) private var workspace
    @State private var expanded: UUID?
    @State private var selectedTrigger: UUID?

    var body: some View {
        Group {
            if editor.pane == .definition || editor.isNew {
                ScrollView {
                    VStack(alignment: .leading, spacing: 28) {
                        header
                        HStack(alignment: .top, spacing: 24) {
                            StructureColumns(editor: editor, expanded: $expanded)
                            StructureCards(editor: editor, expanded: $expanded, selectedTrigger: $selectedTrigger)
                                .frame(width: 340)
                        }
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
                        .padding(.bottom, 24)
                    Group {
                        if editor.pane == .triggers { triggers } else { ddl }
                    }
                    .clipShape(.rect(cornerRadius: 8))
                    .container(nil)
                    .padding([.horizontal, .bottom], 30)
                }
            }
        }
        .background(Color(nsColor: theme.background ?? .textBackgroundColor))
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
                .background(Color(nsColor: theme.sidebar ?? .controlBackgroundColor))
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
                    if !editor.draft.triggers.isEmpty || editor.allows(.triggers) {
                        Text("Triggers").tag(StructureEditor.Pane.triggers)
                    }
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
                SQLView(text: selected?.value.definition ?? "", dialect: editor.engine.dialect)
                    .padding(10)
                    .frame(minHeight: 100)
            }
            Divider()
            HStack {
                if editor.canEdit(.triggers) {
                    Button("Drop Trigger", systemImage: "minus") {
                        if let selected { editor.remove(\.triggers, [selected.id], "Drop Trigger") }
                    }
                    .disabled(selected == nil)
                    .help("Drop the selected trigger")
                }
                Spacer()
                if editor.allows(.triggers) {
                    Button("New Trigger…") { workspace.newQuery(editor.triggerTemplate, on: ref) }
                        .disabled(editor.original?.kind != .table)
                }
            }
            .labelStyle(.iconOnly)
            .padding(.horizontal, 10)
            .frame(height: 38)
        }
    }

    private var ddl: some View {
        let ddl = editor.original?.ddl ?? ""

        return VStack(spacing: 0) {
            SQLView(text: ddl, dialect: editor.engine.dialect)
                .padding(10)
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
                    .background(isEdited ? AnyShapeStyle(.tint.opacity(0.15)) : AnyShapeStyle(.clear), in: .rect(cornerRadius: 4))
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
