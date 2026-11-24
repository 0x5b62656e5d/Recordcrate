import AppKit
import Observation
import RecordcrateKit
import SwiftUI

final class CompletionPopup {
    private let model = CompletionModel()
    private let panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)

    init(accept: @escaping (Completion) -> Void) {
        model.accept = accept
        panel.contentView = FirstMouseView(rootView: CompletionList(model: model))
        panel.backgroundColor = .clear
        panel.isOpaque = false
        panel.hasShadow = true
    }

    var isVisible: Bool {
        panel.isVisible
    }

    var selected: Completion? {
        isVisible && model.items.indices.contains(model.selected) ? model.items[model.selected] : nil
    }

    func show(_ items: [Completion], at range: NSRange, in text: NSTextView) {
        guard let window = text.window, !items.isEmpty else { return hide() }
        model.items = items
        model.selected = 0

        let word = text.firstRect(forCharacterRange: NSRange(location: range.location, length: 0), actualRange: nil)
        let size = CGSize(width: CompletionList.width, height: CompletionList.height(items.count))
        let screen = window.screen?.visibleFrame ?? window.frame
        let isBelow = word.minY - size.height - 4 >= screen.minY
        let x = min(max(word.minX - CompletionList.inset, screen.minX), screen.maxX - size.width)
        panel.setFrame(CGRect(origin: CGPoint(x: x, y: isBelow ? word.minY - size.height - 4 : word.maxY + 4), size: size), display: true)
        if panel.parent !== window {
            hide()
            window.addChildWindow(panel, ordered: .above)
        }
    }

    func hide() {
        guard panel.isVisible || panel.parent != nil else { return }
        panel.parent?.removeChildWindow(panel)
        panel.orderOut(nil)
    }

    func move(_ offset: Int) {
        model.selected = (model.selected + offset + model.items.count) % model.items.count
    }
}

@Observable private final class CompletionModel {
    var items: [Completion] = []
    var selected = 0
    @ObservationIgnored var accept: (Completion) -> Void = { _ in }
}

private final class FirstMouseView: NSHostingView<CompletionList> {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

private struct CompletionList: View {
    static let width: CGFloat = 380
    static let inset: CGFloat = 33
    private static let row: CGFloat = 24
    private static let padding: CGFloat = 4

    let model: CompletionModel

    static func height(_ count: Int) -> CGFloat {
        CGFloat(min(count, 9)) * row + 2 * padding
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(Array(model.items.enumerated()), id: \.offset) { index, item in
                        row(item, isSelected: index == model.selected)
                            .id(index)
                            .onTapGesture { model.accept(item) }
                    }
                }
                .padding(Self.padding)
            }
            .onChange(of: model.selected) { proxy.scrollTo(model.selected) }
            .onChange(of: model.items) { proxy.scrollTo(0) }
        }
        .background(.regularMaterial, in: .rect(cornerRadius: 8))
        .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(.separator) }
    }

    private func row(_ item: Completion, isSelected: Bool) -> some View {
        HStack(spacing: 8) {
            Image(systemName: item.kind.symbol)
                .font(.system(size: 11))
                .foregroundStyle(isSelected ? AnyShapeStyle(.white) : AnyShapeStyle(item.kind.color))
                .frame(width: 16)
            Text(item.label)
                .font(.system(size: 12, design: .monospaced))
                .layoutPriority(1)
            Spacer(minLength: 8)
            Text(item.detail)
                .font(.caption)
                .foregroundStyle(isSelected ? .primary : .secondary)
        }
        .lineLimit(1)
        .padding(.horizontal, 5)
        .frame(height: Self.row)
        .foregroundStyle(isSelected ? AnyShapeStyle(.white) : AnyShapeStyle(.primary))
        .background(isSelected ? AnyShapeStyle(.tint) : AnyShapeStyle(.clear), in: .rect(cornerRadius: 5))
        .contentShape(.rect)
    }
}

private extension Completion.Kind {
    var symbol: String {
        switch self {
        case .column: "rectangle.split.3x1"
        case .table: "tablecells"
        case .view: "eye"
        case .schema: "folder"
        case .keyword: "textformat"
        case .function: "function"
        case .command: "terminal"
        }
    }

    var color: Color {
        switch self {
        case .column: .teal
        case .table, .view: .blue
        case .schema: .brown
        case .keyword: .pink
        case .function: .purple
        case .command: .pink
        }
    }
}
