// Colours as hex, so a theme reads the way its authors publish it. A nil colour keeps the system's.
// The editor uses the syntax colours; the rest of the window uses background, sidebar, surface, text, muted and accent.
public nonisolated struct EditorTheme: Identifiable, Hashable, Sendable {
    public let id: String
    public let name: String
    public let isDark: Bool
    public let background: String?
    public let text: String?
    public let keyword: String
    public let string: String
    public let number: String
    public let comment: String
    public let identifier: String
    public let parameter: String
    public var sidebar: String?
    public var surface: String?
    public var muted: String?
    public var accent: String?

    public static let standard = EditorTheme(id: "default", name: "Default", isDark: false, background: nil, text: nil, keyword: "systemPink", string: "systemOrange", number: "systemBlue", comment: "systemGray", identifier: "systemTeal", parameter: "systemPurple")

    public static let all: [EditorTheme] = [
        standard,
        EditorTheme(id: "github-light", name: "GitHub Light", isDark: false, background: "#ffffff", text: "#1f2328", keyword: "#cf222e", string: "#0a3069", number: "#0550ae", comment: "#6e7781", identifier: "#8250df", parameter: "#953800", sidebar: "#f6f8fa", surface: "#eaeef2", muted: "#656d76", accent: "#0969da"),
        EditorTheme(id: "github-dark", name: "GitHub Dark", isDark: true, background: "#0d1117", text: "#e6edf3", keyword: "#ff7b72", string: "#a5d6ff", number: "#79c0ff", comment: "#8b949e", identifier: "#d2a8ff", parameter: "#ffa657", sidebar: "#010409", surface: "#161b22", muted: "#8d96a0", accent: "#2f81f7"),
        EditorTheme(id: "catppuccin-latte", name: "Catppuccin Latte", isDark: false, background: "#eff1f5", text: "#4c4f69", keyword: "#8839ef", string: "#40a02b", number: "#fe640b", comment: "#9ca0b0", identifier: "#04a5e5", parameter: "#d20f39", sidebar: "#e6e9ef", surface: "#ccd0da", muted: "#6c6f85", accent: "#8839ef"),
        EditorTheme(id: "catppuccin-frappe", name: "Catppuccin Frappé", isDark: true, background: "#303446", text: "#c6d0f5", keyword: "#ca9ee6", string: "#a6d189", number: "#ef9f76", comment: "#737994", identifier: "#99d1db", parameter: "#e78284", sidebar: "#292c3c", surface: "#414559", muted: "#a5adce", accent: "#ca9ee6"),
        EditorTheme(id: "catppuccin-macchiato", name: "Catppuccin Macchiato", isDark: true, background: "#24273a", text: "#cad3f5", keyword: "#c6a0f6", string: "#a6da95", number: "#f5a97f", comment: "#6e738d", identifier: "#91d7e3", parameter: "#ed8796", sidebar: "#1e2030", surface: "#363a4f", muted: "#a5adcb", accent: "#c6a0f6"),
        EditorTheme(id: "catppuccin-mocha", name: "Catppuccin Mocha", isDark: true, background: "#1e1e2e", text: "#cdd6f4", keyword: "#cba6f7", string: "#a6e3a1", number: "#fab387", comment: "#6c7086", identifier: "#89dceb", parameter: "#f38ba8", sidebar: "#181825", surface: "#313244", muted: "#a6adc8", accent: "#cba6f7"),
        EditorTheme(id: "gruvbox-light", name: "Gruvbox Light", isDark: false, background: "#fbf1c7", text: "#3c3836", keyword: "#9d0006", string: "#79740e", number: "#8f3f71", comment: "#928374", identifier: "#427b58", parameter: "#af3a03", sidebar: "#f2e5bc", surface: "#ebdbb2", muted: "#7c6f64", accent: "#076678"),
        EditorTheme(id: "gruvbox-dark", name: "Gruvbox Dark", isDark: true, background: "#282828", text: "#ebdbb2", keyword: "#fb4934", string: "#b8bb26", number: "#d3869b", comment: "#928374", identifier: "#8ec07c", parameter: "#fe8019", sidebar: "#1d2021", surface: "#3c3836", muted: "#a89984", accent: "#fe8019"),
        EditorTheme(id: "solarized-light", name: "Solarized Light", isDark: false, background: "#fdf6e3", text: "#657b83", keyword: "#859900", string: "#2aa198", number: "#d33682", comment: "#93a1a1", identifier: "#268bd2", parameter: "#cb4b16", sidebar: "#eee8d5", surface: "#e8e1cc", muted: "#93a1a1", accent: "#268bd2"),
        EditorTheme(id: "solarized-dark", name: "Solarized Dark", isDark: true, background: "#002b36", text: "#839496", keyword: "#859900", string: "#2aa198", number: "#d33682", comment: "#586e75", identifier: "#268bd2", parameter: "#cb4b16", sidebar: "#00212b", surface: "#073642", muted: "#657b83", accent: "#268bd2"),
        EditorTheme(id: "one-light", name: "One Light", isDark: false, background: "#fafafa", text: "#383a42", keyword: "#a626a4", string: "#50a14f", number: "#986801", comment: "#a0a1a7", identifier: "#0184bc", parameter: "#e45649", sidebar: "#f0f0f0", surface: "#e5e5e6", muted: "#a0a1a7", accent: "#4078f2"),
        EditorTheme(id: "one-dark", name: "One Dark", isDark: true, background: "#282c34", text: "#abb2bf", keyword: "#c678dd", string: "#98c379", number: "#d19a66", comment: "#5c6370", identifier: "#56b6c2", parameter: "#e06c75", sidebar: "#21252b", surface: "#2c313a", muted: "#7f848e", accent: "#61afef"),
        EditorTheme(id: "dracula", name: "Dracula", isDark: true, background: "#282a36", text: "#f8f8f2", keyword: "#ff79c6", string: "#f1fa8c", number: "#bd93f9", comment: "#6272a4", identifier: "#8be9fd", parameter: "#ffb86c", sidebar: "#21222c", surface: "#44475a", muted: "#6272a4", accent: "#bd93f9"),
        EditorTheme(id: "nord", name: "Nord", isDark: true, background: "#2e3440", text: "#d8dee9", keyword: "#81a1c1", string: "#a3be8c", number: "#b48ead", comment: "#616e88", identifier: "#88c0d0", parameter: "#d08770", sidebar: "#272c36", surface: "#3b4252", muted: "#8f9bb3", accent: "#88c0d0"),
        EditorTheme(id: "tokyo-night", name: "Tokyo Night", isDark: true, background: "#1a1b26", text: "#c0caf5", keyword: "#bb9af7", string: "#9ece6a", number: "#ff9e64", comment: "#565f89", identifier: "#7dcfff", parameter: "#e0af68", sidebar: "#16161e", surface: "#24283b", muted: "#a9b1d6", accent: "#7aa2f7"),
    ]

    public static func named(_ id: String) -> EditorTheme {
        all.first { $0.id == id } ?? standard
    }

    // The default follows the system in both appearances; every other theme belongs to one.
    public static func choices(dark: Bool) -> [EditorTheme] {
        all.filter { $0 == standard || $0.isDark == dark }
    }
}
