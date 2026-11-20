import RecordcrateKit
import SwiftUI

struct DatabaseSwitcher: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        Menu {
            ForEach(workspace.connections.filter { workspace.databases[$0.id] != nil }) { connection in
                Section(connection.name) {
                    ForEach(workspace.databases[connection.id] ?? [], id: \.self) { database in
                        let ref = DatabaseRef(connection: connection.id, database: database)
                        Toggle(database, isOn: Binding { workspace.current == ref } set: { _ in workspace.current = ref })
                    }
                }
            }
        } label: {
            HStack(spacing: 6) {
                Circle()
                    .fill(workspace.current == nil ? AnyShapeStyle(.secondary) : AnyShapeStyle(.tint))
                    .frame(width: 7, height: 7)
                Text(title)
            }
        }
        .menuIndicator(.visible)
        .disabled(workspace.current == nil)
    }

    private var title: String {
        guard let current = workspace.current, let connection = workspace.connection(current.connection) else { return "No Database" }
        return "\(connection.name) · \(current.database)"
    }
}
