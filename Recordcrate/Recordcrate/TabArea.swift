import RecordcrateKit
import SwiftUI

struct TabArea: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        if let tab = workspace.activeTab {
            VStack(spacing: 0) {
                TabBar()
                Color(nsColor: .controlBackgroundColor)
            }
            .navigationTitle(tab.name)
            .navigationSubtitle(tab.schema ?? "")
        } else {
            Text("Select a table")
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}
