import Foundation
import os

public final class JSONFile<Value: Codable & Sendable> {
    private let url: URL
    private let queue: DispatchQueue

    public init(_ url: URL) {
        self.url = url
        queue = DispatchQueue(label: "Recordcrate.\(url.lastPathComponent)", qos: .utility)
    }

    // A file that can't be read is kept beside the new one rather than overwritten.
    public func load() -> Value? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        do {
            return try JSONDecoder().decode(Value.self, from: data)
        } catch {
            let copy = url.deletingPathExtension().appendingPathExtension("unreadable.json")
            try? FileManager.default.removeItem(at: copy)
            try? FileManager.default.copyItem(at: url, to: copy)
            Self.log("Reading \(url.lastPathComponent) failed: \(error.localizedDescription)")
            return nil
        }
    }

    public func save(_ value: Value) {
        let url = url
        queue.async { Self.write(value, to: url) }
    }

    public func waitForWrites() {
        queue.sync {}
    }

    private nonisolated static func write(_ value: Value, to url: URL) {
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(value).write(to: url, options: .atomic)
        } catch {
            log("Saving \(url.lastPathComponent) failed: \(error.localizedDescription)")
        }
    }

    private nonisolated static func log(_ message: String) {
        Logger(subsystem: Bundle.main.bundleIdentifier ?? "RecordcrateKit", category: "storage").error("\(message, privacy: .public)")
    }
}
