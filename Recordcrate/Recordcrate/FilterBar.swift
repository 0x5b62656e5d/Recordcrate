import RecordcrateKit
import SwiftUI

struct FilterBar: View {
    private static let prompts: [Dialect: String] = [.mongo: "{ field: value }", .console: "field:value or { query }"]

    @Bindable var tab: BrowseTab
    @State private var editing: Int?

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button("Filter", systemImage: "line.3.horizontal.decrease") {
                    tab.newComparison = tab.fields.first.map { .new($0, dialect: tab.dialect) }
                }
                .foregroundStyle(.primary)
                .disabled(tab.fields.isEmpty)
                .popover(isPresented: Binding { tab.newComparison != nil } set: { if !$0 { tab.newComparison = nil } }, arrowEdge: .bottom) {
                    if let comparison = tab.newComparison {
                        ComparisonEditor(comparison: comparison, fields: tab.fields, dialect: tab.dialect, action: "Add") { tab.addCondition(.comparison($0)) }
                    }
                }
                if tab.engine.has(.sort) { sortMenu }
                Divider()
                    .frame(height: 14)
                TextField("Condition", text: $tab.expressionText, prompt: Text(Self.prompts[tab.dialect] ?? "WHERE …"))
                    .textFieldStyle(.plain)
                    .font(.system(size: 12, design: .monospaced))
                    .onSubmit(addExpression)
                    .onExitCommand { tab.expressionText = "" }
                if !tab.filter.conditions.isEmpty || !tab.sorts.isEmpty {
                    Button("Clear", systemImage: "xmark.circle.fill") {
                        tab.expressionText = ""
                        tab.reload(filter: Filter(), sorts: [])
                    }
                    .labelStyle(.iconOnly)
                    .foregroundStyle(.secondary)
                    .help("Clear filters and sorting")
                }
            }
            .buttonStyle(.borderless)
            .padding(.horizontal, 10)
            .frame(height: 30)

            if !tab.filter.conditions.isEmpty || !tab.sorts.isEmpty {
                Flow(spacing: 6) {
                    conditions
                    sorts
                }
                .buttonStyle(.plain)
                .font(.system(size: 12))
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 10)
                .padding(.bottom, 7)
            }
        }
        .disabled(tab.isLoading)
    }

    private var sortMenu: some View {
        Menu {
            ForEach(tab.fields, id: \.name) { column in
                Menu(column.name) {
                    Button("Ascending", systemImage: "arrow.up") { tab.sort(column.name, descending: false) }
                    Button("Descending", systemImage: "arrow.down") { tab.sort(column.name, descending: true) }
                }
            }
        } label: {
            Label("Sort", systemImage: "arrow.up.arrow.down")
        }
        .menuIndicator(.hidden)
        .fixedSize()
        .disabled(tab.fields.isEmpty)
    }

    @ViewBuilder private var conditions: some View {
        ForEach(Array(tab.filter.conditions.enumerated()), id: \.offset) { index, condition in
            if index == 0 {
                word("WHERE")
            } else {
                Button {
                    var filter = tab.filter
                    filter.matchesAny.toggle()
                    tab.reload(filter: filter)
                } label: {
                    word(tab.filter.matchesAny ? "OR" : "AND")
                }
                .help(tab.filter.matchesAny ? "Match every condition" : "Match any condition")
            }
            Chip(remove: { tab.replaceCondition(index, with: nil) }, action: { editing = index }) { label(condition) }
                .popover(isPresented: Binding { editing == index } set: { if !$0 { editing = nil } }, arrowEdge: .bottom) {
                    switch condition {
                    case .comparison(let comparison):
                        ComparisonEditor(comparison: comparison, fields: tab.fields, dialect: tab.dialect, action: "Apply") { tab.replaceCondition(index, with: .comparison($0)) }
                    case .expression(let text):
                        ExpressionEditor(text: text) { tab.replaceCondition(index, with: .expression($0)) }
                    }
                }
        }
    }

    @ViewBuilder private var sorts: some View {
        ForEach(Array(tab.sorts.enumerated()), id: \.element.column) { index, sort in
            if index == 0 { word("ORDER BY") }
            Chip(remove: { tab.removeSort(sort.column) }, action: { tab.sort(sort.column, descending: !sort.descending) }) {
                HStack(spacing: 4) {
                    Text(sort.column)
                    Text(sort.descending ? "DESC" : "ASC")
                        .foregroundStyle(.secondary)
                    Image(systemName: sort.descending ? "arrow.down" : "arrow.up")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(.secondary)
                }
            }
            .help(sort.descending ? "Sort ascending" : "Sort descending")
        }
    }

    private func word(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 10, weight: .semibold))
            .foregroundStyle(.secondary)
            .frame(height: 22)
            .contentShape(.rect)
    }

    @ViewBuilder private func label(_ condition: Filter.Condition) -> some View {
        switch condition {
        case .comparison(let comparison):
            HStack(spacing: 4) {
                Text(comparison.column.name)
                Text(comparison.op.symbol)
                    .foregroundStyle(.secondary)
                if !comparison.values.isEmpty {
                    Text(truncated(comparison.values.map { $0.isEmpty ? "''" : $0 }.joined(separator: comparison.op == .between ? " and " : ", "), to: 48))
                }
            }
        case .expression(let text):
            Text(truncated(text, to: 64))
                .font(.system(size: 11, design: .monospaced))
        }
    }

    private func addExpression() {
        let text = tab.expressionText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !tab.isLoading else { return }
        tab.expressionText = ""
        tab.addCondition(.expression(text))
    }
}

