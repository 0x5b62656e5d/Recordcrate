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
            .foregroundStyle(tint.map(AnyShapeStyle.init) ?? AnyShapeStyle(.secondary))
            .lineLimit(1)
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .background(tint.map { AnyShapeStyle($0.opacity(0.15)) } ?? AnyShapeStyle(.quaternary), in: .rect(cornerRadius: 4))
    }
}

extension View {
    @ViewBuilder func tappable(_ isEnabled: Bool, action: @escaping () -> Void) -> some View {
        if isEnabled {
            Button(action: action) { contentShape(.rect) }
                .buttonStyle(.plain)
        } else {
            self
        }
    }
}

func endEditing() {
    NSApp.keyWindow?.makeFirstResponder(nil)
}
