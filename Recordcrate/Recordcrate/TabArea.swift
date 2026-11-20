import RecordcrateKit
import SwiftUI

struct TabArea: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        if let tab = workspace.activeTab {
            VStack(spacing: 0) {
                TabBar()
                content(tab)
            }
            .navigationTitle(tab.name)
            .navigationSubtitle(tab.schema ?? "")
        } else {
            Text("Select a table")
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func content(_ tab: Tab) -> some View {
        Grid(tab: tab)
            .overlay {
                if let error = tab.error {
                    VStack(spacing: 8) {
                        Text(error)
                            .foregroundStyle(.red)
                            .multilineTextAlignment(.center)
                            .textSelection(.enabled)
                        Button("Retry") { Task { await tab.load() } }
                    }
                    .padding()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Color(nsColor: .controlBackgroundColor))
                } else if tab.isLoading {
                    ProgressView()
                }
            }
    }
}
