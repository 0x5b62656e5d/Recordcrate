import RecordcrateKit
import SwiftUI
import Truss

final class AppDelegate: NSObject, NSApplicationDelegate {
    let updater = Updater(repo: "0x5b62656e5d/Recordcrate")
    let workspace = Workspace()
    let shortcuts = Shortcuts()

    lazy var settingsWindow = SettingsWindow(panes: [
        SettingsPane("General", systemImage: "gearshape.fill") {
            SettingsDataSection()
        },
        SettingsPane("Keyboard", systemImage: "keyboard") {
            KeyboardSettings(shortcuts: shortcuts)
        },
        .about(updater: updater),
    ])

    func applicationWillFinishLaunching(_ notification: Notification) {
        NSWindow.allowsAutomaticWindowTabbing = false
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        updater.start()
        workspace.showSettings = { [weak self] in self?.settingsWindow.show() }
        Task { await workspace.start() }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let count = workspace.tabs.count { $0.pending > 0 }
        guard count > 0 else { return .terminateNow }

        let alert = NSAlert()
        alert.messageText = "You have unsaved changes in \(plural(count, "tab"))."
        alert.informativeText = "Quitting discards them."
        alert.addButton(withTitle: "Quit Anyway")
        alert.addButton(withTitle: "Cancel")
        return alert.runModal() == .alertFirstButtonReturn ? .terminateNow : .terminateCancel
    }

    func applicationWillTerminate(_ notification: Notification) {
        workspace.closeTunnels()
    }
}
