import AppKit
import RecordcrateKit
import SwiftUI

struct Inspector: View {
    @Environment(Workspace.self) private var workspace
    @State private var mode = BrowseTab.Mode.data

    var body: some View {
        if let editor = workspace.activeStructure {
            StructureInspector(editor: editor)
        } else if let source = workspace.inspected, let row = source.selection.first, row < source.rows.count + ((source as? BrowseTab)?.changes.inserted ?? 0) {
            let tab = source as? BrowseTab

            VStack(spacing: 0) {
                HStack {
                    Text("Row \(source.offset + row + 1)")
                        .font(.headline)
                    Spacer()
                    Picker("View", selection: $mode) {
                        Text("Fields").tag(BrowseTab.Mode.data)
                        Text("JSON").tag(BrowseTab.Mode.json)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .fixedSize()
                }
                .padding(.horizontal, 12)
                .frame(height: 38)
                Divider()
                ScrollView {
                    if mode == .json {
                        Text(JSONView.object(columns: source.columns, row: tab?.values(row) ?? source.rows[row]))
                            .font(.system(size: 12, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(12)
                    } else {
                        VStack(alignment: .leading, spacing: 12) {
                            ForEach(source.columns.indices, id: \.self) { index in
                                field(source, tab, row: row, column: index)
                            }
                        }
                        .padding(12)
                        .id(row)
                    }
                }
            }
        } else {
            Text("No Row Selected")
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func field(_ source: any GridSource, _ tab: BrowseTab?, row: Int, column: Int) -> Field {
        guard let tab else { return Field(column: source.columns[column], edit: .value(source.rows[row][column]), isStaged: false, stage: nil, follow: nil) }
        let isEditable = tab.isEditable && tab.status(row) != .deleted
        let value = row < tab.rows.count ? tab.rows[row][column] : nil
        return Field(
            column: source.columns[column],
            edit: tab.edit(row, column),
            isStaged: tab.changes.edits[row]?[column] != nil,
            stage: isEditable ? { tab.stage($0, row: row, column: column) } : nil,
            follow: source.columns[column].references == nil ? nil : value.map { value in { workspace.follow(source.columns[column], value: value, from: tab.id) } }
        )
    }
}

private struct Field: View {
    let column: Page.Column
    let edit: BrowseTab.Edit
    let isStaged: Bool
    let stage: ((BrowseTab.Edit) -> Void)?
    let follow: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 4) {
                Text(column.name)
                Text(column.type)
                    .foregroundStyle(.secondary)
            }
            .font(.caption)
            .lineLimit(1)
            HStack(spacing: 4) {
                editor
                if let follow {
                    Button("Open Referenced Row", systemImage: "arrow.right.circle", action: follow)
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                        .help("Open Referenced Row")
                }
            }
        }
        .contextMenu {
            if let stage {
                if column.nullable == true { Button("Set NULL") { stage(.value(nil)) } }
                if column.default != nil { Button("Set DEFAULT") { stage(.default) } }
            }
        }
    }

    @ViewBuilder private var editor: some View {
        if let stage, column.kind != .bytes {
            switch column.kind {
            case .boolean:
                popup(["true", "false"], stage)
            case _ where column.values != nil:
                popup(column.values ?? [], stage)
            case .date, .time, .timestamp:
                HStack(spacing: 4) {
                    TextBox(edit: edit, isStaged: isStaged) { stage(.value($0)) }
                    DateButton(kind: column.kind, text: edit.text) { stage(.value($0)) }
                }
            case .json:
                TextBox(edit: edit, isStaged: isStaged, axis: .vertical) { stage(.value($0)) }
            default:
                TextBox(edit: edit, isStaged: isStaged) { stage(.value($0)) }
            }
        } else {
            Text(edit.label)
                .font(.system(size: 12, design: .monospaced))
                .foregroundStyle(edit.text == nil ? .tertiary : .primary)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(6)
                .fieldBackground(isStaged)
        }
    }

    private func popup(_ values: [String], _ stage: @escaping (BrowseTab.Edit) -> Void) -> some View {
        var choices = values.map { BrowseTab.Edit.value($0) }
        if column.nullable == true { choices.append(.value(nil)) }
        if !choices.contains(edit) { choices.append(edit) }

        return Picker("Value", selection: Binding { edit } set: { stage($0) }) {
            ForEach(choices, id: \.self) { Text($0.label).tag($0) }
        }
        .labelsHidden()
        .pickerStyle(.menu)
        .padding(2)
        .background(isStaged ? Color.accentColor.opacity(0.18) : .clear, in: .rect(cornerRadius: 6))
    }
}

private struct DateButton: View {
    let kind: Page.Column.Kind
    let text: String?
    let stage: (String) -> Void

    @State private var isPresented = false

    var body: some View {
        Button("Choose Date", systemImage: "calendar") { isPresented = true }
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
            .popover(isPresented: $isPresented, arrowEdge: .bottom) {
                DatePopover(kind: kind, stamp: Stamp(text, kind: kind) ?? Stamp(date: Stamp.now(""), suffix: ""), stage: stage)
            }
    }
}

private struct DatePopover: View {
    let kind: Page.Column.Kind
    let suffix: String
    let stage: (String) -> Void

    @State private var date: Date

    init(kind: Page.Column.Kind, stamp: Stamp, stage: @escaping (String) -> Void) {
        self.kind = kind
        suffix = stamp.suffix
        self.stage = stage
        _date = State(initialValue: stamp.date)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if kind != .time {
                DatePicker("Date", selection: $date, displayedComponents: .date)
                    .datePickerStyle(.graphical)
            }
            HStack {
                if kind != .date {
                    DatePicker("Time", selection: $date, displayedComponents: .hourAndMinute)
                }
                Spacer()
                Button("Now") { date = Stamp.now(suffix) }
            }
        }
        .labelsHidden()
        .environment(\.timeZone, .gmt)
        .padding()
        .onChange(of: date) { stage(Stamp(date: date, suffix: suffix).text(kind)) }
    }
}

private struct TextBox: View {
    let edit: BrowseTab.Edit
    let isStaged: Bool
    var axis = Axis.horizontal
    let commit: (String) -> Void

