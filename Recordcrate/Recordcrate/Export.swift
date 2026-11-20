import AppKit
import Observation
import RecordcrateKit
import SwiftUI
import UniformTypeIdentifiers

enum ExportFormat: String, CaseIterable {
    case csv = "CSV"
    case json = "JSON"
    case sql = "SQL INSERT"

    var type: UTType {
        switch self {
        case .csv: .commaSeparatedText
        case .json: .json
        case .sql: UTType(filenameExtension: "sql", conformingTo: .plainText) ?? .plainText
        }
    }

    static func choose(name: String, from formats: [ExportFormat]) -> (URL, ExportFormat)? {
        let panel = NSSavePanel()
        panel.title = "Export \(name)"
        panel.nameFieldStringValue = name
        let picker = FormatPicker(panel: panel, formats: formats)
        guard panel.runModal() == .OK, let url = panel.url else { return nil }
        return (url, picker.format)
    }
}

@Observable final class Export: Identifiable {
    let name: String
    let total: Int?
    var rows = 0
    @ObservationIgnored var task: Task<Void, Never>?

    init(name: String, total: Int?) {
        self.name = name
        self.total = total
    }
}

struct ExportFile {
    private let handle: FileHandle
    private let format: ExportFormat
    private var count = 0

    init(url: URL, format: ExportFormat, columns: [Page.Column]) throws {
        FileManager.default.createFile(atPath: url.path, contents: nil)
        handle = try FileHandle(forWritingTo: url)
        self.format = format

        switch format {
        case .csv: try write(Formats.csv(columns.map(\.name)) + "\r\n")
        case .json: try write("[")
        case .sql: break
        }
    }

    mutating func write(_ rows: [[String?]], columns: [Page.Column], statements: [String] = []) throws {
        switch format {
        case .csv: try write(rows.map { Formats.csv($0) + "\r\n" }.joined())
        case .json: try write(rows.enumerated().map { (count + $0 == 0 ? "\n" : ",\n") + JSONView.object(columns: columns, row: $1, indent: "  ") }.joined())
        case .sql: try write(statements.map { $0 + ";\n" }.joined())
        }
        count += rows.count
    }

    func close() throws {
        if format == .json { try write(count == 0 ? "]\n" : "\n]\n") }
        try handle.close()
    }

    private func write(_ text: String) throws {
        try handle.write(contentsOf: Data(text.utf8))
    }
}

struct ExportProgress: View {
    let export: Export

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Exporting \(export.name)…")
                .font(.headline)
            if let total = export.total, total > 0 {
                ProgressView(value: Double(min(export.rows, total)), total: Double(total))
            } else {
                ProgressView().progressViewStyle(.linear)
            }
            HStack {
                Text(export.total.map { "\(export.rows.formatted()) of \($0.formatted()) rows" } ?? plural(export.rows, "row"))
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
                Spacer()
                Button("Cancel", role: .cancel) { export.task?.cancel() }
                    .keyboardShortcut(.cancelAction)
            }
        }
        .padding()
        .frame(width: 360)
    }
}

// AppKit rather than SwiftUI, because SwiftUI doesn't update an accessory view while a button action runs the panel modally.
private final class FormatPicker: NSObject {
    private let panel: NSSavePanel
    private let formats: [ExportFormat]
    private let popup = NSPopUpButton()

    init(panel: NSSavePanel, formats: [ExportFormat]) {
        self.panel = panel
        self.formats = formats
        super.init()

        popup.addItems(withTitles: formats.map(\.rawValue))
        popup.target = self
        popup.action = #selector(changed)
        let stack = NSStackView(views: [NSTextField(labelWithString: "Format:"), popup])
        stack.edgeInsets = NSEdgeInsets(top: 12, left: 12, bottom: 12, right: 12)
        panel.accessoryView = stack
        changed()
    }

    var format: ExportFormat {
        formats[max(popup.indexOfSelectedItem, 0)]
    }

    @objc private func changed() {
        panel.allowedContentTypes = [format.type]
    }
}
