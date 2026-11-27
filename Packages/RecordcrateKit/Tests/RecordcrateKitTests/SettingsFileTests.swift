import Foundation
import Testing
@testable import RecordcrateKit

struct SettingsFileTests {
    @Test func movesOnlyChosenSettings() throws {
        let from = try #require(UserDefaults(suiteName: "settings-from-\(UUID().uuidString)"))
        from.set(16.0, forKey: EditorSettings.Key.fontSize)
        from.set("nord", forKey: EditorSettings.Key.darkTheme)
        from.set(["runAll": "cmd+r"], forKey: Shortcuts.defaultsKey)
        from.set("0 0 900 600", forKey: "NSWindow Frame Main")
        from.set(Date(), forKey: "lastUpdateCheck")

        let to = try #require(UserDefaults(suiteName: "settings-to-\(UUID().uuidString)"))
        to.set("10 10 500 400", forKey: "NSWindow Frame Main")
        to.set(false, forKey: EditorSettings.Key.wraps)
        try SettingsFile.load(try SettingsFile.export(from), into: to)

        #expect(to.double(forKey: EditorSettings.Key.fontSize) == 16)
        #expect(to.string(forKey: EditorSettings.Key.darkTheme) == "nord")
        #expect(to.dictionary(forKey: Shortcuts.defaultsKey) as? [String: String] == ["runAll": "cmd+r"])
        #expect(to.object(forKey: EditorSettings.Key.wraps) == nil)
        #expect(to.string(forKey: "NSWindow Frame Main") == "10 10 500 400")
        #expect(to.object(forKey: "lastUpdateCheck") == nil)

        SettingsFile.reset(to)
        #expect(to.object(forKey: EditorSettings.Key.fontSize) == nil)
        #expect(to.string(forKey: "NSWindow Frame Main") == "10 10 500 400")
    }
}
