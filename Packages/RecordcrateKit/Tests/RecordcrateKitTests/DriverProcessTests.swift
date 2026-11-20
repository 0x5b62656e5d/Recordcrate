import Foundation
import Testing
@testable import RecordcrateKit

struct DriverProcessTests {
    @Test func correlatesRepliesAnsweredOutOfOrder() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read first
            read second
            for line in "$second" "$first"; do
                id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
                method=$(echo "$line" | sed -E 's/.*"method":"([^"]*)".*/\\1/')
                echo "{\\"jsonrpc\\":\\"2.0\\",\\"id\\":$id,\\"result\\":\\"$method\\"}"
            done
            """))

        async let first: String = driver.request("first")
        async let second: String = driver.request("second")

        #expect(try await [first, second] == ["first", "second"])
    }

    @Test(.timeLimit(.minutes(1))) func answersSequentialRequestsWhileStderrIsIdle() async throws {
        let echo = """
            while read line; do
                id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
                echo "{\\"jsonrpc\\":\\"2.0\\",\\"id\\":$id,\\"result\\":$id}"
            done
            """
        let first = try DriverProcess(executable: fakeDriver(echo))
        let second = try DriverProcess(executable: fakeDriver(echo))

        for _ in 0..<3 {
            let a: Int = try await first.request("ping")
            let b: Int = try await second.request("ping")
            #expect(a == b)
        }
    }

    @Test func throwsErrorResponses() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            echo "{\\"jsonrpc\\":\\"2.0\\",\\"id\\":$id,\\"error\\":{\\"code\\":-32601,\\"message\\":\\"Method not found: nope\\"}}"
            """))

        await #expect(throws: DriverError.response(code: -32601, message: "Method not found: nope")) {
            let _: String = try await driver.request("nope")
        }
    }

    @Test func failsPendingRequestsWhenTheProcessExits() async throws {
        let driver = try DriverProcess(executable: fakeDriver("read line"))

        await #expect(throws: DriverError.exited) {
            let _: String = try await driver.request("ping")
        }
    }

    @Test(.timeLimit(.minutes(1))) func reportsExitAfterTerminate() async throws {
        let (exited, continuation) = AsyncStream<Void>.makeStream()
        let driver = try DriverProcess(executable: fakeDriver("read line")) { _ in continuation.finish() }

        await driver.terminate()

        for await _ in exited {}
        withExtendedLifetime(driver) {}
    }

    @Test func encodesParamsInSnakeCase() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            case "$line" in *'"ca_file":"ca.pem"'*) matched=true ;; *) matched=false ;; esac
            echo "{\\"jsonrpc\\":\\"2.0\\",\\"id\\":$id,\\"result\\":$matched}"
            """))

        let matched: Bool = try await driver.request("connect", params: ConnectParams(engine: "postgres", tls: TLS(mode: .require, caFile: "ca.pem")))

        #expect(matched)
    }

    @Test func decodesBrowsePageWithNulls() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"columns":[{"name":"id","type":"int4","kind":"integer"},{"name":"note","type":"text","kind":"text"}],"rows":[["1",null],["2","hi"]],"next_page":null,"total":null}}'
            """))

        let page = try await driver.browse(BrowseRequest(database: "main", object: "notes", limit: 50))

        #expect(page.columns.map(\.kind) == [.integer, .text])
        #expect(page.columns.first?.type == "int4")
        #expect(page.rows == [["1", nil], ["2", "hi"]])
        #expect(page.nextPage == nil)
        #expect(page.total == nil)
    }

    @Test func sendsExecuteAndDecodesTheResult() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            case "$line" in *'"query_id":"q1"'*'"session":"s1"'*|*'"session":"s1"'*'"query_id":"q1"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"columns":[{"name":"n","type":"int4","kind":"integer"}],"rows":[["1"]],"affected":null,"truncated":true}}'
            """))

        let result = try await driver.execute(ExecuteRequest(database: "main", session: "s1", queryId: "q1", statement: "SELECT 1", limit: 1))

        #expect(result.rows == [["1"]])
        #expect(result.affected == nil)
        #expect(result.truncated)
    }

    @Test func sendsCancelAndEndSession() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            while read line; do
                id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
                case "$line" in
                    *'"params":{"query_id":"q1"}'*|*'"params":{"session":"s1"}'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{}}' ;;
                    *) echo '{"jsonrpc":"2.0","id":'$id',"error":{"code":-32000,"message":"bad"}}' ;;
                esac
            done
            """))

        try await driver.cancel(queryId: "q1")
        try await driver.endSession("s1")
    }

    private func fakeDriver(_ script: String) throws -> URL {
        let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let url = folder.appending(path: "driver")
        try "#!/bin/sh\n\(script)\n".write(to: url, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }
}
