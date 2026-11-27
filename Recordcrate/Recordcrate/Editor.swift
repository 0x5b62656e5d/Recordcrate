import AppKit
import RecordcrateKit
import SwiftUI

final class Editor: NSObject, NSTextViewDelegate {
    let scroll = NSScrollView()
    let lexer: SQLLexer
    var catalog: ((Completer, Completer.Context) -> Catalog)?
    var changed = {}
    var run: ((NSRange) -> Void)? { didSet { apply(settings) } }
    private let textView = EditorTextView(usingTextLayoutManager: false)
    private var gutter: Gutter?
    private var settings = EditorSettings(.standard)
    private let wraps: Bool?
    private var colors: [Token.Kind: NSColor] = [:]
    private var textColor = NSColor.textColor
    private var accentColor = NSColor.controlAccentColor
    private var font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
    private let undo = UndoManager()
    private var isTyping = false
    private var isWaiting = false
    private lazy var popup = CompletionPopup { [weak self] in self?.accept($0) }

    var text: NSTextView {
        textView
    }

    init(dialect: Dialect, string: String = "", isEditable: Bool = true, wraps: Bool? = nil) {
        lexer = SQLLexer(dialect: dialect)
        self.wraps = wraps
        super.init()

        let text = textView
        text.minSize = .zero
        text.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude)
        text.isVerticallyResizable = true
        text.autoresizingMask = .width
        scroll.documentView = text
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = true
        text.delegate = self
        text.appearanceChanged = { [weak self] in
            guard let self else { return }
            apply(self.settings)
        }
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
        if isEditable {
            let gutter = Gutter(scroll: scroll, text: text)
            gutter.run = { [weak self] start in self?.runStatement(at: start) }
            scroll.verticalRulerView = gutter
            self.gutter = gutter
        }
        apply(EditorSettings(.standard))
        NotificationCenter.default.addObserver(self, selector: #selector(defaultsChanged), name: UserDefaults.didChangeNotification, object: nil)
    }

    @objc private func defaultsChanged() {
        var settings = EditorSettings(.standard)
        settings.wraps = wraps ?? settings.wraps
        if settings != self.settings { apply(settings) }
    }

    private func apply(_ settings: EditorSettings) {
        var settings = settings
        settings.wraps = wraps ?? settings.wraps
        self.settings = settings
        font = NSFont(name: settings.font, size: settings.editorFontSize) ?? .monospacedSystemFont(ofSize: settings.editorFontSize, weight: .regular)
        let text = textView
        paint(settings.theme(dark: text.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua))
        text.font = font
        text.typingAttributes = [.font: font, .foregroundColor: textColor, .paragraphStyle: paragraph]
        text.highlightsLine = settings.currentLine && text.isEditable

        text.textContainer?.widthTracksTextView = settings.wraps
        text.isHorizontallyResizable = !settings.wraps
        scroll.hasHorizontalScroller = !settings.wraps
        text.autoresizingMask = settings.wraps ? .width : []
        if settings.wraps {
            text.frame.size.width = scroll.contentSize.width
            text.textContainer?.containerSize = NSSize(width: scroll.contentSize.width, height: .greatestFiniteMagnitude)
        } else {
            text.textContainer?.containerSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude)
        }

