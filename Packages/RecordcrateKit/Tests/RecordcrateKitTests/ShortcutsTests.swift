import Foundation
import Testing
@testable import RecordcrateKit

struct ShortcutsTests {
    @Test func formatsGlyphsInMacOrder() {
        #expect(Shortcut("\r", [.shift, .command]).glyphs == "⇧⌘↩")
        #expect(Shortcut(".").glyphs == "⌘.")
        #expect(Shortcut("\u{8}", []).glyphs == "⌫")
        #expect(Shortcut("r", [.command, .option]).glyphs == "⌥⌘R")
        #expect(Shortcut("\u{F708}", [.command, .shift, .option, .control]).glyphs == "⌃⌥⇧⌘F5")
        #expect(Shortcut(" ", .control).glyphs == "⌃Space")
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
    }

    @Test func startsFromTodaysShortcuts() {
        let shortcuts = Shortcuts()

        #expect(shortcuts[.reload] == Shortcut("r"))
        #expect(shortcuts[.runAll] == Shortcut("\r", [.shift, .command]))
        #expect(shortcuts[.deleteRow] == Shortcut("\u{8}", []))
        #expect(shortcuts[.discardChanges] == nil)
        #expect(AppCommand.allCases.allSatisfy(shortcuts.isDefault))
        #expect(Set(AppCommand.allCases.compactMap(\.shortcut)).count == AppCommand.allCases.count - 1)
    }

    @Test func movesAConflictingShortcut() {
        let shortcuts = Shortcuts()
        shortcuts.set(Shortcut("r"), for: .runStatement)

        #expect(shortcuts[.runStatement] == Shortcut("r"))
        #expect(shortcuts[.reload] == nil)
        #expect(shortcuts.moved == [.reload: .runStatement])
        #expect(!shortcuts.isDefault(.reload))

        shortcuts.set(Shortcut("r", [.option, .command]), for: .reload)
        #expect(shortcuts.moved.isEmpty)
    }

    @Test func revertsOneOrAll() {
        let shortcuts = Shortcuts()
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
}
