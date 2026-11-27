import AppKit
import RecordcrateKit
import SwiftUI

struct EditorSettingsView: View {
    private typealias Key = EditorSettings.Key
    private static let sample = "select o.id, c.name, sum(i.quantity * i.price) as total from orders o join customers c on c.id = o.customer_id join order_items i on i.order_id = o.id where o.created_at > now() - interval '30 days' and c.country in ('DE', 'FR') group by o.id, c.name order by total desc limit 20"
    private static let standard = EditorSettings.standard

    @AppStorage(Key.font) private var font = standard.font
    @AppStorage(Key.fontSize) private var fontSize = standard.fontSize
    @AppStorage(Key.lineNumbers) private var lineNumbers = standard.lineNumbers
    @AppStorage(Key.currentLine) private var currentLine = standard.currentLine
    @AppStorage(Key.currentStatement) private var currentStatement = standard.currentStatement
    @AppStorage(Key.wraps) private var wraps = standard.wraps
    @AppStorage(Key.runButtons) private var runButtons = standard.runButtons
    @AppStorage(Key.tabWidth) private var tabWidth = standard.tabWidth
    @AppStorage(Key.spaces) private var spaces = standard.spaces
    @AppStorage(Key.keywordCase) private var keywordCase = standard.keywordCase.rawValue
    @AppStorage(Key.lineWidth) private var lineWidth = standard.lineWidth

    var body: some View {
        Section("Font") {
            Picker("Font", selection: $font) {
                Text("System Monospaced").tag("")
                Divider()
                ForEach(Self.monospacedFonts, id: \.name) { Text($0.family).tag($0.name) }
            }
            LabeledContent("Size") {
                HStack(spacing: 6) {
                    Text("\(Int(fontSize)) pt")
                        .monospacedDigit()
                    Stepper("Size", value: $fontSize, in: 9...28)
                        .labelsHidden()
                }
            }
        }

        Section("Editor") {
            Toggle("Show line numbers", isOn: $lineNumbers)
            Toggle("Show a Run button beside each statement", isOn: $runButtons)
            Toggle("Highlight the current line", isOn: $currentLine)
            Toggle("Highlight the statement Run would run", isOn: $currentStatement)
            Toggle("Wrap long lines", isOn: $wraps)
            Picker("Tab width", selection: $tabWidth) {
                ForEach(EditorSettings.tabWidths, id: \.self) { Text("\($0) spaces").tag($0) }
            }
            Toggle("Insert spaces instead of tabs", isOn: $spaces)
        }

        Section {
            Picker("Keyword case", selection: $keywordCase) {
                Text("Uppercase").tag(EditorSettings.KeywordCase.upper.rawValue)
                Text("Lowercase").tag(EditorSettings.KeywordCase.lower.rawValue)
                Text("As typed").tag(EditorSettings.KeywordCase.typed.rawValue)
            }
            Picker("Line width", selection: $lineWidth) {
                ForEach(EditorSettings.lineWidths, id: \.self) { Text("\($0) characters").tag($0) }
            }
            SQLView(text: preview, dialect: .postgres, wraps: false)
                .frame(height: 210)
                .clipShape(.rect(cornerRadius: 6))
        } header: {
            Text("Formatting and autocomplete")
        } footer: {
            Text("Keyword case applies to keywords that autocomplete inserts and to Format Query (⌥⌘L). Indentation follows the tab width.")
        }
    }

    private var preview: String {
        SQLFormatter(lexer: SQLLexer(dialect: .postgres), options: EditorSettings(.standard).formatting).format(Self.sample)
    }

    private static let monospacedFonts: [(family: String, name: String)] = NSFontManager.shared.availableFontFamilies.compactMap { family in
        guard let member = NSFontManager.shared.availableMembers(ofFontFamily: family)?.first(where: { ($0[3] as? UInt).map { NSFontTraitMask(rawValue: $0).isDisjoint(with: [.boldFontMask, .italicFontMask]) } ?? true }),
              let name = member.first as? String, let font = NSFont(name: name, size: 12), font.isFixedPitch, !family.hasPrefix(".") else { return nil }
        return (family, name)
    }
}
