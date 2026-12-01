import RecordcrateKit
import SwiftUI
import Truss

@main struct RecordcrateApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate

    var body: some Scene {
        Window("Recordcrate", id: "main") {
            ContentView()
                .environment(delegate.workspace)
                .environment(delegate.shortcuts)
                .environment(delegate.theme)
        }
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") { delegate.updater.checkForUpdates() }
            }

            CommandGroup(after: .newItem) {
                item(.newConnection)
                item(.newQueryTab)
                item(.openQuickly)
                item(.editConnection)
                item(.closeTab)
            }

            CommandGroup(replacing: .saveItem) {
                item(.saveChanges)
                item(.previewSQL)
                item(.discardChanges)
                Divider()
                item(.import)
                item(.export)
            }

            CommandGroup(after: .pasteboard) {
                Divider()
                item(.duplicateRow)
                item(.deleteRow)
            }

            CommandGroup(after: .sidebar) {
                item(.toggleInspector)
            }

            CommandGroup(before: .toolbar) {
                item(.commandPalette)
                Divider()
                item(.reload)
                Divider()
                item(.zoomIn)
                item(.zoomOut)
                item(.zoomToFit)
                Divider()
            }

            CommandMenu("Query") {
                item(.runStatement)
                item(.runAll)
                item(.stop)
                Divider()
                item(.explain)
                item(.analyze)
                Divider()
                item(.formatQuery)
                Divider()
                item(.showFavorites)
                item(.showHistory)
            }

            CommandMenu("Database") {
                item(.createTable)
                item(.showRelationships)
                Divider()
                item(.disconnect)
            }

            CommandGroup(before: .windowArrangement) {
                item(.previousTab)
                item(.nextTab)
                Divider()
            }

            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { delegate.settingsWindow.show() }
                    .keyboardShortcut(",")
            }
        }
    }

    private func item(_ command: AppCommand) -> some View {
        Button(delegate.workspace.title(for: command)) { delegate.workspace.perform(command) }
            .keyboardShortcut(delegate.shortcuts[command]?.keyboardShortcut)
            .disabled(!delegate.workspace.canPerform(command))
    }
}
