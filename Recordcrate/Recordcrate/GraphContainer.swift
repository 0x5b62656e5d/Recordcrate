import AppKit

final class GraphContainer: NSView {
    let canvas = GraphCanvas()
    let scrollView = GraphScrollView()
    var zoomed: ((CGFloat) -> Void)?

    private let minimap = GraphMinimap()
    private let tip = GraphTip()
    private var revision = -1
    private var pendingFit = false

    init() {
        super.init(frame: .zero)
        scrollView.contentView = CenteringClipView()
        scrollView.documentView = canvas
        scrollView.allowsMagnification = true
        scrollView.minMagnification = 0.1
        scrollView.maxMagnification = 3
        scrollView.usesPredominantAxisScrolling = false
        scrollView.hasHorizontalScroller = false
        scrollView.hasVerticalScroller = false
        scrollView.backgroundColor = GraphCanvas.background
        scrollView.contentView.postsBoundsChangedNotifications = true
        addSubview(scrollView)
        addSubview(minimap)
        addSubview(tip)

        minimap.canvas = canvas
        tip.isHidden = true
        canvas.changed = { [weak self] in self?.minimap.needsDisplay = true }
        canvas.hover = { [weak self] text, point in self?.showTip(text, at: point) }
        NotificationCenter.default.addObserver(self, selector: #selector(scrolled), name: NSView.boundsDidChangeNotification, object: scrollView.contentView)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func layout() {
        super.layout()
        scrollView.frame = bounds
        minimap.frame = NSRect(x: bounds.maxX - 192, y: 12, width: 180, height: 112)
        canvas.reset()
        if pendingFit, !bounds.isEmpty, !canvas.diagram.cards.isEmpty {
            pendingFit = false
            fit()
        }
    }

    func show(_ diagram: Diagram, revision: Int, fit: Bool) -> Bool {
        guard revision != self.revision else { return false }
        pendingFit = pendingFit || fit || self.revision < 0
        self.revision = revision
        canvas.diagram = diagram
        canvas.reset()
        needsLayout = true
        return true
    }

    func zoom(by factor: CGFloat) {
        zoom(to: scrollView.magnification * factor)
    }

    func zoom(to magnification: CGFloat) {
        let visible = canvas.visibleRect
        scrollView.setMagnification(magnification, centeredAt: NSPoint(x: visible.midX, y: visible.midY))
    }

    func fit() {
        let content = canvas.diagram.contentBounds
        let size = scrollView.contentView.frame.size
        guard !content.isEmpty, size.width > 0 else { return }

        scrollView.magnification = min(1, max(scrollView.minMagnification, min(size.width / content.width, size.height / content.height)))
        let visible = canvas.visibleRect
        canvas.scroll(NSPoint(x: content.midX - visible.width / 2, y: content.midY - visible.height / 2))
    }

    @objc private func scrolled() {
        minimap.needsDisplay = true
        zoomed?(scrollView.magnification)
    }

    private func showTip(_ text: String?, at point: NSPoint) {
        guard let text else {
            tip.isHidden = true
            return
        }
        tip.text = text
        let local = convert(point, from: nil)
        let size = tip.fittingSize
        tip.frame = NSRect(x: min(local.x + 12, bounds.maxX - size.width - 8), y: max(local.y - size.height - 12, 8), width: size.width, height: size.height)
        tip.isHidden = false
    }
}

final class GraphScrollView: NSScrollView {
    // Zooming around a point leaves NSScrollView remembering an origin the centering clip view then moves, so the next scroll jumped back to it. Scrolling through the clip view keeps the two in step.
    override func setMagnification(_ magnification: CGFloat, centeredAt point: NSPoint) {
        let clamped = min(max(magnification, minMagnification), maxMagnification)
        let clip = contentView
        let offset = NSPoint(x: point.x - clip.bounds.minX, y: point.y - clip.bounds.minY)
        let ratio = self.magnification / clamped
        super.setMagnification(clamped, centeredAt: point)
        clip.scroll(to: clip.constrainBoundsRect(NSRect(origin: NSPoint(x: point.x - offset.x * ratio, y: point.y - offset.y * ratio), size: clip.bounds.size)).origin)
        reflectScrolledClipView(clip)
    }
}

private final class CenteringClipView: NSClipView {
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard let context = NSGraphicsContext.current?.cgContext, (enclosingScrollView?.magnification ?? 1) >= 0.4 else { return }
        GraphCanvas.dots(in: dirtyRect, context)
    }

