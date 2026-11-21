import AppKit
import RecordcrateKit
import SwiftUI

extension Shortcut {
    private static let flags: [(Modifiers, EventModifiers, NSEvent.ModifierFlags)] = [
        (.control, .control, .control), (.option, .option, .option), (.shift, .shift, .shift), (.command, .command, .command),
    ]

    var keyboardShortcut: KeyboardShortcut {
        KeyboardShortcut(KeyEquivalent(Character(key)), modifiers: Self.flags.reduce(into: []) { if modifiers.contains($1.0) { $0.insert($1.1) } })
    }

    var modifierFlags: NSEvent.ModifierFlags {
        Self.flags.reduce(into: []) { if modifiers.contains($1.0) { $0.insert($1.2) } }
    }
}
