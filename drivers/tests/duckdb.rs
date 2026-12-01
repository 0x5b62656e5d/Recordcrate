use drivers::handler::{self, State};
use duckdb::Connection;
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

const SETUP_SQL: &str = r#"
CREATE TABLE items (id INTEGER PRIMARY KEY, name VARCHAR);
INSERT INTO items SELECT i, 'item ' || i FROM range(1, 26) t(i);
CREATE VIEW items_view AS SELECT * FROM items;
CREATE TABLE "weird ""name""" ("odd ""col""" INTEGER, "select" VARCHAR);
INSERT INTO "weird ""name""" VALUES (2, 'two'), (1, 'one');
CREATE SCHEMA other;
CREATE TABLE other.things (id INTEGER, label VARCHAR);
INSERT INTO other.things VALUES (7, 'seven');
CREATE TYPE mood AS ENUM ('happy', 'sad');
CREATE SEQUENCE ticket START 5;
CREATE MACRO twice(x) AS x * 2;
CREATE MACRO area(w, h) AS w * h, (s) AS s * s;
CREATE MACRO evens(n) AS TABLE SELECT range AS even FROM range(0, n, 2);
CREATE TABLE types (
    id INTEGER,
    flag BOOLEAN,
    tiny TINYINT,
    small SMALLINT,
    big BIGINT,
    huge HUGEINT,
    unsigned UHUGEINT,
    byte UTINYINT,
    price DECIMAL(10, 2),
    wide DECIMAL(38, 4),
    ratio FLOAT,
    whole DOUBLE,
    day DATE,
    moment TIME,
    zoned_moment TIMETZ,
    stamp TIMESTAMP,
    zoned TIMESTAMPTZ,
    fine TIMESTAMP_NS,
    span INTERVAL,
    data BLOB,
    uid UUID,
    doc JSON,
    note VARCHAR,
    numbers INTEGER[],
    words VARCHAR[],
    triple INTEGER[3],
    pair STRUCT(a INTEGER, "b c" VARCHAR),
    lookup MAP(VARCHAR, INTEGER),
    either UNION(num INTEGER, str VARCHAR),
    feeling mood,
    bits BIT,
    giant BIGNUM
);
INSERT INTO types VALUES
    (1, true, -8, 300, 9007199254740993, 170141183460469231731687303715884105727,
     340282366920938463463374607431768211455, 255, 12.50, 1234567890123456789012345678901234.5678,
     1.5, 1e20, '2026-11-10', '10:00:12.5', '10:00:12+02', '2026-11-10 10:00:12.123456',
     '2026-11-10 10:00:12+02', '2026-11-10 10:00:12.123456789',
     INTERVAL '1 year 2 months 3 days 04:05:06.789', '\xDE\xAD\xBE\xEF'::BLOB,
     'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '{"a": 1}', 'it''s', [1, 2, NULL],
     ['a', 'b c', 'it''s', NULL, ''], [1, 2, 3], {'a': 1, 'b c': 'x, y'}, MAP {'k': 1, 'k2': NULL},
     union_value(str := 'hi'), 'sad', '10101'::BIT, -123456789012345678901234567890),
    (2, false, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, -0.25, '-0044-03-15', NULL,
     NULL, 'infinity', NULL, NULL, INTERVAL '-25 hours', ''::BLOB, NULL, NULL, '', [], NULL, NULL,
     NULL, MAP {}, union_value(num := 3), NULL, NULL, 0);
"#;

struct Scratch {
    _directory: Directory,
    path: PathBuf,
}

struct Directory {
    path: PathBuf,
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn random_id() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

fn scratch() -> Scratch {
    let directory: PathBuf =
        std::env::temp_dir().join(format!("recordcrate-duckdb-{}", random_id()));
    std::fs::create_dir_all(&directory).expect("create scratch directory");
    let path: PathBuf = directory.join("shop.duckdb");
    let connection: Connection = Connection::open(&path).expect("create scratch file");
    connection.execute_batch(SETUP_SQL).expect("setup");
    drop(connection);

    Scratch {
        _directory: Directory { path: directory },
        path,
    }
}

fn prepare(scratch: &Scratch, sql: &str) {
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(sql)
        .expect("prepare scratch file");
}

async fn call(state: &State, method: &str, params: Value) -> Result<Value, String> {
    match Box::pin(handler::handle(
        Arc::clone(state),
        method.to_string(),
        Some(params),
    ))
    .await
    {
        Some(Ok(value)) => Ok(value),
        Some(Err(err)) => Err(err.to_string()),
        None => panic!("unknown method {}", method),
    }
}

fn browse(object: &str, extra: Value) -> Value {
    let mut params: Value = json!({
        "database": "shop",
        "schema": "main",
        "object": object,
        "sort": [],
        "filter": null,
        "limit": 50,
        "page": null,
    });
    for (key, value) in extra.as_object().expect("object") {
        params[key] = value.clone();
    }

    params
}

fn column(page: &Value, row: usize, name: &str) -> Value {
    let index: usize = page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .position(|column| column["name"] == name)
        .expect("column exists");

    page["rows"][row][index].clone()
}

fn kind(page: &Value, name: &str) -> String {
    page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .find(|column| column["name"] == name)
        .expect("column exists")["kind"]
        .as_str()
        .expect("kind")
        .to_string()
}

async fn connect(scratch: &Scratch, read_only: bool) -> Result<State, String> {
    let state: State = State::default();
    let result: Value = call(
        &state,
        "connect",
        json!({ "engine": "duckdb", "path": scratch.path.to_str().unwrap(), "read_only": read_only }),
    )
    .await?;
    assert!(result["server"].as_str().unwrap().starts_with("DuckDB "));
    assert_eq!(result["database"], "shop");

    Ok(state)
}

async fn connected(scratch: &Scratch) -> State {
    connect(scratch, false).await.expect("connect")
}

async fn execute(
    state: &State,
    query_id: &str,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": "shop",
            "session": "a",
            "query_id": query_id,
            "statement": statement,
            "limit": limit,
        }),
    )
    .await
}

