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
            HStack(spacing: 8) {
                if let connection = target?.connection {
                    EngineIcon(engine: connection.engine)
                        .frame(width: 14, height: 14)
                    Text(clipped(connection.name, to: 28))
                        .fontWeight(.medium)
                    Image(systemName: "chevron.compact.right")
                        .imageScale(.small)
                        .foregroundStyle(.tertiary)
                    Text(clipped(target?.database ?? "", to: 24))
                        .foregroundStyle(.secondary)
                } else {
                    Text("No Database")
                        .foregroundStyle(.secondary)
                }
                Image(systemName: "chevron.up.chevron.down")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(.tertiary)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 2)
        }
        .help(target.map { "\($0.connection.name) › \($0.database)" } ?? "")
        .menuIndicator(.hidden)
        .disabled(workspace.target == nil)
    }

    private func isListed(_ connection: SavedConnection) -> Bool {
        guard workspace.databases[connection.id] != nil else { return false }
        return workspace.activeQuery.map { $0.id.connection == connection.id } ?? true
    }

    private func clipped(_ text: String, to limit: Int) -> String {
        guard text.count > limit else { return text }
        let half: Int = (limit - 1) / 2
        return "\(text.prefix(limit - 1 - half))…\(text.suffix(half))"
    }

    private var target: (connection: SavedConnection, database: String)? {
        guard let target = workspace.target, let connection = workspace.connection(target.connection) else { return nil }
        return (connection, target.database)
    }
}
