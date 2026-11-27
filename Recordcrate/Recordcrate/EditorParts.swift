import AppKit

final class EditorTextView: NSTextView {
    var highlightsLine = false
    var lineColor = NSColor.labelColor.withAlphaComponent(0.06)
    var appearanceChanged = {}

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        appearanceChanged()
    }

    override func drawBackground(in rect: NSRect) {
        super.drawBackground(in: rect)
        guard highlightsLine, let line = currentLine() else { return }
        lineColor.setFill()
        line.fill()
    }

    // The caret's line across the full width, or nothing while the selection spans lines.
    private func currentLine() -> NSRect? {
        guard let layoutManager, window?.firstResponder === self else { return nil }
        let selection = selectedRange()
        let string = string as NSString
        guard selection.length == 0 || string.substring(with: selection).rangeOfCharacter(from: .newlines) == nil else { return nil }

        let fragment: NSRect
        if selection.location >= string.length, string.length == 0 || string.character(at: string.length - 1) == 0x0A {
            fragment = layoutManager.extraLineFragmentRect
        } else {
            let glyph = layoutManager.glyphIndexForCharacter(at: min(selection.location, max(string.length - 1, 0)))
            fragment = layoutManager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil)
        }
        return NSRect(x: 0, y: fragment.minY + textContainerOrigin.y, width: bounds.width, height: fragment.height)
    }
}

final class Gutter: NSRulerView {
    var showsNumbers = true { didSet { resize() } }
    var showsRuns = true { didSet { resize() } }
    var lines: [Int] = [0]
    var starts: [Int] = []
    var run: (Int) -> Void = { _ in }
    var background = NSColor.textBackgroundColor
    var numberColor = NSColor.tertiaryLabelColor

    private var font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .regular)

    init(scroll: NSScrollView, text: NSTextView) {
        super.init(scrollView: scroll, orientation: .verticalRuler)
        clientView = text
        resize()
    }

    required init(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    var isNeeded: Bool {
        showsNumbers || showsRuns
    }

    func update(lines: [Int], starts: [Int], fontSize: CGFloat) {
        self.lines = lines
        self.starts = starts
        font = .monospacedDigitSystemFont(ofSize: max(fontSize - 2, 9), weight: .regular)
        resize()
        needsDisplay = true
    }

    override func drawHashMarksAndLabels(in rect: NSRect) {
        background.setFill()
        bounds.fill()
        guard let text = clientView as? NSTextView, let layoutManager = text.layoutManager, let container = text.textContainer else { return }

        let length = (text.string as NSString).length
        let visible = text.visibleRect
        let glyphs = layoutManager.glyphRange(forBoundingRect: visible, in: container)
        let characters = layoutManager.characterRange(forGlyphRange: glyphs, actualGlyphRange: nil)
        let caret = text.selectedRange().location
        var index = max(line(containing: characters.location), 0)

        while index < lines.count, lines[index] <= max(NSMaxRange(characters), characters.location) {
            let start = lines[index]
            let end = index + 1 < lines.count ? lines[index + 1] : length + 1
            let fragment = start < length ? layoutManager.lineFragmentRect(forGlyphAt: layoutManager.glyphIndexForCharacter(at: start), effectiveRange: nil) : layoutManager.extraLineFragmentRect
            let y = convert(NSPoint(x: 0, y: fragment.minY + text.textContainerOrigin.y), from: text).y
            let isCurrent = caret >= start && caret < end

            if showsNumbers {
                let label = NSAttributedString(string: "\(index + 1)", attributes: [.font: font, .foregroundColor: isCurrent ? numberColor.withAlphaComponent(1) : numberColor])
                let size = label.size()
                label.draw(at: NSPoint(x: ruleThickness - size.width - 8, y: y + (fragment.height - size.height) / 2))
            }
            if showsRuns, starts.contains(where: { $0 >= start && $0 < end }), let image = NSImage(systemSymbolName: "play.fill", accessibilityDescription: "Run") {
                let tinted = image.withSymbolConfiguration(.init(pointSize: 8, weight: .bold).applying(.init(paletteColors: [numberColor])))
                tinted?.draw(in: NSRect(x: 6, y: y + (fragment.height - 10) / 2, width: 9, height: 10))
            }
            index += 1
        }
    }

    override func mouseDown(with event: NSEvent) {
        guard showsRuns, let text = clientView as? NSTextView, let layoutManager = text.layoutManager, let container = text.textContainer else { return }
        let point = text.convert(event.locationInWindow, from: nil)
        let glyph = layoutManager.glyphIndex(for: NSPoint(x: 0, y: point.y - text.textContainerOrigin.y), in: container)
        let character = layoutManager.characterIndexForGlyph(at: glyph)
        let index = line(containing: character)
        guard index >= 0 else { return }
        let end = index + 1 < lines.count ? lines[index + 1] : Int.max
        if let start = starts.first(where: { $0 >= lines[index] && $0 < end }) { run(start) }
    }

    private func line(containing location: Int) -> Int {
        var low = 0, high = lines.count - 1
        while low < high {
            let middle = (low + high + 1) / 2
            if lines[middle] <= location { low = middle } else { high = middle - 1 }
        }
        return lines.isEmpty ? -1 : low
    }

    private func resize() {
        let digits = CGFloat(max(String(lines.count).count, 2))
        let numbers = showsNumbers ? digits * font.maximumAdvancement.width + 12 : 0
        ruleThickness = (showsRuns ? 20 : 4) + numbers
    }
}

extension NSColor {
    private static let system: [String: NSColor] = [
        "systemPink": .systemPink, "systemOrange": .systemOrange, "systemBlue": .systemBlue, "systemGray": .systemGray, "systemTeal": .systemTeal, "systemPurple": .systemPurple,
    ]

    // A theme colour: "#rrggbb", or the name of a system colour, which keeps following the appearance.
    static func theme(_ value: String?) -> NSColor? {
        guard let value else { return nil }
        if let color = system[value] { return color }
        guard value.hasPrefix("#"), value.count == 7, let rgb = Int(value.dropFirst(), radix: 16) else { return nil }
        return NSColor(srgbRed: CGFloat(rgb >> 16 & 0xFF) / 255, green: CGFloat(rgb >> 8 & 0xFF) / 255, blue: CGFloat(rgb & 0xFF) / 255, alpha: 1)
    }
}
