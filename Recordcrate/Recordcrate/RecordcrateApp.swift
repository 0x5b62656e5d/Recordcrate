import SwiftUI
import Truss

@main struct RecordcrateApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate

    var body: some Scene {
        WindowGroup {
            ContentView(driverStatus: delegate.driverStatus)
        }
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") { delegate.updater.checkForUpdates() }
            }

            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { delegate.settingsWindow.show() }
                    .keyboardShortcut(",")
            }
        }
    }
}
