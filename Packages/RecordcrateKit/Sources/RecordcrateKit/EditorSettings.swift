import Foundation

public nonisolated struct EditorSettings: Equatable, Sendable {
    public enum KeywordCase: String, CaseIterable, Sendable {
        case upper, lower, typed
    }

    public enum Key {
        public static let font = "editorFont"
        public static let fontSize = "editorFontSize"
        public static let lineNumbers = "editorLineNumbers"
        public static let currentLine = "editorCurrentLine"
        public static let currentStatement = "editorCurrentStatement"
        public static let wraps = "editorWraps"
        public static let runButtons = "editorRunButtons"
        public static let tabWidth = "editorTabWidth"
        public static let spaces = "editorSpaces"
        public static let keywordCase = "editorKeywordCase"
        public static let lineWidth = "formatterLineWidth"
        public static let zoom = "textZoom"
        public static let appearance = "appearance"
        public static let lightTheme = "lightTheme"
        public static let darkTheme = "darkTheme"
    }

    public static let standard = EditorSettings()
    public static let tabWidths = [2, 4, 8]
    public static let lineWidths = [60, 80, 100, 120]
    public static let zooms = -4...12

    // An empty font name is the system's monospaced font.
    public var font = ""
    public var fontSize = 13.0
    public var lineNumbers = true
    public var currentLine = true
    public var currentStatement = true
    public var wraps = true
    public var runButtons = true
    public var tabWidth = 4
    public var spaces = true
    public var keywordCase = KeywordCase.upper
    public var lineWidth = 80
    // Points added to every content font by ⌘+ and ⌘−, so the editor and the grid keep their difference.
    public var zoom = 0
    public var lightTheme = EditorTheme.standard.id
    public var darkTheme = EditorTheme.standard.id

    public init() {}

    public init(_ defaults: UserDefaults) {
        let standard = Self.standard
        font = defaults.string(forKey: Key.font) ?? standard.font
        fontSize = defaults.object(forKey: Key.fontSize) as? Double ?? standard.fontSize
        lineNumbers = defaults.object(forKey: Key.lineNumbers) as? Bool ?? standard.lineNumbers
        currentLine = defaults.object(forKey: Key.currentLine) as? Bool ?? standard.currentLine
        currentStatement = defaults.object(forKey: Key.currentStatement) as? Bool ?? standard.currentStatement
        wraps = defaults.object(forKey: Key.wraps) as? Bool ?? standard.wraps
        runButtons = defaults.object(forKey: Key.runButtons) as? Bool ?? standard.runButtons
        tabWidth = defaults.object(forKey: Key.tabWidth) as? Int ?? standard.tabWidth
        spaces = defaults.object(forKey: Key.spaces) as? Bool ?? standard.spaces
        keywordCase = defaults.string(forKey: Key.keywordCase).flatMap(KeywordCase.init) ?? standard.keywordCase
        lineWidth = defaults.object(forKey: Key.lineWidth) as? Int ?? standard.lineWidth
        lightTheme = defaults.string(forKey: Key.lightTheme) ?? standard.lightTheme
        darkTheme = defaults.string(forKey: Key.darkTheme) ?? standard.darkTheme
        zoom = (defaults.object(forKey: Key.zoom) as? Int).map { min(max($0, Self.zooms.lowerBound), Self.zooms.upperBound) } ?? standard.zoom
    }

    public func theme(dark: Bool) -> EditorTheme {
        EditorTheme.named(dark ? darkTheme : lightTheme)
    }

    public var editorFontSize: Double {
        fontSize + Double(zoom)
    }

    public var formatting: SQLFormatter.Options {
        SQLFormatter.Options(width: lineWidth, indent: tabWidth, tabs: !spaces, keywordCase: keywordCase)
    }
}
