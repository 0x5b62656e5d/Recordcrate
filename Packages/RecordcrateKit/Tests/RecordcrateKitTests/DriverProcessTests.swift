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

    @Test func decodesEngineFeaturesIgnoringUnknownOnes() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"engines":[{"id":"redis","name":"Redis","connection":"network","default_port":6379,"tls":true,"schemas":false,"dialect":"redis","features":["browse","execute","keys","teleport"]}]}}'
            """))

        let engine = try #require(try await driver.describe().first)

        #expect(engine.dialect == .redis)
        #expect(engine.features == [.browse, .execute, .keys])
        #expect(engine.has(.keys))
        #expect(!engine.has(.structure))
    }

    @Test func decodesDeclaredConnectionFields() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"engines":[{"id":"d1","name":"Cloudflare D1","connection":"fields","fields":[{"id":"account_id","label":"Account ID","kind":"text","placeholder":"ID","required":true,"default":null},{"id":"api_token","label":"API Token","kind":"secret","placeholder":null,"required":true,"default":null}],"default_port":null,"tls":false,"schemas":false,"dialect":"sqlite","features":["browse","sort"]}]}}'
            """))

        let engine = try #require(try await driver.describe().first)

        #expect(engine.connection == .fields)
        #expect(engine.fields.map(\.id) == ["account_id", "api_token"])
        #expect(engine.fields.first?.placeholder == "ID")
        #expect(engine.secrets.map(\.id) == ["api_token"])
        #expect(engine.fields.allSatisfy { $0.required })
        #expect(engine.has(.sort))
    }

    @Test func decodesBrowsePageWithNulls() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"columns":[{"name":"id","type":"int4","kind":"integer"},{"name":"note","type":"text","kind":"text"}],"rows":[["1",null],["2","hi"]],"next_page":null,"total":null,"primary_key":[]}}'
            """))

        let page = try await driver.browse(BrowseRequest(database: "main", object: "notes", limit: 50))

        #expect(page.columns.map(\.kind) == [.integer, .text])
        #expect(page.columns.first?.type == "int4")
        #expect(page.rows == [["1", nil], ["2", "hi"]])
        #expect(page.nextPage == nil)
        #expect(page.total == nil)
    }

    @Test func decodesColumnMetadataAndPrimaryKey() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"columns":[{"name":"id","type":"integer","kind":"integer","nullable":false,"default":"now()","values":null,"references":null},{"name":"mood","type":"mood","kind":"text","nullable":true,"default":null,"values":["sad","ok"],"references":{"schema":"public","table":"account","column":"id"}}],"rows":[],"next_page":null,"total":null,"primary_key":["id"]}}'
            """))

        let page = try await driver.browse(BrowseRequest(database: "main", object: "notes", limit: 50))

        #expect(page.primaryKey == ["id"])
        #expect(page.columns.map(\.nullable) == [false, true])
        #expect(page.columns[0].default == "now()")
        #expect(page.columns[1].values == ["sad", "ok"])
        #expect(page.columns[1].references == Page.Column.Reference(schema: "public", table: "account", column: "id"))
    }

    @Test func decodesQueryColumnsWithoutMetadata() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"columns":[{"name":"n","type":"int4","kind":"integer"}],"rows":[],"affected":null,"truncated":false}}'
            """))

        let result = try await driver.execute(ExecuteRequest(database: "main", session: nil, queryId: "q", statement: "SELECT 1", limit: 1))

        #expect(result.columns[0].nullable == nil)
        #expect(result.columns[0].default == nil)
    }

    @Test func sendsApplyAndDecodesTheResult() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            for part in '"method":"apply"' '"preview":true' '"op":"update"' '"match":{"id":"1"}' '"createdAt":null' '"defaults":["updatedAt"]' '"op":"insert"' '"values":{}'; do
                case "$line" in *"$part"*) ;; *) exit 1 ;; esac
            done
            case "$line" in *'"match":null'*) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"statements":["UPDATE a","INSERT b"],"affected":null}}'
            """))

        let applied = try await driver.apply(ApplyRequest(database: "main", schema: nil, object: "notes", preview: true, changes: [
            Change(op: .update, match: ["id": "1"], values: ["createdAt": nil], defaults: ["updatedAt"]),
            Change(op: .insert),
        ]))

        #expect(applied.statements == ["UPDATE a", "INSERT b"])
        #expect(applied.affected == nil)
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

    @Test func decodesStructure() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            for part in '"method":"structure"' '"object":"files"' '"schema":"public"'; do
                case "$line" in *"$part"*) ;; *) exit 1 ;; esac
            done
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"kind":"table","comment":null,"columns":[{"name":"id","type":"text","nullable":false,"default":null,"comment":"Key"}],"primary_key":["id"],"indexes":[{"name":"files_pkey","columns":["id"],"unique":true,"primary":true,"method":"btree","condition":null}],"foreign_keys":[{"name":"files_owner_fkey","columns":["owner_id"],"references":{"schema":"public","table":"account","columns":["id"]},"on_update":"no action","on_delete":"cascade"}],"checks":[{"name":"files_size_check","expression":"size >= 0"}],"referenced_by":[{"name":"uploads_file_fkey","schema":"public","table":"uploads","columns":["file_id"],"references":["id"],"on_update":"no action","on_delete":"cascade"}],"triggers":[{"name":"touch","timing":"before","events":["update"],"enabled":true,"definition":"CREATE TRIGGER touch"}],"ddl":"CREATE TABLE files ();","size":null,"options":{"types":["text"],"index_methods":[],"actions":["cascade"],"comments":false,"sections":["columns","primary_key","indexes"]}}}'
            """))

        let structure = try await driver.structure(database: "main", schema: "public", object: "files")

        #expect(structure.kind == .table)
        #expect(structure.columns == [Structure.Column(name: "id", type: "text", nullable: false, comment: "Key")])
        #expect(structure.indexes.first?.primary == true)
        #expect(structure.foreignKeys.first?.references == Structure.ForeignKey.Target(schema: "public", table: "account", columns: ["id"]))
        #expect(structure.foreignKeys.first?.onDelete == "cascade")
        #expect(structure.checks.first?.expression == "size >= 0")
        #expect(structure.referencedBy.first?.table == "uploads")
        #expect(structure.referencedBy.first?.references == ["id"])
        #expect(structure.referencedBy.first?.onDelete == "cascade")
        #expect(structure.triggers.first?.events == ["update"])
        #expect(structure.size == nil)
        #expect(structure.options.indexMethods.isEmpty)
        #expect(!structure.options.comments)
        #expect(structure.options.sections == [.columns, .primaryKey, .indexes])
    }

    @Test func sendsAlterAndDecodesTheResult() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            for part in '"method":"alter"' '"preview":true' '"op":"alter_column"' '"rename":"url"' '"default":""' '"op":"set_primary_key"' '"columns":["id"]' '"foreign_key":{' '"on_delete":"cascade"' '"op":"create_table"' '"primary_key":[]'; do
                case "$line" in *"$part"*) ;; *) exit 1 ;; esac
            done
            case "$line" in *'"type"'*) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"statements":["ALTER TABLE a"]}}'
            """))

        let altered = try await driver.alter(AlterRequest(database: "main", schema: nil, object: "files", preview: true, changes: [
            .alterColumn(name: "link", rename: "url", default: ""),
            .setPrimaryKey(["id"]),
            .addForeignKey(Structure.ForeignKey(name: "fk", columns: ["owner_id"], references: .init(table: "account", columns: ["id"]), onDelete: "cascade")),
            .createTable(columns: [], primaryKey: []),
        ]))

        #expect(altered.statements == ["ALTER TABLE a"])
    }

    @Test func decodesGraph() async throws {
        let driver = try DriverProcess(executable: fakeDriver("""
            read line
            id=$(echo "$line" | sed -E 's/.*"id":([0-9]+).*/\\1/')
            for part in '"method":"graph"' '"database":"main"'; do
                case "$line" in *"$part"*) ;; *) exit 1 ;; esac
            done
            echo '{"jsonrpc":"2.0","id":'$id',"result":{"tables":[{"schema":null,"name":"files","kind":"table","columns":[{"name":"owner_id","type":"bigint","primary_key":false,"nullable":true}]},{"schema":null,"name":"account","kind":"table","columns":[]}],"edges":[{"name":"files_owner_fkey","from":{"schema":null,"table":"files","columns":["owner_id"]},"to":{"schema":null,"table":"account","columns":["id"]},"nullable":true,"unique":false,"on_delete":"cascade"}]}}'
            """))

        let graph = try await driver.graph(database: "main", schema: nil)

        #expect(graph.tables.map(\.name) == ["files", "account"])
        #expect(graph.tables[0].columns.first?.primaryKey == false)
        #expect(graph.tables[1].columns.isEmpty)
        #expect(graph.edges.first?.to.columns == ["id"])
        #expect(graph.edges.first?.nullable == true)
        #expect(graph.edges.first?.onDelete == "cascade")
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
