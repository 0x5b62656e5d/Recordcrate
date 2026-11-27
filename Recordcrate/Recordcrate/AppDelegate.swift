import RecordcrateKit
import SwiftUI
import Truss

final class AppDelegate: NSObject, NSApplicationDelegate {
    let updater = Updater(repo: "0x5b62656e5d/Recordcrate")
    let workspace = Workspace()
    let shortcuts = Shortcuts()
    lazy var theme = AppTheme()

    lazy var settingsWindow = SettingsWindow(panes: [
        SettingsPane("General", systemImage: "gearshape.fill") {
            Section("Tabs") {
                RestoreTabsToggle()
            }
            SettingsDataSection()
        },
        SettingsPane("Appearance", systemImage: "paintpalette") {
            AppearanceSettings()
        },
        SettingsPane("Query Editor", systemImage: "text.cursor") {
            EditorSettingsView()
        },
        SettingsPane("Keyboard", systemImage: "keyboard") {
            KeyboardSettings(shortcuts: shortcuts)
        },
        .about(updater: updater),
    ])

    func applicationWillFinishLaunching(_ notification: Notification) {
        NSWindow.allowsAutomaticWindowTabbing = false
        applyAppearance()
        NotificationCenter.default.addObserver(self, selector: #selector(applyAppearance), name: UserDefaults.didChangeNotification, object: nil)
    }

    @objc private func applyAppearance() {
        let name = Appearance.current.name
        if NSApp.appearance?.name != name { NSApp.appearance = name.flatMap(NSAppearance.init(named:)) }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // ⌃⇥ and ⌃⇧⇥ cycle tabs as in Safari and Xcode, and ⌘+ zooms like ⌘=, alongside the configurable shortcuts.
        NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let modifiers = event.modifierFlags.intersection([.control, .shift, .option, .command])
            if let self, modifiers == [.command, .shift], event.charactersIgnoringModifiers == "+" || event.keyCode == 24, shortcuts[.zoomIn] == AppCommand.zoomIn.shortcut {
                if workspace.canPerform(.zoomIn) { workspace.perform(.zoomIn) }
                return nil
            }
            guard let self, event.keyCode == 48, modifiers == .control || modifiers == [.control, .shift], event.window?.attachedSheet == nil else { return event }
            workspace.selectTab(offset: modifiers.contains(.shift) ? -1 : 1)
            return nil
        }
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

    func applicationDidResignActive(_ notification: Notification) {
        workspace.saveTabs()
    }

    func applicationWillTerminate(_ notification: Notification) {
        workspace.writeTabs(waiting: true)
        workspace.closeTunnels()
    }
}

private struct RestoreTabsToggle: View {
    @AppStorage("restoresTabs") private var restoresTabs = true

    var body: some View {
        Toggle("Reopen tabs on launch", isOn: $restoresTabs)
    }
}
