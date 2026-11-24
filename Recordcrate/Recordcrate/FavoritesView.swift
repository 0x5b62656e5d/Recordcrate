import AppKit
import RecordcrateKit
import SwiftUI

struct FavoritesView: View {
    let tab: QueryTab
    let dismiss: () -> Void

    @Environment(Workspace.self) private var workspace
    @State private var search = ""
    @State private var editing: Favorite?

    var body: some View {
        if let editing {
            FavoriteEditor(favorite: editing, connection: tab.id.connection, connectionName: tab.connectionName) { saved in
                if let saved { workspace.favorites.save(saved) }
                self.editing = nil
            }
        } else {
            list
        }
    }

    private var list: some View {
        let favorites = workspace.favorites.search(search, connection: tab.id.connection, dialect: tab.engine.dialect)

        return VStack(spacing: 0) {
            TextField("Search favorites", text: $search)
                .textFieldStyle(.roundedBorder)
                .padding(10)
            Divider()
            if favorites.isEmpty {
                Text(search.isEmpty ? "No favorites yet" : "No matches")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                List(favorites) { favorite in
                    Button { open(favorite) } label: { row(favorite) }
                        .buttonStyle(.plain)
                        .help("Click to insert, ⌥-click to open in a new tab")
                        .contextMenu {
                            Button("Edit…") { editing = favorite }
                            Button("Open in New Tab") {
                                workspace.newQuery(favorite.statement, on: tab.ref)
                                dismiss()
                            }
                            Divider()
                            Button("Delete", role: .destructive) { workspace.favorites.delete(favorite.id) }
                        }
                }
            }
            Divider()
            Button(hasSelection ? "Save Selection as Favorite…" : "Save Query as Favorite…", systemImage: "plus") {
                editing = Favorite(name: "", statement: statement, dialect: tab.engine.dialect, connection: tab.id.connection)
            }
            .buttonStyle(.borderless)
            .disabled(statement.isEmpty)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(10)
        }
        .frame(width: 420, height: 380)
    }

    private func row(_ favorite: Favorite) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack {
                Text(favorite.name)
                Spacer()
                if favorite.connection == nil {
                    Image(systemName: "globe")
                        .foregroundStyle(.secondary)
                        .help("Shown in every \(tab.engine.name) connection")
                }
            }
            Text(favorite.statement)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
                .lineLimit(2)
        }
        .padding(.vertical, 2)
        .contentShape(.rect)
    }

    private var hasSelection: Bool {
        tab.editor.text.selectedRange().length > 0
    }

    private var statement: String {
        let text = tab.editor.text
        let part = hasSelection ? (text.string as NSString).substring(with: text.selectedRange()) : text.string
        return part.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func open(_ favorite: Favorite) {
        if NSEvent.modifierFlags.contains(.option) {
            workspace.newQuery(favorite.statement, on: tab.ref)
        } else {
            tab.editor.insert(favorite.statement)
        }
        dismiss()
    }
}

struct FavoriteEditor: View {
    @State var favorite: Favorite
    let connection: UUID
    let connectionName: String
    let finish: (Favorite?) -> Void

    @FocusState private var isFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            TextField("Name", text: $favorite.name)
                .textFieldStyle(.roundedBorder)
                .focused($isFocused)
                .onSubmit(save)
            TextEditor(text: $favorite.statement)
                .font(.system(size: 12, design: .monospaced))
                .autocorrectionDisabled()
                .border(.separator)
            Toggle("Only for \(connectionName)", isOn: Binding { favorite.connection != nil } set: { favorite.connection = $0 ? connection : nil })
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { finish(nil) }
                    .keyboardShortcut(.cancelAction)
                Button("Save", action: save)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!isComplete)
            }
        }
        .padding()
        .frame(width: 420, height: 380)
        .onAppear { isFocused = true }
    }

    private var isComplete: Bool {
        ![favorite.name, favorite.statement].contains { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }

    private func save() {
        if isComplete { finish(favorite) }
    }
}
