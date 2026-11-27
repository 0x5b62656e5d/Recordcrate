import AppKit
import RecordcrateKit
import SwiftUI

struct Tag: View {
    let text: String
    var tint: Color?

    init(_ text: String, tint: Color? = nil) {
        self.text = text
        self.tint = tint
    }

    var body: some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(tint.map(\.themed) ?? AnyShapeStyle(.secondary))
            .lineLimit(1)
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .background(tint.map { AnyShapeStyle($0.themed.opacity(0.15)) } ?? AnyShapeStyle(.quaternary), in: .rect(cornerRadius: 4))
    }
}

extension Color {
    // Color.accentColor is always the system's; the theme's accent only reaches views through .tint.
    var themed: AnyShapeStyle {
        self == .accentColor ? AnyShapeStyle(.tint) : AnyShapeStyle(self)
    }
}

struct SectionLabel: View {
    let title: String

    init(_ title: String) {
        self.title = title
    }

    var body: some View {
        Text(title.uppercased())
            .font(.caption.weight(.semibold))
            .foregroundStyle(.secondary)
            .tracking(0.5)
    }
}

struct Flow: Layout {
    var spacing: CGFloat = 4

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let lines = lines(proposal.width ?? .infinity, subviews)
        let width = lines.map { $0.map(\.size.width).reduce(0, +) + spacing * CGFloat($0.count - 1) }.max() ?? 0
        let height = lines.map { $0.map(\.size.height).max() ?? 0 }.reduce(0, +) + spacing * CGFloat(lines.count - 1)
        return CGSize(width: max(width, 0), height: max(height, 0))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for line in lines(bounds.width, subviews) {
            var x = bounds.minX
            let height = line.map(\.size.height).max() ?? 0
            for (index, size) in line {
                subviews[index].place(at: CGPoint(x: x, y: y + (height - size.height) / 2), proposal: ProposedViewSize(size))
                x += size.width + spacing
            }
            y += height + spacing
        }
    }

    private func lines(_ width: CGFloat, _ subviews: Subviews) -> [[(index: Int, size: CGSize)]] {
        var lines: [[(index: Int, size: CGSize)]] = []
        var x: CGFloat = 0
        for (index, subview) in subviews.enumerated() {
            var size = subview.sizeThatFits(ProposedViewSize(width: width, height: nil))
            size.width = min(size.width, width)
            if lines.isEmpty || x > 0 && x + size.width > width {
                lines.append([])
                x = 0
            }
            lines[lines.count - 1].append((index, size))
            x += size.width + spacing
        }
        return lines
    }
}

struct CommitField: View {
    let text: String
    var prompt = ""
    var suggestions: [String] = []
    var groups: [TypeGroup] = []
    let commit: (String) -> Void

    @State private var draft = ""
    @FocusState private var isFocused: Bool

    var body: some View {
        HStack(spacing: 2) {
            TextField("Value", text: $draft, prompt: Text(prompt))
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .font(.system(size: 12, design: .monospaced))
                .focused($isFocused)
                .onSubmit(save)
                .onChange(of: isFocused) { if !isFocused { save() } }
                .onChange(of: text, initial: true) { draft = text }
                .onDisappear(perform: save)
            if !suggestions.isEmpty || !groups.isEmpty {
                Menu {
                    items(suggestions)
                    ForEach(groups, id: \.kind) { group in
                        if groups.count > 1 {
                            Section(group.kind.rawValue) { items(group.types) }
                        } else {
                            items(group.types)
                        }
                    }
                } label: {
                    Image(systemName: "chevron.up.chevron.down")
                }
                .menuStyle(.button)
                .menuIndicator(.hidden)
                .buttonStyle(.borderless)
                .fixedSize()
            }
        }
    }

    private func items(_ suggestions: [String]) -> some View {
        ForEach(suggestions, id: \.self) { suggestion in
            Button(suggestion) {
                draft = suggestion
                commit(suggestion)
            }
        }
    }

    private func save() {
        if draft != text { commit(draft) }
    }
}

struct Labeled<Content: View>: View {
    let title: String
    @ViewBuilder let content: Content

    init(_ title: String, @ViewBuilder content: () -> Content) {
        self.title = title
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .font(.caption)
                .foregroundStyle(.secondary)
            content
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

extension View {
    func container(_ tint: Color?) -> some View {
        let style = (tint ?? .primary).themed
        return background(style.opacity(tint == nil ? 0.03 : 0.08), in: .rect(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(style.opacity(tint == nil ? 0.1 : 0.35)))
    }

    @ViewBuilder func tappable(_ isEnabled: Bool, action: @escaping () -> Void) -> some View {
        if isEnabled {
            Button(action: action) { contentShape(.rect) }
                .buttonStyle(.plain)
        } else {
            self
        }
    }

    func editingCard() -> some View {
        background(Color(nsColor: .controlBackgroundColor), in: .rect(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(.tint))
    }
}

extension StructureEditor {
    func tint<Value>(_ row: Row<Value>, isEdited: Bool) -> Color? {
        row.isRemoved ? .red : row.origin == nil ? (isNew ? nil : .green) : isEdited ? .accentColor : nil
    }

    func status<Value>(_ row: Row<Value>, isEdited: Bool) -> Tag? {
        if row.isRemoved { return nil }
        if row.origin == nil { return isNew ? nil : Tag("new", tint: .green) }
        return isEdited ? Tag("edited", tint: .accentColor) : nil
    }
}

func endEditing() {
    NSApp.keyWindow?.makeFirstResponder(nil)
}
