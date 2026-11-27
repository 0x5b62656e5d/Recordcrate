import Foundation
import Testing
@testable import RecordcrateKit

struct SQLFormatterTests {
    private func format(_ text: String, _ dialect: Dialect = .postgres) -> String {
        SQLFormatter(lexer: SQLLexer(dialect: dialect)).format(text)
    }

    @Test func keepsShortClausesOnOneLine() {
        #expect(format("select id,name from users u left join orders o on o.user_id=u.id where u.id>=3 and name like 'a%' order by id desc limit 10") == """
            SELECT id, name
            FROM users u
            LEFT JOIN orders o ON o.user_id = u.id
            WHERE u.id >= 3 AND name LIKE 'a%'
            ORDER BY id DESC
            LIMIT 10
            """)
    }

    @Test func breaksLongClauses() {
        #expect(format("select customer_identifier, customer_first_name, customer_last_name, customer_email_address from customers where country_code = 'DE' and created_at between '2026-01-01' and '2026-02-01' or is_important_customer") == """
            SELECT
                customer_identifier,
                customer_first_name,
                customer_last_name,
                customer_email_address
            FROM customers
            WHERE
                country_code = 'DE'
                AND created_at BETWEEN '2026-01-01' AND '2026-02-01'
                OR is_important_customer
            """)
    }

    @Test func indentsSubqueriesAndCommonTables() {
        #expect(format("with recent as (select * from orders where created_at > now() - interval '1 day'), big as (select id from recent) select count(*) from big where id in (select order_id from order_items where quantity > 100 and product_id is not null)") == """
            WITH recent AS (
                SELECT *
                FROM orders
                WHERE created_at > now() - interval '1 day'
            ),
            big AS (
                SELECT id
                FROM recent
            )
            SELECT count(*)
            FROM big
            WHERE
                id IN (
                    SELECT order_id
                    FROM order_items
                    WHERE quantity > 100 AND product_id IS NOT NULL
                )
            """)
    }

    @Test func formatsWrites() {
        #expect(format("insert into t (a, b) values (1, -2), (3, 4) on conflict do update set a = excluded.a returning *") == """
            INSERT INTO t (a, b)
            VALUES (1, -2), (3, 4)
            ON CONFLICT DO UPDATE SET a = excluded.a
            RETURNING *
            """)
        #expect(format("update t set a=1,b=b+1 where id=2") == "UPDATE t\nSET a = 1, b = b + 1\nWHERE id = 2")
        #expect(format("delete from t where id=2") == "DELETE FROM t\nWHERE id = 2")
    }

    @Test func expandsTableDefinitions() {
        #expect(format("create table t (id int primary key, price numeric(10,2) default 0)") == """
            CREATE TABLE t (
                id int PRIMARY KEY,
                price numeric(10, 2) DEFAULT 0
            )
            """)
    }

    @Test func breaksLongCases() {
        #expect(format("select case when status_code_of_order = 1 then 'waiting for payment' when status_code_of_order = 2 then 'sent' else 'x' end as state from orders") == """
            SELECT
                CASE
                    WHEN status_code_of_order = 1 THEN 'waiting for payment'
                    WHEN status_code_of_order = 2 THEN 'sent'
                    ELSE 'x'
                END AS state
            FROM orders
            """)
    }

    @Test func keepsComments() {
        #expect(format("-- top\nselect a, -- first\n  b /* second */\n  -- about c\n  , c from t -- end") == """
            -- top
            SELECT
                a, -- first
                b /* second */
                -- about c
                ,
                c
            FROM t -- end
            """)
    }

    @Test func leavesRoutinesAlone() {
        let procedure = "create procedure p as begin select 1; select 2 end\nGO\nselect  1"
        #expect(format(procedure, .tsql) == "create procedure p as begin select 1; select 2 end\nGO\nSELECT 1")
        #expect(format("db.users.find({a:1})", .mongo) == "db.users.find({a:1})")
    }

    @Test func keepsCaseWhereItMatters() {
        #expect(format("select key, value from t") == "SELECT key, value\nFROM t")
        #expect(format("select t.order, end from t where left(a,1)='x'", .clickhouse) == "SELECT t.order, end\nFROM t\nWHERE left(a, 1) = 'x'")
    }

    @Test(arguments: [
        ("select a::numeric(10,2), b->>'x', arr[1:2], '{}'::jsonb @> c, -1, 1 - -1, a -1 from t x where e'\\'' = $1", Dialect.postgres),
        ("select @@version, @x := 1, `a b`, count (*), concat(a,\"it's\") from t # done", .mysql),
        ("select top 5 [a b], @p, @@rowcount, N'é' from dbo..t cross apply f(x) y where a is distinct from b", .tsql),
        ("select x -> x+1, {p:UInt8}, a.1 from t left any join u using (id) prewhere offset > 1", .clickhouse),
        ("select * from \"t\" where b = {'a': 1} and c in ['x', <<1>>]", .partiql),
        ("select extract(year from d), trim(both 'x' from y), x filter (where y) over (partition by a order by b) from t union all values (1)", .postgres),
    ]) func onlyChangesWhitespaceAndCase(_ text: String, _ dialect: Dialect) {
        func words(_ text: String) -> [String] {
            SQLLexer(dialect: dialect).tokens(in: text).map { (text as NSString).substring(with: $0.range).uppercased() }
        }
        let formatted = format(text, dialect)
        #expect(words(formatted) == words(text))
        #expect(format(formatted, dialect) == formatted)
    }

    @Test func followsTheOptions() {
        let lower = SQLFormatter(lexer: SQLLexer(dialect: .postgres), options: .init(keywordCase: .lower))
        #expect(lower.format("SELECT a FROM t WHERE b IS NULL") == "select a\nfrom t\nwhere b is null")
        let typed = SQLFormatter(lexer: SQLLexer(dialect: .postgres), options: .init(keywordCase: .typed))
        #expect(typed.format("Select a From t") == "Select a\nFrom t")
        let narrow = SQLFormatter(lexer: SQLLexer(dialect: .postgres), options: .init(width: 20, indent: 2, tabs: true))
        #expect(narrow.format("select first_column, second_column from t") == "SELECT\n\tfirst_column,\n\tsecond_column\nFROM t")
    }
}
