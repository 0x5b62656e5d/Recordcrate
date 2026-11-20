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
                Button("Edit Connection…") {
                    if let id = delegate.workspace.selection?.connection { delegate.workspace.edit(id) }
                }
                .keyboardShortcut("i")
            }

            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { delegate.settingsWindow.show() }
                    .keyboardShortcut(",")
            }
        }
    }
}