private struct Chip<Label: View>: View {
    let remove: () -> Void
    let action: () -> Void
    @ViewBuilder let label: Label

    var body: some View {
        HStack(spacing: 2) {
            Button(action: action) {
                label
                    .lineLimit(1)
                    .padding(.leading, 9)
                    .frame(height: 22)
                    .contentShape(.rect)
            }
            Button(action: remove) {
                Image(systemName: "xmark")
                    .font(.system(size: 8, weight: .bold))
                    .foregroundStyle(.secondary)
                    .frame(width: 20, height: 22)
                    .contentShape(.rect)
            }
            .accessibilityLabel("Remove")
        }
        .background(.quaternary.opacity(0.6), in: .capsule)
    }
}

private struct ComparisonEditor: View {
    @Environment(\.dismiss) private var dismiss
    @FocusState private var isFocused: Bool
    @State private var comparison: Filter.Comparison
    @State private var value: String
    @State private var upper: String

    let fields: [Page.Column]
    let dialect: Dialect
    let action: String
    let apply: (Filter.Comparison) -> Void

    init(comparison: Filter.Comparison, fields: [Page.Column], dialect: Dialect, action: String, apply: @escaping (Filter.Comparison) -> Void) {
        _comparison = State(initialValue: comparison)
        _value = State(initialValue: comparison.op == .anyOf ? comparison.values.joined(separator: ", ") : comparison.values.first ?? "")
        _upper = State(initialValue: comparison.op == .between ? comparison.values.last ?? "" : "")
        self.fields = fields
        self.dialect = dialect
        self.action = action
        self.apply = apply
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Picker("Column", selection: Binding { comparison.column.name } set: { select($0) }) {
                ForEach(columns, id: \.name) { Text($0.name).tag($0.name) }
            }
            Picker("Operator", selection: $comparison.op) {
                ForEach(operators, id: \.self) { Text($0.title).tag($0) }
            }
            values
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(action, action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!result.isComplete)
            }
            .buttonSizing(.fitted)
        }
        .labelsHidden()
        .buttonSizing(.flexible)
        .padding(14)
        .frame(width: 280)
        .onSubmit(submit)
        .onAppear { isFocused = true }
    }

    @ViewBuilder private var values: some View {
        switch comparison.op {
        case .isNull, .isNotNull:
            EmptyView()
        case .between:
            HStack {
                field("From", text: $value)
                    .focused($isFocused)
                Text("and")
                    .foregroundStyle(.secondary)
                field("To", text: $upper)
            }
        case .anyOf:
            field("Values, separated by commas", text: $value)
                .focused($isFocused)
        case .equal, .notEqual:
            if let choices {
                Picker("Value", selection: $value) {
                    ForEach(choices, id: \.self) { Text($0).tag($0) }
                }
                .onAppear { if !choices.contains(value) { value = choices.first ?? "" } }
            } else {
                field("Value", text: $value)
                    .focused($isFocused)
            }
        default:
            field("Value", text: $value)
                .focused($isFocused)
        }
    }

    private func field(_ prompt: String, text: Binding<String>) -> some View {
        TextField(prompt, text: text, prompt: Text(prompt))
            .textFieldStyle(.roundedBorder)
    }

    private var columns: [Page.Column] {
        fields.contains { $0.name == comparison.column.name } ? fields : [comparison.column] + fields
    }

    private var operators: [Filter.Operator] {
        let available = Filter.Operator.available(for: comparison.column, dialect: dialect)
        return available.contains(comparison.op) ? available : [comparison.op] + available
    }

    private var choices: [String]? {
        comparison.column.kind == .boolean ? ["true", "false"] : comparison.column.values
    }

    private var result: Filter.Comparison {
        var result = comparison
        result.values = switch comparison.op {
        case .isNull, .isNotNull: []
        case .between: [value, upper]
        case .anyOf: value.split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        default: [value]
        }
        return result
    }

    private func select(_ name: String) {
        guard let column = columns.first(where: { $0.name == name }) else { return }
        comparison.column = column
        let available = Filter.Operator.available(for: column, dialect: dialect)
        if !available.contains(comparison.op) { comparison.op = available[0] }
        if let choices, !choices.contains(value) { value = choices.first ?? "" }
    }

    private func submit() {
        guard result.isComplete else { return }
        dismiss()
        apply(result)
    }
}

private struct ExpressionEditor: View {
    @Environment(\.dismiss) private var dismiss
    @State var text: String

    let apply: (String) -> Void

    var body: some View {
        VStack(alignment: .trailing, spacing: 10) {
            TextField("Condition", text: $text, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .font(.system(size: 12, design: .monospaced))
                .lineLimit(1...8)
            HStack {
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Apply", action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(isEmpty)
            }
        }
        .labelsHidden()
        .onSubmit(submit)
        .padding(14)
        .frame(width: 380)
    }

    private var isEmpty: Bool {
        text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func submit() {
        guard !isEmpty else { return }
        dismiss()
        apply(text)
    }
}
