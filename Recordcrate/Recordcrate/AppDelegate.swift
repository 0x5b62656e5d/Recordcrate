import SwiftUI
import Truss

final class AppDelegate: NSObject, NSApplicationDelegate {
    let updater = Updater(repo: "0x5b62656e5d/Recordcrate")
    let workspace = Workspace()

    lazy var settingsWindow = SettingsWindow(panes: [
        SettingsPane("General", systemImage: "gearshape.fill") {
            SettingsDataSection()
        },
        .about(updater: updater),
    ])

    func applicationWillFinishLaunching(_ notification: Notification) {
        NSWindow.allowsAutomaticWindowTabbing = false
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        updater.start()
        Task { await workspace.start() }
    }
}
