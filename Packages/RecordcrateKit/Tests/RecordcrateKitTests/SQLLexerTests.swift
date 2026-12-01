import Foundation
import Testing
@testable import RecordcrateKit

struct SQLLexerTests {
    private let postgres = SQLLexer(dialect: .postgres)
    private let sqlite = SQLLexer(dialect: .sqlite)
    private let redis = SQLLexer(dialect: .redis)
    private let mysql = SQLLexer(dialect: .mysql)
    private let tsql = SQLLexer(dialect: .tsql)
    private let clickhouse = SQLLexer(dialect: .clickhouse)
    private let partiql = SQLLexer(dialect: .partiql)
    private let mongo = SQLLexer(dialect: .mongo)
    private let oracle = SQLLexer(dialect: .oracle)
    private let console = SQLLexer(dialect: .console)

    @Test func findsTransactionsInAScript() {
        let postgres = SQLLexer(dialect: .postgres), tsql = SQLLexer(dialect: .tsql)
        #expect(["BEGIN", "start transaction", "commit", "END", "rollback to x"].allSatisfy(postgres.endsTransaction))
        #expect(!["select 'commit'", "insert into t values ('BEGIN')", "create table commits (id int)"].contains(where: postgres.endsTransaction))
        #expect(["set nocount on begin tran insert t values (1) commit", "BEGIN TRANSACTION"].allSatisfy(tsql.endsTransaction))
        #expect(!["begin insert t values (1) end", "create procedure p as begin tran; commit"].contains(where: tsql.endsTransaction))
        #expect(["COMMIT", "rollback", "set transaction read only"].allSatisfy(oracle.endsTransaction))
        #expect(!["BEGIN NULL; END;", "declare n number; begin null; end;", "select 'commit' from dual"].contains(where: oracle.endsTransaction))
    }

    @Test func splitsOraclePLSQLUnitsOnSlashLines() {
        let block = "DECLARE\n  n NUMBER := 10 / 2;\nBEGIN\n  UPDATE t SET a = n;\n  COMMIT;\nEND;"
        let body = "CREATE OR REPLACE PACKAGE BODY p AS\n  PROCEDURE go IS BEGIN NULL; END;\nEND p;"
        let text = "SELECT a\n/ 2 FROM t;\nSELECT 1 FROM dual\n/\n\(block)\n  /  \n\(body)\n/\nINSERT INTO t VALUES (1);\nbegin\n  null;\nend;"
        #expect(substrings(text, oracle.statements(in: text)) == ["SELECT a\n/ 2 FROM t", "SELECT 1 FROM dual", block, body, "INSERT INTO t VALUES (1)", "begin\n  null;\nend;"])
        let view = "CREATE OR REPLACE VIEW v AS SELECT 1 AS n FROM dual; CREATE EDITIONABLE TRIGGER tr BEFORE INSERT ON t BEGIN NULL; END;"
        #expect(substrings(view, oracle.statements(in: view)) == ["CREATE OR REPLACE VIEW v AS SELECT 1 AS n FROM dual", "CREATE EDITIONABLE TRIGGER tr BEFORE INSERT ON t BEGIN NULL; END;"])
    }

