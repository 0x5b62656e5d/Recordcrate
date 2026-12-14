import AppKit
import RecordcrateKit

final class MenuAction: NSObject {
    private let handler: () -> Void

    private init(_ handler: @escaping () -> Void) {
        self.handler = handler
    }

    static func item(_ title: String, shortcut: Shortcut? = nil, handler: @escaping () -> Void) -> NSMenuItem {
        let action = MenuAction(handler)
        let item = NSMenuItem(title: title, action: #selector(run), keyEquivalent: shortcut?.key ?? "")
        item.keyEquivalentModifierMask = shortcut?.modifierFlags ?? []
        item.target = action
        item.representedObject = action
        return item
    }

    @objc private func run() {
        handler()
    }
}
