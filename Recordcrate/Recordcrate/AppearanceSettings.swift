import AppKit
import RecordcrateKit
import SwiftUI

enum Appearance: String, CaseIterable {
    case system, light, dark

    var name: NSAppearance.Name? {
        switch self {
        case .system: nil
        case .light: .aqua
        case .dark: .darkAqua
        }
    }

    static var current: Appearance {
        UserDefaults.standard.string(forKey: EditorSettings.Key.appearance).flatMap(Appearance.init) ?? .system
    }
}

struct AppearanceSettings: View {
    private typealias Key = EditorSettings.Key
    private static let sample = "-- Orders of the last month\nSELECT o.id, c.name, sum(i.price) AS total\nFROM orders o\nJOIN customers c ON c.id = o.customer_id\nWHERE o.created_at > :since AND \"status\" = 'paid'\nGROUP BY o.id, c.name\nLIMIT 20"

    @AppStorage(Key.appearance) private var appearance = Appearance.system.rawValue
    @AppStorage(Key.lightTheme) private var lightTheme = EditorTheme.standard.id
    @AppStorage(Key.darkTheme) private var darkTheme = EditorTheme.standard.id

    var body: some View {
        Section {
            Picker("Appearance", selection: $appearance) {
                Text("System").tag(Appearance.system.rawValue)
                Text("Light").tag(Appearance.light.rawValue)
                Text("Dark").tag(Appearance.dark.rawValue)
            }
        } footer: {
            Text("System follows the Mac's setting in System Settings › Appearance.")
        }

        Section {
            theme("Light", selection: $lightTheme, dark: false)
            theme("Dark", selection: $darkTheme, dark: true)
        } header: {
            Text("Themes")
        } footer: {
            Text("Recordcrate uses the light theme while it's light and the dark one while it's dark. Menus, alerts and popovers keep the system's colours.")
        }
    }

    private func theme(_ title: String, selection: Binding<String>, dark: Bool) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Picker(title, selection: selection) {
                ForEach(EditorTheme.choices(dark: dark)) { Text($0.name).tag($0.id) }
            }
            SQLView(text: Self.sample, dialect: .postgres, wraps: false, appearance: dark ? .darkAqua : .aqua)
                .frame(height: 130)
                .clipShape(.rect(cornerRadius: 6))
                .id(selection.wrappedValue)
        }
    }
}