    @Test func lexesOracle() {
        #expect(lex(oracle, "SELECT q'[it's; a]' , nq'!x!' FROM t# WHERE v = :id") == [
            .keyword("SELECT"), .string("q'[it's; a]'"), .punctuation(","), .string("nq'!x!'"), .keyword("FROM"), .identifier("t#"), .keyword("WHERE"),
            .identifier("v"), .operator("="), .parameter(":id"),
        ])
        #expect(!oracle.isWrite("WITH a AS (SELECT 1 n FROM dual) SELECT n FROM a"))
        #expect(oracle.isWrite("BEGIN NULL; END;"))
        #expect(oracle.isWrite("MERGE INTO t USING s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET a = 1"))
    }

    @Test func classifiesReads() {
        #expect(!postgres.isWrite("SELECT 1"))
        #expect(!postgres.isWrite("-- latest\n  select * from t"))
        #expect(!sqlite.isWrite("/* c */ SELECT 1"))
        #expect(!postgres.isWrite("show search_path"))
        #expect(!postgres.isWrite("EXPLAIN SELECT * FROM t"))
        #expect(!postgres.isWrite("VALUES (1), (2)"))
        #expect(!postgres.isWrite("TABLE t"))
        #expect(!postgres.isWrite("WITH a AS (SELECT 1) SELECT * FROM a"))
        #expect(!postgres.isWrite("WITH a AS (SELECT 'DELETE' AS \"update\") SELECT * FROM a"))
        #expect(!postgres.isWrite(""))
    }

    @Test func classifiesWrites() {
        #expect(postgres.isWrite("INSERT INTO t VALUES (1)"))
        #expect(postgres.isWrite("update t set a = 1"))
        #expect(postgres.isWrite("DELETE FROM t"))
        #expect(postgres.isWrite("CREATE TABLE t (a int)"))
        #expect(postgres.isWrite("BEGIN"))
        #expect(postgres.isWrite("EXPLAIN ANALYZE DELETE FROM t"))
        #expect(postgres.isWrite("explain (analyze) delete from t"))
        #expect(postgres.isWrite("WITH a AS (DELETE FROM t RETURNING *) SELECT * FROM a"))
        #expect(postgres.isWrite("with a as (select 1) merge into t using a on true when matched then delete"))
        #expect(sqlite.isWrite("PRAGMA foreign_keys = on"))
    }

    @Test func classifiesRedisCommands() {
        #expect(!redis.isWrite("GET a"))
        #expect(!redis.isWrite("hgetall user:1"))
        #expect(!redis.isWrite("  SCAN 0 MATCH sessions:*"))
        #expect(redis.isWrite("SET a 1"))
        #expect(redis.isWrite("del a"))
        #expect(redis.isWrite("FLUSHALL"))
        #expect(redis.isWrite("EVAL \"return 1\" 0"))
    }

    @Test func classifiesReadsByDialect() {
        #expect(!mysql.isWrite("SHOW TABLES"))
        #expect(!mysql.isWrite("describe users"))
        #expect(!mysql.isWrite("DESC users"))
        #expect(!mysql.isWrite("# note\nEXPLAIN SELECT 1"))
        #expect(mysql.isWrite("EXPLAIN ANALYZE SELECT 1"))
        #expect(mysql.isWrite("REPLACE INTO t VALUES (1)"))
        #expect(!tsql.isWrite("SELECT TOP 10 * FROM [users]"))
        #expect(!tsql.isWrite("WITH a AS (SELECT 1 AS n) SELECT n FROM a"))
        #expect(tsql.isWrite("SELECT * INTO backup FROM users"))
        #expect(tsql.isWrite("EXEC sp_help 'users'"))
        #expect(tsql.isWrite("SHOW TABLES"))
        #expect(!clickhouse.isWrite("SHOW DATABASES"))
        #expect(clickhouse.isWrite("OPTIMIZE TABLE t FINAL"))
        #expect(!partiql.isWrite("SELECT * FROM \"Music\" WHERE Artist = 'Acme'"))
        #expect(partiql.isWrite("UPDATE \"Music\" SET Plays = 1"))
        #expect(!mongo.isWrite("  "))
        #expect(!mongo.isWrite("db.users.find({ age: { $gt: 1 } }).sort({ age: -1 })"))
        #expect(!mongo.isWrite("db.getCollection('users').countDocuments()"))
        #expect(!mongo.isWrite("show collections"))
        #expect(!mongo.isWrite("db.users.aggregate([{ $match: {} }])"))
        #expect(!mongo.isWrite("db.runCommand({ ping: 1 })"))
        #expect(mongo.isWrite("db.users.aggregate([{ $out: 'copy' }])"))
        #expect(mongo.isWrite("db.users.insertOne({ name: 'find' })"))
        #expect(mongo.isWrite("db.runCommand({ 'drop': 'users' })"))
    }

    @Test func quotesIdentifiersAndStringsByDialect() {
        #expect(Dialect.postgres.quote("a\"b") == "\"a\"\"b\"")
        #expect(Dialect.sqlite.quote("a") == "\"a\"")
        #expect(Dialect.partiql.quote("a") == "\"a\"")
        #expect(Dialect.mysql.quote("a`b") == "`a``b`")
        #expect(Dialect.clickhouse.quote("a") == "`a`")
        #expect(Dialect.tsql.quote("a]b") == "[a]]b]")
        #expect(Dialect.postgres.string(#"it's a\b"#) == #"'it''s a\b'"#)
        #expect(Dialect.mysql.string(#"it's a\b"#) == #"'it''s a\\b'"#)
        #expect(Dialect.mongo.quote("first_name") == "first_name")
        #expect(Dialect.mongo.quote("address.city") == #""address.city""#)
        #expect(Dialect.mongo.string(#"it's "a"/b"#) == #""it's \"a\"/b""#)
    }

    @Test func lexesMySQL() {
        #expect(lex(mysql, "SELECT `a``b` # note\nFROM t") == [.keyword("SELECT"), .quotedIdentifier("`a``b`"), .comment("# note"), .keyword("FROM"), .identifier("t")])
        #expect(lex(mysql, "a -- note\nb") == [.identifier("a"), .comment("-- note"), .identifier("b")])
        #expect(lex(mysql, "1--2") == [.number("1"), .operator("--"), .number("2")])
        #expect(lex(mysql, #"'it\'s' "a\"b" x"#) == [.string(#"'it\'s'"#), .string(#""a\"b""#), .identifier("x")])
        #expect(lex(mysql, "@total") == [.parameter("@total")])
        let text = "SELECT ';' # ;\n; SELECT 2"
        #expect(substrings(text, mysql.statements(in: text)) == ["SELECT ';'", "SELECT 2"])
    }

    @Test func lexesTSQL() {
        #expect(lex(tsql, "SELECT [a]]b], \"c\" FROM t WHERE n = N'é' AND v = @id") == [
            .keyword("SELECT"), .quotedIdentifier("[a]]b]"), .punctuation(","), .quotedIdentifier("\"c\""), .keyword("FROM"), .identifier("t"),
            .keyword("WHERE"), .identifier("n"), .operator("="), .string("N'é'"), .keyword("AND"), .identifier("v"), .operator("="), .parameter("@id"),
        ])
        #expect(lex(tsql, "go") == [.keyword("go")])
        #expect(lex(postgres, "go") == [.identifier("go")])
        #expect(lex(tsql, #"'a\' x"#) == [.string(#"'a\'"#), .identifier("x")])
    }

    @Test func splitsTSQLBatchesOnGo() {
        let text = "SELECT 1\nGO\nSELECT 2; SELECT 3\n  go  \r\nSELECT go_on FROM t GO"
        #expect(substrings(text, tsql.statements(in: text)) == ["SELECT 1", "SELECT 2", "SELECT 3", "SELECT go_on FROM t GO"])
    }

    @Test func keepsTSQLRoutinesTogetherUntilGo() {
        let procedure = "CREATE OR ALTER PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END"
        let text = "DROP PROCEDURE p;\nGO\n\(procedure)\nGO\nEXEC p; EXEC p"
        #expect(substrings(text, tsql.statements(in: text)) == ["DROP PROCEDURE p", procedure, "EXEC p", "EXEC p"])
    }

    @Test func lexesClickHouse() {
        #expect(lex(clickhouse, #"SELECT `a`, "b" FROM t WHERE s = 'it\'s'"#) == [
            .keyword("SELECT"), .quotedIdentifier("`a`"), .punctuation(","), .quotedIdentifier(#""b""#), .keyword("FROM"), .identifier("t"),
            .keyword("WHERE"), .identifier("s"), .operator("="), .string(#"'it\'s'"#),
        ])
    }

    @Test func lexesPartiQL() {
        #expect(lex(partiql, #"SELECT "Plays" FROM "Music" WHERE a = 'it''s' -- c"#) == [
            .keyword("SELECT"), .quotedIdentifier(#""Plays""#), .keyword("FROM"), .quotedIdentifier(#""Music""#), .keyword("WHERE"),
            .identifier("a"), .operator("="), .string("'it''s'"), .comment("-- c"),
        ])
        #expect(lex(partiql, "`a`") != [.quotedIdentifier("`a`")])
    }

    @Test func splitsMongoStatements() {
        let text = "  db.users.find({ name: \"a;b\",\n  age: 1 }); db.a.drop()\n// note\ndb.users.find()\n  .sort({ a: 1 }) // last\ndb.users.countDocuments(\n)\n"
        #expect(substrings(text, mongo.statements(in: text)) == [
            "db.users.find({ name: \"a;b\",\n  age: 1 })", "db.a.drop()", "db.users.find()\n  .sort({ a: 1 })", "db.users.countDocuments(\n)",
        ])
        #expect(mongo.statement(at: 0, in: text) == mongo.statements(in: text).first)
        #expect(mongo.statement(at: (text as NSString).range(of: "// last").location, in: text) == mongo.statements(in: text)[2])
        #expect(mongo.statements(in: " \n").isEmpty)
    }

    @Test func splitsConsoleRequests() {
        let search = "GET /users/_search?size=5\n{\n  \"query\": {\"match_all\": {}}\n}"
        let bulk = "post _bulk\n{\"index\": {\"_index\": \"users\"}}\n{\"name\": \"Ada\"}"
        let script = "PUT users/_doc/1\n{\"note\": \"\"\"\nGET inside\n\"\"\"}"
        let text = "# setup\n\(search)\n\n// next\n# more\n\n\(bulk)\n  \(script)\n\nGET _cat/indices\n"
        #expect(substrings(text, console.statements(in: text)) == [search, bulk, script, "GET _cat/indices"])
        #expect(console.statement(at: (text as NSString).range(of: "// next").location, in: text).map { (text as NSString).substring(with: $0) } == search)
        #expect(console.statement(at: (text as NSString).range(of: "Ada").location, in: text).map { (text as NSString).substring(with: $0) } == bulk)
        #expect(console.statements(in: "GET\n{\"a\": \"GET x\"}").count == 1)
    }

    @Test func lexesConsole() {
        #expect(lex(console, "GET /users/_search?q=a:b\n# note\n{\"size\": -10, \"a\": [true, null], \"s\": \"x\\\"y\"}\n// end") == [
            .keyword("GET"), .identifier("/users/_search?q=a:b"), .comment("# note"), .punctuation("{"), .quotedIdentifier("\"size\""), .punctuation(":"), .number("-10"),
            .punctuation(","), .quotedIdentifier("\"a\""), .punctuation(":"), .punctuation("["), .keyword("true"), .punctuation(","), .keyword("null"), .punctuation("]"),
            .punctuation(","), .quotedIdentifier("\"s\""), .punctuation(":"), .string("\"x\\\"y\""), .punctuation("}"), .comment("// end"),
        ])
        #expect(lex(console, "POST _sql\n{\"query\": \"\"\"\nSELECT 1\n\"\"\"}") == [
            .keyword("POST"), .identifier("_sql"), .punctuation("{"), .quotedIdentifier("\"query\""), .punctuation(":"), .string("\"\"\"\nSELECT 1\n\"\"\""), .punctuation("}"),
        ])
        #expect(lex(console, "GET\n{\"a\": 1} # x") == [.identifier("GET"), .punctuation("{"), .quotedIdentifier("\"a\""), .punctuation(":"), .number("1"), .punctuation("}"), .punctuation("#"), .identifier("x")])
    }

    @Test func classifiesConsoleReads() {
        #expect(!["GET users/_search", "head /users", "POST /users/_search?scroll=1m", "post _msearch\n{}\n{}", "POST _sql?format=txt", "POST users/_count/", "# c\nGET _cat/indices"].contains(where: console.isWrite))
        #expect(["PUT users", "DELETE users", "POST users/_doc", "POST _bulk", "POST users/_update_by_query", "PATCH x", "POST users/_search_template", "{}"].allSatisfy(console.isWrite))
        #expect(!console.endsTransaction("POST _commit"))
    }

    @Test func lexesMongo() {
        #expect(lex(mongo, #"find('a\'b') // x"#) == [.identifier("find"), .punctuation("("), .string(#"'a\'b'"#), .punctuation(")"), .comment("// x")])
        #expect(lex(mongo, #"{ $gt: 5, name : /^a\/[/]b/i, "k": 1.5 }"#) == [
            .punctuation("{"), .keyword("$gt"), .punctuation(":"), .number("5"), .punctuation(","), .quotedIdentifier("name"), .punctuation(":"),
            .string(#"/^a\/[/]b/i"#), .punctuation(","), .string(#""k""#), .punctuation(":"), .number("1.5"), .punctuation("}"),
        ])
        #expect(lex(mongo, "a / 2") == [.identifier("a"), .operator("/"), .number("2")])
    }

    @Test func lexesBasicStatement() {
        #expect(lex(postgres, "SELECT id, name FROM users WHERE age >= 18;") == [
            .keyword("SELECT"), .identifier("id"), .punctuation(","), .identifier("name"), .keyword("FROM"), .identifier("users"),
            .keyword("WHERE"), .identifier("age"), .operator(">="), .number("18"), .punctuation(";"),
        ])
    }

    @Test func matchesKeywordsCaseInsensitively() {
        #expect(lex(sqlite, "select Current_Timestamp sel3ct en$") == [
            .keyword("select"), .keyword("Current_Timestamp"), .identifier("sel3ct"), .identifier("en$"),
        ])
    }

    @Test func doublesQuotesInsideStrings() {
        #expect(lex(sqlite, "'it''s' x") == [.string("'it''s'"), .identifier("x")])
        #expect(lex(sqlite, "''") == [.string("''")])
    }

    @Test func readsBackslashEscapesOnlyInPostgresEscapeStrings() {
        #expect(lex(postgres, #"E'it\'s' x"#) == [.string(#"E'it\'s'"#), .identifier("x")])
        #expect(lex(postgres, #"e'\\' x"#) == [.string(#"e'\\'"#), .identifier("x")])
        #expect(lex(postgres, #"'a\' x"#) == [.string(#"'a\'"#), .identifier("x")])
        #expect(lex(sqlite, "X'00ff' x") == [.string("X'00ff'"), .identifier("x")])
    }

    @Test func lexesComments() {
        #expect(lex(postgres, "a -- note ; 'x'\nb") == [.identifier("a"), .comment("-- note ; 'x'"), .identifier("b")])
        #expect(lex(postgres, "a /* x; */ b") == [.identifier("a"), .comment("/* x; */"), .identifier("b")])
        #expect(lex(postgres, "1--2") == [.number("1"), .comment("--2")])
        #expect(lex(postgres, "a+/*c*/b") == [.identifier("a"), .operator("+"), .comment("/*c*/"), .identifier("b")])
    }

    @Test func nestsBlockCommentsOnlyInPostgres() {
        #expect(lex(postgres, "/* a /* b */ c */ d") == [.comment("/* a /* b */ c */"), .identifier("d")])
        #expect(lex(sqlite, "/* a /* b */ c") == [.comment("/* a /* b */"), .identifier("c")])
    }

    @Test func lexesDollarQuotes() {
        #expect(lex(postgres, "$$ it's; $$ x") == [.string("$$ it's; $$"), .identifier("x")])
        #expect(lex(postgres, "$fn$ a $$ b $fn$ x") == [.string("$fn$ a $$ b $fn$"), .identifier("x")])
        #expect(lex(postgres, "$1 + $23") == [.parameter("$1"), .operator("+"), .parameter("$23")])
    }

    @Test func lexesQuotedIdentifiers() {
        #expect(lex(postgres, #""my ""col""" x"#) == [.quotedIdentifier(#""my ""col""""#), .identifier("x")])
        #expect(lex(sqlite, "`a``b` [c d] x") == [.quotedIdentifier("`a``b`"), .quotedIdentifier("[c d]"), .identifier("x")])
        #expect(lex(postgres, "a[1]") == [.identifier("a"), .punctuation("["), .number("1"), .punctuation("]")])
    }

    @Test func lexesParameters() {
        #expect(lex(sqlite, "? ?2 :name @at $dollar") == [
            .parameter("?"), .parameter("?2"), .parameter(":name"), .parameter("@at"), .parameter("$dollar"),
        ])
        #expect(lex(postgres, "x::int = :name") == [.identifier("x"), .operator("::"), .keyword("int"), .operator("="), .parameter(":name")])
        #expect(lex(postgres, "data ? 'k'") == [.identifier("data"), .operator("?"), .string("'k'")])
    }

    @Test func lexesNumbers() {
        #expect(lex(postgres, "1 1.5 .5 1e10 2.5E-3 0xFF 3.") == [
            .number("1"), .number("1.5"), .number(".5"), .number("1e10"), .number("2.5E-3"), .number("0xFF"), .number("3."),
        ])
        #expect(lex(postgres, "t.a") == [.identifier("t"), .punctuation("."), .identifier("a")])
    }

    @Test func runsUnterminatedTokensToTheEnd() {
        #expect(lex(postgres, "SELECT 'abc") == [.keyword("SELECT"), .string("'abc")])
        #expect(lex(postgres, "SELECT /* abc") == [.keyword("SELECT"), .comment("/* abc")])
        #expect(lex(postgres, "/* a /* b */") == [.comment("/* a /* b */")])
        #expect(lex(postgres, "$x$ abc") == [.string("$x$ abc")])
        #expect(lex(postgres, #"E'\"#) == [.string(#"E'\"#)])
        #expect(lex(postgres, #""abc"#) == [.quotedIdentifier(#""abc"#)])
        #expect(lex(sqlite, "[abc") == [.quotedIdentifier("[abc")])
        #expect(lex(postgres, "-- end") == [.comment("-- end")])
    }

    @Test func usesUTF16Ranges() {
        let text = "SELECT '🦆', café"
        let tokens = postgres.tokens(in: text)
        #expect(tokens.map(\.range) == [NSRange(location: 0, length: 6), NSRange(location: 7, length: 4), NSRange(location: 11, length: 1), NSRange(location: 13, length: 4)])
        #expect(lex(postgres, text) == [.keyword("SELECT"), .string("'🦆'"), .punctuation(","), .identifier("café")])
    }

    @Test func splitsStatementsOutsideStringsAndComments() {
        let text = "SELECT ';';\n-- a; b\nSELECT $$;$$ /* ; */ ;\n\n;  UPDATE t SET a = 1  "
        #expect(substrings(text, postgres.statements(in: text)) == ["SELECT ';'", "SELECT $$;$$", "UPDATE t SET a = 1"])
    }

    @Test func keepsSQLiteTriggerBodiesTogether() {
        let trigger = "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE a SET n = CASE WHEN n > 0 THEN 1 END; SELECT 1; END"
        let text = "BEGIN; \(trigger); DROP TRIGGER t; COMMIT"
        #expect(substrings(text, sqlite.statements(in: text)) == ["BEGIN", trigger, "DROP TRIGGER t", "COMMIT"])
    }

    @Test func skipsStatementsMadeOfComments() {
        let text = "SELECT 1; -- done\n/* really */"
        #expect(substrings(text, sqlite.statements(in: text)) == ["SELECT 1"])
        #expect(sqlite.statements(in: "").isEmpty)
        #expect(sqlite.statements(in: " ;; ").isEmpty)
    }

    @Test func findsTheStatementAtTheCursor() {
        let text = "SELECT 1;\nSELECT 2;\n\n"
        func at(_ location: Int) -> String? {
            postgres.statement(at: location, in: text).map { (text as NSString).substring(with: $0) }
        }

        #expect(at(0) == "SELECT 1")
        #expect(at(3) == "SELECT 1")
        #expect(at(9) == "SELECT 1")
        #expect(at(10) == "SELECT 2")
        #expect(at(19) == "SELECT 2")
        #expect(at(21) == "SELECT 2")
        #expect(postgres.statement(at: 0, in: "") == nil)
        #expect(postgres.statement(at: 2, in: " \n") == nil)
    }

    @Test func treatsEachRedisLineAsACommand() {
        let text = "SET k \"a b\" \n\n  HGETALL user:1\nincrby n -5"
        #expect(substrings(text, redis.statements(in: text)) == [#"SET k "a b""#, "HGETALL user:1", "incrby n -5"])
        #expect(lex(redis, text) == [
            .keyword("SET"), .identifier("k"), .string(#""a b""#), .keyword("HGETALL"), .identifier("user:1"),
            .keyword("incrby"), .identifier("n"), .number("-5"),
        ])
        #expect(lex(redis, #"SET k "a\"b" 'c"#) == [.keyword("SET"), .identifier("k"), .string(#""a\"b""#), .string("'c")])
    }

    @Test func findsTheRedisLineAtTheCursor() {
        let text = "GET a\n\nGET b\n"
        #expect(redis.statement(at: 5, in: text) == NSRange(location: 0, length: 5))
        #expect(redis.statement(at: 6, in: text) == NSRange(location: 0, length: 5))
        #expect(redis.statement(at: 8, in: text) == NSRange(location: 7, length: 5))
        #expect(redis.statement(at: 13, in: text) == NSRange(location: 7, length: 5))
    }

    @Test(.timeLimit(.minutes(1))) func lexesLargeScriptsQuickly() {
        let line = "SELECT u.id, 'it''s' AS note, count(*) FROM \"users\" u /* c */ WHERE u.age >= 18 AND u.name LIKE $1; -- tail\n"
        let script = String(repeating: line, count: 5_000)

        let clock = ContinuousClock()
        var tokens: [Token] = []
        var statements: [NSRange] = []
        let elapsed = clock.measure {
            tokens = postgres.tokens(in: script)
            statements = postgres.statements(in: script)
        }

        #expect(tokens.count == 5_000 * 31)
        #expect(statements.count == 5_000)
        #expect(elapsed < .milliseconds(500))
    }

    private func lex(_ lexer: SQLLexer, _ text: String) -> [Lexeme] {
        lexer.tokens(in: text).map { Lexeme($0.kind, (text as NSString).substring(with: $0.range)) }
    }

    private func substrings(_ text: String, _ ranges: [NSRange]) -> [String] {
        ranges.map { (text as NSString).substring(with: $0) }
    }
}

private struct Lexeme: Equatable, CustomStringConvertible {
    let kind: Token.Kind
    let text: String

    init(_ kind: Token.Kind, _ text: String) {
        self.kind = kind
        self.text = text
    }

    static func keyword(_ text: String) -> Lexeme { Lexeme(.keyword, text) }
    static func identifier(_ text: String) -> Lexeme { Lexeme(.identifier, text) }
    static func quotedIdentifier(_ text: String) -> Lexeme { Lexeme(.quotedIdentifier, text) }
    static func string(_ text: String) -> Lexeme { Lexeme(.string, text) }
    static func number(_ text: String) -> Lexeme { Lexeme(.number, text) }
    static func comment(_ text: String) -> Lexeme { Lexeme(.comment, text) }
    static func `operator`(_ text: String) -> Lexeme { Lexeme(.operator, text) }
    static func punctuation(_ text: String) -> Lexeme { Lexeme(.punctuation, text) }
    static func parameter(_ text: String) -> Lexeme { Lexeme(.parameter, text) }

    var description: String {
        "\(kind)(\(text))"
    }
}
