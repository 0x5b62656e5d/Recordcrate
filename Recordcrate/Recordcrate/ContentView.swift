import RecordcrateKit
import SwiftUI

struct ContentView: View {
    @Environment(Workspace.self) private var workspace
    @Environment(AppTheme.self) private var theme
    @Environment(\.undoManager) private var undoManager

    var body: some View {
        @Bindable var workspace = workspace

        NavigationSplitView {
            Sidebar()
                .scrollContentBackground(theme.isThemed ? .hidden : .automatic)
                .background(theme.sidebar.map { Color(nsColor: $0) } ?? .clear)
        } detail: {
            TabArea()
                .background(theme.background.map { Color(nsColor: $0) } ?? .clear)
                .toolbar {
                    ToolbarItem(placement: .navigation) { DatabaseSwitcher() }
                }
                .inspector(isPresented: Binding { workspace.showsInspector && workspace.activeStructure == nil } set: { if workspace.activeStructure == nil { workspace.showsInspector = $0 } }) {
                    Inspector()
                        .background(theme.sidebar.map { Color(nsColor: $0) } ?? .clear)
                        .inspectorColumnWidth(min: 240, ideal: 280, max: 420)
                        .toolbar {
                            Spacer()
                            Button("Toggle Inspector", systemImage: "sidebar.right") { workspace.showsInspector.toggle() }
                        }
                }
        }
        .frame(minWidth: 720, minHeight: 420)
        .themed(theme)
        .overlay {
            if let mode = workspace.palette { Palette(mode: mode) }
        }
        .onChange(of: undoManager, initial: true) { workspace.undoManager = undoManager }
        .sheet(isPresented: Binding { workspace.editing != nil } set: { if !$0 { workspace.editing = nil } }) { ConnectionSheet() }
        .sheet(item: $workspace.askingPassword) { PasswordPrompt(connection: $0) }
        .sheet(item: $workspace.tableAction) { TableActionSheet(action: $0) }
        .sheet(item: $workspace.naming) { FolderSheet(naming: $0) }
        .sheet(item: $workspace.importing) { ImportSheet(model: $0) }
        .sheet(item: $workspace.exporting) { ExportProgress(export: $0).interactiveDismissDisabled() }
        .sheet(isPresented: Binding { workspace.dropping != nil } set: { if !$0 { workspace.dropping = nil } }) {
            if case .object(_, _, _, let name)? = workspace.dropping, let node = workspace.dropping {
                DropTableSheet(name: name) { workspace.dropTable(node) }
            }
        }
        .confirmsDeletion(in: workspace, when: workspace.editing == nil)
    }
}

extension View {
    func confirmsDeletion(in workspace: Workspace, when isActive: Bool = true) -> some View {
        confirmationDialog(
            "Delete “\(workspace.deleting?.name ?? "")”?",
            isPresented: Binding { isActive && workspace.deleting != nil } set: { if !$0 { workspace.deleting = nil } },
            presenting: workspace.deleting
        ) { connection in
            Button("Delete", role: .destructive) { workspace.delete(connection.id) }
        } message: { _ in
            Text("Its saved password is removed from the Keychain too.")
        }
    }
}
