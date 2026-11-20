import RecordcrateKit
import SwiftUI

struct DatabaseSwitcher: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        Menu {
            ForEach(workspace.connections.filter { isListed($0) }) { connection in
                Section(connection.name) {
                    ForEach(workspace.databases[connection.id] ?? [], id: \.self) { database in
                        let ref = DatabaseRef(connection: connection.id, database: database)
                        Toggle(database, isOn: Binding { workspace.target == ref } set: { _ in workspace.setTarget(ref) })
                    }
                }
            }
        } label: {
            HStack(spacing: 6) {
                Circle()
                    .fill(workspace.target == nil ? AnyShapeStyle(.secondary) : AnyShapeStyle(.tint))
                    .frame(width: 7, height: 7)
                Text(title)
            }
        }
        .menuIndicator(.visible)
        .disabled(workspace.target == nil)
    }

    private func isListed(_ connection: SavedConnection) -> Bool {
        guard workspace.databases[connection.id] != nil else { return false }
        return workspace.activeQuery.map { $0.id.connection == connection.id } ?? true
    }

    private var title: String {
        guard let target = workspace.target, let connection = workspace.connection(target.connection) else { return "No Database" }
        return "\(connection.name) · \(target.database)"
    }
}
