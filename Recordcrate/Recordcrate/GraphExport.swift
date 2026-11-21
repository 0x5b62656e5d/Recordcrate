import AppKit
import RecordcrateKit
import UniformTypeIdentifiers

enum GraphExport: String, CaseIterable {
    case png = "PNG"
    case pdf = "PDF"
    case svg = "SVG"
    case mermaid = "Mermaid"

    private static let maxPixels: CGFloat = 64_000_000

    var type: UTType {
        switch self {
        case .png: .png
        case .pdf: .pdf
        case .svg: .svg
        case .mermaid: UTType(filenameExtension: "mmd", conformingTo: .plainText) ?? .plainText
        }
    }

    func save(_ diagram: Diagram, name: String, appearance: NSAppearance) {
        let panel = NSSavePanel()
        panel.title = "Export \(name)"
        panel.nameFieldStringValue = name
        panel.allowedContentTypes = [type]
        guard panel.runModal() == .OK, let url = panel.url else { return }

        do {
            try data(diagram, appearance: appearance).write(to: url, options: .atomic)
        } catch {
            NSAlert(error: error).runModal()
        }
    }

    func data(_ diagram: Diagram, appearance: NSAppearance) throws -> Data {
        switch self {
        case .png: try Self.image(diagram, appearance: appearance)
        case .pdf: Self.pdf(diagram, appearance: appearance)
        case .svg: Data(SVGWriter(appearance: appearance).write(diagram).utf8)
        case .mermaid: Data(Self.mermaid(diagram).utf8)
        }
    }

    static func mermaid(_ diagram: Diagram) -> String {
        let counts = Dictionary(diagram.cards.map { ($0.key.schema, 1) }, uniquingKeysWith: +)
        let main = counts.max { $0.value < $1.value }?.key
        func entity(_ key: TableKey) -> String {
            word(key.schema == main ? key.name : key.id)
        }

        var lines = ["erDiagram"]
        for card in diagram.cards where !card.columns.isEmpty {
            lines.append("    \(entity(card.key)) {")
            for column in card.columns {
                let keys = [column.primaryKey ? "PK" : nil, card.foreign.contains(column.name) ? "FK" : nil].compactMap(\.self)
                lines.append("        \(word(column.type)) \(word(column.name))\(keys.isEmpty ? "" : " " + keys.joined(separator: ", "))")
            }
            lines.append("    }")
        }
        for link in diagram.links {
            let edge = link.edge
            let many = edge.unique ? "|o" : "}o"
            let one = edge.nullable ? "o|" : "||"
            lines.append("    \(entity(diagram.cards[link.from].key)) \(many)--\(one) \(entity(diagram.cards[link.to].key)) : \"\(edge.name.replacingOccurrences(of: "\"", with: "'"))\"")
        }
        return lines.joined(separator: "\n") + "\n"
    }

    private static func word(_ text: String) -> String {
        let cleaned = String(text.map { $0.isASCII && ($0.isLetter || $0.isNumber || "_-()[]".contains($0)) ? $0 : "_" })
        return cleaned.first.map { $0.isLetter || $0 == "_" } == true ? cleaned : "_" + cleaned
    }

    private static func canvas(_ diagram: Diagram, appearance: NSAppearance) -> GraphCanvas {
        let content = diagram.contentBounds
        let canvas = GraphCanvas(frame: NSRect(origin: .zero, size: content.size))
        canvas.appearance = appearance
        canvas.isExporting = true
        canvas.diagram = diagram
        canvas.setFrameSize(content.size)
        canvas.bounds = content
        return canvas
    }

    private static func pdf(_ diagram: Diagram, appearance: NSAppearance) -> Data {
        let canvas = canvas(diagram, appearance: appearance)
        return canvas.dataWithPDF(inside: canvas.bounds)
    }

    private static func image(_ diagram: Diagram, appearance: NSAppearance) throws -> Data {
        let canvas = canvas(diagram, appearance: appearance)
        let size = canvas.bounds.size
        let scale = min(2, (maxPixels / max(size.width * size.height, 1)).squareRoot())
        guard let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * scale), pixelsHigh: Int(size.height * scale), bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else {
            throw CocoaError(.fileWriteUnknown)
        }

        rep.size = size
        canvas.cacheDisplay(in: canvas.bounds, to: rep)
        guard let data = rep.representation(using: .png, properties: [:]) else { throw CocoaError(.fileWriteUnknown) }
        return data
    }
}

private struct SVGWriter {
    let appearance: NSAppearance

