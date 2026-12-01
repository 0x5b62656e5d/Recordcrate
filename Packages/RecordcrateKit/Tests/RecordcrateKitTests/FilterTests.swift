import RecordcrateKit
import Testing

struct FilterTests {
    private let name = Page.Column(name: "name", type: "text", kind: .text)
    private let age = Page.Column(name: "age", type: "integer", kind: .integer)

    private func sql(_ column: Page.Column, _ op: Filter.Operator, _ values: [String] = [], _ dialect: Dialect = .postgres) -> String? {
        Filter([.comparison(Filter.Comparison(column: column, op: op, values: values))]).expression(dialect)
    }

    @Test func emptyFilterHasNoExpression() {
        #expect(Filter().expression(.postgres) == nil)
    }

    @Test func comparesValues() {
        #expect(sql(age, .equal, ["3"]) == #""age" = 3"#)
        #expect(sql(age, .notEqual, ["3"]) == #""age" <> 3"#)
        #expect(sql(age, .less, ["3"]) == #""age" < 3"#)
        #expect(sql(age, .lessOrEqual, ["3"]) == #""age" <= 3"#)
        #expect(sql(age, .greater, ["3"]) == #""age" > 3"#)
        #expect(sql(age, .greaterOrEqual, ["-3.5"]) == #""age" >= -3.5"#)
        #expect(sql(age, .between, ["3", "9"]) == #""age" BETWEEN 3 AND 9"#)
        #expect(sql(age, .anyOf, ["3", "9"]) == #""age" IN (3, 9)"#)
        #expect(sql(age, .isNull) == #""age" IS NULL"#)
        #expect(sql(name, .isNotNull, [], .mysql) == "`name` IS NOT NULL")
    }

    @Test func quotesValues() {
        #expect(sql(name, .equal, ["it's"]) == #""name" = 'it''s'"#)
        #expect(sql(age, .equal, ["1 OR 1=1"]) == #""age" = '1 OR 1=1'"#)
        #expect(sql(name, .equal, ["é"], .tsql) == "[name] = N'é'")
        #expect(sql(name, .equal, ["e"], .tsql) == "[name] = 'e'")
    }

    @Test func writesBooleansPerDialect() {
        let column = Page.Column(name: "on", type: "bit", kind: .boolean)
        #expect(sql(column, .equal, ["true"]) == #""on" = true"#)
        #expect(sql(column, .equal, ["true"], .tsql) == "[on] = 1")
        #expect(sql(column, .notEqual, ["false"], .tsql) == "[on] <> 0")
    }

    @Test func matchesTextPerDialect() {
        #expect(sql(name, .contains, ["a"]) == #""name" ILIKE '%a%'"#)
        #expect(sql(age, .begins, ["1"]) == #""age"::text ILIKE '1%'"#)
        #expect(sql(name, .notContains, ["a"], .mysql) == "`name` NOT LIKE '%a%'")
        #expect(sql(name, .ends, ["a"], .clickhouse) == "toString(`name`) ILIKE '%a'")
        #expect(sql(name, .begins, ["a"], .partiql) == #"begins_with("name", 'a')"#)
        #expect(sql(name, .notContains, ["a"], .partiql) == #"NOT contains("name", 'a')"#)
    }

    @Test func matchesOracleTextIgnoringCase() {
        let document = Page.Column(name: "DOC", type: "JSON", kind: .json)
        #expect(sql(name, .contains, ["A"], .oracle) == #"LOWER("name") LIKE LOWER('%A%')"#)
        #expect(sql(age, .begins, ["1"], .oracle) == #"LOWER(TO_CHAR("age")) LIKE LOWER('1%')"#)
        #expect(sql(name, .notContains, ["5%"], .oracle) == #"LOWER("name") NOT LIKE LOWER('%5\%%') ESCAPE '\'"#)
        #expect(sql(document, .contains, ["k"], .oracle) == #"LOWER(JSON_SERIALIZE("DOC")) LIKE LOWER('%k%')"#)
        #expect(sql(age, .between, ["3", "9"], .oracle) == #""age" BETWEEN 3 AND 9"#)
    }

    @Test func escapesWildcards() {
        #expect(sql(name, .contains, ["5%_"]) == #""name" ILIKE '%5\%\_%'"#)
        #expect(sql(name, .contains, ["5%"], .mysql) == #"`name` LIKE '%5\\%%'"#)
        #expect(sql(name, .contains, ["5%"], .sqlite) == #""name" LIKE '%5\%%' ESCAPE '\'"#)
        #expect(sql(name, .contains, ["[a]"], .tsql) == #"[name] LIKE '%\[a]%' ESCAPE '\'"#)
    }

    @Test func dynamoTreatsMissingAsNull() {
        #expect(sql(name, .isNull, [], .partiql) == #"("name" IS MISSING OR "name" IS NULL)"#)
        #expect(sql(name, .anyOf, ["a", "b"], .partiql) == #""name" IN ['a', 'b']"#)
    }

