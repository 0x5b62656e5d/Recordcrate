import AppKit
import RecordcrateKit

enum GraphAction: Int {
    case data, structure, around
}

final class GraphCanvas: NSView {
    static let background = NSColor(name: nil) { appearance in
        appearance.isDark ? NSColor.controlBackgroundColor.blended(withFraction: 0.35, of: .black) ?? .black : NSColor.windowBackgroundColor.blended(withFraction: 0.04, of: .black) ?? .white
    }
    static let fill = NSColor(name: nil) { appearance in
        appearance.isDark ? NSColor.controlBackgroundColor.blended(withFraction: 0.08, of: .white) ?? .black : .controlBackgroundColor
    }

    private static let header = NSColor(name: nil) { appearance in
        NSColor.labelColor.withAlphaComponent(appearance.isDark ? 0.06 : 0.04)
    }
    private static let title = NSFont.boldSystemFont(ofSize: 12)
    private static let mono = NSFont.monospacedSystemFont(ofSize: 11, weight: .regular)
    private static let truncating = {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        return style
    }()

    var diagram = Diagram() {
        didSet { resize() }
    }
    var selected: TableKey? {
        didSet { if selected != oldValue { refresh() } }
    }
    var isExporting = false
    var moved: ((Int, CGPoint) -> Void)?
    var action: ((GraphAction, TableKey) -> Void)?
    var hover: ((String?, NSPoint) -> Void)?
    var changed: (() -> Void)?

    private enum Drag {
        case card(Int, CGSize, moved: Bool)
        case pan(NSPoint, NSPoint)
    }

    private var drag: Drag?
    private var hovered: Int?
    private var menuKey: TableKey?

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    var selectedIndex: Int? {
        selected.flatMap { key in diagram.cards.firstIndex { $0.key == key } }
    }

    private var scale: CGFloat {
        isExporting ? 1 : enclosingScrollView?.magnification ?? 1
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        if isExporting {
            NSColor.windowBackgroundColor.setFill()
            dirtyRect.fill()
        }

        let selection = selectedIndex
        let near = selection.map(diagram.neighbors)
        for (index, link) in diagram.links.enumerated() where link.bounds.insetBy(dx: -10, dy: -10).intersects(dirtyRect) {
            let isSelected = selection.map { link.from == $0 || link.to == $0 } ?? false
            let color: NSColor = isSelected ? .controlAccentColor : selection != nil ? .quaternaryLabelColor : hovered == index ? .labelColor : .secondaryLabelColor
            draw(link, color: color, width: isSelected ? 2 : 1.25, context)
        }
        for (index, card) in diagram.cards.enumerated() where card.frame.insetBy(dx: -16, dy: -16).intersects(dirtyRect) {
            draw(card, isSelected: index == selection, isDimmed: near.map { !$0.contains(index) } ?? false, context)
        }
    }

    static func dots(in rect: NSRect, _ context: CGContext) {
        let spacing: CGFloat = 20
        context.setFillColor(NSColor.labelColor.withAlphaComponent(0.12).cgColor)
        var x = (rect.minX / spacing).rounded(.down) * spacing
        while x <= rect.maxX {
            var y = (rect.minY / spacing).rounded(.down) * spacing
            while y <= rect.maxY {
                context.fill(CGRect(x: x - 0.75, y: y - 0.75, width: 1.5, height: 1.5))
                y += spacing
            }
            x += spacing
        }
    }

    private func draw(_ link: GraphLink, color: NSColor, width: CGFloat, _ context: CGContext) {
        let points = link.points.reduce(into: [CGPoint]()) { if $0.last != $1 { $0.append($1) } }
        guard points.count > 1, let end = points.last else { return }

        let path = CGMutablePath()
        path.move(to: points[0])
        for index in 1..<points.count - 1 {
            let before = hypot(points[index].x - points[index - 1].x, points[index].y - points[index - 1].y)
            let after = hypot(points[index + 1].x - points[index].x, points[index + 1].y - points[index].y)
            path.addArc(tangent1End: points[index], tangent2End: points[index + 1], radius: min(5, before / 2, after / 2))
        }
        let previous = points[points.count - 2]
        let angle = atan2(end.y - previous.y, end.x - previous.x)
        let tip = CGPoint(x: end.x - cos(angle), y: end.y - sin(angle))
        path.addLine(to: CGPoint(x: end.x - 7 * cos(angle), y: end.y - 7 * sin(angle)))

        context.addPath(path)
        context.setStrokeColor(color.cgColor)
        context.setLineWidth(width)
        context.setLineJoin(.round)
        context.strokePath()

        context.move(to: tip)
        context.addLine(to: CGPoint(x: tip.x - 8 * cos(angle) + 4 * sin(angle), y: tip.y - 8 * sin(angle) - 4 * cos(angle)))
        context.addLine(to: CGPoint(x: tip.x - 8 * cos(angle) - 4 * sin(angle), y: tip.y - 8 * sin(angle) + 4 * cos(angle)))
        context.closePath()
        context.setFillColor(color.cgColor)
        context.fillPath()
    }

