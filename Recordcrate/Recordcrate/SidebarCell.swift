import AppKit

final class SidebarCell: NSTableCellView {
    struct Colors: Equatable {
        var text: NSColor
        var secondary: NSColor
        var accent: NSColor
        var icon: NSColor
    }

    static let identifier = NSUserInterfaceItemIdentifier("sidebar")
    private static let iconSize: CGFloat = 14
    private static let caption = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize - 1)
    private static var engineImages: [String: NSImage] = [:]

    var retry: (() -> Void)?

    private let icon = NSImageView()
    private let title = NSTextField(labelWithString: "")
    private let dot = Dot()
    private let lock = NSImageView()
    private let detail = NSTextField(labelWithString: "")
    private let spinner = NSProgressIndicator()
    private let message = NSTextField(wrappingLabelWithString: "")
    private let retryButton = NSButton(title: "Retry", target: nil, action: nil)
    private let errorRow = NSStackView()
    private var painted: (SidebarModel.Display, Colors)?

    override init(frame: NSRect) {
        super.init(frame: frame)
        identifier = Self.identifier
        imageView = icon
        textField = title

        icon.imageScaling = .scaleNone
        icon.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 13, weight: .regular)
        title.lineBreakMode = .byTruncatingTail
        detail.lineBreakMode = .byTruncatingTail
        detail.alignment = .right
        lock.image = NSImage(systemSymbolName: "lock.fill", accessibilityDescription: "Read-only")
        lock.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 11, weight: .regular)
        lock.toolTip = "Read-only"
        spinner.style = .spinning
        spinner.controlSize = .mini
        spinner.isDisplayedWhenStopped = false

        message.font = Self.caption
        message.maximumNumberOfLines = 3
        message.cell?.truncatesLastVisibleLine = true
        message.isSelectable = false
        retryButton.isBordered = false
        retryButton.target = self
        retryButton.action = #selector(runRetry)

        let spacer = NSView()
        let main = NSStackView(views: [icon, title, dot, lock, spacer, detail, spinner])
        main.spacing = 6
        main.alignment = .centerY
        errorRow.setViews([message, retryButton], in: .leading)
        errorRow.spacing = 6
        errorRow.alignment = .firstBaseline

        let stack = NSStackView(views: [main, errorRow])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 2
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)

        // The title gives way last, so a narrow sidebar loses the server name before the connection's.
        title.setContentCompressionResistancePriority(.init(260), for: .horizontal)
        detail.setContentCompressionResistancePriority(.init(240), for: .horizontal)
        message.setContentCompressionResistancePriority(.init(240), for: .horizontal)
        spacer.setContentHuggingPriority(.init(1), for: .horizontal)
        spacer.setContentCompressionResistancePriority(.init(1), for: .horizontal)
        for view in [icon, dot, lock, spinner, retryButton] as [NSView] {
            view.setContentHuggingPriority(.required, for: .horizontal)
            view.setContentCompressionResistancePriority(.required, for: .horizontal)
        }

        NSLayoutConstraint.activate([
            icon.widthAnchor.constraint(equalToConstant: 18),
            main.heightAnchor.constraint(greaterThanOrEqualToConstant: 18),
            main.widthAnchor.constraint(equalTo: stack.widthAnchor),
            errorRow.widthAnchor.constraint(lessThanOrEqualTo: stack.widthAnchor),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 2),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            stack.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            stack.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// Returns whether the row's height may have changed.
    @discardableResult func configure(_ display: SidebarModel.Display, colors: Colors) -> Bool {
        if let painted, painted == (display, colors) { return false }
        let changesHeight = painted?.0.error != display.error
        painted = (display, colors)

        switch display.icon {
        case .engine(let engine): icon.image = Self.engineImage(engine)
        case .symbol(let name): icon.image = NSImage(systemSymbolName: name, accessibilityDescription: nil)
        }
        title.stringValue = display.title
        title.font = .systemFont(ofSize: NSFont.systemFontSize, weight: display.isBold ? .bold : .regular)
        detail.stringValue = display.detail ?? ""
        detail.isHidden = display.detail == nil

        dot.isHidden = !display.isConnected && !display.isCurrent
        dot.color = display.isConnected ? .systemGreen : colors.accent
        dot.toolTip = display.isConnected ? "Connected" : nil
        lock.isHidden = !display.isReadOnly
        tint()

        spinner.isHidden = !display.isLoading
        if display.isLoading { spinner.startAnimation(nil) } else { spinner.stopAnimation(nil) }

        message.stringValue = display.error ?? ""
        errorRow.isHidden = display.error == nil
        return changesHeight
    }

    // A themed colour doesn't turn white on the selected row by itself the way a system one does.
    override var backgroundStyle: NSView.BackgroundStyle {
        didSet { if backgroundStyle != oldValue { tint() } }
    }

    private func tint() {
        guard let colors = painted?.1 else { return }
        let selected: NSColor? = backgroundStyle == .emphasized ? .alternateSelectedControlTextColor : nil
        title.textColor = selected ?? colors.text
        detail.textColor = selected?.withAlphaComponent(0.75) ?? colors.secondary
        lock.contentTintColor = selected?.withAlphaComponent(0.75) ?? colors.secondary
        icon.contentTintColor = selected ?? colors.icon
        message.textColor = selected ?? .systemRed
        retryButton.attributedTitle = NSAttributedString(string: "Retry", attributes: [
            .font: Self.caption,
            .foregroundColor: selected ?? .linkColor,
            .underlineStyle: selected == nil ? 0 : NSUnderlineStyle.single.rawValue,
        ])
    }

    @objc private func runRetry() {
        retry?()
    }

    private static func engineImage(_ engine: String) -> NSImage? {
        if let image = engineImages[engine] { return image }
        guard let image = NSImage(named: engine)?.copy() as? NSImage, image.size.width > 0, image.size.height > 0 else {
            return NSImage(systemSymbolName: "cylinder", accessibilityDescription: nil)
        }

        let scale = iconSize / max(image.size.width, image.size.height)
        image.size = NSSize(width: image.size.width * scale, height: image.size.height * scale)
        engineImages[engine] = image
        return image
    }
}

private final class Dot: NSView {
    var color = NSColor.systemGreen {
        didSet { needsDisplay = true }
    }

    override var intrinsicContentSize: NSSize {
        NSSize(width: 6, height: 6)
    }

    override func draw(_ dirtyRect: NSRect) {
        color.setFill()
        NSBezierPath(ovalIn: bounds).fill()
    }
}
