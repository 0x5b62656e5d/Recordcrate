import RecordcrateKit
import SwiftUI

struct Sidebar: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        @Bindable var workspace = workspace

        VStack(spacing: 0) {
            HStack {
                Text("Connections")
                    .font(.subheadline.bold())
                Spacer()
                Button("New Connection", systemImage: "plus") { workspace.newConnection() }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.borderless)
                    .focusable(false)
            }
            .padding(.leading, 14)
            .padding(.trailing, 20)
            .padding(.vertical, 6)

            SidebarOutline()
        }
        .searchable(text: $workspace.filter, placement: .sidebar, prompt: "Filter")
        .navigationSplitViewColumnWidth(min: 240, ideal: 320)
    }
}

struct DropTableSheet: View {
    let name: String
    let drop: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var typed = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Drop \(name)?")
                .font(.headline)
            Text("The table and all of its rows are deleted. This can't be undone. Type the table's name to confirm.")
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            TextField("Table name", text: $typed, prompt: Text(name))
                .textFieldStyle(.roundedBorder)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Drop Table", role: .destructive) {
                    dismiss()
                    drop()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(typed != name)
            }
        }
        .padding()
        .frame(width: 380)
    }
}

struct TableAction: Identifiable {
    let id = UUID()
    let node: Node
    let isCopy: Bool
}

struct TableActionSheet: View {
    let action: TableAction

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var includesRows = true

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(action.isCopy ? "Duplicate \(current)" : "Rename \(current)")
                .font(.headline)
            TextField("Name", text: $name, prompt: Text("New name"))
                .textFieldStyle(.roundedBorder)
                .onSubmit(run)
            if action.isCopy {
                Toggle("Copy its rows too", isOn: $includesRows)
            }
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(action.isCopy ? "Duplicate" : "Rename", action: run)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!isValid)
            }
        }
        .padding()
        .frame(width: 380)
        .onAppear { name = action.isCopy ? "\(current)_copy" : current }
    }

    private var current: String {
        if case .object(_, _, _, let name) = action.node { name } else { "" }
    }

    private var isValid: Bool {
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        return !trimmed.isEmpty && trimmed != current
    }

    private func run() {
        guard isValid else { return }
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        dismiss()
        if action.isCopy { workspace.copyTable(action.node, as: trimmed, data: includesRows) } else { workspace.renameTable(action.node, to: trimmed) }
    }
}

struct FolderNaming: Identifiable {
    let id = UUID()
    var connection: UUID?
    var folder: String?
}

struct FolderSheet: View {
    let naming: FolderNaming

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(naming.folder.map { "Rename \($0)" } ?? "New Folder")
                .font(.headline)
            TextField("Name", text: $name, prompt: Text("Folder name"))
                .textFieldStyle(.roundedBorder)
                .onSubmit(run)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(naming.folder == nil ? "Create" : "Rename", action: run)
                    .keyboardShortcut(.defaultAction)
                    .disabled(trimmed.isEmpty || trimmed == naming.folder)
            }
        }
        .padding()
        .frame(width: 380)
        .onAppear { name = naming.folder ?? "" }
    }

    private var trimmed: String {
        name.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func run() {
        guard !trimmed.isEmpty, trimmed != naming.folder else { return }
        dismiss()
        if let folder = naming.folder { workspace.renameFolder(folder, to: trimmed) }
        if let connection = naming.connection { workspace.move([connection], to: trimmed) }
    }
}
