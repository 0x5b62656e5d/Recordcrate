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
    var catalog: ((Completer, Completer.Context) -> Catalog)?
    var changed = {}
    private let undo = UndoManager()
    private var isTyping = false
    private var isWaiting = false
    private lazy var popup = CompletionPopup { [weak self] in self?.accept($0) }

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

    func replace(_ range: NSRange, with string: String) {
        guard text.shouldChangeText(in: range, replacementString: string) else { return }
        text.textStorage?.replaceCharacters(in: range, with: string)
        text.didChangeText()
    }

    func format() {
        let selection = text.selectedRange()
        let range = selection.length > 0 ? selection : NSRange(location: 0, length: (text.string as NSString).length)
        let source = (text.string as NSString).substring(with: range)
        let formatted = SQLFormatter(lexer: lexer).format(source)
        guard formatted != source else { return }
        replace(range, with: formatted)
        if selection.length > 0 { text.setSelectedRange(NSRange(location: range.location, length: (formatted as NSString).length)) }
    }

    func textView(_ view: NSTextView, shouldChangeTextIn range: NSRange, replacementString: String?) -> Bool {
        isTyping = true
        return true
    }

    func textDidChange(_ notification: Notification) {
        highlight()
        changed()
        if isTyping { completeTyping() }
        isTyping = false
    }

    func textViewDidChangeSelection(_ notification: Notification) {
        if !isTyping { hideCompletions() }
    }

    func textDidEndEditing(_ notification: Notification) {
        hideCompletions()
    }

    func textView(_ view: NSTextView, doCommandBy selector: Selector) -> Bool {
        switch selector {
        case #selector(NSResponder.cancelOperation), #selector(NSResponder.complete):
            if popup.isVisible { hideCompletions() } else { complete() }
            return catalog != nil
        case #selector(NSResponder.moveDown) where popup.isVisible:
            popup.move(1)
        case #selector(NSResponder.moveUp) where popup.isVisible:
            popup.move(-1)
        case #selector(NSResponder.insertNewline) where popup.isVisible, #selector(NSResponder.insertTab) where popup.isVisible:
            if let selected = popup.selected { accept(selected) }
        default:
            return false
        }
        return true
    }

    func updateCompletions() {
        if popup.isVisible || isWaiting { complete() }
    }

    func hideCompletions() {
        isWaiting = false
        popup.hide()
    }


    func undoManager(for view: NSTextView) -> UndoManager? {
        undo
    }

    private func completeTyping() {
        guard catalog != nil, !undo.isUndoing, !undo.isRedoing, text.hasMarkedText() == false, let context = context() else { return hideCompletions() }
        let string = text.string as NSString
        let location = text.selectedRange().location
        let last = location > 0 ? string.substring(with: NSRange(location: location - 1, length: 1)) : ""
        let starts = !context.prefix.isEmpty || last == "." || (last == " " && context.expectsTable)
        if starts { complete(context) } else { hideCompletions() }
    }

    private func complete() {
        if let context = context() { complete(context) } else { hideCompletions() }
    }

    private func complete(_ context: Completer.Context) {
        guard let catalog else { return }
        isWaiting = true
        let completer = Completer(lexer: lexer)
        popup.show(completer.completions(for: context, in: catalog(completer, context)), at: context.range, in: text)
    }

    private func context() -> Completer.Context? {
        let selection = text.selectedRange()
        return selection.length == 0 ? Completer(lexer: lexer).context(in: text.string, at: selection.location) : nil
    }

    private func accept(_ completion: Completion) {
        hideCompletions()
        guard let context = context() else { return }
        text.insertText(completion.insertion, replacementRange: context.range)
        if completion.insertion.hasSuffix("()") { text.setSelectedRange(NSRange(location: text.selectedRange().location - 1, length: 0)) }
        hideCompletions()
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
