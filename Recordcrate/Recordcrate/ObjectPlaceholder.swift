import RecordcrateKit
import SwiftUI

struct ObjectPlaceholder: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        Group {
            if case .object(let id, let database, let schema, let name)? = workspace.selectedObject, let connection = workspace.connection(id) {
                Text([connection.name, database, [schema, name].compactMap(\.self).joined(separator: ".")].joined(separator: " › "))
            } else {
                Text("Select a table")
                    .foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
