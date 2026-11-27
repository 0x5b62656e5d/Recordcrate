import AppKit
import Observation
import RecordcrateKit
import SwiftUI

// The theme for the app's current appearance. Default leaves every colour to the system.
@Observable final class AppTheme {
    private(set) var theme = EditorTheme.standard

    @ObservationIgnored private var observation: NSKeyValueObservation?

    init() {
        update()
        NotificationCenter.default.addObserver(self, selector: #selector(update), name: UserDefaults.didChangeNotification, object: nil)
        observation = NSApp.observe(\.effectiveAppearance) { [weak self] _, _ in
            Task { @MainActor [weak self] in self?.update() }
        }
    }

    @objc private func update() {
        let isDark = NSApp.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        let theme = EditorSettings(.standard).theme(dark: isDark)
        if theme != self.theme { self.theme = theme }
    }

    var isThemed: Bool {
        theme != .standard
    }

    var background: NSColor? { NSColor.theme(theme.background) }
    var sidebar: NSColor? { NSColor.theme(theme.sidebar) }
    var surface: NSColor? { NSColor.theme(theme.surface) }
    var text: NSColor? { NSColor.theme(theme.text) }
    var muted: NSColor? { NSColor.theme(theme.muted) }
    var accent: NSColor? { NSColor.theme(theme.accent) }
}

extension View {
    func themed(_ theme: AppTheme) -> some View {
        modifier(Themed(theme: theme))
    }
}

private struct Themed: ViewModifier {
    let theme: AppTheme

    func body(content: Content) -> some View {
        if let text = theme.text, let background = theme.background {
            content
                .foregroundStyle(Color(nsColor: text))
                .tint(theme.accent.map { Color(nsColor: $0) })
                .toolbarBackground(Color(nsColor: background), for: .windowToolbar)
                .toolbarBackgroundVisibility(.visible, for: .windowToolbar)
        } else {
            content
        }
    }
}
