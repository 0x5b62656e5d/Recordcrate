import Foundation
import Testing
@testable import RecordcrateKit

struct CompleterTests {
    private let catalog = Catalog(schemas: ["public", "audit"], tables: [
        .init(schema: "public", name: "users", kind: .table, columns: [.init(name: "id", type: "int"), .init(name: "email", type: "text"), .init(name: "user_name", type: "text")]),
        .init(schema: "public", name: "orders", kind: .table, columns: [.init(name: "id", type: "int"), .init(name: "user_id", type: "int")]),
        .init(schema: "public", name: "Odd Name", kind: .view),
        .init(schema: "audit", name: "events", kind: .table, columns: [.init(name: "at", type: "timestamp")]),
    ])

    // The cursor is at the "|" mark.
    private func complete(_ marked: String, _ dialect: Dialect = .postgres) -> [Completion]? {
        let completer = Completer(lexer: SQLLexer(dialect: dialect))
        let location = (marked as NSString).range(of: "|").location
        return completer.context(in: marked.replacingOccurrences(of: "|", with: ""), at: location).map { completer.completions(for: $0, in: catalog) }
    }

    private func labels(_ marked: String, _ dialect: Dialect = .postgres) -> [String] {
        complete(marked, dialect)?.map(\.label) ?? []
    }

    @Test func offersTablesAfterFrom() {
        #expect(labels("select * from |").prefix(4) == ["users", "orders", "Odd Name", "events"])
        #expect(labels("select * from us|") == ["users"])
        #expect(labels("select * from users u, or|") == ["orders"])
        #expect(labels("insert into o|").first == "orders")
        #expect(complete("select * from ev|")?.first?.insertion == "audit.events")
        #expect(complete("select * from odd|")?.first?.insertion == "\"Odd Name\"")
        #expect(complete("select * from \"od|")?.first?.insertion == "\"Odd Name\"")
        #expect(labels("select * from audit.|") == ["events"])
    }

    @Test func quotesOracleNamesThatArentUppercase() {
        #expect(complete("select * from us|", .oracle)?.first?.insertion == "\"users\"")
        #expect(labels("select nv| from users", .oracle).contains("NVL"))
        #expect(labels("select sysd| from dual", .oracle) == ["SYSDATE"])
    }

    @Test func offersColumnsOfTheTablesInScope() {
        #expect(labels("select | from users").prefix(3) == ["id", "email", "user_name"])
        #expect(labels("select em| from users").first == "email")
        #expect(labels("select * from users u where u.|") == ["id", "email", "user_name"])
        #expect(labels("select * from users u where u.na|") == ["user_name"])
        #expect(labels("select * from users u join orders o on o.user_id = u.i|") == ["id"])
        #expect(labels("select * from audit.events where a|").first == "at")
        #expect(labels("update users set em|").first == "email")
        #expect(labels("insert into orders (|") == ["id", "user_id"])
        #expect(complete("select * from users u join orders o on |")?.first?.detail == "u · int")
    }

    @Test func respectsNesting() {
        #expect(labels("select * from users where id in (select | from orders)").contains("user_id"))
        #expect(!labels("select | from users where id in (select 1 from orders)").contains("user_id"))
        #expect(labels("select * from (select id, email as address from users) x where x.|") == ["id", "address"])
        #expect(labels("with recent as (select id, count(*) as total from orders) select * from recent r where r.t|") == ["total"])
        #expect(labels("with recent as (select id from orders) select * from rec|") == ["recent"])
        #expect(!labels("select 1 from users; select e|").contains("email"))
    }

    @Test func offersKeywordsInTheTypedCase() {
        #expect(complete("sel|")?.first?.insertion == "select")
        #expect(complete("SEL|")?.first?.insertion == "SELECT")
        #expect(labels("select * from users wh|").first == "WHERE")
        #expect(complete("select cou| from users")?.first?.insertion == "count()")
        #expect(complete("select toS|", .clickhouse)?.map(\.insertion).contains("toString()") == true)
    }

    @Test func staysQuietInCommentsStringsAndNumbers() {
        #expect(complete("select 'us|'") == nil)
        #expect(complete("select 'us|") == nil)
        #expect(complete("select 1 -- us|") == nil)
        #expect(complete("select 12|") == nil)
        #expect(labels("select id from users|").isEmpty)
    }

    @Test func completesConsoleRequests() {
        #expect(labels("ge|", .console) == ["GET"])
        #expect(labels("GET _search\n{}\n\nPO|", .console) == ["POST"])
        #expect(labels("GET |", .console).prefix(3) == ["users", "orders", "Odd Name"])
        #expect(labels("GET us|", .console) == ["users", "_cluster/health"])
        #expect(labels("GET /users/_se|", .console) == ["_search", "_settings"])
        #expect(labels("GET /users/_sea|", .console) == ["_search"])
        #expect(labels("GET _cat/in|", .console) == ["_cat/indices"])
        let completer = Completer(lexer: SQLLexer(dialect: .console))
        #expect(completer.context(in: "GET users,or", at: 12)?.range == NSRange(location: 10, length: 2))
        #expect(completer.context(in: "GET /users/_se", at: 14)?.range == NSRange(location: 11, length: 3))
        #expect(labels("GET users/_search?q|", .console).isEmpty)
    }

