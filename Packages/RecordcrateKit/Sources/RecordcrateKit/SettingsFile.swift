import Foundation

// The settings a person chose, as a plist. Window frames, file dialog folders and update checks stay out,
// so moving the file to another Mac changes nothing but those choices.
public enum SettingsFile {
    public static let keys: [String] = [
        EditorSettings.Key.font, EditorSettings.Key.fontSize, EditorSettings.Key.lineNumbers, EditorSettings.Key.currentLine,
        EditorSettings.Key.currentStatement, EditorSettings.Key.wraps, EditorSettings.Key.runButtons, EditorSettings.Key.tabWidth,
        EditorSettings.Key.spaces, EditorSettings.Key.keywordCase, EditorSettings.Key.lineWidth, EditorSettings.Key.zoom,
        EditorSettings.Key.appearance, EditorSettings.Key.lightTheme, EditorSettings.Key.darkTheme,
        Shortcuts.defaultsKey, "pageSize", "restoresTabs", "checksForUpdates",
    ]

    public static func export(_ defaults: UserDefaults) throws -> Data {
        let chosen = keys.reduce(into: [String: Any]()) { settings, key in settings[key] = defaults.object(forKey: key) }
        return try PropertyListSerialization.data(fromPropertyList: chosen, format: .xml, options: 0)
    }

    // A setting the file leaves out goes back to its default, so the result matches the file exactly.
    public static func load(_ data: Data, into defaults: UserDefaults) throws {
        guard let settings = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else {
            throw CocoaError(.fileReadCorruptFile)
        }
        for key in keys {
            if let value = settings[key] { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
        }
    }

    public static func reset(_ defaults: UserDefaults) {
        for key in keys { defaults.removeObject(forKey: key) }
    }
}
