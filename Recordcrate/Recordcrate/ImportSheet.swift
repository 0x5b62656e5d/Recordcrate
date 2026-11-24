import AppKit
import RecordcrateKit
import SwiftUI

struct ImportSheet: View {
    @Bindable var model: Import

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Import \(model.url.lastPathComponent)")
                    .font(.headline)
                Text("\(model.connectionName) › \(model.ref.database)")
                    .foregroundStyle(.secondary)
            }
            if let problem = model.problem {
                banner(problem, symbol: "xmark.octagon.fill", color: .red)
            }
            Group {
                if model.kind == .sql { statements } else { table }
            }
            .disabled(model.isRunning)
            atomic
            footer
        }
        .padding()
        .frame(width: 620)
        .interactiveDismissDisabled(model.isRunning)
        .alert("The import of \(model.url.lastPathComponent) failed.", isPresented: Binding { model.failure != nil } set: { if !$0 { model.failure = nil } }, presenting: model.failure) { _ in
            Button("OK") {}
        } message: {
            Text($0)
        }
        .onAppear {
            // Otherwise the SQL preview takes the focus and swallows Return.
            Task { NSApp.keyWindow?.makeFirstResponder(nil) }
        }
    }

    @ViewBuilder private var table: some View {
        SwiftUI.Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 10) {
            GridRow {
                Text("Into")
                    .gridColumnAlignment(.trailing)
                Picker("Table", selection: $model.table) {
                    if model.table == nil { Text("Choose a table").tag(Node?.none) }
                    ForEach(model.tables, id: \.self) { Text(title($0)).tag(Optional($0)) }
                }
                .labelsHidden()
                .fixedSize()
            }
            if model.kind == .csv {
                GridRow {
                    Text("Separator")
                    HStack(spacing: 16) {
                        Picker("Separator", selection: $model.delimiter) {
                            Text("Comma").tag(Character(","))
                            Text("Tab").tag(Character("\t"))
                            Text("Semicolon").tag(Character(";"))
                            Text("Pipe").tag(Character("|"))
                        }
                        .labelsHidden()
                        .fixedSize()
                        Toggle("First row is a header", isOn: $model.hasHeader)
                        Toggle("Empty values are NULL", isOn: $model.emptyIsNull)
                    }
                }
            }
        }
        if let source = model.source, model.table != nil {
            mapping(source)
        }
        if !model.warnings.isEmpty {
            banner(model.warnings.joined(separator: "\n"), symbol: "exclamationmark.triangle.fill", color: .orange)
        }
    }

    private func mapping(_ source: ImportedTable) -> some View {
        VStack(spacing: 0) {
            HStack {
                Text("In the file").frame(width: 160, alignment: .leading)
                Text("First value").frame(maxWidth: .infinity, alignment: .leading)
                Text("Column").frame(width: 220, alignment: .leading)
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            .padding(.horizontal, 10)
            .frame(height: 26)
            Divider()
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(source.columns.indices.filter(model.mapping.indices.contains), id: \.self) { index in
                        HStack {
                            Text(source.columns[index])
                                .frame(width: 160, alignment: .leading)
                            Text(source.rows.lazy.compactMap { $0[index] }.first ?? "")
                                .foregroundStyle(.secondary)
                                .frame(maxWidth: .infinity, alignment: .leading)
                            Picker("Column", selection: $model.mapping[index]) {
                                Text("Skip").tag(String?.none)
                                Divider()
                                ForEach(choices(for: source.columns[index]), id: \.self) { Text($0).tag(Optional($0)) }
                            }
                            .labelsHidden()
                            .buttonSizing(.flexible)
                            .frame(width: 220)
                        }
                        .lineLimit(1)
                        .padding(.horizontal, 10)
                        .frame(height: 30)
                    }
                }
                .padding(.vertical, 4)
            }
            .frame(height: min(CGFloat(source.columns.count) * 30 + 8, 248))
        }
        .background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 8))
        .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(.separator) }
    }

    @ViewBuilder private var statements: some View {
        if !model.statements.isEmpty {
            SQLView(text: model.statements.prefix(50).map { $0 + ";" }.joined(separator: "\n"), dialect: model.engine.dialect)
                .frame(height: 220)
                .clipShape(.rect(cornerRadius: 8))
                .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(.separator) }
            Text(model.statements.count > 50 ? "The first 50 of \(plural(model.statements.count, "statement"))" : plural(model.statements.count, "statement"))
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    private var atomic: some View {
        VStack(alignment: .leading, spacing: 4) {
            Toggle("All or nothing", isOn: Binding { model.isAtomic && model.canBeAtomic } set: { model.isAtomic = $0 })
                .disabled(!model.canBeAtomic || model.isRunning)
            Text(model.atomicNote ?? (model.isAtomic ? "If anything fails, the whole import is undone." : "If something fails, what came before it stays in."))
                .font(.caption)
                .foregroundStyle(.secondary)
                .padding(.leading, 20)
        }
    }

    private var footer: some View {
        HStack {
            switch model.phase {
            case .ready:
                EmptyView()
            case .running:
                ProgressView(value: Double(model.completed), total: Double(max(model.total, 1)))
                    .frame(width: 160)
                Text("\(model.completed.formatted()) of \(plural(model.total, model.unit))")
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            case .finished(let message):
                Label(message, systemImage: "checkmark.circle.fill")
                    .foregroundStyle(.green)
            case .failed(let message):
                Label(message, systemImage: "xmark.octagon.fill")
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer()
            if case .finished = model.phase {
                Button("Done") { dismiss() }
                    .keyboardShortcut(.defaultAction)
            } else {
                Button(model.isRunning ? "Stop" : "Cancel", role: .cancel) { if model.isRunning { model.cancel() } else { dismiss() } }
                    .keyboardShortcut(.cancelAction)
                Button(model.kind == .sql ? "Run \(plural(model.total, "Statement"))" : "Import \(plural(model.total, "Row"))") { model.start() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!model.canStart)
            }
        }
    }

    private func banner(_ text: String, symbol: String, color: Color) -> some View {
        Label {
            Text(text)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        } icon: {
            Image(systemName: symbol)
                .foregroundStyle(color)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(color.opacity(0.12), in: .rect(cornerRadius: 8))
    }

    private func choices(for column: String) -> [String] {
        let names = model.columns.map(\.name)
        return model.takesNewColumns && !names.contains(column) ? names + [column] : names
    }

    private func title(_ node: Node) -> String {
        guard case .object(_, _, let schema, let name) = node else { return "" }
        return schema.map { "\($0).\(name)" } ?? name
    }
}