    private func draw(_ card: GraphCard, isSelected: Bool, isDimmed: Bool, _ context: CGContext) {
        if isDimmed {
            context.setAlpha(0.45)
            context.beginTransparencyLayer(auxiliaryInfo: nil)
        }
        defer {
            if isDimmed {
                context.endTransparencyLayer()
                context.setAlpha(1)
            }
        }

        let frame = card.frame
        let shape = CGPath(roundedRect: frame.insetBy(dx: 0.5, dy: 0.5), cornerWidth: 8, cornerHeight: 8, transform: nil)
        let detail = scale >= 0.35

        if card.isStandIn {
            context.addPath(shape)
            context.setLineDash(phase: 0, lengths: [4, 3])
            context.setStrokeColor((isSelected ? NSColor.controlAccentColor : .secondaryLabelColor).cgColor)
            context.setLineWidth(isSelected ? 2 : 1)
            context.strokePath()
            context.setLineDash(phase: 0, lengths: [])
            if detail { text(card.key.id, in: CGRect(x: frame.minX + 12, y: frame.minY + 8, width: frame.width - 24, height: 16), font: Self.title, color: .secondaryLabelColor) }
            return
        }

        context.saveGState()
        if isSelected { context.setShadow(offset: .zero, blur: 14, color: NSColor.controlAccentColor.withAlphaComponent(0.6).cgColor) }
        context.addPath(shape)
        context.setFillColor(Self.fill.cgColor)
        context.fillPath()
        context.restoreGState()

        context.saveGState()
        context.addPath(shape)
        context.clip()
        context.setFillColor(Self.header.cgColor)
        context.fill(CGRect(x: frame.minX, y: frame.minY, width: frame.width, height: GraphCard.header))
        context.setFillColor(NSColor.separatorColor.cgColor)
        if !card.columns.isEmpty { context.fill(CGRect(x: frame.minX, y: frame.minY + GraphCard.header - 0.5, width: frame.width, height: 1 / max(scale, 0.5))) }
        context.restoreGState()

        context.addPath(shape)
        context.setStrokeColor((isSelected ? NSColor.controlAccentColor : .separatorColor).cgColor)
        context.setLineWidth(isSelected ? 2 : 1)
        context.strokePath()

        guard detail else { return }
        let symbol = NSImage(systemSymbolName: card.kind == .view ? "eye" : "tablecells", accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 11, weight: .regular).applying(NSImage.SymbolConfiguration(hierarchicalColor: .secondaryLabelColor)))
        symbol?.draw(in: CGRect(x: frame.minX + 10, y: frame.minY + 9, width: 15, height: 14).insetBy(dx: (15 - (symbol?.size.width ?? 15)) / 2, dy: (14 - (symbol?.size.height ?? 14)) / 2))
        text(card.key.name, in: CGRect(x: frame.minX + 32, y: frame.minY + 8, width: frame.width - 42, height: 16), font: Self.title, color: .labelColor)