        gutter?.showsNumbers = settings.lineNumbers
        gutter?.showsRuns = settings.runButtons && run != nil
        scroll.hasVerticalRuler = gutter?.isNeeded == true
        scroll.rulersVisible = gutter?.isNeeded == true
        highlight()
        text.needsDisplay = true
    }

    private func paint(_ theme: EditorTheme) {
        let background = NSColor.theme(theme.background) ?? .textBackgroundColor
        let comment = NSColor.theme(theme.comment) ?? .systemGray
        textColor = NSColor.theme(theme.text) ?? .textColor
        accentColor = NSColor.theme(theme.accent) ?? .controlAccentColor
        colors = [
            .keyword: NSColor.theme(theme.keyword) ?? .systemPink,
            .string: NSColor.theme(theme.string) ?? .systemOrange,
            .number: NSColor.theme(theme.number) ?? .systemBlue,
            .comment: comment,
            .quotedIdentifier: NSColor.theme(theme.identifier) ?? .systemTeal,
            .parameter: NSColor.theme(theme.parameter) ?? .systemPurple,
        ]
        textView.backgroundColor = background
        scroll.backgroundColor = background
        textView.insertionPointColor = theme.text == nil ? .textInsertionPointColor : textColor
        textView.selectedTextAttributes = [.backgroundColor: theme.text == nil ? NSColor.selectedTextBackgroundColor : textColor.withAlphaComponent(0.22)]
        textView.lineColor = (theme.text == nil ? NSColor.labelColor : textColor).withAlphaComponent(0.06)
        gutter?.background = background
        gutter?.numberColor = theme.text == nil ? .tertiaryLabelColor : comment
    }

    private var paragraph: NSParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.tabStops = []
        style.defaultTabInterval = CGFloat(settings.tabWidth) * (" " as NSString).size(withAttributes: [.font: font]).width
        return style
    }

    private func runStatement(at start: Int) {
        guard let range = lexer.statements(in: text.string).first(where: { $0.location == start }) else { return }
        run?(range)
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
        let formatted = SQLFormatter(lexer: lexer, options: settings.formatting).format(source)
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
        markStatement()
        textView.needsDisplay = true
        gutter?.needsDisplay = true
    }

    func textDidBeginEditing(_ notification: Notification) {
        textView.needsDisplay = true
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
        case #selector(NSResponder.insertTab) where settings.spaces:
            let string = text.string as NSString
            let location = text.selectedRange().location
            let newline = string.rangeOfCharacter(from: .newlines, options: .backwards, range: NSRange(location: 0, length: location))
            let start = newline.location == NSNotFound ? 0 : NSMaxRange(newline)
            text.insertText(String(repeating: " ", count: settings.tabWidth - (location - start) % settings.tabWidth), replacementRange: text.selectedRange())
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
        let completer = Completer(lexer: lexer, keywordCase: settings.keywordCase)
        popup.show(completer.completions(for: context, in: catalog(completer, context)), at: context.range, in: text)
    }

    private func context() -> Completer.Context? {
        let selection = text.selectedRange()
        return selection.length == 0 ? Completer(lexer: lexer, keywordCase: settings.keywordCase).context(in: text.string, at: selection.location) : nil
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
        storage.addAttributes([.font: font, .foregroundColor: textColor, .paragraphStyle: paragraph], range: NSRange(location: 0, length: storage.length))
        for token in tokens {
            if let color = colors[token.kind] { storage.addAttribute(.foregroundColor, value: color, range: token.range) }
        }
        storage.endEditing()

        guard let gutter else { return }
        let units = Array(storage.string.utf16)
        let lines = [0] + units.indices.filter { units[$0] == 0x0A }.map { $0 + 1 }
        gutter.update(lines: lines, starts: lexer.statements(in: storage.string).map(\.location), fontSize: font.pointSize)
        markStatement()
    }

    // A faint background behind the statement Run would run.
    private func markStatement() {
        guard let layoutManager = textView.layoutManager else { return }
        let length = (text.string as NSString).length
        layoutManager.removeTemporaryAttribute(.backgroundColor, forCharacterRange: NSRange(location: 0, length: length))
        let selection = text.selectedRange()
        guard settings.currentStatement, text.isEditable, selection.length == 0,
              let statement = lexer.statement(at: selection.location, in: text.string),
              selection.location >= statement.location, selection.location <= NSMaxRange(statement) else { return }
        layoutManager.addTemporaryAttribute(.backgroundColor, value: accentColor.withAlphaComponent(0.1), forCharacterRange: statement)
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
    var wraps: Bool?
    var appearance: NSAppearance.Name?

    func makeCoordinator() -> Editor {
        Editor(dialect: dialect, isEditable: false, wraps: wraps)
    }

    func makeNSView(context: Context) -> NSScrollView {
        context.coordinator.scroll.appearance = appearance.flatMap(NSAppearance.init(named:))
        return context.coordinator.scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        if context.coordinator.text.string != text { context.coordinator.show(text) }
    }
}