async fn rows(state: &State, object: &str, sort: &str) -> Value {
    call(
        state,
        "browse",
        browse(
            object,
            json!({ "sort": [{ "column": sort, "descending": false }] }),
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn missing_file() {
    let scratch: Scratch = scratch();
    let state: State = State::default();
    let path: PathBuf = scratch.path.with_file_name("missing.duckdb");
    let err: String = call(
        &state,
        "connect",
        json!({ "engine": "duckdb", "path": path.to_str().unwrap() }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, format!("No such file: {}", path.to_str().unwrap()));
    assert!(!path.exists());

    let err: String = call(&state, "connect", json!({ "engine": "duckdb" }))
        .await
        .unwrap_err();
    assert_eq!(err, "Missing path");
}

#[tokio::test]
async fn catalog() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let databases: Value = call(&state, "databases", json!({})).await.unwrap();
    assert_eq!(databases, json!([{ "name": "shop" }]));

    let other: PathBuf = scratch.path.with_file_name("extra.duckdb");
    let attach: String = format!(
        "ATTACH '{}' AS extra; CREATE TABLE extra.main.notes (id INTEGER)",
        other.to_str().unwrap()
    );
    execute(&state, "attach", &attach, 10).await.unwrap();
    let databases: Value = call(&state, "databases", json!({})).await.unwrap();
    assert_eq!(databases, json!([{ "name": "extra" }, { "name": "shop" }]));
    let objects: Value = call(
        &state,
        "objects",
        json!({ "database": "extra", "schema": "main" }),
    )
    .await
    .unwrap();
    assert_eq!(objects, json!([{ "name": "notes", "kind": "table" }]));

    let schemas: Value = call(&state, "schemas", json!({ "database": "shop" }))
        .await
        .unwrap();
    assert_eq!(schemas, json!([{ "name": "main" }, { "name": "other" }]));

    let objects: Value = call(
        &state,
        "objects",
        json!({ "database": "shop", "schema": "main" }),
    )
    .await
    .unwrap();
    assert_eq!(
        objects,
        json!([
            { "name": "items", "kind": "table" },
            { "name": "types", "kind": "table" },
            { "name": "weird \"name\"", "kind": "table" },
            { "name": "items_view", "kind": "view" },
            { "name": "area", "kind": "function", "signature": "s" },
            { "name": "area", "kind": "function", "signature": "w, h" },
            { "name": "evens", "kind": "function", "signature": "n" },
            { "name": "twice", "kind": "function", "signature": "x" },
            { "name": "ticket", "kind": "sequence" },
            { "name": "mood", "kind": "type" },
        ])
    );

    let objects: Value = call(
        &state,
        "objects",
        json!({ "database": "shop", "schema": "other" }),
    )
    .await
    .unwrap();
    assert_eq!(objects, json!([{ "name": "things", "kind": "table" }]));
}

#[tokio::test]
async fn paging_and_sorting() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;
    let ascending: Value =
        json!({ "sort": [{ "column": "id", "descending": false }], "limit": 10 });

    let first: Value = call(&state, "browse", browse("items", ascending.clone()))
        .await
        .unwrap();
    assert_eq!(first["rows"].as_array().unwrap().len(), 10);
    assert_eq!(first["rows"][0], json!(["1", "item 1"]));
    assert_eq!(first["next_page"], "10");
    assert_eq!(first["total"], json!({ "count": 25, "exact": true }));
    assert_eq!(
        first["columns"][0],
        json!({
            "name": "id",
            "type": "INTEGER",
            "kind": "integer",
            "nullable": false,
            "default": null,
            "values": null,
            "references": null,
        })
    );
    assert_eq!(first["primary_key"], json!(["id"]));

    let mut extra: Value = ascending.clone();
    extra["page"] = first["next_page"].clone();
    let second: Value = call(&state, "browse", browse("items", extra))
        .await
        .unwrap();
    assert_eq!(second["rows"][0][0], "11");
    assert_eq!(second["next_page"], "20");

    let mut extra: Value = ascending.clone();
    extra["page"] = second["next_page"].clone();
    let last: Value = call(&state, "browse", browse("items", extra))
        .await
        .unwrap();
    assert_eq!(last["rows"].as_array().unwrap().len(), 5);
    assert_eq!(last["rows"][4][0], "25");
    assert_eq!(last["next_page"], Value::Null);

    let descending: Value = call(
        &state,
        "browse",
        browse(
            "items",
            json!({ "sort": [{ "column": "id", "descending": true }] }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(descending["rows"][0][0], "25");

    let err: String = call(
        &state,
        "browse",
        browse(
            "items",
            json!({ "sort": [{ "column": "rowid", "descending": false }] }),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Unknown sort column: rowid");

    let err: String = call(&state, "browse", browse("missing", json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, "No such table: missing");

    let view: Value = call(
        &state,
        "browse",
        browse("items_view", json!({ "limit": 3 })),
    )
    .await
    .unwrap();
    assert_eq!(view["rows"].as_array().unwrap().len(), 3);
    assert_eq!(view["primary_key"], json!([]));
    assert_eq!(view["total"], json!({ "count": 25, "exact": true }));

    let other: Value = call(
        &state,
        "browse",
        browse("things", json!({ "schema": "other" })),
    )
    .await
    .unwrap();
    assert_eq!(other["rows"], json!([["7", "seven"]]));
}

#[tokio::test]
async fn quoting_and_filters() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let weird: Value = call(
        &state,
        "browse",
        browse(
            "weird \"name\"",
            json!({ "sort": [{ "column": "odd \"col\"", "descending": true }] }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(weird["rows"], json!([["2", "two"], ["1", "one"]]));
    assert_eq!(weird["columns"][1]["name"], "select");

    let filtered: Value = call(
        &state,
        "browse",
        browse(
            "items",
            json!({ "filter": "id > 20 AND name LIKE 'item%' -- trailing", "limit": 3 }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(filtered["rows"].as_array().unwrap().len(), 3);
    assert_eq!(filtered["total"]["count"], 5);

    let quoted: Value = call(
        &state,
        "browse",
        browse(
            "items",
            json!({ "filter": "name <> 'a;b' AND name <> $$c;d$$" }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(quoted["total"]["count"], 25);

    for filter in [
        "1 = 1); DROP TABLE items; SELECT (1",
        "$$x$$ = $$x$$); DROP TABLE items; --",
        "[']'; DROP TABLE items; SELECT '['] IS NOT NULL",
    ] {
        let err: String = call(
            &state,
            "browse",
            browse("items", json!({ "filter": filter })),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err, "The filter can't end the statement and start another",
            "{}",
            filter
        );
    }
    let still: Value = rows(&state, "items", "id").await;
    assert_eq!(still["total"]["count"], 25);
}

#[tokio::test]
async fn type_matrix() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let types: Value = call(
        &state,
        "browse",
        browse(
            "types",
            json!({ "sort": [{ "column": "id", "descending": false }] }),
        ),
    )
    .await
    .unwrap();
    let expected: [(&str, &str, &str, Value, Value); 31] = [
        ("flag", "BOOLEAN", "boolean", json!("true"), json!("false")),
        ("tiny", "TINYINT", "integer", json!("-8"), Value::Null),
        ("small", "SMALLINT", "integer", json!("300"), Value::Null),
        (
            "big",
            "BIGINT",
            "integer",
            json!("9007199254740993"),
            Value::Null,
        ),
        (
            "huge",
            "HUGEINT",
            "integer",
            json!("170141183460469231731687303715884105727"),
            Value::Null,
        ),
        (
            "unsigned",
            "UHUGEINT",
            "integer",
            json!("340282366920938463463374607431768211455"),
            Value::Null,
        ),
        ("byte", "UTINYINT", "integer", json!("255"), Value::Null),
        (
            "price",
            "DECIMAL(10,2)",
            "decimal",
            json!("12.50"),
            Value::Null,
        ),
        (
            "wide",
            "DECIMAL(38,4)",
            "decimal",
            json!("1234567890123456789012345678901234.5678"),
            Value::Null,
        ),
        ("ratio", "FLOAT", "float", json!("1.5"), Value::Null),
        ("whole", "DOUBLE", "float", json!("1e+20"), json!("-0.25")),
        (
            "day",
            "DATE",
            "date",
            json!("2026-11-10"),
            json!("0045-03-15 (BC)"),
        ),
        ("moment", "TIME", "time", json!("10:00:12.5"), Value::Null),
        (
            "zoned_moment",
            "TIME WITH TIME ZONE",
            "time",
            json!("10:00:12"),
            Value::Null,
        ),
        (
            "stamp",
            "TIMESTAMP",
            "timestamp",
            json!("2026-11-10 10:00:12.123456"),
            json!("infinity"),
        ),
        (
            "zoned",
            "TIMESTAMP WITH TIME ZONE",
            "timestamp",
            json!("2026-11-10 08:00:12+00"),
            Value::Null,
        ),
        (
            "fine",
            "TIMESTAMP_NS",
            "timestamp",
            json!("2026-11-10 10:00:12.123456789"),
            Value::Null,
        ),
        (
            "span",
            "INTERVAL",
            "other",
            json!("1 year 2 months 3 days 04:05:06.789"),
            json!("-25:00:00"),
        ),
        ("data", "BLOB", "bytes", json!("\\xdeadbeef"), json!("\\x")),
        (
            "uid",
            "UUID",
            "uuid",
            json!("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
            Value::Null,
        ),
        ("doc", "JSON", "json", json!("{\"a\": 1}"), Value::Null),
        ("note", "VARCHAR", "text", json!("it's"), json!("")),
        (
            "numbers",
            "INTEGER[]",
            "other",
            json!("[1, 2, NULL]"),
            json!("[]"),
        ),
        (
            "words",
            "VARCHAR[]",
            "other",
            json!("[a, b c, 'it\\'s', NULL, '']"),
            Value::Null,
        ),
        (
            "triple",
            "INTEGER[3]",
            "other",
            json!("[1, 2, 3]"),
            Value::Null,
        ),
        (
            "pair",
            "STRUCT(a INTEGER, \"b c\" VARCHAR)",
            "other",
            json!("{'a': 1, 'b c': 'x, y'}"),
            Value::Null,
        ),
        (
            "lookup",
            "MAP(VARCHAR, INTEGER)",
            "other",
            json!("{k=1, k2=NULL}"),
            json!("{}"),
        ),
        (
            "either",
            "UNION(num INTEGER, str VARCHAR)",
            "other",
            json!("hi"),
            json!("3"),
        ),
        (
            "feeling",
            "ENUM('happy', 'sad')",
            "text",
            json!("sad"),
            Value::Null,
        ),
        ("bits", "BIT", "other", json!("10101"), Value::Null),
        (
            "giant",
            "BIGNUM",
            "integer",
            json!("-123456789012345678901234567890"),
            json!("0"),
        ),
    ];
    let feeling: &Value = types["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|column| column["name"] == "feeling")
        .unwrap();
    assert_eq!(feeling["values"], json!(["happy", "sad"]));
    let names: Vec<&str> = expected.iter().map(|(name, ..)| *name).collect();
    let listed: String = names
        .iter()
        .map(|name| format!("\"{}\"", name))
        .collect::<Vec<String>>()
        .join(", ");
    let queried: Value = execute(
        &state,
        "types",
        &format!("SELECT {} FROM types ORDER BY id", listed),
        10,
    )
    .await
    .unwrap();
    let rendered: Value = execute(
        &state,
        "rendered",
        &format!(
            "SELECT CAST(COLUMNS(*) AS VARCHAR) FROM (SELECT {} FROM types ORDER BY id)",
            listed
        ),
        10,
    )
    .await
    .unwrap();
    let lossy: [&str; 2] = ["data", "zoned_moment"];
    for (position, (name, r#type, expected_kind, first, second)) in expected.into_iter().enumerate()
    {
        let described: &Value = &types["columns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|column| column["name"] == name)
            .cloned()
            .unwrap();
        assert_eq!(described["type"], r#type, "type of {}", name);
        assert_eq!(kind(&types, name), expected_kind, "kind of {}", name);
        assert_eq!(column(&types, 0, name), first, "row 1 {}", name);
        assert_eq!(column(&types, 1, name), second, "row 2 {}", name);

        let query_type: &str = if name == "feeling" { "ENUM" } else { r#type };
        assert_eq!(
            queried["columns"][position]["type"], query_type,
            "query type of {}",
            name
        );
        assert_eq!(
            queried["columns"][position]["kind"], expected_kind,
            "query kind of {}",
            name
        );
        assert_eq!(queried["rows"][0][position], first, "query row 1 {}", name);
        assert_eq!(queried["rows"][1][position], second, "query row 2 {}", name);
        if !lossy.contains(&name) {
            assert_eq!(
                rendered["rows"][0][position], first,
                "server row 1 {}",
                name
            );
            assert_eq!(
                rendered["rows"][1][position], second,
                "server row 2 {}",
                name
            );
        }
    }
}

#[tokio::test]
async fn execute_statements() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let select: Value = execute(
        &state,
        "q1",
        "SELECT id, flag, data, price, whole, id * 2 AS twice FROM types ORDER BY id",
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        select["columns"],
        json!([
            { "name": "id", "type": "INTEGER", "kind": "integer" },
            { "name": "flag", "type": "BOOLEAN", "kind": "boolean" },
            { "name": "data", "type": "BLOB", "kind": "bytes" },
            { "name": "price", "type": "DECIMAL(10,2)", "kind": "decimal" },
            { "name": "whole", "type": "DOUBLE", "kind": "float" },
            { "name": "twice", "type": "INTEGER", "kind": "integer" },
        ])
    );
    assert_eq!(
        select["rows"],
        json!([
            ["1", "true", "\\xdeadbeef", "12.50", "1e+20", "2"],
            ["2", "false", "\\x", null, "-0.25", "4"],
        ])
    );
    assert_eq!(select["affected"], Value::Null);
    assert_eq!(select["truncated"], false);
    assert_eq!(select["more"], false);

    let created: Value = execute(&state, "q2", "CREATE TABLE scratch (id INTEGER)", 10)
        .await
        .unwrap();
    assert_eq!(
        created,
        json!({ "columns": [], "rows": [], "affected": null, "truncated": false, "more": false })
    );

    let cases: [(&str, Value); 6] = [
        ("INSERT INTO scratch SELECT id FROM items", json!(25)),
        ("UPDATE scratch SET id = id + 100 WHERE id > 20", json!(5)),
        ("/* tidy */ DELETE FROM scratch WHERE id < 3", json!(2)),
        ("CREATE INDEX scratch_id ON scratch (id)", Value::Null),
        ("CREATE TABLE copied AS SELECT * FROM scratch", Value::Null),
        ("SET threads = 2", Value::Null),
    ];
    for (statement, affected) in cases {
        let result: Value = execute(&state, "q3", statement, 10).await.unwrap();
        assert_eq!(result["affected"], affected, "{}", statement);
        assert_eq!(result["columns"], json!([]), "{}", statement);
    }

    let returning: Value = execute(
        &state,
        "q4",
        "INSERT INTO scratch VALUES (500), (501) RETURNING id",
        10,
    )
    .await
    .unwrap();
    assert_eq!(returning["rows"], json!([["500"], ["501"]]));
    assert_eq!(returning["affected"], Value::Null);

    let empty: Value = execute(&state, "q5", "SELECT id FROM scratch WHERE false", 10)
        .await
        .unwrap();
    assert_eq!(empty["columns"][0]["name"], "id");
    assert_eq!(empty["rows"], json!([]));

    let truncated: Value = execute(&state, "q6", "FROM items ORDER BY id", 10)
        .await
        .unwrap();
    assert_eq!(truncated["rows"].as_array().unwrap().len(), 10);
    assert_eq!(truncated["truncated"], true);

    let exact: Value = execute(&state, "q7", "SELECT id FROM items", 25)
        .await
        .unwrap();
    assert_eq!(exact["truncated"], false);

    let several: Value = execute(
        &state,
        "q8",
        "CREATE TABLE later (id INTEGER); INSERT INTO later VALUES (1); SELECT count(*) AS n FROM later",
        10,
    )
    .await
    .unwrap();
    assert_eq!(several["rows"], json!([["1"]]));

    let shown: Value = execute(&state, "q9", "DESCRIBE items", 10).await.unwrap();
    assert_eq!(shown["rows"][0][0], "id");

    let called: Value = execute(
        &state,
        "q10",
        "SELECT twice(21) AS t, area(3, 4) AS a, area(5) AS s",
        10,
    )
    .await
    .unwrap();
    assert_eq!(called["rows"], json!([["42", "12", "25"]]));

    let nothing: Value = execute(&state, "q12", "SELECT NULL AS nothing, [NULL] AS list", 10)
        .await
        .unwrap();
    assert_eq!(nothing["rows"], json!([[null, "[NULL]"]]));

    let err: String = execute(&state, "q11", "SELECT * FORM items", 10)
        .await
        .unwrap_err();
    assert!(err.contains("syntax error"), "{}", err);
}

#[tokio::test]
async fn execute_parquet_and_csv() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;
    let parquet: PathBuf = scratch.path.with_file_name("items.parquet");
    let csv: PathBuf = scratch.path.with_file_name("items.csv");

    let copied: Value = execute(
        &state,
        "copy",
        &format!(
            "COPY (SELECT id, name, id * 1.5 AS score FROM items ORDER BY id) TO '{}' (FORMAT parquet)",
            parquet.to_str().unwrap()
        ),
        10,
    )
    .await
    .unwrap();
    assert_eq!(copied["columns"], json!([]));
    assert!(parquet.exists());

    let read: Value = execute(
        &state,
        "read",
        &format!(
            "SELECT * FROM read_parquet('{}') WHERE id IN (1, 25) ORDER BY id",
            parquet.to_str().unwrap()
        ),
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        read["columns"],
        json!([
            { "name": "id", "type": "INTEGER", "kind": "integer" },
            { "name": "name", "type": "VARCHAR", "kind": "text" },
            { "name": "score", "type": "DECIMAL(12,1)", "kind": "decimal" },
        ])
    );
    assert_eq!(
        read["rows"],
        json!([["1", "item 1", "1.5"], ["25", "item 25", "37.5"]])
    );

    execute(
        &state,
        "csv",
        &format!("COPY items TO '{}' (HEADER)", csv.to_str().unwrap()),
        10,
    )
    .await
    .unwrap();
    let counted: Value = execute(
        &state,
        "count",
        &format!("SELECT count(*) AS n FROM '{}'", csv.to_str().unwrap()),
        10,
    )
    .await
    .unwrap();
    assert_eq!(counted["rows"], json!([["25"]]));
}

#[tokio::test]
async fn execute_cancel() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let running = tokio::spawn({
        let state: State = Arc::clone(&state);
        async move {
            execute(
                &state,
                "slow",
                "SELECT count(*) FROM range(100000000) a, range(100000000) b WHERE a.range + b.range < 0",
                10,
            )
            .await
        }
    });

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let started: std::time::Instant = std::time::Instant::now();
    let cancelled: Value = call(&state, "cancel", json!({ "query_id": "slow" }))
        .await
        .unwrap();
    assert_eq!(cancelled, json!({}));
    let err: String = running.await.unwrap().unwrap_err();
    assert_eq!(err, "Query cancelled");
    assert!(
        started.elapsed().as_secs() < 2,
        "took {:?}",
        started.elapsed()
    );

    let next: Value = execute(&state, "after", "SELECT 1 AS one", 10)
        .await
        .unwrap();
    assert_eq!(next["rows"], json!([["1"]]));

    let unknown: Value = call(&state, "cancel", json!({ "query_id": "slow" }))
        .await
        .unwrap();
    assert_eq!(unknown, json!({}));
}

async fn run_in(state: &State, session: &str, statement: &str) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": "shop",
            "session": session,
            "query_id": random_id(),
            "statement": statement,
            "limit": 100,
        }),
    )
    .await
}

#[tokio::test]
async fn sessions() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    run_in(&state, "a", "BEGIN").await.unwrap();
    run_in(&state, "a", "INSERT INTO items VALUES (100, 'pending')")
        .await
        .unwrap();
    run_in(&state, "a", "CREATE TEMP TABLE mine AS SELECT 1 AS x")
        .await
        .unwrap();
    let inside: Value = run_in(&state, "a", "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(inside["rows"], json!([["26"]]));
    let outside: Value = run_in(&state, "b", "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(outside["rows"], json!([["25"]]));
    let page: Value = rows(&state, "items", "id").await;
    assert_eq!(page["total"]["count"], 25);
    let err: String = run_in(&state, "b", "SELECT * FROM mine").await.unwrap_err();
    assert!(err.contains("mine"), "{}", err);

    run_in(&state, "a", "SELECT * FORM items")
        .await
        .unwrap_err();
    let aborted: String = run_in(&state, "a", "SELECT 1").await.unwrap_err();
    assert!(aborted.contains("aborted"), "{}", aborted);
    run_in(&state, "a", "ROLLBACK").await.unwrap();
    let after: Value = run_in(&state, "a", "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(after["rows"], json!([["25"]]));

    run_in(&state, "c", "BEGIN").await.unwrap();
    run_in(&state, "c", "DELETE FROM items").await.unwrap();
    run_in(&state, "c", "CREATE TABLE gone (id INTEGER)")
        .await
        .unwrap();
    call(&state, "end_session", json!({ "session": "c" }))
        .await
        .unwrap();
    let kept: Value = run_in(&state, "a", "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(kept["rows"], json!([["25"]]));
    let err: String = run_in(&state, "a", "SELECT * FROM gone").await.unwrap_err();
    assert!(err.contains("gone"), "{}", err);

    run_in(&state, "d", "USE shop.other").await.unwrap();
    let things: Value = run_in(&state, "d", "SELECT count(*) FROM things")
        .await
        .unwrap();
    assert_eq!(things["rows"], json!([["1"]]));
}

const EDITS_SQL: &str = r#"
CREATE TABLE edits (
    id INTEGER PRIMARY KEY,
    name VARCHAR NOT NULL,
    note VARCHAR,
    amount DECIMAL(10, 2),
    created TIMESTAMP DEFAULT TIMESTAMP '2026-01-01 00:00:00',
    tags VARCHAR[],
    data BLOB,
    feeling mood DEFAULT 'happy'
);
INSERT INTO edits (id, name, note, amount) VALUES (1, 'one', 'first', 1.5), (2, 'two', NULL, 2), (3, 'three', NULL, 3);
CREATE TABLE loose (a INTEGER, b VARCHAR, tags INTEGER[]);
INSERT INTO loose VALUES (1, 'x', [1, 2]), (1, 'x', [1, 2]), (2, NULL, NULL);
"#;

async fn apply(
    state: &State,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "apply",
        json!({
            "database": "shop",
            "schema": "main",
            "object": object,
            "preview": preview,
            "changes": changes,
        }),
    )
    .await
}

#[tokio::test]
async fn apply_changes() {
    let scratch: Scratch = scratch();
    prepare(&scratch, EDITS_SQL);
    let state: State = connected(&scratch).await;
    let first: Value = json!({
        "op": "update",
        "match": { "id": "1" },
        "values": { "name": "uno", "note": null, "amount": "2.5", "tags": "[a, b]", "data": "\\x00ff", "feeling": "sad" },
        "defaults": ["created"],
    });

    let preview: Value = apply(
        &state,
        "edits",
        json!([
            first,
            { "op": "insert", "match": null, "values": { "id": "4", "name": "four" }, "defaults": ["created", "feeling"] },
            { "op": "delete", "match": { "id": "3" }, "values": {}, "defaults": [] },
        ]),
        true,
    )
    .await
    .unwrap();
    assert_eq!(preview["affected"], Value::Null);
    assert_eq!(
        preview["statements"],
        json!([
            "UPDATE \"shop\".\"main\".\"edits\" SET \"name\" = 'uno', \"note\" = NULL, \"amount\" = 2.5, \"created\" = DEFAULT, \"tags\" = '[a, b]', \"data\" = from_hex('00ff'), \"feeling\" = 'sad' WHERE \"id\" = 1",
            "INSERT INTO \"shop\".\"main\".\"edits\" (\"id\", \"name\") VALUES (4, 'four')",
            "DELETE FROM \"shop\".\"main\".\"edits\" WHERE \"id\" = 3",
        ])
    );

    let applied: Value = apply(
        &state,
        "edits",
        json!([
            first,
            { "op": "insert", "match": null, "values": { "id": "4", "name": "four" }, "defaults": ["created", "feeling"] },
            { "op": "delete", "match": { "id": "3" }, "values": {}, "defaults": [] },
            { "op": "update", "match": { "id": "2", "note": null }, "values": { "note": "was null" }, "defaults": [] },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(applied["affected"], 4);

    let page: Value = rows(&state, "edits", "id").await;
    assert_eq!(
        page["rows"],
        json!([
            [
                "1",
                "uno",
                null,
                "2.50",
                "2026-01-01 00:00:00",
                "[a, b]",
                "\\x00ff",
                "sad"
            ],
            [
                "2",
                "two",
                "was null",
                "2.00",
                "2026-01-01 00:00:00",
                null,
                null,
                "happy"
            ],
            [
                "4",
                "four",
                null,
                null,
                "2026-01-01 00:00:00",
                null,
                null,
                "happy"
            ],
        ])
    );

    let err: String = apply(
        &state,
        "edits",
        json!([
            { "op": "update", "match": { "id": "1" }, "values": { "name": "again" }, "defaults": [] },
            { "op": "delete", "match": { "id": "99" }, "values": {}, "defaults": [] },
        ]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 2 matched 0 rows");
    let err: String = apply(
        &state,
        "edits",
        json!([{ "op": "update", "match": { "id": "1" }, "values": { "amount": "lots" }, "defaults": [] }]),
        false,
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("Change 1: Conversion Error"), "{}", err);
    let unchanged: Value = rows(&state, "edits", "id").await;
    assert_eq!(unchanged["rows"][0][1], "uno");

    let loose: Value = apply(
        &state,
        "loose",
        json!([
            { "op": "update", "match": { "a": "2", "b": null, "tags": null }, "values": { "b": "y", "tags": "[3]" }, "defaults": [] },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(loose["affected"], 1);
    let err: String = apply(
        &state,
        "loose",
        json!([{ "op": "delete", "match": { "a": "1", "b": "x", "tags": "[1, 2]" }, "values": {}, "defaults": [] }]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 1 matched 2 rows");
    let page: Value = rows(&state, "loose", "a").await;
    assert_eq!(page["total"]["count"], 3);
    assert_eq!(page["rows"][2], json!(["2", "y", "[3]"]));
}

#[tokio::test]
async fn read_only() {
    let scratch: Scratch = scratch();
    let state: State = connect(&scratch, true).await.unwrap();

    let page: Value = rows(&state, "items", "id").await;
    assert_eq!(page["total"]["count"], 25);

    let delete: Value =
        json!([{ "op": "delete", "match": { "id": "1" }, "values": {}, "defaults": [] }]);
    let err: String = apply(&state, "items", delete.clone(), false)
        .await
        .unwrap_err();
    assert_eq!(err, "This connection is read-only");
    let preview: Value = apply(&state, "items", delete, true).await.unwrap();
    assert_eq!(preview["statements"].as_array().unwrap().len(), 1);

    let err: String = execute(&state, "write", "DELETE FROM items", 10)
        .await
        .unwrap_err();
    assert!(err.contains("read-only"), "{}", err);
    let err: String = run_in(&state, "b", "CREATE TABLE nope (id INTEGER)")
        .await
        .unwrap_err();
    assert!(err.contains("read-only"), "{}", err);

    let err: String = call(
        &state,
        "import",
        json!({ "database": "shop", "schema": "main", "object": "items", "columns": ["id"], "rows": [["99"]], "transaction": null, "finish": null }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "This connection is read-only");

    let err: String = call(
        &state,
        "alter",
        json!({ "database": "shop", "schema": "main", "object": "items", "preview": false, "changes": [{ "op": "drop_table" }] }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "This connection is read-only");

    let still: Value = rows(&state, "items", "id").await;
    assert_eq!(still["total"]["count"], 25);
}

const SHAPES_SQL: &str = r#"
CREATE SEQUENCE serial START 1;
CREATE TABLE owners (id INTEGER PRIMARY KEY, email VARCHAR UNIQUE, name VARCHAR NOT NULL DEFAULT 'anon');
CREATE TABLE pets (
    id INTEGER PRIMARY KEY DEFAULT nextval('serial'),
    owner_id INTEGER REFERENCES owners (id),
    name VARCHAR NOT NULL,
    weight DECIMAL(6, 2) CHECK (weight > 0),
    doubled DECIMAL(7, 2) GENERATED ALWAYS AS (weight * 2) VIRTUAL
);
CREATE INDEX pets_name ON pets (name);
CREATE UNIQUE INDEX pets_owner_name ON pets (owner_id, lower(name));
COMMENT ON TABLE pets IS 'Animals';
COMMENT ON COLUMN pets.name IS 'What they answer to';
CREATE VIEW pet_names AS SELECT name FROM pets;
CREATE TABLE plain (id INTEGER, label VARCHAR, size INTEGER);
INSERT INTO plain VALUES (1, 'a', 10), (2, 'b', NULL);
INSERT INTO owners VALUES (1, 'ada@example.com', 'Ada');
INSERT INTO pets (owner_id, name, weight) VALUES (1, 'Rex', 12.5), (NULL, 'Stray', 3);
"#;

async fn structure(state: &State, object: &str) -> Value {
    call(
        state,
        "structure",
        json!({ "database": "shop", "schema": "main", "object": object }),
    )
    .await
    .unwrap()
}

async fn alter(
    state: &State,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "alter",
        json!({
            "database": "shop",
            "schema": "main",
            "object": object,
            "preview": preview,
            "changes": changes,
        }),
    )
    .await
}

fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .expect("list")
        .iter()
        .map(|item| item["name"].as_str().expect("name").to_string())
        .collect()
}

#[tokio::test]
async fn structure_of_table_and_view() {
    let scratch: Scratch = scratch();
    prepare(&scratch, SHAPES_SQL);
    let state: State = connected(&scratch).await;

    let pets: Value = structure(&state, "pets").await;
    assert_eq!(pets["kind"], "table");
    assert_eq!(pets["comment"], "Animals");
    assert_eq!(
        pets["columns"],
        json!([
            { "name": "id", "type": "INTEGER", "nullable": false, "default": "nextval('serial')", "comment": null },
            { "name": "owner_id", "type": "INTEGER", "nullable": true, "default": null, "comment": null },
            { "name": "name", "type": "VARCHAR", "nullable": false, "default": null, "comment": "What they answer to" },
            { "name": "weight", "type": "DECIMAL(6,2)", "nullable": true, "default": null, "comment": null },
            { "name": "doubled", "type": "DECIMAL(7,2)", "nullable": true, "default": null, "comment": null },
        ])
    );
    assert_eq!(pets["primary_key"], json!(["id"]));
    assert_eq!(
        pets["indexes"],
        json!([
            { "name": "pets_id_pkey", "columns": ["id"], "unique": true, "primary": true, "method": null, "condition": null },
            { "name": "pets_name", "columns": ["name"], "unique": false, "primary": false, "method": null, "condition": null },
            { "name": "pets_owner_name", "columns": ["owner_id", "(lower(\"name\"))"], "unique": true, "primary": false, "method": null, "condition": null },
        ])
    );
    assert_eq!(
        pets["foreign_keys"],
        json!([{
            "name": "pets_owner_id_id_fkey",
            "columns": ["owner_id"],
            "references": { "schema": "main", "table": "owners", "columns": ["id"] },
            "on_update": "no action",
            "on_delete": "no action",
        }])
    );
    assert_eq!(
        pets["checks"],
        json!([{ "name": "pets_weight_check", "expression": "(weight > 0)" }])
    );
    assert_eq!(pets["triggers"], json!([]));
    assert_eq!(pets["size"], Value::Null);
    assert_eq!(
        pets["options"]["sections"],
        json!(["columns", "primary_key", "indexes"])
    );
    assert_eq!(pets["options"]["index_methods"], json!([]));
    assert_eq!(pets["options"]["comments"], true);
    let types: &Vec<Value> = pets["options"]["types"].as_array().unwrap();
    assert!(types.contains(&json!("HUGEINT")));
    assert!(types.contains(&json!("mood")));
    let ddl: &str = pets["ddl"].as_str().unwrap();
    assert!(ddl.starts_with("CREATE TABLE pets("), "{}", ddl);
    assert!(
        ddl.contains("CREATE UNIQUE INDEX pets_owner_name ON pets"),
        "{}",
        ddl
    );
    assert!(
        ddl.ends_with(
            "COMMENT ON COLUMN \"shop\".\"main\".\"pets\".\"name\" IS 'What they answer to';"
        ),
        "{}",
        ddl
    );

    let owners: Value = structure(&state, "owners").await;
    assert_eq!(
        names(&owners["indexes"]),
        vec!["owners_id_pkey", "owners_email_key"]
    );
    assert_eq!(
        owners["referenced_by"],
        json!([{
            "name": "pets_owner_id_id_fkey",
            "schema": "main",
            "table": "pets",
            "columns": ["owner_id"],
            "references": ["id"],
            "on_update": "no action",
            "on_delete": "no action",
        }])
    );

    let view: Value = structure(&state, "pet_names").await;
    assert_eq!(view["kind"], "view");
    assert_eq!(
        view["columns"],
        json!([{ "name": "name", "type": "VARCHAR", "nullable": true, "default": null, "comment": null }])
    );
    assert_eq!(
        view["ddl"],
        "CREATE VIEW pet_names AS SELECT \"name\" FROM pets;"
    );

    let err: String = call(
        &state,
        "structure",
        json!({ "database": "shop", "schema": "main", "object": "nothing" }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "No such table: nothing");

    let page: Value = rows(&state, "pets", "id").await;
    let owner: &Value = &page["columns"][1];
    assert_eq!(
        owner["references"],
        json!({ "schema": "main", "table": "owners", "column": "id" })
    );
    assert_eq!(page["columns"][4]["default"], Value::Null);
    assert_eq!(page["rows"][0], json!(["1", "1", "Rex", "12.50", "25.00"]));
}

#[tokio::test]
async fn alter_columns_and_indexes() {
    let scratch: Scratch = scratch();
    prepare(&scratch, SHAPES_SQL);
    let state: State = connected(&scratch).await;

    let changes: Value = json!([
        { "op": "add_column", "column": { "name": "added", "type": "INTEGER", "nullable": false, "default": "7", "comment": "New" } },
        { "op": "alter_column", "name": "size", "rename": "volume", "type": "BIGINT", "nullable": false, "default": "0", "comment": "Litres" },
        { "op": "alter_column", "name": "label", "rename": null, "type": "VARCHAR", "nullable": true, "default": null, "comment": null },
        { "op": "drop_column", "name": "added" },
        { "op": "set_primary_key", "columns": ["id"] },
        { "op": "set_comment", "comment": "Plain things" },
    ]);
    let preview: Value = alter(&state, "plain", changes.clone(), true).await.unwrap();
    assert_eq!(
        preview["statements"],
        json!([
            "ALTER TABLE \"shop\".\"main\".\"plain\" ADD COLUMN \"added\" INTEGER DEFAULT 7 NOT NULL",
            "COMMENT ON COLUMN \"shop\".\"main\".\"plain\".\"added\" IS 'New'",
            "ALTER TABLE \"shop\".\"main\".\"plain\" ALTER COLUMN \"size\" SET DATA TYPE BIGINT",
            "ALTER TABLE \"shop\".\"main\".\"plain\" ALTER COLUMN \"size\" SET DEFAULT 0",
            "ALTER TABLE \"shop\".\"main\".\"plain\" ALTER COLUMN \"size\" SET NOT NULL",
            "COMMENT ON COLUMN \"shop\".\"main\".\"plain\".\"size\" IS 'Litres'",
            "ALTER TABLE \"shop\".\"main\".\"plain\" RENAME COLUMN \"size\" TO \"volume\"",
            "ALTER TABLE \"shop\".\"main\".\"plain\" DROP COLUMN \"added\"",
            "ALTER TABLE \"shop\".\"main\".\"plain\" ADD PRIMARY KEY (\"id\")",
            "COMMENT ON TABLE \"shop\".\"main\".\"plain\" IS 'Plain things'",
        ])
    );
    let err: String = alter(&state, "plain", changes.clone(), false)
        .await
        .unwrap_err();
    assert!(err.starts_with("Change 2: Constraint Error"), "{}", err);
    assert_eq!(
        structure(&state, "plain").await["columns"][2]["type"],
        "INTEGER"
    );

    execute(
        &state,
        "fill",
        "UPDATE plain SET size = 20 WHERE size IS NULL",
        10,
    )
    .await
    .unwrap();
    alter(&state, "plain", changes, false).await.unwrap();
    let plain: Value = structure(&state, "plain").await;
    assert_eq!(plain["comment"], "Plain things");
    assert_eq!(plain["primary_key"], json!(["id"]));
    assert_eq!(
        plain["columns"],
        json!([
            { "name": "id", "type": "INTEGER", "nullable": false, "default": null, "comment": null },
            { "name": "label", "type": "VARCHAR", "nullable": true, "default": null, "comment": null },
            { "name": "volume", "type": "BIGINT", "nullable": false, "default": "0", "comment": "Litres" },
        ])
    );

    let indexed: Value = alter(
        &state,
        "plain",
        json!([
            { "op": "add_index", "index": { "name": "plain_label", "columns": ["label"], "unique": true, "method": null, "condition": null } },
            { "op": "alter_column", "name": "volume", "rename": null, "type": null, "nullable": null, "default": "", "comment": "" },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        indexed["statements"],
        json!([
            "CREATE UNIQUE INDEX \"plain_label\" ON \"shop\".\"main\".\"plain\" (\"label\")",
            "ALTER TABLE \"shop\".\"main\".\"plain\" ALTER COLUMN \"volume\" DROP DEFAULT",
            "COMMENT ON COLUMN \"shop\".\"main\".\"plain\".\"volume\" IS NULL",
        ])
    );
    let plain: Value = structure(&state, "plain").await;
    assert_eq!(
        names(&plain["indexes"]),
        vec!["plain_id_pkey", "plain_label"]
    );
    assert_eq!(plain["columns"][2]["default"], Value::Null);
    assert_eq!(plain["columns"][2]["comment"], Value::Null);

    alter(
        &state,
        "plain",
        json!([{ "op": "drop_index", "name": "plain_label" }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        names(&structure(&state, "plain").await["indexes"]),
        vec!["plain_id_pkey"]
    );

    let other: Value = call(
        &state,
        "alter",
        json!({
            "database": "shop",
            "schema": "other",
            "object": "things",
            "preview": false,
            "changes": [{ "op": "add_index", "index": { "name": "things_label", "columns": ["label"], "unique": false, "method": null, "condition": null } }],
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        other["statements"],
        json!(["CREATE INDEX \"things_label\" ON \"shop\".\"other\".\"things\" (\"label\")"])
    );
}

#[tokio::test]
async fn alter_refusals() {
    let scratch: Scratch = scratch();
    prepare(&scratch, SHAPES_SQL);
    let state: State = connected(&scratch).await;

    let cases: [(&str, Value, &str); 9] = [
        (
            "pets",
            json!({ "op": "set_primary_key", "columns": ["name"] }),
            "Change 1: DuckDB can't drop or change a primary key, only add one to a table without",
        ),
        (
            "pets",
            json!({ "op": "drop_index", "name": "pets_id_pkey" }),
            "Change 1: DuckDB can't drop or change a primary key, only add one to a table without",
        ),
        (
            "owners",
            json!({ "op": "drop_index", "name": "owners_email_key" }),
            "Change 1: DuckDB can't drop a table's UNIQUE constraint",
        ),
        (
            "pets",
            json!({ "op": "add_foreign_key", "foreign_key": { "name": "x", "columns": ["owner_id"], "references": { "schema": "main", "table": "owners", "columns": ["id"] }, "on_update": "no action", "on_delete": "no action" } }),
            "Change 1: DuckDB can't add or drop foreign keys on an existing table",
        ),
        (
            "pets",
            json!({ "op": "drop_check", "name": "pets_weight_check" }),
            "Change 1: DuckDB can't add or drop checks on an existing table",
        ),
        (
            "pets",
            json!({ "op": "drop_trigger", "name": "t" }),
            "Change 1: DuckDB has no triggers",
        ),
        (
            "pets",
            json!({ "op": "add_index", "index": { "name": "partial", "columns": ["name"], "unique": false, "method": null, "condition": "weight > 1" } }),
            "Change 1: DuckDB can't create partial indexes",
        ),
        (
            "pets",
            json!({ "op": "add_index", "index": { "name": "hashed", "columns": ["name"], "unique": false, "method": "hash", "condition": null } }),
            "Change 1: DuckDB has only one kind of index",
        ),
        (
            "pet_names",
            json!({ "op": "drop_column", "name": "name" }),
            "Views can't be altered",
        ),
    ];
    for (object, change, expected) in cases {
        let err: String = alter(&state, object, json!([change]), false)
            .await
            .unwrap_err();
        assert_eq!(err, expected);
    }

    let err: String = alter(
        &state,
        "pets",
        json!([{ "op": "alter_column", "name": "name", "rename": "label", "type": null, "nullable": null, "default": null, "comment": null }]),
        false,
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("Change 1: Dependency Error"), "{}", err);
    let err: String = alter(
        &state,
        "plain",
        json!([
            { "op": "add_column", "column": { "name": "fine", "type": "INTEGER", "nullable": true, "default": null, "comment": null } },
            { "op": "add_column", "column": { "name": "broken", "type": "NOSUCHTYPE", "nullable": true, "default": null, "comment": null } },
        ]),
        false,
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("Change 2: Catalog Error"), "{}", err);
    assert_eq!(
        structure(&state, "plain").await["columns"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let err: String = alter(
        &state,
        "plain",
        json!([{ "op": "add_column", "column": { "name": "bad", "type": "INTEGER; DROP TABLE plain", "nullable": true, "default": null, "comment": null } }]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 1: Invalid type: INTEGER; DROP TABLE plain");
    let err: String = alter(
        &state,
        "plain",
        json!([{ "op": "add_column", "column": { "name": "bad", "type": "INTEGER", "nullable": true, "default": "0; DROP TABLE plain", "comment": null } }]),
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "Change 1: a default or type can't end the statement and start another"
    );
    assert_eq!(rows(&state, "plain", "id").await["total"]["count"], 2);
}

#[tokio::test]
async fn alter_whole_tables() {
    let scratch: Scratch = scratch();
    prepare(&scratch, SHAPES_SQL);
    let state: State = connected(&scratch).await;

    let created: Value = alter(
        &state,
        "fresh",
        json!([{
            "op": "create_table",
            "columns": [
                { "name": "id", "type": "INTEGER", "nullable": false, "default": null, "comment": null },
                { "name": "label", "type": "VARCHAR", "nullable": true, "default": "'none'", "comment": "Shown" },
            ],
            "primary_key": ["id"],
        }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        created["statements"],
        json!([
            "CREATE TABLE \"shop\".\"main\".\"fresh\" (\"id\" INTEGER NOT NULL, \"label\" VARCHAR DEFAULT 'none', PRIMARY KEY (\"id\"))",
            "COMMENT ON COLUMN \"shop\".\"main\".\"fresh\".\"label\" IS 'Shown'",
        ])
    );
    let fresh: Value = structure(&state, "fresh").await;
    assert_eq!(fresh["primary_key"], json!(["id"]));
    assert_eq!(fresh["columns"][1]["comment"], "Shown");

    let copy: Value = alter(
        &state,
        "pets",
        json!([{ "op": "copy_table", "name": "pets_copy", "data": true }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        copy["statements"],
        json!([
            "CREATE TABLE \"shop\".\"main\".\"pets_copy\" (id INTEGER DEFAULT(nextval('serial')) PRIMARY KEY, owner_id INTEGER, \"name\" VARCHAR NOT NULL, weight DECIMAL(6,2), doubled DECIMAL(7,2) GENERATED ALWAYS AS((weight * 2)), CHECK((weight > 0)))",
            "CREATE INDEX \"pets_copy_name\" ON \"shop\".\"main\".\"pets_copy\" (\"name\")",
            "CREATE UNIQUE INDEX \"pets_copy_owner_name\" ON \"shop\".\"main\".\"pets_copy\" (owner_id, (lower(\"name\")))",
            "INSERT INTO \"shop\".\"main\".\"pets_copy\" (\"id\", \"owner_id\", \"name\", \"weight\") SELECT \"id\", \"owner_id\", \"name\", \"weight\" FROM \"shop\".\"main\".\"pets\"",
        ])
    );
    let copied: Value = structure(&state, "pets_copy").await;
    assert_eq!(copied["foreign_keys"], json!([]));
    assert_eq!(copied["checks"][0]["expression"], "(weight > 0)");
    assert_eq!(
        names(&copied["indexes"]),
        vec![
            "pets_copy_id_pkey",
            "pets_copy_name",
            "pets_copy_owner_name"
        ]
    );
    assert_eq!(rows(&state, "pets_copy", "id").await["total"]["count"], 2);

    let empty: Value = alter(
        &state,
        "plain",
        json!([{ "op": "copy_table", "name": "plain_shape", "data": false }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(empty["statements"].as_array().unwrap().len(), 1);
    assert_eq!(rows(&state, "plain_shape", "id").await["total"]["count"], 0);

    alter(
        &state,
        "plain_shape",
        json!([{ "op": "rename_table", "name": "renamed" }]),
        false,
    )
    .await
    .unwrap();
    alter(&state, "plain", json!([{ "op": "truncate_table" }]), false)
        .await
        .unwrap();
    assert_eq!(rows(&state, "plain", "id").await["total"]["count"], 0);
    alter(&state, "renamed", json!([{ "op": "drop_table" }]), false)
        .await
        .unwrap();

    let objects: Value = call(
        &state,
        "objects",
        json!({ "database": "shop", "schema": "main" }),
    )
    .await
    .unwrap();
    let tables: Vec<String> = objects
        .as_array()
        .unwrap()
        .iter()
        .filter(|object| object["kind"] == "table")
        .map(|object| object["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        tables,
        vec![
            "fresh",
            "items",
            "owners",
            "pets",
            "pets_copy",
            "plain",
            "types",
            "weird \"name\""
        ]
    );

    let err: String = alter(
        &state,
        "owners",
        json!([{ "op": "rename_table", "name": "people" }]),
        false,
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("Change 1: Dependency Error"), "{}", err);
    let err: String = alter(
        &state,
        "fresh",
        json!([{ "op": "drop_table" }, { "op": "truncate_table" }]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "drop_table must be the only change");
}

#[tokio::test]
async fn graph_of_tables_and_views() {
    let scratch: Scratch = scratch();
    prepare(&scratch, SHAPES_SQL);
    prepare(
        &scratch,
        "CREATE TABLE other.parents (id INTEGER PRIMARY KEY); \
         CREATE TABLE other.links (id INTEGER PRIMARY KEY, parent INTEGER UNIQUE REFERENCES other.parents (id));",
    );
    let state: State = connected(&scratch).await;

    let graph: Value = call(
        &state,
        "graph",
        json!({ "database": "shop", "schema": "main" }),
    )
    .await
    .unwrap();
    assert_eq!(
        graph["edges"],
        json!([{
            "name": "pets_owner_id_id_fkey",
            "from": { "schema": "main", "table": "pets", "columns": ["owner_id"] },
            "to": { "schema": "main", "table": "owners", "columns": ["id"] },
            "nullable": true,
            "unique": false,
            "on_delete": "no action",
        }])
    );
    let tables: Vec<(String, String)> = graph["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|table| {
            (
                table["name"].as_str().unwrap().to_string(),
                table["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert!(tables.contains(&("pet_names".to_string(), "view".to_string())));
    assert!(tables.contains(&("owners".to_string(), "table".to_string())));
    assert!(!tables.iter().any(|(name, _)| name == "things"));
    let owners: &Value = graph["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|table| table["name"] == "owners")
        .unwrap();
    assert_eq!(
        owners["columns"][0],
        json!({ "name": "id", "type": "INTEGER", "primary_key": true, "nullable": false })
    );

    let everything: Value = call(
        &state,
        "graph",
        json!({ "database": "shop", "schema": null }),
    )
    .await
    .unwrap();
    let link: &Value = everything["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|edge| edge["from"]["table"] == "links")
        .unwrap();
    assert_eq!(link["unique"], true);
    assert_eq!(
        link["to"],
        json!({ "schema": "other", "table": "parents", "columns": ["id"] })
    );
    assert!(
        everything["tables"]
            .as_array()
            .unwrap()
            .iter()
            .any(|table| table["name"] == "things" && table["schema"] == "other")
    );
}

async fn explain(state: &State, statement: &str, analyze: bool) -> Result<Value, String> {
    call(
        state,
        "explain",
        json!({
            "database": "shop",
            "session": "a",
            "query_id": random_id(),
            "statement": statement,
            "analyze": analyze,
        }),
    )
    .await
}

fn titles(node: &Value, found: &mut Vec<String>) {
    found.push(node["title"].as_str().unwrap().to_string());
    for child in node["children"].as_array().unwrap() {
        titles(child, found);
    }
}

#[tokio::test]
async fn explain_statements() {
    let scratch: Scratch = scratch();
    prepare(&scratch, SHAPES_SQL);
    let state: State = connected(&scratch).await;
    let statement: &str =
        "SELECT o.name, count(*) FROM owners o JOIN pets p ON p.owner_id = o.id GROUP BY o.name";

    let plan: Value = explain(&state, statement, false).await.unwrap();
    let root: &Value = &plan["nodes"][0];
    let mut found: Vec<String> = Vec::new();
    titles(root, &mut found);
    assert!(found.contains(&"HASH_JOIN".to_string()), "{:?}", found);
    assert!(found.contains(&"SEQ_SCAN".to_string()), "{:?}", found);
    assert_eq!(root["time"], Value::Null);
    assert_eq!(root["actual_rows"], Value::Null);
    assert!(root["rows"].is_number());
    assert!(plan["text"].as_str().unwrap().starts_with('['));

    let analyzed: Value = explain(&state, statement, true).await.unwrap();
    let root: &Value = &analyzed["nodes"][0];
    assert_eq!(root["actual_rows"], 1.0);
    assert!(root["time"].as_f64().unwrap() >= 0.0);
    let labels: Vec<&str> = root["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|detail| detail["label"].as_str().unwrap())
        .collect();
    assert!(labels.contains(&"Total time"), "{:?}", labels);

    explain(&state, "DELETE FROM plain", false).await.unwrap();
    assert_eq!(rows(&state, "plain", "id").await["total"]["count"], 2);
    explain(&state, "DELETE FROM plain WHERE id = 1", true)
        .await
        .unwrap();
    assert_eq!(rows(&state, "plain", "id").await["total"]["count"], 1);

    let err: String = explain(&state, "SELECT 1; DROP TABLE plain", false)
        .await
        .unwrap_err();
    assert_eq!(err, "Explain one statement at a time");
    let err: String = explain(&state, "EXPLAIN SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(err, "Remove EXPLAIN from the start of the statement first");
    assert_eq!(rows(&state, "plain", "id").await["total"]["count"], 1);
}

async fn import(
    state: &State,
    rows: Value,
    transaction: Value,
    finish: Value,
) -> Result<Value, String> {
    call(
        state,
        "import",
        json!({
            "database": "shop",
            "schema": "main",
            "object": "loads",
            "columns": ["id", "label", "amount"],
            "rows": rows,
            "transaction": transaction,
            "finish": finish,
        }),
    )
    .await
}

fn numbered(range: std::ops::RangeInclusive<usize>) -> Value {
    range
        .map(|number| json!([number.to_string(), format!("row {}", number), "1.25"]))
        .collect()
}

#[tokio::test]
async fn import_rows() {
    let scratch: Scratch = scratch();
    prepare(
        &scratch,
        "CREATE TABLE loads (id INTEGER PRIMARY KEY, label VARCHAR NOT NULL, amount DECIMAL(8, 2), created DATE DEFAULT DATE '2026-01-01');",
    );
    let state: State = connected(&scratch).await;

    let imported: Value = import(&state, numbered(1..=5000), Value::Null, Value::Null)
        .await
        .unwrap();
    assert_eq!(imported, json!({ "inserted": 5000 }));
    let page: Value = rows(&state, "loads", "id").await;
    assert_eq!(page["total"]["count"], 5000);
    assert_eq!(page["rows"][0], json!(["1", "row 1", "1.25", "2026-01-01"]));

    let mut bad: Value = numbered(5001..=5100);
    bad[36][2] = json!("lots");
    let err: String = import(&state, bad, Value::Null, Value::Null)
        .await
        .unwrap_err();
    assert!(err.starts_with("Row 37: Conversion Error"), "{}", err);

    let mut duplicate: Value = numbered(5101..=5200);
    duplicate[70][0] = json!("5110");
    let err: String = import(&state, duplicate, Value::Null, Value::Null)
        .await
        .unwrap_err();
    assert!(err.starts_with("Row 71: Constraint Error"), "{}", err);

    let mut missing: Value = numbered(5201..=5210);
    missing[0][1] = Value::Null;
    let err: String = import(&state, missing, Value::Null, Value::Null)
        .await
        .unwrap_err();
    assert!(err.starts_with("Row 1: Constraint Error"), "{}", err);
    assert_eq!(rows(&state, "loads", "id").await["total"]["count"], 5000);

    let err: String = call(
        &state,
        "import",
        json!({ "database": "shop", "schema": "main", "object": "loads", "columns": ["nope"], "rows": [["1"]], "transaction": null, "finish": null }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Unknown column: nope");
}

#[tokio::test]
async fn import_transactions() {
    let scratch: Scratch = scratch();
    prepare(
        &scratch,
        "CREATE TABLE loads (id INTEGER PRIMARY KEY, label VARCHAR NOT NULL, amount DECIMAL(8, 2));",
    );
    let state: State = connected(&scratch).await;

    import(&state, numbered(1..=10), json!("t1"), Value::Null)
        .await
        .unwrap();
    import(&state, numbered(11..=20), json!("t1"), Value::Null)
        .await
        .unwrap();
    assert_eq!(rows(&state, "loads", "id").await["total"]["count"], 0);
    let committed: Value = import(&state, numbered(21..=25), json!("t1"), json!("commit"))
        .await
        .unwrap();
    assert_eq!(committed, json!({ "inserted": 5 }));
    assert_eq!(rows(&state, "loads", "id").await["total"]["count"], 25);

    import(&state, numbered(26..=30), json!("t2"), Value::Null)
        .await
        .unwrap();
    let rolled: Value = import(&state, json!([]), json!("t2"), json!("rollback"))
        .await
        .unwrap();
    assert_eq!(rolled, json!({ "inserted": 0 }));
    assert_eq!(rows(&state, "loads", "id").await["total"]["count"], 25);

    import(&state, numbered(31..=40), json!("t3"), Value::Null)
        .await
        .unwrap();
    let err: String = import(&state, numbered(1..=3), json!("t3"), Value::Null)
        .await
        .unwrap_err();
    assert!(err.starts_with("Row 1: Constraint Error"), "{}", err);
    let restarted: Value = import(&state, numbered(41..=42), json!("t3"), json!("commit"))
        .await
        .unwrap();
    assert_eq!(restarted, json!({ "inserted": 2 }));
    assert_eq!(rows(&state, "loads", "id").await["total"]["count"], 27);
}

async fn definition(
    state: &State,
    object: &str,
    kind: &str,
    signature: Option<&str>,
) -> Result<String, String> {
    call(
        state,
        "definition",
        json!({ "database": "shop", "schema": "main", "object": object, "kind": kind, "signature": signature }),
    )
    .await
    .map(|result| result["ddl"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn definitions() {
    let scratch: Scratch = scratch();
    prepare(&scratch, SHAPES_SQL);
    let state: State = connected(&scratch).await;

    let cases: [(&str, &str, Option<&str>, &str); 6] = [
        (
            "pet_names",
            "view",
            None,
            "CREATE OR REPLACE VIEW pet_names AS SELECT \"name\" FROM pets",
        ),
        (
            "twice",
            "function",
            None,
            "CREATE OR REPLACE MACRO \"main\".\"twice\"(x) AS (x * 2)",
        ),
        (
            "area",
            "function",
            Some("w, h"),
            "CREATE OR REPLACE MACRO \"main\".\"area\"(s) AS (s * s), (w, h) AS (w * h)",
        ),
        (
            "evens",
            "function",
            Some("n"),
            "CREATE OR REPLACE MACRO \"main\".\"evens\"(n) AS TABLE SELECT \"range\" AS even FROM \"range\"(0, n, 2)",
        ),
        (
            "serial",
            "sequence",
            None,
            "CREATE SEQUENCE \"main\".\"serial\" INCREMENT BY 1 MINVALUE 1 MAXVALUE 9223372036854775807 START WITH 3 NO CYCLE",
        ),
        (
            "mood",
            "type",
            None,
            "CREATE TYPE \"main\".\"mood\" AS ENUM('happy', 'sad')",
        ),
    ];
    for (object, kind, signature, expected) in cases {
        let ddl: String = definition(&state, object, kind, signature).await.unwrap();
        assert_eq!(ddl, expected);
        if kind == "view" || kind == "function" {
            execute(&state, &random_id(), &ddl, 10)
                .await
                .unwrap_or_else(|err| panic!("{}: {}", ddl, err));
        }
    }
    let ticket: String = definition(&state, "ticket", "sequence", None)
        .await
        .unwrap();
    execute(&state, "drop", "DROP SEQUENCE ticket", 10)
        .await
        .unwrap();
    execute(&state, "recreate", &ticket, 10).await.unwrap();
    let next: Value = execute(&state, "next", "SELECT nextval('ticket')", 10)
        .await
        .unwrap();
    assert_eq!(next["rows"], json!([["5"]]));

    let table: String = definition(&state, "owners", "table", None).await.unwrap();
    assert!(table.starts_with("CREATE TABLE owners("), "{}", table);

    let err: String = definition(&state, "area", "function", None)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Several functions are named area, so a signature is needed"
    );
    let err: String = definition(&state, "area", "function", Some("q"))
        .await
        .unwrap_err();
    assert_eq!(err, "No function area(q)");
    let err: String = definition(&state, "nothing", "view", None)
        .await
        .unwrap_err();
    assert_eq!(err, "No such view: main.nothing");
    let err: String = definition(&state, "pets", "procedure", None)
        .await
        .unwrap_err();
    assert_eq!(err, "DuckDB has no procedure to show");
}

const CLOSED: &str = "This result is closed. Run the statement again.";

fn series(last: u32) -> String {
    format!(
        "SELECT range AS n, 'row ' || range AS label FROM range(1, {} + 1)",
        last
    )
}

async fn kept(
    state: &State,
    session: Option<&str>,
    query_id: &str,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": "shop",
            "session": session,
            "query_id": query_id,
            "statement": statement,
            "limit": limit,
            "keep": true,
        }),
    )
    .await
}

async fn fetch(state: &State, query_id: &str, limit: u32) -> Result<Value, String> {
    call(
        state,
        "fetch",
        json!({ "query_id": query_id, "limit": limit }),
    )
    .await
}

fn numbers(result: &Value) -> Vec<u32> {
    result["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row[0].as_str().expect("number").parse().expect("integer"))
        .collect()
}

#[tokio::test]
async fn fetch_pages() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let first: Value = kept(&state, Some("a"), "pages", &series(2500), 1000)
        .await
        .unwrap();
    assert_eq!(first["more"], true);
    assert_eq!(first["truncated"], true);
    assert_eq!(
        first["columns"][0],
        json!({ "name": "n", "type": "BIGINT", "kind": "integer" })
    );
    assert_eq!(numbers(&first), (1..=1000).collect::<Vec<u32>>());
    let second: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(second["more"], true);
    assert_eq!(numbers(&second), (1001..=2000).collect::<Vec<u32>>());
    let last: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(last["more"], false);
    assert_eq!(numbers(&last), (2001..=2500).collect::<Vec<u32>>());
    assert_eq!(last["rows"][499], json!(["2500", "row 2500"]));
    assert_eq!(fetch(&state, "pages", 1000).await.unwrap_err(), CLOSED);

    let exact: Value = kept(&state, Some("a"), "exact", &series(1000), 1000)
        .await
        .unwrap();
    assert_eq!(exact["more"], false);
    assert_eq!(exact["truncated"], false);
    assert_eq!(fetch(&state, "exact", 10).await.unwrap_err(), CLOSED);

    let small: Value = kept(&state, None, "small", &series(2500), 7).await.unwrap();
    assert_eq!(small["more"], true);
    let page: Value = fetch(&state, "small", 3).await.unwrap();
    assert_eq!(numbers(&page), vec![8, 9, 10]);
    let rest: Value = fetch(&state, "small", 100_000).await.unwrap();
    assert_eq!(rest["more"], false);
    assert_eq!(numbers(&rest), (11..=2500).collect::<Vec<u32>>());

    let limited: Value = execute(&state, "limited", &series(100_001), 100_000)
        .await
        .unwrap();
    assert_eq!(limited["rows"].as_array().unwrap().len(), 100_000);
    assert_eq!(limited["rows"][99_999], json!(["100000", "row 100000"]));
    assert_eq!(limited["truncated"], true);
}

#[tokio::test]
async fn fetch_releases() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;
    let rows: String = series(100_000_000);
    let selects = |session: &'static str, number: &'static str| {
        let state: State = Arc::clone(&state);
        async move {
            let result: Value = run_in(&state, session, &format!("SELECT {}", number))
                .await
                .unwrap();
            assert_eq!(result["rows"], json!([[number]]));
        }
    };

    kept(&state, Some("a"), "closing", &rows, 10).await.unwrap();
    let closed: Value = call(&state, "close_result", json!({ "query_id": "closing" }))
        .await
        .unwrap();
    assert_eq!(closed, json!({}));
    assert_eq!(fetch(&state, "closing", 10).await.unwrap_err(), CLOSED);
    selects("a", "1").await;

    kept(&state, Some("a"), "replaced", &rows, 10)
        .await
        .unwrap();
    selects("a", "2").await;
    assert_eq!(fetch(&state, "replaced", 10).await.unwrap_err(), CLOSED);

    kept(&state, Some("b"), "elsewhere", &rows, 10)
        .await
        .unwrap();
    selects("a", "3").await;
    let page: Value = call(&state, "browse", browse("items", json!({})))
        .await
        .unwrap();
    assert!(!page["rows"].as_array().unwrap().is_empty());
    let next: Value = fetch(&state, "elsewhere", 10).await.unwrap();
    assert_eq!(numbers(&next), (11..=20).collect::<Vec<u32>>());

    kept(&state, None, "browsed", &rows, 10).await.unwrap();
    call(&state, "browse", browse("items", json!({})))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "browsed", 10).await.unwrap_err(), CLOSED);

    call(&state, "end_session", json!({ "session": "b" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "elsewhere", 10).await.unwrap_err(), CLOSED);
    selects("b", "4").await;

    kept(&state, Some("b"), "cancelled", &rows, 10)
        .await
        .unwrap();
    call(&state, "cancel", json!({ "query_id": "cancelled" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "cancelled", 10).await.unwrap_err(), CLOSED);
    selects("b", "5").await;
}
