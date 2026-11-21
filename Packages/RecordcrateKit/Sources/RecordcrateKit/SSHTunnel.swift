import Darwin
import Foundation

public final class SSHTunnel {
    private static let timeout = Duration.seconds(20)

    public let port: Int
    private let process = Process()
    private let once = URL.temporaryDirectory.appending(path: "recordcrate-ssh-\(UUID().uuidString)")
    private var reason: String?
    private var onExit: ((String) -> Void)?

    public init(_ connection: SavedConnection, defaultPort: Int?, askpass: URL?, password: String?, onExit: @escaping (String) -> Void) async throws {
        port = try Self.freePort()
        process.executableURL = URL(filePath: "/usr/bin/ssh")
        process.arguments = connection.tunnelArguments(localPort: port, defaultPort: defaultPort)

        var environment = ProcessInfo.processInfo.environment
        environment["SSH_ASKPASS"] = askpass?.path
        environment["SSH_ASKPASS_REQUIRE"] = "force"
        environment["DISPLAY"] = ":0"
        environment["RECORDCRATE_SSH_ONCE"] = once.path
        environment["RECORDCRATE_SSH_PASSWORD"] = password?.nilIfEmpty
        process.environment = environment

        let errors = Pipe()
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = errors
        try process.run()
        watch(errors.fileHandleForReading)

        do {
            try await waitUntilReady()
        } catch {
            close()
            throw error
        }
        self.onExit = onExit
    }

    isolated deinit {
        close()
    }

    public func close() {
        onExit = nil
        if process.isRunning {
            for pid in Self.descendants(of: process.processIdentifier) { kill(pid, SIGTERM) }
            process.terminate()
        }
        try? FileManager.default.removeItem(at: once)
    }

    private func waitUntilReady() async throws {
        var deadline = ContinuousClock.now + Self.timeout
        while !Self.accepts(port) {
            if let reason { throw SSHTunnelError(message: "SSH tunnel closed: \(reason)") }
            if isPrompting { deadline = .now + Self.timeout }
            guard ContinuousClock.now < deadline else { throw SSHTunnelError(message: "SSH tunnel timed out without connecting.") }
            try await Task.sleep(for: .milliseconds(100))
        }
    }

    // A thread of its own drains stderr for the tunnel's whole life, so a chatty ssh never blocks on a full pipe.
    private func watch(_ handle: FileHandle) {
        let process = process
        Thread.detachNewThread { [weak self] in
            var output = Data()
            while let data = try? handle.read(upToCount: 4096), !data.isEmpty { output = (output + data).suffix(8192) }
            process.waitUntilExit()
            let reason = Self.reason(from: String(decoding: output, as: UTF8.self), status: process.terminationStatus, signalled: process.terminationReason == .uncaughtSignal)
            Task { @MainActor in self?.exited(reason) }
        }
    }

    private func exited(_ reason: String) {
        self.reason = reason
        try? FileManager.default.removeItem(at: once)
        onExit?(reason)
        onExit = nil
    }

    private var isPrompting: Bool {
        Self.descendants(of: process.processIdentifier).contains { pid in
            var name = [CChar](repeating: 0, count: 64)
            proc_name(pid, &name, UInt32(name.count))
            return strcmp(name, "ssh") != 0
        }
    }

    nonisolated static func reason(from output: String, status: Int32, signalled: Bool = false) -> String {
        let lines = output.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("Warning: Permanently added") }
            .map { $0.hasPrefix("ssh: ") ? String($0.dropFirst(5)) : $0 }
        guard lines.isEmpty else { return lines.suffix(2).joined(separator: " ") }
        return signalled ? "ssh was killed by signal \(status)." : status == 0 ? "ssh quit." : "ssh exited with status \(status)."
    }

    nonisolated static func freePort() throws -> Int {
        let socket = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard socket >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        defer { Darwin.close(socket) }

        var address = loopback(port: 0)
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        let bound = withUnsafeMutablePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(socket, $0, length) == 0 && getsockname(socket, $0, &length) == 0 }
        }
        guard bound else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        return Int(UInt16(bigEndian: address.sin_port))
    }

    nonisolated static func accepts(_ port: Int) -> Bool {
        let socket = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard socket >= 0 else { return false }
        defer { Darwin.close(socket) }

        var address = loopback(port: port)
        return withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(socket, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) == 0 }
        }
    }

    private nonisolated static func loopback(port: Int) -> sockaddr_in {
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = UInt16(port).bigEndian
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        return address
    }

    private nonisolated static func descendants(of pid: pid_t) -> [pid_t] {
        var children = [pid_t](repeating: 0, count: 32)
        let count = proc_listchildpids(pid, &children, Int32(children.count * MemoryLayout<pid_t>.size))
        let direct = Array(children.prefix(Int(max(count, 0))))
        return direct + direct.flatMap(descendants)
    }
}

public nonisolated struct SSHTunnelError: LocalizedError {
    public let message: String

    public var errorDescription: String? { message }
}
