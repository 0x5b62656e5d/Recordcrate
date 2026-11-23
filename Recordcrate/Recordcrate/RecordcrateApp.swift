import RecordcrateKit
import SwiftUI
import Truss

@main struct RecordcrateApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environment(delegate.workspace)
                .environment(delegate.shortcuts)
        }
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") { delegate.updater.checkForUpdates() }
            }

            CommandGroup(after: .newItem) {
                Button("New Connection…") { delegate.workspace.newConnection() }
                    .keyboardShortcut(key(.newConnection))

                Button("New Query Tab") { delegate.workspace.newQuery() }
                    .keyboardShortcut(key(.newQueryTab))
                    .disabled(!delegate.workspace.canQuery)

                Button("Edit Connection…") {
                    if let id = delegate.workspace.selection?.connection { delegate.workspace.edit(id) }
                }
                .keyboardShortcut(key(.editConnection))

                Button("Close Tab") {
                    if let tab = delegate.workspace.active { delegate.workspace.close(tab) } else { NSApp.keyWindow?.performClose(nil) }
                }
                .keyboardShortcut(key(.closeTab))
            }

            CommandGroup(replacing: .saveItem) {
                let structure = delegate.workspace.activeStructure
                let browse = delegate.workspace.activeBrowse
                let isPending = structure.map { $0.changeCount > 0 && !$0.isSaving } ?? browse.map { $0.changeCount > 0 && !$0.isSaving } ?? false

                Button("Save Changes") { if let structure { structure.commit() } else { browse?.commit() } }
                    .keyboardShortcut(key(.saveChanges))
                    .disabled(!isPending)
                Button("Preview Changes") { if let structure { structure.showPreview() } else { browse?.showPreview() } }
                    .keyboardShortcut(key(.previewSQL))
                    .disabled(!isPending)
                Button("Discard Changes") { if let structure { structure.discard() } else { browse?.discard() } }
                    .keyboardShortcut(key(.discardChanges))
                    .disabled(!isPending)
                Divider()
                Button("Export…") { delegate.workspace.export() }
                    .keyboardShortcut(key(.export))
                    .disabled(!delegate.workspace.canExport)
            }

            CommandGroup(after: .pasteboard) {
                let browse = delegate.workspace.activeBrowse
                let rows = browse?.isEditable == true && browse?.mode != .structure ? browse?.selection ?? [] : []

                Divider()
                Button("Duplicate Row") { browse?.duplicate(rows) }
                    .keyboardShortcut(key(.duplicateRow))
                    .disabled(rows.isEmpty)
                Button("Delete Row") { browse?.delete(rows) }
                    .keyboardShortcut(key(.deleteRow))
                    .disabled(rows.isEmpty || browse?.isGridFocused != true)
            }

            CommandGroup(after: .sidebar) {
                Button("Toggle Inspector") { delegate.workspace.showsInspector.toggle() }
                    .keyboardShortcut(key(.toggleInspector))
                    .disabled(delegate.workspace.activeStructure != nil)
            }

            CommandGroup(before: .toolbar) {
                let graph = delegate.workspace.activeGraph

                Button("Reload") { delegate.workspace.reloadCurrent() }
                    .keyboardShortcut(key(.reload))
                Divider()
                Button("Zoom In") { graph?.view?.zoom(by: 1.25) }
                    .keyboardShortcut(key(.zoomIn))
                    .disabled(graph == nil)
                Button("Zoom Out") { graph?.view?.zoom(by: 0.8) }
                    .keyboardShortcut(key(.zoomOut))
                    .disabled(graph == nil)
                Button("Zoom to Fit") { graph?.view?.fit() }
                    .keyboardShortcut(key(.zoomToFit))
                    .disabled(graph == nil)
                Divider()
            }

            CommandMenu("Query") {
                let query = delegate.workspace.activeQuery

                Button("Run Statement") { query?.runCurrent() }
                    .keyboardShortcut(key(.runStatement))
                    .disabled(query == nil || query?.isRunning == true)
                Button("Run All") { query?.runAll() }
                    .keyboardShortcut(key(.runAll))
                    .disabled(query == nil || query?.isRunning == true)
                Button("Stop") { query?.stop() }
                    .keyboardShortcut(key(.stop))
                    .disabled(query?.isRunning != true)
            }

            CommandGroup(before: .windowArrangement) {
                Button("Show Previous Tab") { delegate.workspace.selectTab(offset: -1) }
                    .keyboardShortcut(key(.previousTab))
                Button("Show Next Tab") { delegate.workspace.selectTab(offset: 1) }
                    .keyboardShortcut(key(.nextTab))
                Divider()
            }

            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { delegate.settingsWindow.show() }
                    .keyboardShortcut(",")
            }
        }
    }

    private func key(_ command: AppCommand) -> KeyboardShortcut? {
        delegate.shortcuts[command]?.keyboardShortcut
    }
}