        for (row, column) in card.columns.enumerated() {
            let y = frame.minY + GraphCard.header + CGFloat(row) * GraphCard.row + 4
            let isKey = card.isKey(column)
            if column.primaryKey {
                text("◆", in: CGRect(x: frame.minX + 11, y: y + 1, width: 12, height: 16), font: .systemFont(ofSize: 9), color: .controlAccentColor)
            } else if card.foreign.contains(column.name) {
                text("→", in: CGRect(x: frame.minX + 10, y: y, width: 14, height: 16), font: .systemFont(ofSize: 11, weight: .semibold), color: .systemBlue)
            }
            let type = NSAttributedString(string: column.type, attributes: [.font: Self.mono])
            let typeWidth = min(ceil(type.size().width), 84)
            text(column.type, in: CGRect(x: frame.maxX - 10 - typeWidth, y: y, width: typeWidth, height: 16), font: Self.mono, color: .tertiaryLabelColor)
            text(column.name, in: CGRect(x: frame.minX + 28, y: y, width: frame.width - 46 - typeWidth, height: 16), font: Self.mono, color: isKey ? .labelColor : .secondaryLabelColor)
        }
    }

    private func text(_ string: String, in rect: CGRect, font: NSFont, color: NSColor) {
        NSAttributedString(string: string, attributes: [.font: font, .foregroundColor: color, .paragraphStyle: Self.truncating])
            .draw(with: rect, options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
    }

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        let point = convert(event.locationInWindow, from: nil)
        guard let index = card(at: point) else {
            selected = nil
            drag = .pan(event.locationInWindow, visibleRect.origin)
            return
        }

        let card = diagram.cards[index]
        if event.clickCount == 2 {
            action?(.data, card.key)
            return
        }
        selected = card.key
        drag = .card(index, CGSize(width: point.x - card.frame.minX, height: point.y - card.frame.minY), moved: false)
    }

    override func mouseDragged(with event: NSEvent) {
        switch drag {
        case .card(let index, let offset, _):
            let point = convert(event.locationInWindow, from: nil)
            diagram.move(index, to: CGPoint(x: max(0, point.x - offset.width), y: max(0, point.y - offset.height)))
            drag = .card(index, offset, moved: true)
            refresh()
            autoscroll(with: event)
        case .pan(let start, let origin):
            scroll(NSPoint(x: origin.x - (event.locationInWindow.x - start.x) / scale, y: origin.y + (event.locationInWindow.y - start.y) / scale))
        case nil:
            break
        }
    }

    override func mouseUp(with event: NSEvent) {
        if case .card(let index, _, true) = drag { moved?(index, diagram.cards[index].frame.origin) }
        drag = nil
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        guard let index = card(at: convert(event.locationInWindow, from: nil)) else { return nil }
        menuKey = diagram.cards[index].key
        selected = menuKey

        let menu = NSMenu()
        for (title, action) in [("Open Data", GraphAction.data), ("Open Structure", .structure), ("Show Relationships Around This Table", .around)] {
            let item = NSMenuItem(title: title, action: #selector(choose(_:)), keyEquivalent: "")
            item.target = self
            item.tag = action.rawValue
            menu.addItem(item)
        }
        return menu
    }

    @objc private func choose(_ item: NSMenuItem) {
        guard let key = menuKey, let graphAction = GraphAction(rawValue: item.tag) else { return }
        action?(graphAction, key)
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self))
    }

    override func mouseMoved(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        let index = card(at: point) == nil ? link(at: point) : nil
        if index != hovered {
            hovered = index
            needsDisplay = true
        }
        hover?(index.map { diagram.describe(diagram.links[$0]) }, event.locationInWindow)
    }

    override func mouseExited(with event: NSEvent) {
        hovered = nil
        needsDisplay = true
        hover?(nil, .zero)
    }

    private func card(at point: CGPoint) -> Int? {
        diagram.cards.indices.last { diagram.cards[$0].frame.contains(point) }
    }

    private func link(at point: CGPoint) -> Int? {
        let tolerance = 5 / scale
        return diagram.links.indices.first { index in
            let points = diagram.links[index].points
            return zip(points, points.dropFirst()).contains { a, b in
                CGRect(x: min(a.x, b.x), y: min(a.y, b.y), width: abs(a.x - b.x), height: abs(a.y - b.y)).insetBy(dx: -tolerance, dy: -tolerance).contains(point)
            }
        }
    }

    private func refresh() {
        needsDisplay = true
        changed?()
    }

    private func resize() {
        let size = diagram.size
        let grown = NSSize(width: max(size.width, frame.width), height: max(size.height, frame.height))
        if grown != frame.size { setFrameSize(grown) }
        refresh()
    }

    func reset() {
        setFrameSize(diagram.size)
        resize()
    }
}

private extension NSAppearance {
    var isDark: Bool {
        bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
    }
}
