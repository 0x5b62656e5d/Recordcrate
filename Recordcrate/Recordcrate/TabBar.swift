import RecordcrateKit
import SwiftUI

struct TabBar: View {
    @Environment(Workspace.self) private var workspace
    @Environment(AppTheme.self) private var theme
    @Environment(\.colorScheme) private var colorScheme
    @State private var width: CGFloat = 0
    @State private var dragging: Node?
    @State private var offset: CGFloat = 0
    @State private var moved = 0
    @State private var isSettling = false

    var body: some View {
        let count = CGFloat(workspace.tabs.count)
        let itemWidth = min(230, max(140, (width - count - 32) / count))

        ScrollView(.horizontal) {
            HStack(spacing: 0) {
                ForEach(workspace.tabs) { tab in
                    let isDragged = dragging == tab.id
                    HStack(spacing: 0) {
                        TabItem(tab: tab, width: itemWidth)
                        Divider()
                    }
                    .offset(x: isDragged ? offset : 0)
                    .zIndex(isDragged ? 1 : 0)
                    .shadow(color: .black.opacity(isDragged ? 0.25 : 0), radius: 6)
                    .transaction { if isDragged && !isSettling { $0.animation = nil } }
                    .gesture(DragGesture(minimumDistance: 4, coordinateSpace: .global).onChanged { drag(tab.id, by: $0.translation.width, step: itemWidth + 1) }.onEnded { _ in drop() })
                }
                Button("New Query Tab", systemImage: "plus") { workspace.newQuery() }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.borderless)
                    .frame(width: 32, height: 38)
                    .disabled(!workspace.canQuery)
            }
        }
        .scrollIndicators(.never)
        .frame(height: 38)
        .background {
            if let sidebar = theme.sidebar {
                Color(nsColor: sidebar)
            } else {
                Color(nsColor: .controlBackgroundColor).overlay(.black.opacity(colorScheme == .dark ? 0.3 : 0.08))
            }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
    }

    // The dragged tab follows the pointer; once it passes half a neighbour, the two swap places.
    private func drag(_ id: Node, by translation: CGFloat, step: CGFloat) {
        guard !isSettling else { return }
        if dragging != id {
            dragging = id
            moved = 0
        }
        offset = translation - CGFloat(moved) * step
        guard let index = workspace.tabs.firstIndex(where: { $0.id == id }) else { return }

        let direction = offset > step / 2 ? 1 : offset < -step / 2 ? -1 : 0
        guard direction != 0, workspace.tabs.indices.contains(index + direction) else { return }
        withAnimation(.snappy(duration: 0.2)) { workspace.moveTab(id, to: workspace.tabs[index + direction].id) }
        moved += direction
        offset -= CGFloat(direction) * step
    }

    private func drop() {
        isSettling = true
        withAnimation(.snappy(duration: 0.2)) { offset = 0 } completion: {
            dragging = nil
            isSettling = false
        }
    }
}

private struct TabItem: View {
    let tab: Tab
    let width: CGFloat

    @Environment(Workspace.self) private var workspace
    @Environment(AppTheme.self) private var theme
    @State private var isHovering = false

    var body: some View {
        let isActive = workspace.active == tab.id

        HStack(spacing: 6) {
            Image(systemName: tab.symbol)
                .foregroundStyle(.secondary)
            Text(tab.name)
                .fontWeight(isActive ? .semibold : nil)
                .foregroundStyle(isActive ? .primary : .secondary)
                .lineLimit(1)
                .layoutPriority(1)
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
        .background(isActive ? Color(nsColor: theme.background ?? .controlBackgroundColor) : .clear, ignoresSafeAreaEdges: [])
        .overlay(alignment: .top) {
            if isActive { Rectangle().fill(.tint).frame(height: 2) }
        }
        .contentShape(.rect)
        .onTapGesture { workspace.selection = tab.id }
        .onHover { isHovering = $0 }
    }

    private var label: String? {
        guard let ref = tab.ref, let connection = workspace.connection(ref.connection), workspace.current != ref else { return nil }
        if case .browse(let tab) = tab, tab.isKeys { return connection.name }
        return "\(connection.name) · \(ref.database)"
    }
}
