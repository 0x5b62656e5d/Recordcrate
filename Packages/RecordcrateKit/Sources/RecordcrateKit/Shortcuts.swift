import Foundation
import Observation

public nonisolated struct Shortcut: Hashable, Sendable {
    public struct Modifiers: OptionSet, Hashable, Sendable {
        public let rawValue: Int

        public init(rawValue: Int) {
            self.rawValue = rawValue
        }

        public static let control = Modifiers(rawValue: 1 << 0)
        public static let option = Modifiers(rawValue: 1 << 1)
        public static let shift = Modifiers(rawValue: 1 << 2)
        public static let command = Modifiers(rawValue: 1 << 3)
    }

    static let modifiers: [(modifier: Modifiers, glyph: String, name: String)] = [
        (.control, "⌃", "ctrl"), (.option, "⌥", "opt"), (.shift, "⇧", "shift"), (.command, "⌘", "cmd"),
    ]
    static let reserved: Set<Shortcut> = [
        Shortcut("q"), Shortcut("h"), Shortcut("h", [.option, .command]), Shortcut("m"), Shortcut(","), Shortcut("`"),
        Shortcut("\t"), Shortcut(" "), Shortcut(" ", [.control, .command]), Shortcut("q", [.control, .command]),
        Shortcut("f", [.control, .command]), Shortcut("3", [.shift, .command]), Shortcut("4", [.shift, .command]), Shortcut("5", [.shift, .command]),
    ]
    static let specials: [String: (glyph: String, name: String)] = [
        "\r": ("↩", "return"), "\u{8}": ("⌫", "delete"), "\u{F728}": ("⌦", "forwardDelete"), "\t": ("⇥", "tab"), " ": ("Space", "space"),
        "\u{F700}": ("↑", "up"), "\u{F701}": ("↓", "down"), "\u{F702}": ("←", "left"), "\u{F703}": ("→", "right"),
        "\u{F729}": ("↖", "home"), "\u{F72B}": ("↘", "end"), "\u{F72C}": ("⇞", "pageUp"), "\u{F72D}": ("⇟", "pageDown"),
    ]

    public let key: String
    public let modifiers: Modifiers

    public init(_ key: String, _ modifiers: Modifiers = .command) {
        self.key = key.lowercased()
        self.modifiers = modifiers
    }

    public var glyphs: String {
        Self.modifiers.filter { modifiers.contains($0.modifier) }.map(\.glyph).joined() + (Self.specials[key]?.glyph ?? functionKey.map { "F\($0)" } ?? key.uppercased())
    }

    public var encoded: String {
        (Self.modifiers.filter { modifiers.contains($0.modifier) }.map(\.name) + [Self.specials[key]?.name ?? functionKey.map { "f\($0)" } ?? key]).joined(separator: "+")
    }

    public init?(encoded: String) {
        var name = Substring(encoded)
        var modifiers: Modifiers = []
        for (modifier, _, prefix) in Self.modifiers where name.hasPrefix(prefix + "+") {
            modifiers.insert(modifier)
            name = name.dropFirst(prefix.count + 1)
        }

        if let special = Self.specials.first(where: { $0.value.name == name }) {
            self.init(special.key, modifiers)
        } else if name.count > 1, name.hasPrefix("f"), let number = Int(name.dropFirst()), (1...19).contains(number), let scalar = UnicodeScalar(0xF703 + number) {
            self.init(String(scalar), modifiers)
        } else if name.count == 1 {
            self.init(String(name), modifiers)
        } else {
            return nil
        }
    }

    public var isAllowed: Bool {
        if functionKey != nil { return true }
        if Self.specials[key] != nil { return !modifiers.isEmpty }
        let isPrintable = key.count == 1 && key.unicodeScalars.allSatisfy { ![.control, .privateUse, .spaceSeparator].contains($0.properties.generalCategory) }
        return isPrintable && !modifiers.isDisjoint(with: [.command, .option, .control])
    }

    public var isReserved: Bool {
        Self.reserved.contains(self)
    }

    var functionKey: Int? {
        guard key.unicodeScalars.count == 1, let value = key.unicodeScalars.first?.value, (0xF704...0xF716).contains(value) else { return nil }
        return Int(value) - 0xF703
    }
}