    @Test func writesMongoDocuments() {
        let id = Page.Column(name: "_id", type: "objectId", kind: .text)
        let date = Page.Column(name: "at", type: "date | null", kind: .timestamp)
        let tags = Page.Column(name: "tags", type: "array", kind: .json)
        #expect(sql(age, .greaterOrEqual, ["3"], .mongo) == "{ age: { $gte: 3 } }")
        #expect(sql(age, .between, ["3", "9"], .mongo) == "{ age: { $gte: 3, $lte: 9 } }")
        #expect(sql(id, .equal, ["ab"], .mongo) == #"{ _id: ObjectId("ab") }"#)
        #expect(sql(date, .less, ["2026-01-01"], .mongo) == #"{ at: { $lt: ISODate("2026-01-01") } }"#)
        #expect(sql(name, .contains, ["a.b"], .mongo) == #"{ name: { $regex: "a\\.b", $options: "i" } }"#)
        #expect(sql(name, .notContains, ["a"], .mongo) == #"{ name: { $not: { $regex: "a", $options: "i" } } }"#)
        #expect(sql(tags, .equal, ["new"], .mongo) == #"{ tags: "new" }"#)
        #expect(sql(tags, .equal, [#"["new"]"#], .mongo) == #"{ tags: ["new"] }"#)
    }

    @Test func joinsConditions() {
        let adult = Filter.Condition.comparison(Filter.Comparison(column: age, op: .greaterOrEqual, values: ["18"]))
        #expect(Filter([.expression("a OR b")]).expression(.postgres) == "a OR b")
        #expect(Filter([adult, .expression("a OR b")]).expression(.postgres) == "\"age\" >= 18 AND (a OR b\n)")
        #expect(Filter([adult, adult], matchesAny: true).expression(.postgres) == #""age" >= 18 OR "age" >= 18"#)
        #expect(Filter([adult, .expression("{ a: 1 }")], matchesAny: true).expression(.mongo) == "{ $or: [{ age: { $gte: 18 } }, { a: 1 }] }")
    }

    @Test func writesConsoleQueries() {
        let status = Page.Column(name: "status", type: "keyword", kind: .text)
        let active = Page.Column(name: "active", type: "boolean", kind: .boolean)
        let tags = Page.Column(name: "tags", type: "object", kind: .json)
        #expect(sql(status, .equal, ["on"], .console) == #"{"term": {"status": "on"}}"#)
        #expect(sql(name, .equal, ["Ada L"], .console) == #"{"match_phrase": {"name": "Ada L"}}"#)
        #expect(sql(active, .notEqual, ["true"], .console) == #"{"bool": {"must_not": [{"term": {"active": true}}]}}"#)
        #expect(sql(age, .less, ["3"], .console) == #"{"range": {"age": {"lt": 3}}}"#)
        #expect(sql(age, .between, ["3", "x"], .console) == #"{"range": {"age": {"gte": 3, "lte": "x"}}}"#)
        #expect(sql(status, .anyOf, ["a", "b"], .console) == #"{"terms": {"status": ["a", "b"]}}"#)
        #expect(sql(name, .anyOf, ["a", "b"], .console) == #"{"bool": {"should": [{"match_phrase": {"name": "a"}}, {"match_phrase": {"name": "b"}}], "minimum_should_match": 1}}"#)
        #expect(sql(status, .contains, ["a*b?"], .console) == #"{"wildcard": {"status": {"value": "*a\\*b\\?*", "case_insensitive": true}}}"#)
        #expect(sql(status, .notContains, ["a"], .console) == #"{"bool": {"must_not": [{"wildcard": {"status": {"value": "*a*", "case_insensitive": true}}}]}}"#)
        #expect(sql(status, .begins, [#"a\"#], .console) == #"{"wildcard": {"status": {"value": "a\\\\*", "case_insensitive": true}}}"#)
        #expect(sql(status, .ends, ["a"], .console) == #"{"wildcard": {"status": {"value": "*a", "case_insensitive": true}}}"#)
        #expect(sql(status, .isNull, [], .console) == #"{"bool": {"must_not": [{"exists": {"field": "status"}}]}}"#)
        #expect(sql(status, .isNotNull, [], .console) == #"{"exists": {"field": "status"}}"#)
        #expect(Filter.Operator.available(for: tags, dialect: .console) == [.isNull, .isNotNull])
        #expect(Filter.Operator.available(for: active, dialect: .console) == [.equal, .notEqual, .isNull, .isNotNull])
    }

    @Test func joinsConsoleQueries() {
        let adult = Filter.Condition.comparison(Filter.Comparison(column: age, op: .greaterOrEqual, values: ["18"]))
        #expect(Filter([.expression("status:active AND age:>30")]).expression(.console) == "status:active AND age:>30")
        #expect(Filter([adult, .expression("a:1")]).expression(.console) == #"{"bool": {"filter": [{"range": {"age": {"gte": 18}}}, {"query_string": {"query": "a:1"}}]}}"#)
        #expect(Filter([adult, .expression(#"{"term": {"a": 1}}"#)], matchesAny: true).expression(.console) == #"{"bool": {"should": [{"range": {"age": {"gte": 18}}}, {"term": {"a": 1}}], "minimum_should_match": 1}}"#)
    }

    @Test func offersOperatorsByKind() {
        let data = Page.Column(name: "d", type: "bytea", kind: .bytes)
        #expect(Filter.Operator.available(for: data, dialect: .postgres) == [.isNull, .isNotNull])
        #expect(!Filter.Operator.available(for: age, dialect: .postgres).contains(.contains))
        #expect(!Filter.Operator.available(for: name, dialect: .partiql).contains(.ends))
    }
}
