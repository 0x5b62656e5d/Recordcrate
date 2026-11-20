import AppKit
import RecordcrateKit
import SwiftUI

struct HistoryView: View {
    let tab: QueryTab
    let dismiss: () -> Void

    @Environment(Workspace.self) private var workspace
    @State private var search = ""

    var body: some View {
        let entries = workspace.history.search(search, connection: tab.id.connection)

        VStack(spacing: 0) {
            TextField("Search history", text: $search)
                .textFieldStyle(.roundedBorder)
                .padding(10)
            Divider()
            if entries.isEmpty {
                Text(search.isEmpty ? "No history yet" : "No matches")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                List(entries.prefix(500)) { entry in
                    Button { open(entry) } label: { row(entry) }
                        .buttonStyle(.plain)
                        .help("Click to insert, ⌥-click to open in a new tab")
                }
            }
        }
        .frame(width: 480, height: 440)
    }

    private func row(_ entry: HistoryEntry) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(entry.statement)
                .font(.system(size: 12, design: .monospaced))
                .lineLimit(2)
            HStack {
                Text(entry.database)
                Text(entry.date, format: .relative(presentation: .named))
                Spacer()
                outcome(entry.outcome)
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .padding(.vertical, 2)
        .contentShape(.rect)
    }

    @ViewBuilder private func outcome(_ outcome: HistoryEntry.Outcome) -> some View {
        switch outcome {
        case .rows(let count, let truncated):
            Text(truncated ? "first \(count.formatted()) rows" : plural(count, "row"))
        case .affected(let count):
            Text("\(plural(count, "row")) affected")
        case .done:
            Text("Done")
        case .error(let message):
            Text(message).foregroundStyle(.red).lineLimit(1)
        }
    }

    private func open(_ entry: HistoryEntry) {
        if NSEvent.modifierFlags.contains(.option) {
            workspace.newQuery(entry.statement, on: DatabaseRef(connection: entry.connection, database: entry.database))
        } else {
            tab.editor.insert(entry.statement)
        }
        dismiss()
    }
}