public nonisolated enum AppCommand: String, CaseIterable, Sendable {
    case openQuickly, commandPalette
    case newConnection, editConnection, disconnect, reload
    case newQueryTab, closeTab, previousTab, nextTab
    case runStatement, runAll, stop, explain, analyze, formatQuery, showFavorites, showHistory
    case saveChanges, previewSQL, discardChanges
    case duplicateRow, deleteRow, toggleInspector, `import`, export
    case createTable, showRelationships
    case zoomIn, zoomOut, zoomToFit

    public static let groups = ["General", "Connections", "Tabs", "Query", "Editing", "Table", "Graph", "View"]

    public var title: String { info.title }
    public var group: String { info.group }
    public var shortcut: Shortcut? { info.shortcut }

    private var info: (title: String, group: String, shortcut: Shortcut?) {
        switch self {
        case .openQuickly: ("Open Quickly…", "General", Shortcut("p"))
        case .commandPalette: ("Command Palette…", "General", Shortcut("p", [.shift, .command]))
        case .newConnection: ("New Connection…", "Connections", Shortcut("n", [.shift, .command]))
        case .editConnection: ("Edit Connection…", "Connections", Shortcut("i"))
        case .disconnect: ("Disconnect", "Connections", nil)
        case .reload: ("Reload", "Connections", Shortcut("r"))
        case .newQueryTab: ("New Query Tab", "Tabs", Shortcut("t"))
        case .closeTab: ("Close Tab", "Tabs", Shortcut("w"))
        case .previousTab: ("Show Previous Tab", "Tabs", Shortcut("[", [.shift, .command]))
        case .nextTab: ("Show Next Tab", "Tabs", Shortcut("]", [.shift, .command]))
        case .runStatement: ("Run Statement", "Query", Shortcut("\r"))
        case .runAll: ("Run All", "Query", Shortcut("\r", [.shift, .command]))
        case .stop: ("Stop", "Query", Shortcut("."))
        case .explain: ("Explain", "Query", Shortcut("e", [.option, .command]))
        case .analyze: ("Explain Analyze", "Query", Shortcut("e", [.option, .shift, .command]))
        case .formatQuery: ("Format Query", "Query", Shortcut("l", [.option, .command]))
        case .showFavorites: ("Favorites", "Query", nil)
        case .showHistory: ("History", "Query", Shortcut("y"))
        case .saveChanges: ("Save Changes", "Editing", Shortcut("s"))
        case .previewSQL: ("Preview Changes", "Editing", Shortcut("p", [.option, .command]))
        case .discardChanges: ("Discard Changes", "Editing", nil)
        case .duplicateRow: ("Duplicate Row", "Table", Shortcut("d"))
        case .deleteRow: ("Delete Row", "Table", Shortcut("\u{8}", []))
        case .toggleInspector: ("Toggle Inspector", "Table", Shortcut("i", [.option, .command]))
        case .import: ("Import…", "Table", Shortcut("i", [.shift, .command]))
        case .export: ("Export…", "Table", Shortcut("e", [.shift, .command]))
        case .createTable: ("Create Table…", "Table", nil)
        case .showRelationships: ("Show Relationships", "Graph", nil)
        case .zoomIn: ("Zoom In", "View", Shortcut("="))
        case .zoomOut: ("Zoom Out", "View", Shortcut("-"))
        case .zoomToFit: ("Actual Size", "View", Shortcut("0"))
        }
    }
}

@Observable public final class Shortcuts {
    public static let defaultsKey = "keyboardShortcuts"
    private static let none = "none"

    public private(set) var overrides: [AppCommand: Shortcut?] = [:]
    public private(set) var moved: [AppCommand: AppCommand] = [:]

    @ObservationIgnored private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        for (id, value) in defaults.dictionary(forKey: Self.defaultsKey) as? [String: String] ?? [:] {
            guard let command = AppCommand(rawValue: id) else { continue }
            if value == Self.none { overrides[command] = .some(nil) } else if let shortcut = Shortcut(encoded: value) { overrides[command] = shortcut }
        }
    }

    public subscript(command: AppCommand) -> Shortcut? {
        overrides[command] ?? command.shortcut
    }

    public func isDefault(_ command: AppCommand) -> Bool {
        !overrides.keys.contains(command)
    }

    public func set(_ shortcut: Shortcut?, for command: AppCommand) {
        if let shortcut {
            for other in AppCommand.allCases where other != command && self[other] == shortcut {
                store(nil, for: other)
                moved[other] = command
            }
        }
        store(shortcut, for: command)
        moved[command] = nil
        save()
    }

    public func revert(_ command: AppCommand) {
        set(command.shortcut, for: command)
    }

    public func revertAll() {
        overrides = [:]
        moved = [:]
        save()
    }

    private func store(_ shortcut: Shortcut?, for command: AppCommand) {
        if shortcut == command.shortcut { overrides[command] = nil } else { overrides[command] = .some(shortcut) }
    }

    private func save() {
        guard !overrides.isEmpty else { return defaults.removeObject(forKey: Self.defaultsKey) }
        defaults.set(overrides.reduce(into: [String: String]()) { $0[$1.key.rawValue] = $1.value?.encoded ?? Self.none }, forKey: Self.defaultsKey)
    }
}
