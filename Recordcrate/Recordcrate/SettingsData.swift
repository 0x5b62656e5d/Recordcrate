import AppKit
import RecordcrateKit
import SwiftUI
import Truss
import UniformTypeIdentifiers

struct SettingsData: View {
    @State private var isConfirmingReset = false

    var body: some View {
        Section {
            LabeledContent("Export") {
                Button("Export settings…", action: export)
            }
            LabeledContent("Import") {
                Button("Import settings…", action: load)
            }
            LabeledContent("Reset") {
                Button("Reset settings and restart…") { isConfirmingReset = true }
            }
        } header: {
            Text("Settings Data")
        } footer: {
            Text("Covers the choices in these settings and your keyboard shortcuts. Connections, favorites and window positions stay as they are.")
        }
        .alert("Reset all settings?", isPresented: $isConfirmingReset) {
            Button("Reset and Restart", role: .destructive) {
                SettingsFile.reset(.standard)
                NSApp.relaunch()
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Recordcrate restarts with its default settings and shortcuts.")
        }
    }

    private func export() {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "Recordcrate Settings.plist"
        panel.allowedContentTypes = [.propertyList]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            try SettingsFile.export(.standard).write(to: url)
        } catch {
            NSAlert(error: error).runModal()
        }
    }

    private func load() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.propertyList]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            try SettingsFile.load(Data(contentsOf: url), into: .standard)
            NSApp.relaunch()
        } catch {
            NSAlert(error: error).runModal()
        }
    }
}
