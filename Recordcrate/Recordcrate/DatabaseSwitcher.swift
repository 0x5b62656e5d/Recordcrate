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
            HStack(spacing: 7) {
                if let connection = target?.connection {
                    EngineIcon(engine: connection.engine)
                        .frame(width: 14, height: 14)
                    Text(connection.name)
                        .fontWeight(.medium)
                    Image(systemName: "chevron.compact.right")
                        .imageScale(.small)
                        .foregroundStyle(.tertiary)
                    Text(target?.database ?? "")
                        .foregroundStyle(.secondary)
                } else {
                    Text("No Database")
                        .foregroundStyle(.secondary)
                }
                Image(systemName: "chevron.up.chevron.down")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(.tertiary)
            }
            .padding(.horizontal, 6)
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .disabled(workspace.target == nil)
    }

    private func isListed(_ connection: SavedConnection) -> Bool {
        guard workspace.databases[connection.id] != nil else { return false }
        return workspace.activeQuery.map { $0.id.connection == connection.id } ?? true
    }

    private var target: (connection: SavedConnection, database: String)? {
        guard let target = workspace.target, let connection = workspace.connection(target.connection) else { return nil }
        return (connection, target.database)
    }
}
