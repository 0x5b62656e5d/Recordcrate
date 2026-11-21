import SwiftUI
import Truss

@main struct RecordcrateApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environment(delegate.workspace)
        }
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") { delegate.updater.checkForUpdates() }
            }

            CommandGroup(after: .newItem) {
                Button("New Connection…") { delegate.workspace.newConnection() }
                    .keyboardShortcut("n", modifiers: [.command, .shift])

                Button("New Query Tab") { delegate.workspace.newQuery() }
                    .keyboardShortcut("t")
                    .disabled(delegate.workspace.target == nil)

                Button("Edit Connection…") {
                    if let id = delegate.workspace.selection?.connection { delegate.workspace.edit(id) }
                }
                .keyboardShortcut("i")

                Button("Close Tab") {
                    if let tab = delegate.workspace.active { delegate.workspace.close(tab) } else { NSApp.keyWindow?.performClose(nil) }
                }
                .keyboardShortcut("w")
            }

            CommandGroup(replacing: .saveItem) {
                let structure = delegate.workspace.activeStructure
                let browse = delegate.workspace.activeBrowse
                let isPending = structure.map { $0.changeCount > 0 && !$0.isSaving } ?? browse.map { $0.changeCount > 0 && !$0.isSaving } ?? false

                Button("Save Changes") { if let structure { structure.commit() } else { browse?.commit() } }
                    .keyboardShortcut("s")
                    .disabled(!isPending)
                Button("Preview SQL") { if let structure { structure.showPreview() } else { browse?.showPreview() } }
                    .keyboardShortcut("p", modifiers: [.command, .shift])
                    .disabled(!isPending)
                Button("Discard Changes") { if let structure { structure.discard() } else { browse?.discard() } }
                    .disabled(!isPending)
                Divider()
                Button("Export…") { delegate.workspace.export() }
                    .keyboardShortcut("e", modifiers: [.command, .shift])
                    .disabled(!delegate.workspace.canExport)
            }

            CommandGroup(after: .pasteboard) {
                let browse = delegate.workspace.activeBrowse
                let rows = browse?.isEditable == true && browse?.mode != .structure ? browse?.selection ?? [] : []

                Divider()
                Button("Duplicate Row") { browse?.duplicate(rows) }
                    .keyboardShortcut("d")
                    .disabled(rows.isEmpty)
                Button("Delete Row") { browse?.delete(rows) }
                    .keyboardShortcut(.delete, modifiers: [])
                    .disabled(rows.isEmpty || browse?.isGridFocused != true)
            }

            CommandGroup(after: .sidebar) {
                Button("Toggle Inspector") { delegate.workspace.showsInspector.toggle() }
                    .keyboardShortcut("i", modifiers: [.command, .option])
                    .disabled(delegate.workspace.activeStructure != nil)
            }

            CommandGroup(before: .toolbar) {
                let graph = delegate.workspace.activeGraph

                Button("Reload") { delegate.workspace.reloadCurrent() }
                    .keyboardShortcut("r")
                Divider()
                Button("Zoom In") { graph?.view?.zoom(by: 1.25) }
                    .keyboardShortcut("=")
                    .disabled(graph == nil)
                Button("Zoom Out") { graph?.view?.zoom(by: 0.8) }
                    .keyboardShortcut("-")
                    .disabled(graph == nil)
                Button("Zoom to Fit") { graph?.view?.fit() }
                    .keyboardShortcut("0")
                    .disabled(graph == nil)
                Divider()
            }

            CommandMenu("Query") {
                let query = delegate.workspace.activeQuery

                Button("Run Statement") { query?.runCurrent() }
                    .keyboardShortcut(.return)
                    .disabled(query == nil || query?.isRunning == true)
                Button("Run All") { query?.runAll() }
                    .keyboardShortcut(.return, modifiers: [.command, .shift])
                    .disabled(query == nil || query?.isRunning == true)
                Button("Stop") { query?.stop() }
                    .keyboardShortcut(".")
                    .disabled(query?.isRunning != true)
            }

            CommandGroup(before: .windowArrangement) {
                Button("Show Previous Tab") { delegate.workspace.selectTab(offset: -1) }
                    .keyboardShortcut("[", modifiers: [.command, .shift])
                Button("Show Next Tab") { delegate.workspace.selectTab(offset: 1) }
                    .keyboardShortcut("]", modifiers: [.command, .shift])
                Divider()
            }

            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { delegate.settingsWindow.show() }
                    .keyboardShortcut(",")
            }
        }
    }
}
