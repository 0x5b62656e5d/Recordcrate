import RecordcrateKit
import SwiftUI

struct TabBar: View {
    @Environment(Workspace.self) private var workspace
    @Environment(\.colorScheme) private var colorScheme
    @State private var width: CGFloat = 0

    var body: some View {
        let count = CGFloat(workspace.tabs.count)

        ScrollView(.horizontal) {
            HStack(spacing: 0) {
                ForEach(workspace.tabs) { tab in
                    TabItem(tab: tab, width: min(230, max(140, (width - count - 32) / count)))
                    Divider()
                }
                Button("New Query Tab", systemImage: "plus") { workspace.newQuery() }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.borderless)
                    .frame(width: 32, height: 38)
                    .disabled(workspace.target == nil)
            }
        }
        .scrollIndicators(.never)
        .frame(height: 38)
        .background(Color(nsColor: .controlBackgroundColor).overlay(.black.opacity(colorScheme == .dark ? 0.3 : 0.08)))
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
    }
}

private struct TabItem: View {
    let tab: Tab
    let width: CGFloat

    @Environment(Workspace.self) private var workspace
    @State private var isHovering = false

    var body: some View {
        let isActive = workspace.active == tab.id

        HStack(spacing: 6) {
            Image(systemName: icon)
                .foregroundStyle(.secondary)
            Text(tab.name)
                .fontWeight(isActive ? .semibold : nil)
                .foregroundStyle(isActive ? .primary : .secondary)
                .lineLimit(1)
            if tab.pending > 0 {
                Circle()
                    .fill(.secondary)
                    .frame(width: 6, height: 6)
                    .help("Unsaved changes")
            }
            if let ref = tab.ref, workspace.connection(ref.connection)?.safeMode == .readOnly {
                Image(systemName: "lock.fill")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .help("Read-only")
            }
            if let label {
                Text(label)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(.quaternary, in: .rect(cornerRadius: 4))
                    .fixedSize()
            }
            Spacer(minLength: 0)
            Button("Close Tab", systemImage: "xmark") { workspace.close(tab.id) }
                .labelStyle(.iconOnly)
                .buttonStyle(.borderless)
                .controlSize(.small)
                .opacity(isActive || isHovering ? 1 : 0)
        }
        .padding(.horizontal, 10)
        .frame(width: width, height: 38)
        .background(isActive ? Color(nsColor: .controlBackgroundColor) : .clear, ignoresSafeAreaEdges: [])
        .overlay(alignment: .top) {
            if isActive { Rectangle().fill(.tint).frame(height: 2) }
        }
        .contentShape(.rect)
        .onTapGesture { workspace.selection = tab.id }
        .onHover { isHovering = $0 }
    }

    private var icon: String {
        switch tab {
        case .browse(let tab): tab.isKeys ? "key" : tab.kind == .view ? "eye" : "tablecells"
        case .create: "tablecells.badge.ellipsis"
        case .query: "apple.terminal"
        case .graph: "point.3.connected.trianglepath.dotted"
        }
    }

    private var label: String? {
        guard let ref = tab.ref, let connection = workspace.connection(ref.connection), workspace.current != ref else { return nil }
        if case .browse(let tab) = tab, tab.isKeys { return connection.name }
        return "\(connection.name) · \(ref.database)"
    }
}