    @State private var draft = ""
    @FocusState private var isFocused: Bool

    var body: some View {
        TextField("Value", text: $draft, prompt: Text(edit == .default ? "DEFAULT" : "NULL"), axis: axis)
            .labelsHidden()
            .textFieldStyle(.plain)
            .font(.system(size: 12, design: .monospaced))
            .lineLimit(axis == .vertical ? 4 : 1, reservesSpace: axis == .vertical)
            .focused($isFocused)
            .onSubmit(save)
            .onChange(of: isFocused) { if !isFocused { save() } }
            .onChange(of: edit, initial: true) { draft = edit.text ?? "" }
            .onDisappear(perform: save)
            .padding(6)
            .fieldBackground(isStaged)
    }

    private func save() {
        if draft != edit.text ?? "" { commit(draft) }
    }
}

private extension View {
    func fieldBackground(_ isStaged: Bool) -> some View {
        background(isStaged ? Color.accentColor.opacity(0.18) : Color(nsColor: .textBackgroundColor), in: .rect(cornerRadius: 5))
            .overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(.separator))
    }
}

// Server-printed values are wall-clock text, so they're parsed and shown in GMT and written back with their own offset.
private struct Stamp {
    private static let formats: [Page.Column.Kind: String] = [.timestamp: "yyyy-MM-dd HH:mm:ss", .date: "yyyy-MM-dd", .time: "HH:mm:ss"]

    var date: Date
    var suffix: String

    init(date: Date, suffix: String) {
        self.date = date
        self.suffix = suffix
    }

    init?(_ text: String?, kind: Page.Column.Kind) {
        guard let text else { return nil }
        let parts = kind == .date ? nil : text.wholeMatch(of: /(.+?)(\.\d+)?([+-]\d\d(?::?\d\d)?)?/)
        guard let date = Self.formatter(kind).date(from: parts.map { String($0.1) } ?? text) else { return nil }
        self.date = date
        suffix = parts?.3.map(String.init) ?? ""
    }

    static func now(_ suffix: String) -> Date {
        let digits = suffix.filter(\.isNumber)
        let offset = suffix.isEmpty ? TimeZone.current.secondsFromGMT() : (Int(digits.prefix(2)) ?? 0) * 3600 + (Int(digits.dropFirst(2)) ?? 0) * 60
        return .now.addingTimeInterval(TimeInterval(suffix.hasPrefix("-") ? -offset : offset))
    }

    func text(_ kind: Page.Column.Kind) -> String {
        Self.formatter(kind).string(from: date) + suffix
    }

    private static func formatter(_ kind: Page.Column.Kind) -> DateFormatter {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = .gmt
        formatter.dateFormat = formats[kind]
        return formatter
    }
}

private extension BrowseTab.Edit {
    var label: String {
        text ?? (self == .default ? "DEFAULT" : "NULL")
    }
}
