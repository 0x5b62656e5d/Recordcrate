import Foundation
import os

public actor DriverProcess {
    private let process = Process()
    private let input = Pipe()
    private let logger = Logger(subsystem: Bundle.main.bundleIdentifier ?? "RecordcrateKit", category: "drivers")
    private var nextID = 0
    private var pending: [Int: CheckedContinuation<Data, any Error>] = [:]
    private var isRunning = true

    public init(executable: URL, onExit: @escaping @Sendable (DriverProcess) -> Void = { _ in }) throws {
        let output = Pipe()
        let errors = Pipe()
        process.executableURL = executable
        process.standardInput = input
        process.standardOutput = output
        process.standardError = errors
        // A write after the helper exits would otherwise kill the app with SIGPIPE.
        _ = fcntl(input.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1)
        try process.run()

        let replies = Self.lines(of: output.fileHandleForReading)
        Task { [weak self] in
            for await line in replies { await self?.receive(line) }
            guard let self else { return }
            await failPending()
            onExit(self)
        }

        let logger = logger
        let stderr = Self.lines(of: errors.fileHandleForReading)
        Task {
            for await line in stderr { logger.log("\(line, privacy: .public)") }
        }
    }

    deinit {
        if process.isRunning { process.terminate() }
    }

    public func terminate() {
        if process.isRunning { process.terminate() }
    }

    public nonisolated func request<Result: Decodable>(_ method: String, params: (any Encodable & Sendable)? = nil) async throws -> Result {
        let reply = try await send(method, params: params)
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(Reply<Result>.self, from: reply).result
    }

    private func send(_ method: String, params: (any Encodable & Sendable)?) async throws -> Data {
        guard isRunning else { throw DriverError.exited }

        nextID += 1
        let id = nextID
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        var line = try encoder.encode(Request(id: id, method: method, params: params))
        line.append(0x0A)

        return try await withCheckedThrowingContinuation { continuation in
            pending[id] = continuation
            do {
                try input.fileHandleForWriting.write(contentsOf: line)
            } catch {
                pending[id] = nil
                continuation.resume(throwing: error)
            }
        }
    }

    // FileHandle.bytes serves every handle in the process from one serial queue with blocking reads,
    // so an idle helper's stderr would starve every stdout.
    private static func lines(of handle: FileHandle) -> AsyncStream<String> {
        AsyncStream { continuation in
            nonisolated(unsafe) var buffer = Data()
            handle.readabilityHandler = { handle in
                let data = handle.availableData
                guard !data.isEmpty else {
                    handle.readabilityHandler = nil
                    continuation.finish()
                    return
                }

                buffer.append(data)
                while let newline = buffer.firstIndex(of: 0x0A) {
                    continuation.yield(String(decoding: buffer[..<newline], as: UTF8.self))
                    buffer.removeSubrange(...newline)
                }
            }
        }
    }

    private func receive(_ line: String) {
        let data = Data(line.utf8)
        guard let header = try? JSONDecoder().decode(Header.self, from: data), let id = header.id, let continuation = pending.removeValue(forKey: id) else {
            logger.error("Unexpected driver output: \(line, privacy: .public)")
            return
        }

        if let error = header.error {
            continuation.resume(throwing: DriverError.response(code: error.code, message: error.message))
        } else {
            continuation.resume(returning: data)
        }
    }

    private func failPending() {
        isRunning = false
        for continuation in pending.values { continuation.resume(throwing: DriverError.exited) }
        pending.removeAll()
    }
}

public nonisolated enum DriverError: LocalizedError, Equatable {
    case response(code: Int, message: String)
    case exited

    public var errorDescription: String? {
        switch self {
        case .response(_, let message): message
        case .exited: "The driver helper exited."
        }
    }
}

private nonisolated struct Request: Encodable {
    let id: Int
    let method: String
    let params: (any Encodable & Sendable)?

    enum CodingKeys: CodingKey {
        case jsonrpc, id, method, params
    }

    func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode("2.0", forKey: .jsonrpc)
        try container.encode(id, forKey: .id)
        try container.encode(method, forKey: .method)
        if let params { try container.encode(params, forKey: .params) }
    }
}

private nonisolated struct Header: Decodable {
    struct Failure: Decodable {
        let code: Int
        let message: String
    }

    let id: Int?
    let error: Failure?
}

private nonisolated struct Reply<Result: Decodable>: Decodable {
    let result: Result
}