    @Test func completesConsoleBodies() {
        #expect(labels("GET users/_search\n{\n  \"qu|", .console) == ["query", "query_string"])
        #expect(complete("GET users/_search\n{\n  \"qu|\"\n}", .console)?.first?.insertion == "\"query\"")
        #expect(complete("GET users/_search\n{\n  ma|", .console)?.first?.insertion == "\"match\"")
        #expect(labels("GET users/_search\n{\"query\": {\"bool\": {}, em|", .console) == ["email"])
        #expect(labels("GET users/_search\n{\"query\": {\"term\": {|", .console) == ["id", "email", "user_name"])
        #expect(labels("GET users/_search\n{\"_source\": [\"id\", |", .console) == ["id", "email", "user_name"])
        #expect(labels("GET users/_search\n{\"query\": {\"term\": {\"email\": \"a|", .console).isEmpty)
        #expect(labels("GET users/_search\n{\"size\": 1|", .console).isEmpty)
        #expect(labels("GET _search\n{\"query\": {\"term\": {|", .console).isEmpty)
    }

    @Test func handlesMongoAndRedis() {
        #expect(labels("db.us|", .mongo) == ["users"])
        #expect(labels("db.users.fi|", .mongo) == ["find", "findOne"])
        #expect(labels("db.users.find({ em|", .mongo).first == "email")
        #expect(labels("db.users.find({ email: { $g|", .mongo) == ["$gt", "$gte", "$group"])
        #expect(labels("db.users.find({}).|", .mongo) == ["sort", "limit", "skip"])
        #expect(labels("HG|", .redis) == ["HGET", "HGETALL"])
        #expect(complete("GET us|", .redis) == nil)
    }
}

struct KeywordCaseTests {
    @Test func casesKeywordsAsChosen() throws {
        for (keywordCase, expected) in [(EditorSettings.KeywordCase.upper, "SELECT"), (.lower, "select"), (.typed, "select")] {
            let completer = Completer(lexer: SQLLexer(dialect: .postgres), keywordCase: keywordCase)
            let context = try #require(completer.context(in: "sel", at: 3))
            #expect(completer.completions(for: context, in: Catalog()).first?.insertion == expected)
        }
    }
}

struct EditorSettingsTests {
    @Test func readsWhatWasSaved() throws {
        let defaults = try #require(UserDefaults(suiteName: "editor-settings-\(UUID().uuidString)"))
        #expect(EditorSettings(defaults) == .standard)
        defaults.set(15.0, forKey: EditorSettings.Key.fontSize)
        defaults.set(false, forKey: EditorSettings.Key.wraps)
        defaults.set("lower", forKey: EditorSettings.Key.keywordCase)
        let settings = EditorSettings(defaults)
        #expect(settings.fontSize == 15 && !settings.wraps && settings.keywordCase == .lower)
        #expect(settings.formatting.keywordCase == .lower)
        defaults.set(40, forKey: EditorSettings.Key.zoom)
        #expect(EditorSettings(defaults).zoom == EditorSettings.zooms.upperBound)
        #expect(EditorSettings(defaults).editorFontSize == 15 + Double(EditorSettings.zooms.upperBound))
    }
}

struct EditorThemeTests {
    @Test func offersThemesForEachAppearance() throws {
        #expect(Set(EditorTheme.all.map(\.id)).count == EditorTheme.all.count)
        #expect(EditorTheme.choices(dark: true).allSatisfy { $0 == .standard || $0.isDark })
        #expect(EditorTheme.choices(dark: false).contains { $0.id == "catppuccin-latte" })
        #expect(EditorTheme.named("missing") == .standard)
        let colours = EditorTheme.all.dropFirst().flatMap { [$0.background, $0.text, $0.sidebar, $0.surface, $0.muted, $0.accent].map { $0 ?? "missing" } + [$0.keyword, $0.string, $0.number, $0.comment, $0.identifier, $0.parameter] }
        #expect(colours.allSatisfy { $0.wholeMatch(of: /#[0-9a-f]{6}/) != nil })

        let defaults = try #require(UserDefaults(suiteName: "editor-theme-\(UUID().uuidString)"))
        defaults.set("nord", forKey: EditorSettings.Key.darkTheme)
        #expect(EditorSettings(defaults).theme(dark: true).name == "Nord")
        #expect(EditorSettings(defaults).theme(dark: false) == .standard)
    }
}
