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

    init(_ key: String, flags: NSEvent.ModifierFlags) {
        self.init(key, Self.flags.reduce(into: []) { if flags.contains($1.2) { $0.insert($1.0) } })
    }
}

struct KeyboardSettings: View {
    let shortcuts: Shortcuts

    @State private var query = ""
    @State private var isConfirmingReset = false

    var body: some View {
        Section {
            SearchField(text: $query)
        }

        ForEach(AppCommand.groups, id: \.self) { group in
            let commands = AppCommand.allCases.filter { $0.group == group && matches($0) }
            if !commands.isEmpty {
                Section(group) {
                    ForEach(commands, id: \.self, content: row)
                }
            }
        }

        Section {
            HStack {
                Spacer()
                Button("Restore All Defaults…") { isConfirmingReset = true }
                    .disabled(shortcuts.overrides.isEmpty)
            }
        }
        .alert("Restore all keyboard shortcuts?", isPresented: $isConfirmingReset) {
            Button("Restore Defaults", role: .destructive) { shortcuts.revertAll() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Every command goes back to its default shortcut.")
        }
    }

    private func row(_ command: AppCommand) -> some View {
        LabeledContent {
            HStack(spacing: 6) {
                if !shortcuts.isDefault(command) {
                    Button("Restore Default", systemImage: "arrow.uturn.backward") { shortcuts.revert(command) }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                        .help("Restore default: \(command.shortcut?.glyphs ?? "None")")
                }
                ShortcutField(shortcut: shortcuts[command]) { shortcuts.set($0, for: command) }
            }
        } label: {
            Text(command.title)
            if let taker = shortcuts.moved[command] {
                Text("Shortcut moved to \(taker.title)")
            }
        }
    }

    private func matches(_ command: AppCommand) -> Bool {
        let query = query.trimmingCharacters(in: .whitespaces)
        return query.isEmpty || command.title.localizedCaseInsensitiveContains(query) || shortcuts[command]?.glyphs.localizedCaseInsensitiveContains(query) == true
    }
}

private struct ShortcutField: View {
    let shortcut: Shortcut?
    let set: (Shortcut?) -> Void

    @State private var isRecording = false
    @State private var held: Shortcut.Modifiers = []
    @State private var rejection: String?
    @State private var rejections = 0

    var body: some View {
        Text(label)
            .monospacedDigit()
            .foregroundStyle(shortcut == nil || isRecording ? .secondary : .primary)
            .frame(width: 130, height: 22)
            .background(Color(nsColor: .controlBackgroundColor), in: .rect(cornerRadius: 5))
            .overlay {
                RoundedRectangle(cornerRadius: 5)
                    .strokeBorder(isRecording ? Color.accentColor : Color(nsColor: .separatorColor), lineWidth: isRecording ? 2 : 1)
            }
            .overlay {
                Recorder(onRecording: { isRecording = $0; held = []; rejection = nil }, onModifiers: { held = $0 }, onKey: record)
            }
            .keyframeAnimator(initialValue: 0.0, trigger: rejections) { content, offset in
                content.offset(x: offset)
            } keyframes: { _ in
                KeyframeTrack {
                    LinearKeyframe(-5, duration: 0.05)
                    LinearKeyframe(5, duration: 0.1)
                    LinearKeyframe(-3, duration: 0.08)
                    LinearKeyframe(0, duration: 0.05)
                }
            }
    }

    private var label: String {
        guard isRecording else { return shortcut?.glyphs ?? "None" }
        if !held.isEmpty { return Shortcut("", held).glyphs + "…" }
        return rejection ?? "Type a shortcut…"
    }

    private func record(_ shortcut: Shortcut) -> Bool {
        if shortcut.modifiers.isEmpty, ["\u{8}", "\u{F728}"].contains(shortcut.key) {
            set(nil)
        } else if shortcut.isReserved {
            return reject("Reserved by macOS")
        } else if shortcut.isAllowed {
            set(shortcut)
        } else {
            return reject("Add ⌘, ⌥ or ⌃")
        }
        return true
    }

    private func reject(_ message: String) -> Bool {
        held = []
        rejection = message
        rejections += 1
        return false
    }
}

private struct Recorder: NSViewRepresentable {
    let onRecording: (Bool) -> Void
    let onModifiers: (Shortcut.Modifiers) -> Void
    let onKey: (Shortcut) -> Bool

    func makeNSView(context: Context) -> RecorderView {
        RecorderView()
    }

    func updateNSView(_ view: RecorderView, context: Context) {
        view.onRecording = onRecording
        view.onModifiers = onModifiers
        view.onKey = onKey
    }
}

private final class RecorderView: NSView {
    var onRecording: (Bool) -> Void = { _ in }
    var onModifiers: (Shortcut.Modifiers) -> Void = { _ in }
    var onKey: (Shortcut) -> Bool = { _ in true }
    private var monitor: Any?

    override var acceptsFirstResponder: Bool { true }

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
    }

    override func becomeFirstResponder() -> Bool {
        // A local monitor sees key equivalents before the window and the menus do, so ⌘W or ⌘Q can be recorded.
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .flagsChanged, .leftMouseDown, .rightMouseDown]) { [weak self] event in
            guard let self else { return event }
            return handle(event)
        }
        onRecording(true)
        return true
    }

    override func resignFirstResponder() -> Bool {
        monitor.map(NSEvent.removeMonitor)
        monitor = nil
        onRecording(false)
        return true
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        stop()
        NotificationCenter.default.removeObserver(self)
        if let newWindow { NotificationCenter.default.addObserver(self, selector: #selector(stop), name: NSWindow.didResignKeyNotification, object: newWindow) }
    }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 { return stop() }
        let key = event.characters(byApplyingModifiers: []) ?? ""
        if onKey(Shortcut(key == "\u{7F}" ? "\u{8}" : key, flags: event.modifierFlags)) { stop() }
    }

    override func flagsChanged(with event: NSEvent) {
        onModifiers(Shortcut("", flags: event.modifierFlags).modifiers)
    }

    @objc private func stop() {
        if window?.firstResponder === self { window?.makeFirstResponder(nil) }
    }

    private func handle(_ event: NSEvent) -> NSEvent? {
        guard event.window === window else { return event }
        switch event.type {
        case .keyDown: keyDown(with: event)
        case .flagsChanged: flagsChanged(with: event)
        default:
            if !bounds.contains(convert(event.locationInWindow, from: nil)) { stop() }
            return event
        }
        return nil
    }
}

private struct SearchField: NSViewRepresentable {
    @Binding var text: String

    func makeCoordinator() -> Coordinator {
        Coordinator(text: $text)
    }

    func makeNSView(context: Context) -> NSSearchField {
        let field = NSSearchField()
        field.placeholderString = "Search by command or shortcut"
        field.delegate = context.coordinator
        return field
    }

    func updateNSView(_ field: NSSearchField, context: Context) {
        if field.stringValue != text { field.stringValue = text }
    }

    final class Coordinator: NSObject, NSSearchFieldDelegate {
        private let text: Binding<String>

        init(text: Binding<String>) {
            self.text = text
        }

        func controlTextDidChange(_ notification: Notification) {
            text.wrappedValue = (notification.object as? NSSearchField)?.stringValue ?? ""
        }
    }
}
