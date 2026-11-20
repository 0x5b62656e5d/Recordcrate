import SwiftUI
import Truss

final class AppDelegate: NSObject, NSApplicationDelegate {
    let updater = Updater(repo: "0x5b62656e5d/Recordcrate")

    lazy var settingsWindow = SettingsWindow(panes: [
        SettingsPane("General", systemImage: "gearshape.fill") {
            SettingsDataSection()
        },
        .about(updater: updater),
    ])

    func applicationDidFinishLaunching(_ notification: Notification) {
        updater.start()
    }
}
