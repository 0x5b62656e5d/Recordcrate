import Foundation
import Testing
@testable import RecordcrateKit

struct ShortcutsTests {
    private let suite = "recordcrate-tests-\(UUID().uuidString)"

    @Test func formatsGlyphsInMacOrder() {
        #expect(Shortcut("\r", [.shift, .command]).glyphs == "⇧⌘↩")
        #expect(Shortcut(".").glyphs == "⌘.")
        #expect(Shortcut("\u{8}", []).glyphs == "⌫")
        #expect(Shortcut("r", [.command, .option]).glyphs == "⌥⌘R")
        #expect(Shortcut("\u{F708}", [.command, .shift, .option, .control]).glyphs == "⌃⌥⇧⌘F5")
        #expect(Shortcut(" ", .control).glyphs == "⌃Space")
    }

    @Test func encodesAndDecodesShortcuts() {
        let cases: [(Shortcut, String)] = [
            (Shortcut("r", [.option, .command]), "opt+cmd+r"),
            (Shortcut("\r", [.shift, .command]), "shift+cmd+return"),
            (Shortcut("\u{8}", []), "delete"),
            (Shortcut("\u{F70D}", .control), "ctrl+f10"),
            (Shortcut("+"), "cmd++"),
            (Shortcut("f"), "cmd+f"),
        ]
        for (shortcut, encoded) in cases {
            #expect(shortcut.encoded == encoded)
            #expect(Shortcut(encoded: encoded) == shortcut)
        }
        #expect(Shortcut(encoded: "cmd+nonsense") == nil)
        #expect(Shortcut(encoded: "none") == nil)
    }

    @Test func allowsOnlyRealKeyEquivalents() {
        #expect(Shortcut("r").isAllowed)
        #expect(Shortcut("r", .control).isAllowed)
        #expect(!Shortcut("r", []).isAllowed)
        #expect(!Shortcut("r", .shift).isAllowed)
        #expect(!Shortcut("5", []).isAllowed)
        #expect(Shortcut("\u{F704}", []).isAllowed)
        #expect(Shortcut("\u{8}", .shift).isAllowed)
        #expect(!Shortcut("\u{8}", []).isAllowed)
        #expect(!Shortcut("\r", []).isAllowed)
        #expect(!Shortcut("\u{1B}", .command).isAllowed)
        #expect(Shortcut("q").isReserved)
        #expect(Shortcut(",").isReserved)
        #expect(Shortcut("4", [.shift, .command]).isReserved)
        #expect(!Shortcut("r").isReserved)
    }

    @Test func startsFromTodaysShortcuts() {
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let shortcuts = Shortcuts(defaults: defaults)

        #expect(shortcuts[.reload] == Shortcut("r"))
        #expect(shortcuts[.runAll] == Shortcut("\r", [.shift, .command]))
        #expect(shortcuts[.deleteRow] == Shortcut("\u{8}", []))
        #expect(shortcuts[.discardChanges] == nil)
        #expect(AppCommand.allCases.allSatisfy(shortcuts.isDefault))
        let taken = AppCommand.allCases.compactMap(\.shortcut)
        #expect(Set(taken).count == taken.count)
    }

    @Test func movesAConflictingShortcut() {
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let shortcuts = Shortcuts(defaults: defaults)
        shortcuts.set(Shortcut("r"), for: .runStatement)

        #expect(shortcuts[.runStatement] == Shortcut("r"))
        #expect(shortcuts[.reload] == nil)
        #expect(shortcuts.moved == [.reload: .runStatement])
        #expect(!shortcuts.isDefault(.reload))

        shortcuts.set(Shortcut("r", [.option, .command]), for: .reload)
        #expect(shortcuts.moved.isEmpty)
    }

    @Test func revertsOneOrAll() {
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let shortcuts = Shortcuts(defaults: defaults)
        shortcuts.set(nil, for: .stop)
        shortcuts.set(Shortcut("k"), for: .reload)
        #expect(shortcuts[.stop] == nil)

        shortcuts.revert(.stop)
        #expect(shortcuts[.stop] == Shortcut("."))
        #expect(shortcuts.isDefault(.stop))

        shortcuts.set(Shortcut("."), for: .zoomIn)
        shortcuts.revert(.stop)
        #expect(shortcuts[.zoomIn] == nil)
        #expect(shortcuts.moved == [.zoomIn: .stop])

        shortcuts.revertAll()
        #expect(AppCommand.allCases.allSatisfy(shortcuts.isDefault))
        #expect(shortcuts.moved.isEmpty)
    }

    @Test func storesOnlyChangedShortcuts() {
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let shortcuts = Shortcuts(defaults: defaults)
        shortcuts.set(Shortcut("r", [.option, .command]), for: .reload)
        shortcuts.set(nil, for: .stop)
        shortcuts.set(Shortcut("t"), for: .newQueryTab)

        #expect(defaults.dictionary(forKey: Shortcuts.defaultsKey) as? [String: String] == ["reload": "opt+cmd+r", "stop": "none"])

        let reloaded = Shortcuts(defaults: defaults)
        #expect(reloaded[.reload] == Shortcut("r", [.option, .command]))
        #expect(reloaded[.stop] == nil)
        #expect(!reloaded.isDefault(.stop))
        #expect(reloaded.isDefault(.newQueryTab))

        reloaded.revertAll()
        #expect(defaults.object(forKey: Shortcuts.defaultsKey) == nil)
    }
}
