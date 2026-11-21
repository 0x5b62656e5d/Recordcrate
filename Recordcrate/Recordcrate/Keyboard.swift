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
                ShortcutField(shortcut: shortcuts[command])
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

    var body: some View {
        Text(shortcut?.glyphs ?? "None")
            .monospacedDigit()
            .foregroundStyle(shortcut == nil ? .secondary : .primary)
            .frame(width: 130, height: 22)
            .background(Color(nsColor: .controlBackgroundColor), in: .rect(cornerRadius: 5))
            .overlay { RoundedRectangle(cornerRadius: 5).strokeBorder(Color(nsColor: .separatorColor)) }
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