    func write(_ diagram: Diagram) -> String {
        let content = diagram.contentBounds
        var out = [
            #"<?xml version="1.0" encoding="UTF-8"?>"#,
            #"<svg xmlns="http://www.w3.org/2000/svg" width="\#(number(content.width))" height="\#(number(content.height))" viewBox="\#(number(content.minX)) \#(number(content.minY)) \#(number(content.width)) \#(number(content.height))">"#,
            #"<rect x="\#(number(content.minX))" y="\#(number(content.minY))" width="\#(number(content.width))" height="\#(number(content.height))" \#(paint("fill", .windowBackgroundColor))/>"#,
        ]

        for link in diagram.links {
            let points = link.points
            guard points.count > 1, let end = points.last else { continue }
            let previous = points[points.count - 2]
            let angle = atan2(end.y - previous.y, end.x - previous.x)
            let base = CGPoint(x: end.x - 8 * cos(angle), y: end.y - 8 * sin(angle))
            let path = points.enumerated().map { "\($0 == 0 ? "M" : "L")\(number($1.x)) \(number($1.y))" }.joined(separator: " ")
            out.append(#"<path d="\#(path)" fill="none" stroke-width="1.25" \#(paint("stroke", .secondaryLabelColor))/>"#)
            out.append(#"<path d="M\#(number(end.x)) \#(number(end.y)) L\#(number(base.x + 4 * sin(angle))) \#(number(base.y - 4 * cos(angle))) L\#(number(base.x - 4 * sin(angle))) \#(number(base.y + 4 * cos(angle))) Z" \#(paint("fill", .secondaryLabelColor))/>"#)
        }

        for card in diagram.cards {
            let frame = card.frame
            let rect = #"x="\#(number(frame.minX))" y="\#(number(frame.minY))" width="\#(number(frame.width))" height="\#(number(frame.height))" rx="8""#
            if card.isStandIn {
                out.append(#"<rect \#(rect) fill="none" stroke-dasharray="4 3" \#(paint("stroke", .secondaryLabelColor))/>"#)
                out.append(text(card.key.id, x: frame.minX + 12, y: frame.minY + 20, size: 12, weight: "bold", color: .secondaryLabelColor))
                continue
            }

            let header = "M\(number(frame.minX)) \(number(frame.minY + GraphCard.header)) V\(number(frame.minY + 8)) Q\(number(frame.minX)) \(number(frame.minY)) \(number(frame.minX + 8)) \(number(frame.minY)) H\(number(frame.maxX - 8)) Q\(number(frame.maxX)) \(number(frame.minY)) \(number(frame.maxX)) \(number(frame.minY + 8)) V\(number(frame.minY + GraphCard.header)) Z"
            out.append(#"<rect \#(rect) \#(paint("fill", GraphCanvas.fill))/>"#)
            out.append(#"<path d="\#(header)" \#(paint("fill", NSColor.labelColor.withAlphaComponent(0.05)))/>"#)
            out.append(#"<rect \#(rect) fill="none" \#(paint("stroke", .separatorColor))/>"#)
            out.append(text(card.key.name, x: frame.minX + 12, y: frame.minY + 20, size: 12, weight: "bold", color: .labelColor))

            for (row, column) in card.columns.enumerated() {
                let y = frame.minY + GraphCard.header + CGFloat(row) * GraphCard.row + 16
                if column.primaryKey {
                    out.append(text("◆", x: frame.minX + 11, y: y - 1, size: 9, color: .controlAccentColor))
                } else if card.foreign.contains(column.name) {
                    out.append(text("→", x: frame.minX + 10, y: y, size: 11, weight: "bold", color: .systemBlue))
                }
                let type = clipped(column.type, characters: 12)
                out.append(text(type, x: frame.maxX - 10, y: y, size: 11, mono: true, anchor: "end", color: .tertiaryLabelColor))
                out.append(text(clipped(column.name, characters: 22 - type.count), x: frame.minX + 28, y: y, size: 11, mono: true, color: card.isKey(column) ? .labelColor : .secondaryLabelColor))
            }
        }

        out.append("</svg>")
        return out.joined(separator: "\n") + "\n"
    }

    private func text(_ string: String, x: CGFloat, y: CGFloat, size: CGFloat, weight: String = "normal", mono: Bool = false, anchor: String = "start", color: NSColor) -> String {
        let family = mono ? "ui-monospace, SFMono-Regular, Menlo, monospace" : "-apple-system, BlinkMacSystemFont, Helvetica, sans-serif"
        return #"<text x="\#(number(x))" y="\#(number(y))" font-family="\#(family)" font-size="\#(number(size))" font-weight="\#(weight)" text-anchor="\#(anchor)" \#(paint("fill", color))>\#(escaped(string))</text>"#
    }

    private func paint(_ attribute: String, _ color: NSColor) -> String {
        var components = (red: CGFloat(0), green: CGFloat(0), blue: CGFloat(0), alpha: CGFloat(1))
        appearance.performAsCurrentDrawingAppearance {
            color.usingColorSpace(.sRGB)?.getRed(&components.red, green: &components.green, blue: &components.blue, alpha: &components.alpha)
        }
        let hex = [components.red, components.green, components.blue].map { String(format: "%02x", Int(($0 * 255).rounded())) }.joined()
        return "\(attribute)=\"#\(hex)\" \(attribute)-opacity=\"\(number(components.alpha))\""
    }

    private func clipped(_ string: String, characters: Int) -> String {
        string.count > characters ? String(string.prefix(max(characters - 1, 1))) + "…" : string
    }

    private func escaped(_ string: String) -> String {
        string.replacingOccurrences(of: "&", with: "&amp;").replacingOccurrences(of: "<", with: "&lt;").replacingOccurrences(of: ">", with: "&gt;").replacingOccurrences(of: "\"", with: "&quot;")
    }

    private func number(_ value: CGFloat) -> String {
        String(format: "%.2f", value).replacingOccurrences(of: ".00", with: "")
    }
}