    override func constrainBoundsRect(_ proposedBounds: NSRect) -> NSRect {
        var rect = super.constrainBoundsRect(proposedBounds)
        guard let document = documentView else { return rect }
        if rect.width > document.frame.width { rect.origin.x = (document.frame.width - rect.width) / 2 }
        if rect.height > document.frame.height { rect.origin.y = (document.frame.height - rect.height) / 2 }
        return rect
    }

    override func mouseDown(with event: NSEvent) {
        documentView?.mouseDown(with: event)
    }

    override func mouseDragged(with event: NSEvent) {
        documentView?.mouseDragged(with: event)
    }

    override func mouseUp(with event: NSEvent) {
        documentView?.mouseUp(with: event)
    }
}

private final class GraphMinimap: NSView {
    weak var canvas: GraphCanvas?

    override var isFlipped: Bool { true }

    private var transform: (scale: CGFloat, origin: CGPoint) {
        let content = canvas?.bounds.size ?? .zero
        let area = bounds.insetBy(dx: 8, dy: 8)
        let scale = content.width > 0 ? min(area.width / content.width, area.height / content.height) : 1
        return (scale, CGPoint(x: area.midX - content.width * scale / 2, y: area.midY - content.height * scale / 2))
    }

    override func draw(_ dirtyRect: NSRect) {
        let shape = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 6, yRadius: 6)
        NSColor.windowBackgroundColor.withAlphaComponent(0.92).setFill()
        shape.fill()
        NSColor.separatorColor.setStroke()
        shape.stroke()
        guard let canvas else { return }

        let (scale, origin) = transform
        func map(_ rect: CGRect) -> CGRect {
            CGRect(x: origin.x + rect.minX * scale, y: origin.y + rect.minY * scale, width: rect.width * scale, height: rect.height * scale)
        }
        let selection = canvas.selectedIndex
        for (index, card) in canvas.diagram.cards.enumerated() {
            (index == selection ? canvas.accent : NSColor.tertiaryLabelColor).setFill()
            NSBezierPath(rect: map(card.frame)).fill()
        }

        let viewport = NSBezierPath(rect: map(canvas.visibleRect).intersection(bounds.insetBy(dx: 1, dy: 1)))
        canvas.accent.withAlphaComponent(0.12).setFill()
        viewport.fill()
        canvas.accent.setStroke()
        viewport.stroke()
    }

    override func mouseDown(with event: NSEvent) {
        move(event)
    }

    override func mouseDragged(with event: NSEvent) {
        move(event)
    }

    private func move(_ event: NSEvent) {
        guard let canvas else { return }
        let point = convert(event.locationInWindow, from: nil)
        let (scale, origin) = transform
        let visible = canvas.visibleRect
        canvas.scroll(NSPoint(x: (point.x - origin.x) / scale - visible.width / 2, y: (point.y - origin.y) / scale - visible.height / 2))
    }
}

private final class GraphTip: NSView {
    private static let attributes: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.labelColor]

    var text = "" {
        didSet { needsDisplay = true }
    }

    override var fittingSize: NSSize {
        let size = (text as NSString).size(withAttributes: Self.attributes)
        return NSSize(width: ceil(size.width) + 16, height: ceil(size.height) + 8)
    }

    override func draw(_ dirtyRect: NSRect) {
        let shape = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 5, yRadius: 5)
        NSColor.windowBackgroundColor.setFill()
        shape.fill()
        NSColor.separatorColor.setStroke()
        shape.stroke()
        (text as NSString).draw(at: NSPoint(x: 8, y: 4), withAttributes: Self.attributes)
    }
}
