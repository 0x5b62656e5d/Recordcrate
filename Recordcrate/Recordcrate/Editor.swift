import AppKit
import RecordcrateKit
import SwiftUI

final class Editor: NSObject, NSTextViewDelegate {
    private static let font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
    private static let colors: [Token.Kind: NSColor] = [
        .keyword: .systemPink,
        .string: .systemOrange,
        .number: .systemBlue,
        .comment: .systemGray,
        .quotedIdentifier: .systemTeal,
        .parameter: .systemPurple,
    ]

    let scroll = NSTextView.scrollableTextView()
    let lexer: SQLLexer
    private let undo = UndoManager()

    var text: NSTextView {
        scroll.documentView as? NSTextView ?? NSTextView()
    }

    init(dialect: Dialect, string: String = "", isEditable: Bool = true) {
        lexer = SQLLexer(dialect: dialect)
        super.init()

        let text = text
        text.delegate = self
        text.font = Self.font
        text.typingAttributes = [.font: Self.font, .foregroundColor: NSColor.textColor]
        text.selectedTextAttributes = [.backgroundColor: NSColor.selectedTextBackgroundColor]
        text.isRichText = false
        text.importsGraphics = false
        text.allowsUndo = true
        text.usesFindBar = true
        text.isIncrementalSearchingEnabled = true
        text.smartInsertDeleteEnabled = false
        text.isAutomaticQuoteSubstitutionEnabled = false
        text.isAutomaticDashSubstitutionEnabled = false
        text.isAutomaticTextReplacementEnabled = false
        text.isAutomaticSpellingCorrectionEnabled = false
        text.isAutomaticLinkDetectionEnabled = false
        text.isAutomaticDataDetectionEnabled = false
        text.isAutomaticTextCompletionEnabled = false
        text.isContinuousSpellCheckingEnabled = false
        text.isGrammarCheckingEnabled = false
        text.textContainerInset = NSSize(width: 6, height: 8)
        text.string = string
        text.isEditable = isEditable
        highlight()
    }

    func show(_ string: String) {
        text.string = string
        highlight()
    }

    func select(_ range: NSRange) {
        text.setSelectedRange(range)
        text.scrollRangeToVisible(range)
        text.window?.makeFirstResponder(text)
    }

    func insert(_ string: String) {
        text.window?.makeFirstResponder(text)
        text.insertText(string, replacementRange: text.selectedRange())
    }

    func textDidChange(_ notification: Notification) {
        highlight()
    }

    func undoManager(for view: NSTextView) -> UndoManager? {
        undo
    }

    private func highlight() {
        guard let storage = text.textStorage else { return }
        let tokens = lexer.tokens(in: storage.string)

        storage.beginEditing()
        storage.addAttributes([.font: Self.font, .foregroundColor: NSColor.textColor], range: NSRange(location: 0, length: storage.length))
        for token in tokens {
            if let color = Self.colors[token.kind] { storage.addAttribute(.foregroundColor, value: color, range: token.range) }
        }
        storage.endEditing()
    }
}

struct EditorView: NSViewRepresentable {
    let editor: Editor

    func makeNSView(context: Context) -> NSScrollView {
        Task { editor.text.window?.makeFirstResponder(editor.text) }
        return editor.scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {}
}

struct SQLView: NSViewRepresentable {
    let text: String
    let dialect: Dialect

    func makeCoordinator() -> Editor {
        Editor(dialect: dialect, isEditable: false)
    }

    func makeNSView(context: Context) -> NSScrollView {
        context.coordinator.scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        if context.coordinator.text.string != text { context.coordinator.show(text) }
    }
}
