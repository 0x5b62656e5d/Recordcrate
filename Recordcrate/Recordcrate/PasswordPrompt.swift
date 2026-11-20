import RecordcrateKit
import SwiftUI

struct PasswordPrompt: View {
    let connection: SavedConnection

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var password = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Password for \(connection.name)")
                .font(.headline)
            SecureField("Password", text: $password)
                .labelsHidden()
                .frame(width: 280)
            HStack {
                Spacer()
                Button("Cancel") {
                    workspace.setExpanded(.connection(connection.id), false)
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)
                Button("Connect") {
                    dismiss()
                    workspace.open(connection.id, password: password)
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
    }
}
