import AppKit
import RecordcrateKit
import SwiftUI

struct PlanView: View {
    private enum Mode {
        case tree, text
    }

    let plan: Plan

    @State private var mode = Mode.tree
    @AppStorage(EditorSettings.Key.zoom) private var zoom = 0
    @State private var expanded: Set<Int> = []

    var body: some View {
        VStack(spacing: 0) {
            if mode == .text || plan.nodes.isEmpty {
                text
            } else {
                tree
            }
            Divider()
            HStack {
                Picker("View", selection: $mode) {
                    Text("Plan").tag(Mode.tree)
                    Text("Text").tag(Mode.text)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .disabled(plan.nodes.isEmpty)
                Button("Copy", systemImage: "doc.on.doc") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(plan.text, forType: .string)
                }
                .buttonStyle(.borderless)
                Spacer()
            }
            .padding(.horizontal, 10)
            .frame(height: 38)
        }
    }

    private var text: some View {
        ScrollView([.horizontal, .vertical]) {
            Text(plan.text)
                .font(.system(size: 12 + CGFloat(zoom), design: .monospaced))
                .textSelection(.enabled)
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var tree: some View {
        let steps = plan.steps
        let isAnalyzed = plan.isAnalyzed
        let hasShare = steps.contains { $0.share != nil }

        return VStack(spacing: 0) {
            HStack(spacing: 0) {
                Text("Step").frame(maxWidth: .infinity, alignment: .leading)
                if hasShare { Text(isAnalyzed && steps.contains { $0.node.time != nil } ? "Time" : "Cost").frame(width: 150, alignment: .leading) }
                Text(isAnalyzed ? "Estimated" : "Rows").frame(width: 90, alignment: .trailing)
                if isAnalyzed { Text("Actual").frame(width: 90, alignment: .trailing) }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            .padding(.horizontal, 14)
            .frame(height: 26)
            Divider()
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(steps) { step in
                        row(step, isAnalyzed: isAnalyzed, hasShare: hasShare)
                        if expanded.contains(step.id) { details(step) }
                    }
                }
                .padding(.vertical, 4)
            }
        }
    }

    private func row(_ step: Plan.Step, isAnalyzed: Bool, hasShare: Bool) -> some View {
        Button {
            if expanded.remove(step.id) == nil { expanded.insert(step.id) }
        } label: {
            HStack(spacing: 0) {
                HStack(spacing: 6) {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(.tertiary)
                        .rotationEffect(.degrees(expanded.contains(step.id) ? 90 : 0))
                        .opacity(step.node.details.isEmpty ? 0 : 1)
                    Text(step.node.title)
                        .fontWeight(.medium)
                        .layoutPriority(1)
                    if let target = step.node.target {
                        Text(target)
                            .foregroundStyle(.secondary)
                    }
                }
                .lineLimit(1)
                .padding(.leading, CGFloat(step.depth) * 18)
                .frame(maxWidth: .infinity, alignment: .leading)
                if hasShare { share(step) }
                Text(count(step.node.rows))
                    .frame(width: 90, alignment: .trailing)
                if isAnalyzed {
                    Text(count(step.node.actualRows))
                        .foregroundStyle((step.estimateError ?? 1) >= 10 ? .orange : .primary)
                        .frame(width: 90, alignment: .trailing)
                        .help((step.estimateError ?? 1) >= 10 ? "The estimate is off by \(Int(step.estimateError ?? 1).formatted())×" : "")
                }
            }
            .monospacedDigit()
            .font(.system(size: 13 + CGFloat(zoom)))
            .padding(.horizontal, 14)
            .frame(height: 28 + 2 * CGFloat(zoom))
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .disabled(step.node.details.isEmpty)
    }

    private func share(_ step: Plan.Step) -> some View {
        let share = step.share ?? 0

        return HStack(spacing: 8) {
            ZStack(alignment: .leading) {
                Capsule().fill(.quaternary)
                Capsule()
                    .fill((share >= 0.5 ? .red : share >= 0.2 ? .orange : Color.accentColor).themed)
                    .frame(width: 60 * share)
            }
            .frame(width: 60, height: 5)
            Text(measure(step.node))
                .foregroundStyle(.secondary)
            Spacer(minLength: 0)
        }
        .frame(width: 150)
    }

    private func details(_ step: Plan.Step) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            ForEach(step.node.details, id: \.self) { detail in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(detail.label)
                        .foregroundStyle(.secondary)
                        .frame(width: 140, alignment: .trailing)
                    Text(detail.value)
                        .font(.system(size: 11 + CGFloat(zoom), design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
        .font(.callout)
        .padding(.leading, CGFloat(step.depth) * 18 + 14)
        .padding(.trailing, 14)
        .padding(.bottom, 8)
    }

    private func measure(_ node: Plan.Node) -> String {
        if let time = node.time { return "\(time.formatted(.number.precision(.fractionLength(time < 10 ? 2 : 0)))) ms" }
        return node.cost.map { $0.formatted(.number.precision(.fractionLength(0...1))) } ?? ""
    }

    private func count(_ value: Double?) -> String {
        value.map { $0.formatted(.number.precision(.fractionLength(0))) } ?? "–"
    }
}
