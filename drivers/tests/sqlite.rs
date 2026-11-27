use drivers::handler::{self, State};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

const SETUP_SQL: &str = r#"
CREATE TABLE items (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT);
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 25)
INSERT INTO items (id, name) SELECT i, 'item ' || i FROM n;
CREATE VIEW items_view AS SELECT * FROM items;
CREATE TABLE "weird ""name""" ("odd ""col""" INTEGER, "select" TEXT);
INSERT INTO "weird ""name""" VALUES (2, 'two'), (1, 'one');
CREATE TABLE types (
    id INTEGER,
    flag BOOLEAN,
    data BLOB,
    note TEXT,
    label VARCHAR(10),
    created DATETIME,
    stamp TIMESTAMP,
    day DATE,
    moment TIME,
    doc JSON,
    uid UUID,
    price DECIMAL(10, 2),
    ratio REAL,
    whole DOUBLE,
    loose
);
INSERT INTO types VALUES
    (1, 1, x'deadbeef', NULL, 'hi', '2026-11-10 10:00:12', '2026-11-10T10:00:12Z', '2026-11-10',
     '10:00:12', '{"a": 1}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 12.5, 1.5, 2.0, x'00ff'),
    (2, 0, x'', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, -0.25, 7);
"#;

struct Scratch {
    path: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut path = self.path.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
}

fn scratch() -> Scratch {
    let name: String = format!(
        "recordcrate-test-{:016x}.sqlite",
        RandomState::new().build_hasher().finish()
    );
    let path: PathBuf = std::env::temp_dir().join(name);
    let connection: Connection = Connection::open(&path).expect("create scratch file");
    connection.execute_batch(SETUP_SQL).expect("setup");

    Scratch { path }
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
        "database": "main",
        "schema": null,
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

async fn connected(scratch: &Scratch) -> State {
    let state: State = State::default();
    let result: Value = call(
        &state,
        "connect",
        json!({ "engine": "sqlite", "path": scratch.path.to_str().unwrap() }),
    )
    .await
    .expect("connect");
    assert!(result["server"].as_str().unwrap().starts_with("SQLite 3."));
    assert_eq!(result["database"], "main");

    state
}

#[tokio::test]
async fn not_connected() {
    let state: State = State::default();
    let err: String = call(&state, "browse", browse("items", json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, "Not connected");
}

#[tokio::test]
async fn missing_file() {
    let state: State = State::default();
    let path: PathBuf = std::env::temp_dir().join("recordcrate-test-missing.sqlite");
    let err: String = call(
        &state,
        "connect",
        json!({ "engine": "sqlite", "path": path.to_str().unwrap() }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("unable to open"), "{}", err);
    assert!(!path.exists());

    let err: String = call(&state, "connect", json!({ "engine": "sqlite" }))
        .await
        .unwrap_err();
    assert_eq!(err, "Missing path");
}

#[tokio::test]
async fn catalog() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let databases: Value = call(&state, "databases", json!({})).await.unwrap();
    assert_eq!(databases, json!([{ "name": "main" }]));

    let err: String = call(&state, "schemas", json!({ "database": "main" }))
        .await
        .unwrap_err();
    assert_eq!(err, "SQLite has no schemas");

    let objects: Value = call(
        &state,
        "objects",
        json!({ "database": "main", "schema": null }),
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
        ])
    );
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
            "nullable": true,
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
    assert_eq!(descending["next_page"], Value::Null);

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
    assert_eq!(view["total"], json!({ "count": 25, "exact": true }));
}

#[tokio::test]
async fn quoting() {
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
    let expected: [(&str, &str, Value, Value); 14] = [
        ("flag", "boolean", json!("true"), json!("false")),
        ("data", "bytes", json!("\\xdeadbeef"), json!("\\x")),
        ("note", "text", Value::Null, Value::Null),
        ("label", "text", json!("hi"), Value::Null),
        (
            "created",
            "timestamp",
            json!("2026-11-10 10:00:12"),
            Value::Null,
        ),
        (
            "stamp",
            "timestamp",
            json!("2026-11-10T10:00:12Z"),
            Value::Null,
        ),
        ("day", "date", json!("2026-11-10"), Value::Null),
        ("moment", "time", json!("10:00:12"), Value::Null),
        ("doc", "json", json!("{\"a\": 1}"), Value::Null),
        (
            "uid",
            "uuid",
            json!("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
            Value::Null,
        ),
        ("price", "decimal", json!("12.5"), Value::Null),
        ("ratio", "float", json!("1.5"), Value::Null),
        ("whole", "float", json!("2.0"), json!("-0.25")),
        ("loose", "other", json!("\\x00ff"), json!("7")),
    ];
    for (name, expected_kind, first, second) in expected {
        assert_eq!(kind(&types, name), expected_kind, "kind of {}", name);
        assert_eq!(column(&types, 0, name), first, "row 1 {}", name);
        assert_eq!(column(&types, 1, name), second, "row 2 {}", name);
    }
    assert_eq!(types["columns"][11]["type"], "DECIMAL(10, 2)");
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
            "database": "main",
            "session": "a",
            "query_id": query_id,
            "statement": statement,
            "limit": limit,
        }),
    )
    .await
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
            { "name": "price", "type": "DECIMAL(10, 2)", "kind": "decimal" },
            { "name": "whole", "type": "DOUBLE", "kind": "float" },
            { "name": "twice", "type": "", "kind": "other" },
        ])
    );
    assert_eq!(
        select["rows"],
        json!([
            ["1", "true", "\\xdeadbeef", "12.5", "2.0", "2"],
            ["2", "false", "\\x", null, "-0.25", "4"],
        ])
    );
    assert_eq!(select["affected"], Value::Null);
    assert_eq!(select["truncated"], false);

    let created: Value = execute(&state, "q2", "CREATE TABLE scratch (id INTEGER)", 10)
        .await
        .unwrap();
    assert_eq!(
        created,
        json!({ "columns": [], "rows": [], "affected": null, "truncated": false, "more": false })
    );

    let cases: [(&str, Value); 4] = [
        ("INSERT INTO scratch SELECT id FROM items", json!(25)),
        ("UPDATE scratch SET id = id + 100 WHERE id > 20", json!(5)),
        ("/* tidy */ DELETE FROM scratch WHERE id < 3", json!(2)),
        ("CREATE INDEX scratch_id ON scratch (id)", Value::Null),
    ];
    for (statement, affected) in cases {
        let result: Value = execute(&state, "q3", statement, 10).await.unwrap();
        assert_eq!(result["affected"], affected, "{}", statement);
    }

    let truncated: Value = execute(&state, "q4", "SELECT id FROM items ORDER BY id", 10)
        .await
        .unwrap();
    assert_eq!(truncated["rows"].as_array().unwrap().len(), 10);
    assert_eq!(truncated["truncated"], true);

    let exact: Value = execute(&state, "q5", "SELECT id FROM items", 25)
        .await
        .unwrap();
    assert_eq!(exact["truncated"], false);

    let err: String = execute(&state, "q6", "SELECT * FORM items", 10)
        .await
        .unwrap_err();
    assert!(err.contains("syntax error"), "{}", err);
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
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000000000) \
                 SELECT count(*) FROM n",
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

    let ended: Value = call(&state, "end_session", json!({ "session": "a" }))
        .await
        .unwrap();
    assert_eq!(ended, json!({}));
}

const METADATA_SQL: &str = r#"
CREATE TABLE owners (id INTEGER PRIMARY KEY);
CREATE TABLE pairs (b INTEGER, a INTEGER, note TEXT, PRIMARY KEY (a, b));
CREATE TABLE meta (
    id INTEGER PRIMARY KEY,
    owner_id INTEGER NOT NULL REFERENCES owners (id),
    implicit_id INTEGER REFERENCES owners,
    pair_id INTEGER REFERENCES pairs,
    label TEXT DEFAULT 'none',
    a INTEGER,
    b INTEGER,
    FOREIGN KEY (a, b) REFERENCES pairs (a, b)
);
CREATE VIEW meta_view AS SELECT * FROM meta;
"#;

fn described(page: &Value, name: &str) -> Value {
    page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .find(|column| column["name"] == name)
        .expect("column exists")
        .clone()
}

#[tokio::test]
async fn browse_metadata() {
    let scratch: Scratch = scratch();
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(METADATA_SQL)
        .expect("setup metadata");
    let state: State = connected(&scratch).await;

    let meta: Value = call(&state, "browse", browse("meta", json!({})))
        .await
        .unwrap();
    assert_eq!(meta["primary_key"], json!(["id"]));
    assert_eq!(
        described(&meta, "owner_id"),
        json!({
            "name": "owner_id",
            "type": "INTEGER",
            "kind": "integer",
            "nullable": false,
            "default": null,
            "values": null,
            "references": { "schema": null, "table": "owners", "column": "id" },
        })
    );
    assert_eq!(
        described(&meta, "implicit_id")["references"],
        json!({ "schema": null, "table": "owners", "column": "id" })
    );
    assert_eq!(described(&meta, "pair_id")["references"], Value::Null);

    let label: Value = described(&meta, "label");
    assert_eq!(label["nullable"], true);
    assert_eq!(label["default"], "'none'");
    assert_eq!(label["values"], Value::Null);

    assert_eq!(described(&meta, "a")["references"], Value::Null);
    assert_eq!(described(&meta, "b")["references"], Value::Null);

    let pairs: Value = call(&state, "browse", browse("pairs", json!({})))
        .await
        .unwrap();
    assert_eq!(pairs["primary_key"], json!(["a", "b"]));

    let view: Value = call(&state, "browse", browse("meta_view", json!({})))
        .await
        .unwrap();
    assert_eq!(view["primary_key"], json!([]));

    let loose: Value = call(&state, "browse", browse("weird \"name\"", json!({})))
        .await
        .unwrap();
    assert_eq!(loose["primary_key"], json!([]));
}

#[tokio::test]
async fn browse_filters() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;
    let filtered = |filter: &str| {
        browse(
            "items",
            json!({ "filter": filter, "sort": [{ "column": "id", "descending": false }] }),
        )
    };

    let page: Value = call(&state, "browse", filtered("id > 20 AND name LIKE 'item%'"))
        .await
        .unwrap();
    assert_eq!(page["rows"].as_array().unwrap().len(), 5);
    assert_eq!(page["rows"][0][0], "21");
    assert_eq!(page["total"], json!({ "count": 5, "exact": true }));

    let commented: Value = call(&state, "browse", filtered("id <= 3 -- the first few"))
        .await
        .unwrap();
    assert_eq!(commented["total"], json!({ "count": 3, "exact": true }));

    let err: String = call(&state, "browse", filtered("nope > 1"))
        .await
        .unwrap_err();
    assert_eq!(err, "no such column: nope");

    for filter in [
        "1=1; DROP TABLE items",
        "1=1) LIMIT 1; DROP TABLE items; SELECT (1",
    ] {
        let err: String = call(&state, "browse", filtered(filter)).await.unwrap_err();
        println!("{} -> {}", filter, err);
    }
    let err: String = call(
        &state,
        "browse",
        browse(
            "items",
            json!({ "filter": "1=1) LIMIT 1; DROP TABLE items; SELECT (1" }),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Multiple statements provided");

    let survived: Value = call(&state, "browse", browse("items", json!({})))
        .await
        .unwrap();
    assert_eq!(survived["total"], json!({ "count": 25, "exact": true }));
}

const EDITS_SQL: &str = r#"
CREATE TABLE edits (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    note TEXT,
    flag BOOLEAN,
    data BLOB,
    amount REAL,
    created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    mood TEXT DEFAULT 'calm'
);
INSERT INTO edits (id, name, note) VALUES (1, 'one', 'first'), (2, 'two', NULL), (3, 'three', 'x');
CREATE TABLE logs (msg TEXT, n INTEGER);
INSERT INTO logs VALUES ('a', 1), ('dup', NULL), ('dup', NULL);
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
            "database": "main",
            "schema": null,
            "object": object,
            "preview": preview,
            "changes": changes,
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
async fn apply_changes() {
    let scratch: Scratch = scratch();
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(EDITS_SQL)
        .expect("setup edits");
    let state: State = connected(&scratch).await;

    let applied: Value = apply(
        &state,
        "edits",
        json!([
            { "op": "update", "match": { "id": "1" }, "values": { "name": "uno", "note": null, "amount": "2.5" }, "defaults": [] },
            { "op": "insert", "match": null, "values": { "id": "4", "name": "four" }, "defaults": ["created", "mood"] },
            { "op": "delete", "match": { "id": "3" }, "values": {}, "defaults": [] },
            { "op": "update", "match": { "id": "2", "note": null }, "values": { "note": "was null" }, "defaults": [] },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(applied["affected"], 4);

    let page: Value = rows(&state, "edits", "id").await;
    assert_eq!(page["total"]["count"], 3);
    assert_eq!(column(&page, 0, "name"), "uno");
    assert_eq!(column(&page, 0, "note"), Value::Null);
    assert_eq!(column(&page, 0, "amount"), "2.5");
    assert_eq!(column(&page, 1, "note"), "was null");
    assert_eq!(column(&page, 2, "id"), "4");
    assert_eq!(column(&page, 2, "mood"), "calm");
    assert!(column(&page, 2, "created").is_string());

    let applied: Value = apply(
        &state,
        "edits",
        json!([
            { "op": "update", "match": { "id": "1" }, "values": { "data": "\\xdeadbeef", "flag": "true" } },
            { "op": "update", "match": { "id": "2" }, "values": { "data": "\\x", "flag": "false" }, "defaults": ["mood"] },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(applied["affected"], 2);
    let page: Value = rows(&state, "edits", "id").await;
    assert_eq!(column(&page, 0, "data"), "\\xdeadbeef");
    assert_eq!(column(&page, 0, "flag"), "true");
    assert_eq!(column(&page, 1, "data"), "\\x");
    assert_eq!(column(&page, 1, "flag"), "false");
    assert_eq!(column(&page, 1, "mood"), "calm");

    let applied: Value = apply(
        &state,
        "logs",
        json!([{ "op": "update", "match": { "msg": "a", "n": "1" }, "values": { "n": "10" } }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(applied["affected"], 1);

    let err: String = apply(
        &state,
        "logs",
        json!([
            { "op": "update", "match": { "msg": "a", "n": "10" }, "values": { "n": "99" } },
            { "op": "delete", "match": { "msg": "dup", "n": null } },
        ]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 2 matched 2 rows");
    let page: Value = rows(&state, "logs", "msg").await;
    assert_eq!(page["rows"][0], json!(["a", "10"]));
    assert_eq!(page["total"]["count"], 3);

    let err: String = apply(
        &state,
        "edits",
        json!([
            { "op": "update", "match": { "id": "1" }, "values": { "name": "kept?" } },
            { "op": "update", "match": { "id": "2" }, "values": { "nope": "x" } },
        ]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 2: Unknown column: nope");

    let err: String = apply(
        &state,
        "edits",
        json!([
            { "op": "update", "match": { "id": "1" }, "values": { "name": "kept?" } },
            { "op": "insert", "values": { "id": "2", "name": "again" } },
        ]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 2: UNIQUE constraint failed: edits.id");
    let page: Value = rows(&state, "edits", "id").await;
    assert_eq!(column(&page, 0, "name"), "uno");

    let preview: Value = apply(
        &state,
        "edits",
        json!([
            { "op": "update", "match": { "id": "1" }, "values": { "name": "it's", "note": null, "flag": "false" } },
            { "op": "insert", "values": { "id": "5", "name": "five", "data": "\\x00ff" }, "defaults": ["mood"] },
            { "op": "update", "match": { "id": "5" }, "values": {}, "defaults": ["mood", "note"] },
            { "op": "delete", "match": { "id": "2" } },
        ]),
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        preview,
        json!({
            "affected": null,
            "statements": [
                "UPDATE \"edits\" SET \"name\" = 'it''s', \"note\" = NULL, \"flag\" = 0 WHERE \"id\" = '1'",
                "INSERT INTO \"edits\" (\"id\", \"name\", \"data\") VALUES ('5', 'five', X'00ff')",
                "UPDATE \"edits\" SET \"note\" = NULL, \"mood\" = 'calm' WHERE \"id\" = '5'",
                "DELETE FROM \"edits\" WHERE \"id\" = '2'",
            ],
        })
    );
    let page: Value = rows(&state, "edits", "id").await;
    assert_eq!(column(&page, 0, "name"), "uno");
    assert_eq!(page["total"]["count"], 3);
}

#[tokio::test]
async fn read_only() {
    let scratch: Scratch = scratch();
    let state: State = State::default();
    call(
        &state,
        "connect",
        json!({ "engine": "sqlite", "path": scratch.path.to_str().unwrap(), "read_only": true }),
    )
    .await
    .expect("connect");

    let err: String = apply(
        &state,
        "items",
        json!([{ "op": "delete", "match": { "id": "1" } }]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "This connection is read-only");

    let err: String = execute(&state, "w", "INSERT INTO items (name) VALUES ('nope')", 10)
        .await
        .unwrap_err();
    assert!(err.contains("readonly database"), "{}", err);

    let select: Value = execute(&state, "r", "SELECT count(*) AS n FROM items", 10)
        .await
        .unwrap();
    assert_eq!(select["rows"], json!([["25"]]));
}

const SHAPES_SQL: &str = r#"
CREATE TABLE parents (pa INTEGER, pb TEXT, PRIMARY KEY (pa, pb));
INSERT INTO parents VALUES (1, 'x'), (2, 'y');
CREATE TABLE shape_log (a INTEGER, label TEXT);
CREATE TABLE shapes (
    a INTEGER,
    b TEXT,
    label VARCHAR(40) NOT NULL DEFAULT 'none',
    size REAL CHECK (size >= 0),
    pa INTEGER,
    pb TEXT,
    PRIMARY KEY (a, b),
    CONSTRAINT label_long CHECK (length(label) > 1 AND label <> ')'),
    FOREIGN KEY (pa, pb) REFERENCES parents (pa, pb) ON DELETE CASCADE
);
INSERT INTO shapes VALUES (1, 'one', 'first', 1.5, 1, 'x'), (2, 'two', 'second', NULL, 2, 'y');
CREATE UNIQUE INDEX shapes_label_idx ON shapes (label) WHERE size > 0;
CREATE INDEX shapes_lower_idx ON shapes (lower(label), a);
CREATE TRIGGER shapes_touch AFTER UPDATE OF label ON shapes
BEGIN
    INSERT INTO shape_log VALUES (NEW.a, NEW.label);
END;
CREATE VIEW shapes_view AS SELECT a, label FROM shapes;
CREATE TRIGGER "view insert" INSTEAD OF INSERT ON shapes_view BEGIN SELECT 1; END;
"#;

const NOTES_SQL: &str = r#"
CREATE TABLE notes (
    id INTEGER PRIMARY KEY,
    pa INTEGER,
    pb TEXT,
    FOREIGN KEY (pa, pb) REFERENCES Parents ON UPDATE CASCADE
);
"#;

fn shapes() -> Scratch {
    let scratch: Scratch = scratch();
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(SHAPES_SQL)
        .expect("setup shapes");

    scratch
}

async fn structure(state: &State, object: &str) -> Value {
    call(
        state,
        "structure",
        json!({ "database": "main", "schema": null, "object": object }),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn structure_of_table_and_view() {
    let scratch: Scratch = shapes();
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(NOTES_SQL)
        .expect("setup notes");
    let state: State = connected(&scratch).await;

    let shape: Value = structure(&state, "shapes").await;
    assert_eq!(shape["kind"], "table");
    assert_eq!(shape["comment"], Value::Null);
    assert_eq!(
        shape["columns"],
        json!([
            { "name": "a", "type": "INTEGER", "nullable": true, "default": null, "comment": null },
            { "name": "b", "type": "TEXT", "nullable": true, "default": null, "comment": null },
            { "name": "label", "type": "VARCHAR(40)", "nullable": false, "default": "'none'", "comment": null },
            { "name": "size", "type": "REAL", "nullable": true, "default": null, "comment": null },
            { "name": "pa", "type": "INTEGER", "nullable": true, "default": null, "comment": null },
            { "name": "pb", "type": "TEXT", "nullable": true, "default": null, "comment": null },
        ])
    );
    assert_eq!(shape["primary_key"], json!(["a", "b"]));
    assert_eq!(
        shape["indexes"],
        json!([
            { "name": "sqlite_autoindex_shapes_1", "columns": ["a", "b"], "unique": true, "primary": true, "method": null, "condition": null },
            { "name": "shapes_label_idx", "columns": ["label"], "unique": true, "primary": false, "method": null, "condition": "size > 0" },
            { "name": "shapes_lower_idx", "columns": ["lower(label)", "a"], "unique": false, "primary": false, "method": null, "condition": null },
        ])
    );
    assert_eq!(
        shape["foreign_keys"],
        json!([{
            "name": "fk_shapes_pa_pb",
            "columns": ["pa", "pb"],
            "references": { "schema": null, "table": "parents", "columns": ["pa", "pb"] },
            "on_update": "no action",
            "on_delete": "cascade",
        }])
    );
    assert_eq!(
        shape["checks"],
        json!([
            { "name": "check_1", "expression": "size >= 0" },
            { "name": "label_long", "expression": "length(label) > 1 AND label <> ')'" },
        ])
    );
    assert_eq!(shape["triggers"].as_array().unwrap().len(), 1);
    let trigger: &Value = &shape["triggers"][0];
    assert_eq!(trigger["name"], "shapes_touch");
    assert_eq!(trigger["timing"], "after");
    assert_eq!(trigger["events"], json!(["update"]));
    assert_eq!(trigger["enabled"], true);
    assert!(
        trigger["definition"]
            .as_str()
            .unwrap()
            .starts_with("CREATE TRIGGER shapes_touch AFTER UPDATE OF label ON shapes")
    );

    let ddl: &str = shape["ddl"].as_str().unwrap();
    for part in [
        "CREATE TABLE shapes (",
        "CONSTRAINT label_long CHECK",
        "FOREIGN KEY (pa, pb) REFERENCES parents (pa, pb) ON DELETE CASCADE\n);",
        "CREATE UNIQUE INDEX shapes_label_idx ON shapes (label) WHERE size > 0;",
        "CREATE INDEX shapes_lower_idx ON shapes (lower(label), a);",
        "CREATE TRIGGER shapes_touch AFTER UPDATE OF label ON shapes",
        "END;",
    ] {
        assert!(ddl.contains(part), "ddl is missing {}:\n{}", part, ddl);
    }

    let size: &Value = &shape["size"];
    assert!(size["data"].as_i64().unwrap() > 0, "{}", size);
    assert!(size["indexes"].as_i64().unwrap() > 0, "{}", size);
    assert_eq!(
        size["total"].as_i64().unwrap(),
        size["data"].as_i64().unwrap() + size["indexes"].as_i64().unwrap()
    );

    let options: &Value = &shape["options"];
    assert_eq!(options["comments"], false);
    assert_eq!(
        options["sections"],
        json!([
            "columns",
            "primary_key",
            "indexes",
            "foreign_keys",
            "checks",
            "triggers"
        ])
    );
    assert_eq!(options["index_methods"], json!([]));
    assert_eq!(
        options["types"],
        json!([
            "INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC", "BOOLEAN", "DATE", "DATETIME", "JSON"
        ])
    );
    assert_eq!(
        options["actions"],
        json!([
            "no action",
            "restrict",
            "cascade",
            "set null",
            "set default"
        ])
    );

    let parents: Value = structure(&state, "parents").await;
    assert_eq!(parents["checks"], json!([]));
    assert_eq!(parents["foreign_keys"], json!([]));
    assert_eq!(
        parents["referenced_by"],
        json!([
            {
                "name": "fk_notes_pa_pb",
                "schema": null,
                "table": "notes",
                "columns": ["pa", "pb"],
                "references": ["pa", "pb"],
                "on_update": "cascade",
                "on_delete": "no action",
            },
            {
                "name": "fk_shapes_pa_pb",
                "schema": null,
                "table": "shapes",
                "columns": ["pa", "pb"],
                "references": ["pa", "pb"],
                "on_update": "no action",
                "on_delete": "cascade",
            },
        ])
    );
    assert_eq!(shape["referenced_by"], json!([]));

    let notes: Value = structure(&state, "notes").await;
    assert_eq!(notes["columns"][0]["nullable"], false);
    assert_eq!(notes["columns"][1]["nullable"], true);

    let view: Value = structure(&state, "shapes_view").await;
    assert_eq!(view["kind"], "view");
    assert_eq!(view["columns"][0]["name"], "a");
    assert_eq!(view["columns"][1]["type"], "VARCHAR(40)");
    assert_eq!(view["primary_key"], json!([]));
    assert_eq!(view["indexes"], json!([]));
    assert_eq!(view["foreign_keys"], json!([]));
    assert_eq!(view["checks"], json!([]));
    assert_eq!(view["triggers"][0]["name"], "view insert");
    assert_eq!(view["triggers"][0]["timing"], "instead of");
    assert_eq!(view["triggers"][0]["events"], json!(["insert"]));
    assert_eq!(view["size"], Value::Null);
    assert_eq!(
        view["ddl"],
        "CREATE VIEW shapes_view AS SELECT a, label FROM shapes;\n\n\
         CREATE TRIGGER \"view insert\" INSTEAD OF INSERT ON shapes_view BEGIN SELECT 1; END;"
    );

    let err: String = call(
        &state,
        "structure",
        json!({ "database": "main", "schema": null, "object": "nope" }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "No such table: nope");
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
            "database": "main",
            "schema": null,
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

fn kinds(scratch: &Scratch) {
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(
            "CREATE TABLE kinds (id INTEGER PRIMARY KEY); INSERT INTO kinds VALUES (1), (2);",
        )
        .expect("setup kinds");
}

#[tokio::test]
async fn alter_natively() {
    let scratch: Scratch = shapes();
    let state: State = connected(&scratch).await;

    let altered: Value = alter(
        &state,
        "shapes",
        json!([
            { "op": "add_column", "column": { "name": "weight", "type": "INTEGER", "nullable": false, "default": "0", "comment": null } },
            { "op": "alter_column", "name": "label", "rename": "title", "type": null, "nullable": null, "default": null, "comment": null },
            { "op": "add_index", "index": { "name": "shapes_pa_idx", "columns": ["pa"], "unique": false, "method": null, "condition": "pa > 0" } },
            { "op": "drop_index", "name": "shapes_lower_idx" },
            { "op": "drop_column", "name": "weight" },
            { "op": "drop_trigger", "name": "shapes_touch" },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        altered["statements"],
        json!([
            "ALTER TABLE \"shapes\" ADD COLUMN \"weight\" INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE \"shapes\" RENAME COLUMN \"label\" TO \"title\"",
            "CREATE INDEX \"shapes_pa_idx\" ON \"shapes\" (\"pa\") WHERE pa > 0",
            "DROP INDEX \"shapes_lower_idx\"",
            "ALTER TABLE \"shapes\" DROP COLUMN \"weight\"",
            "DROP TRIGGER \"shapes_touch\"",
        ])
    );

    let shape: Value = structure(&state, "shapes").await;
    assert_eq!(
        names(&shape["columns"]),
        ["a", "b", "title", "size", "pa", "pb"]
    );
    assert_eq!(
        names(&shape["indexes"]),
        [
            "sqlite_autoindex_shapes_1",
            "shapes_label_idx",
            "shapes_pa_idx"
        ]
    );
    assert_eq!(shape["indexes"][1]["columns"], json!(["title"]));
    assert_eq!(shape["indexes"][2]["condition"], "pa > 0");
    assert_eq!(shape["triggers"], json!([]));
    assert_eq!(
        shape["checks"][1]["expression"],
        "length(\"title\") > 1 AND \"title\" <> ')'"
    );
    let page: Value = rows(&state, "shapes", "a").await;
    assert_eq!(page["total"]["count"], 2);
    assert_eq!(column(&page, 0, "title"), "first");

    let preview: Value = alter(
        &state,
        "shapes",
        json!([{ "op": "add_column", "column": { "name": "made", "type": "DATETIME", "nullable": true, "default": "CURRENT_TIMESTAMP", "comment": null } }]),
        true,
    )
    .await
    .unwrap();
    let statements: &Vec<Value> = preview["statements"].as_array().unwrap();
    assert_eq!(statements[0], "PRAGMA foreign_keys = OFF");
    assert!(
        statements[3]
            .as_str()
            .unwrap()
            .contains("\"made\" DATETIME DEFAULT (CURRENT_TIMESTAMP)"),
        "{:?}",
        statements
    );
    let shape: Value = structure(&state, "shapes").await;
    assert_eq!(
        names(&shape["columns"]),
        ["a", "b", "title", "size", "pa", "pb"]
    );
}

#[tokio::test]
async fn alter_rebuilds() {
    let scratch: Scratch = shapes();
    kinds(&scratch);
    let state: State = connected(&scratch).await;

    let altered: Value = alter(
        &state,
        "shapes",
        json!([
            { "op": "alter_column", "name": "b", "rename": null, "type": "VARCHAR(10)", "nullable": null, "default": null, "comment": null },
            { "op": "alter_column", "name": "pa", "rename": null, "type": "BIGINT", "nullable": false, "default": null, "comment": null },
            { "op": "alter_column", "name": "label", "rename": "title", "type": null, "nullable": null, "default": null, "comment": null },
            { "op": "add_foreign_key", "foreign_key": { "name": "", "columns": ["a"], "references": { "schema": null, "table": "kinds", "columns": ["id"] }, "on_update": "cascade", "on_delete": "set null" } },
            { "op": "add_check", "check": { "name": "pa_positive", "expression": "pa > 0" } },
            { "op": "drop_column", "name": "size" },
            { "op": "add_index", "index": { "name": "shapes_pb_idx", "columns": ["pb"], "unique": false, "method": null, "condition": null } },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        altered["statements"],
        json!([
            "PRAGMA foreign_keys = OFF",
            "PRAGMA legacy_alter_table = ON",
            "BEGIN",
            "CREATE TABLE \"recordcrate_rebuild_shapes\" (\n    \"a\" INTEGER,\n    \"b\" VARCHAR(10),\n    \"title\" VARCHAR(40) NOT NULL DEFAULT 'none',\n    \"pa\" BIGINT NOT NULL,\n    \"pb\" TEXT,\n    PRIMARY KEY (\"a\", \"b\"),\n    FOREIGN KEY (\"pa\", \"pb\") REFERENCES \"parents\" (\"pa\", \"pb\") ON UPDATE NO ACTION ON DELETE CASCADE,\n    FOREIGN KEY (\"a\") REFERENCES \"kinds\" (\"id\") ON UPDATE CASCADE ON DELETE SET NULL,\n    CONSTRAINT \"label_long\" CHECK (length(\"title\") > 1 AND \"title\" <> ')'),\n    CONSTRAINT \"pa_positive\" CHECK (pa > 0)\n)",
            "INSERT INTO \"recordcrate_rebuild_shapes\" (\"a\", \"b\", \"title\", \"pa\", \"pb\") SELECT \"a\", \"b\", \"label\", \"pa\", \"pb\" FROM \"shapes\"",
            "DROP TABLE \"shapes\"",
            "ALTER TABLE \"recordcrate_rebuild_shapes\" RENAME TO \"shapes\"",
            "-- Dropped check \"check_1\" because it uses a dropped column",
            "-- Dropped index \"shapes_label_idx\" because it uses a dropped column",
            "CREATE INDEX shapes_lower_idx ON shapes (lower(\"title\"), a)",
            "CREATE INDEX \"shapes_pb_idx\" ON \"shapes\" (\"pb\")",
            "CREATE TRIGGER shapes_touch AFTER UPDATE OF \"title\" ON shapes\nBEGIN\n    INSERT INTO shape_log VALUES (NEW.a, NEW.\"title\");\nEND",
            "PRAGMA foreign_key_check",
            "COMMIT",
            "PRAGMA legacy_alter_table = OFF",
            "PRAGMA foreign_keys = ON",
        ])
    );

    let shape: Value = structure(&state, "shapes").await;
    assert_eq!(
        shape["columns"],
        json!([
            { "name": "a", "type": "INTEGER", "nullable": true, "default": null, "comment": null },
            { "name": "b", "type": "VARCHAR(10)", "nullable": true, "default": null, "comment": null },
            { "name": "title", "type": "VARCHAR(40)", "nullable": false, "default": "'none'", "comment": null },
            { "name": "pa", "type": "BIGINT", "nullable": false, "default": null, "comment": null },
            { "name": "pb", "type": "TEXT", "nullable": true, "default": null, "comment": null },
        ])
    );
    assert_eq!(shape["primary_key"], json!(["a", "b"]));
    assert_eq!(
        names(&shape["indexes"]),
        [
            "sqlite_autoindex_shapes_1",
            "shapes_lower_idx",
            "shapes_pb_idx"
        ]
    );
    assert_eq!(
        names(&shape["foreign_keys"]),
        ["fk_shapes_pa_pb", "fk_shapes_a"]
    );
    assert_eq!(shape["foreign_keys"][1]["on_delete"], "set null");
    assert_eq!(names(&shape["checks"]), ["label_long", "pa_positive"]);
    assert_eq!(names(&shape["triggers"]), ["shapes_touch"]);

    let page: Value = rows(&state, "shapes", "a").await;
    assert_eq!(page["total"]["count"], 2);
    assert_eq!(column(&page, 0, "title"), "first");
    assert_eq!(column(&page, 1, "b"), "two");
    assert_eq!(column(&page, 1, "pa"), "2");

    execute(
        &state,
        "s",
        "UPDATE shapes SET title = 'renamed' WHERE a = 1",
        10,
    )
    .await
    .unwrap();
    let logged: Value = execute(&state, "s", "SELECT a, label FROM shape_log", 10)
        .await
        .unwrap();
    assert_eq!(logged["rows"], json!([["1", "renamed"]]));
    let pragma: Value = execute(&state, "s", "PRAGMA foreign_keys", 10)
        .await
        .unwrap();
    assert_eq!(pragma["rows"], json!([["1"]]));
    let err: String = execute(
        &state,
        "s",
        "INSERT INTO shapes VALUES (9, 'z', 'zz', 1, 'x')",
        10,
    )
    .await
    .unwrap_err();
    assert!(err.contains("FOREIGN KEY constraint failed"), "{}", err);

    let altered: Value = alter(
        &state,
        "shapes",
        json!([
            { "op": "drop_foreign_key", "name": "fk_shapes_a" },
            { "op": "drop_check", "name": "pa_positive" },
            { "op": "set_primary_key", "columns": ["a"] },
        ]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(altered["statements"].as_array().unwrap().len(), 14);
    let shape: Value = structure(&state, "shapes").await;
    assert_eq!(shape["primary_key"], json!(["a"]));
    assert_eq!(names(&shape["foreign_keys"]), ["fk_shapes_pa_pb"]);
    assert_eq!(names(&shape["checks"]), ["label_long"]);
    assert_eq!(rows(&state, "shapes", "a").await["total"]["count"], 2);
}

#[tokio::test]
async fn alter_rebuild_rolls_back() {
    let scratch: Scratch = shapes();
    kinds(&scratch);
    let state: State = connected(&scratch).await;
    execute(&state, "s", "DELETE FROM kinds WHERE id = 2", 10)
        .await
        .unwrap();
    let before: Value = structure(&state, "shapes").await;

    let err: String = alter(
        &state,
        "shapes",
        json!([
            { "op": "alter_column", "name": "label", "rename": "title", "type": "TEXT", "nullable": null, "default": null, "comment": null },
            { "op": "add_foreign_key", "foreign_key": { "name": "", "columns": ["a"], "references": { "schema": null, "table": "kinds", "columns": ["id"] }, "on_update": "no action", "on_delete": "no action" } },
        ]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "Rebuilding shapes: foreign key check failed: 1 rows have no match, the first in shapes referencing kinds"
    );
    let after: Value = structure(&state, "shapes").await;
    assert_eq!(after["ddl"], before["ddl"]);
    let page: Value = rows(&state, "shapes", "a").await;
    assert_eq!(page["total"]["count"], 2);
    assert_eq!(column(&page, 1, "label"), "second");
    let pragma: Value = execute(&state, "s", "PRAGMA foreign_keys", 10)
        .await
        .unwrap();
    assert_eq!(pragma["rows"], json!([["1"]]));

    let err: String = alter(
        &state,
        "shapes",
        json!([{ "op": "add_check", "check": { "name": "sneaky", "expression": "1); DROP TABLE parents; --" } }]),
        false,
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("Rebuilding shapes: "), "{}", err);
    assert_eq!(structure(&state, "parents").await["kind"], "table");
    assert_eq!(structure(&state, "shapes").await["ddl"], before["ddl"]);

    let err: String = alter(
        &state,
        "shapes",
        json!([
            { "op": "add_column", "column": { "name": "x", "type": "TEXT", "nullable": true, "default": null, "comment": null } },
            { "op": "add_column", "column": { "name": "x", "type": "TEXT", "nullable": true, "default": null, "comment": null } },
        ]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 2: The column x already exists");
}

#[tokio::test]
async fn alter_refusals() {
    let scratch: Scratch = shapes();
    let state: State = connected(&scratch).await;

    let cases: [(Value, &str); 7] = [
        (
            json!([{ "op": "set_comment", "comment": "Shapes" }]),
            "Change 1: SQLite has no comments",
        ),
        (
            json!([{ "op": "add_column", "column": { "name": "x", "type": "TEXT", "nullable": true, "default": null, "comment": "Note" } }]),
            "Change 1: SQLite has no comments",
        ),
        (
            json!([{ "op": "alter_column", "name": "label", "rename": null, "type": null, "nullable": null, "default": null, "comment": "Note" }]),
            "Change 1: SQLite has no comments",
        ),
        (
            json!([{ "op": "add_column", "column": { "name": "x", "type": "TEXT); DROP TABLE parents", "nullable": true, "default": null, "comment": null } }]),
            "Change 1: Invalid type: TEXT); DROP TABLE parents",
        ),
        (
            json!([{ "op": "add_index", "index": { "name": "i", "columns": ["a"], "unique": false, "method": "btree", "condition": null } }]),
            "Change 1: SQLite has only one kind of index",
        ),
        (
            json!([{ "op": "drop_column", "name": "a" }]),
            "Change 1: a is part of the primary key, change the primary key first",
        ),
        (
            json!([{ "op": "drop_table" }, { "op": "drop_column", "name": "b" }]),
            "drop_table must be the only change",
        ),
    ];
    for (changes, expected) in cases {
        let err: String = alter(&state, "shapes", changes, false).await.unwrap_err();
        assert_eq!(err, expected);
    }
    let err: String = alter(
        &state,
        "shapes_view",
        json!([{ "op": "drop_table" }]),
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Views can't be altered");

    let state: State = State::default();
    call(
        &state,
        "connect",
        json!({ "engine": "sqlite", "path": scratch.path.to_str().unwrap(), "read_only": true }),
    )
    .await
    .expect("connect");
    let changes: Value = json!([{ "op": "drop_column", "name": "pb" }]);
    let err: String = alter(&state, "shapes", changes.clone(), false)
        .await
        .unwrap_err();
    assert_eq!(err, "This connection is read-only");
    let preview: Value = alter(&state, "shapes", changes, true).await.unwrap();
    assert_eq!(preview["statements"][2], "BEGIN");
}

#[tokio::test]
async fn alter_whole_tables() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let altered: Value = alter(
        &state,
        "fresh",
        json!([{
            "op": "create_table",
            "columns": [
                { "name": "id", "type": "INTEGER", "nullable": false, "default": null, "comment": null },
                { "name": "label", "type": "TEXT", "nullable": true, "default": "'x'", "comment": null },
            ],
            "primary_key": ["id"],
        }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        altered["statements"],
        json!([
            "CREATE TABLE \"fresh\" (\n    \"id\" INTEGER NOT NULL,\n    \"label\" TEXT DEFAULT 'x',\n    PRIMARY KEY (\"id\")\n)"
        ])
    );
    assert_eq!(
        structure(&state, "fresh").await["primary_key"],
        json!(["id"])
    );

    execute(&state, "s", "INSERT INTO fresh (id) VALUES (1), (2)", 10)
        .await
        .unwrap();
    let altered: Value = alter(&state, "fresh", json!([{ "op": "truncate_table" }]), false)
        .await
        .unwrap();
    assert_eq!(altered["statements"], json!(["DELETE FROM \"fresh\""]));
    assert_eq!(rows(&state, "fresh", "id").await["total"]["count"], 0);

    let altered: Value = alter(&state, "fresh", json!([{ "op": "drop_table" }]), false)
        .await
        .unwrap();
    assert_eq!(altered["statements"], json!(["DROP TABLE \"fresh\""]));
    let err: String = call(
        &state,
        "structure",
        json!({ "database": "main", "schema": null, "object": "fresh" }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "No such table: fresh");
}

const GRAPH_SQL: &str = r#"
CREATE TABLE regions (code TEXT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE accounts (
    id INTEGER PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    region TEXT REFERENCES Regions ON DELETE SET NULL
);
CREATE TABLE profiles (account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE, bio TEXT);
CREATE TABLE passports (id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts (id));
CREATE UNIQUE INDEX passports_account ON passports (account_id);
CREATE TABLE employees (id INTEGER PRIMARY KEY, manager_id INTEGER REFERENCES employees (id));
CREATE TABLE coupons (id INTEGER PRIMARY KEY);
CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE RESTRICT,
    coupon_id INTEGER REFERENCES coupons (id)
);
CREATE UNIQUE INDEX orders_coupon ON orders (coupon_id) WHERE coupon_id > 0;
CREATE TABLE products (sku TEXT, version INTEGER, title VARCHAR(40), PRIMARY KEY (sku, version));
CREATE TABLE order_items (
    order_id INTEGER NOT NULL REFERENCES orders (id) ON DELETE CASCADE,
    sku TEXT NOT NULL,
    version INTEGER NOT NULL,
    PRIMARY KEY (order_id, sku, version),
    FOREIGN KEY (sku, version) REFERENCES products
);
CREATE TABLE account_coupons (
    account_id INTEGER NOT NULL REFERENCES accounts (id),
    coupon_id INTEGER NOT NULL REFERENCES coupons (id),
    PRIMARY KEY (account_id, coupon_id)
);
CREATE TABLE ghosts (id INTEGER PRIMARY KEY, haunt_id INTEGER REFERENCES missing (id));
CREATE VIEW big_orders AS SELECT id, account_id FROM orders;
CREATE TABLE gone (id INTEGER);
CREATE VIEW broken AS SELECT id FROM gone;
DROP TABLE gone;
"#;

fn graphed() -> Scratch {
    let name: String = format!(
        "recordcrate-test-{:016x}.sqlite",
        RandomState::new().build_hasher().finish()
    );
    let path: PathBuf = std::env::temp_dir().join(name);
    let connection: Connection = Connection::open(&path).expect("create scratch file");
    connection.execute_batch(GRAPH_SQL).expect("setup graph");

    Scratch { path }
}

#[tokio::test]
async fn graph_of_tables_and_views() {
    let scratch: Scratch = graphed();
    let state: State = connected(&scratch).await;

    let graph: Value = call(
        &state,
        "graph",
        json!({ "database": "main", "schema": null }),
    )
    .await
    .unwrap();
    assert_eq!(
        graph["tables"],
        json!([
            { "schema": null, "name": "account_coupons", "kind": "table", "columns": [
                { "name": "account_id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "coupon_id", "type": "INTEGER", "primary_key": true, "nullable": false },
            ] },
            { "schema": null, "name": "accounts", "kind": "table", "columns": [
                { "name": "id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "email", "type": "TEXT", "primary_key": false, "nullable": false },
                { "name": "region", "type": "TEXT", "primary_key": false, "nullable": true },
            ] },
            { "schema": null, "name": "big_orders", "kind": "view", "columns": [
                { "name": "id", "type": "INTEGER", "primary_key": false, "nullable": true },
                { "name": "account_id", "type": "INTEGER", "primary_key": false, "nullable": true },
            ] },
            { "schema": null, "name": "broken", "kind": "view", "columns": [] },
            { "schema": null, "name": "coupons", "kind": "table", "columns": [
                { "name": "id", "type": "INTEGER", "primary_key": true, "nullable": false },
            ] },
            { "schema": null, "name": "employees", "kind": "table", "columns": [
                { "name": "id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "manager_id", "type": "INTEGER", "primary_key": false, "nullable": true },
            ] },
            { "schema": null, "name": "ghosts", "kind": "table", "columns": [
                { "name": "id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "haunt_id", "type": "INTEGER", "primary_key": false, "nullable": true },
            ] },
            { "schema": null, "name": "missing", "kind": "table", "columns": [] },
            { "schema": null, "name": "order_items", "kind": "table", "columns": [
                { "name": "order_id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "sku", "type": "TEXT", "primary_key": true, "nullable": false },
                { "name": "version", "type": "INTEGER", "primary_key": true, "nullable": false },
            ] },
            { "schema": null, "name": "orders", "kind": "table", "columns": [
                { "name": "id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "account_id", "type": "INTEGER", "primary_key": false, "nullable": false },
                { "name": "coupon_id", "type": "INTEGER", "primary_key": false, "nullable": true },
            ] },
            { "schema": null, "name": "passports", "kind": "table", "columns": [
                { "name": "id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "account_id", "type": "INTEGER", "primary_key": false, "nullable": false },
            ] },
            { "schema": null, "name": "products", "kind": "table", "columns": [
                { "name": "sku", "type": "TEXT", "primary_key": true, "nullable": true },
                { "name": "version", "type": "INTEGER", "primary_key": true, "nullable": true },
                { "name": "title", "type": "VARCHAR(40)", "primary_key": false, "nullable": true },
            ] },
            { "schema": null, "name": "profiles", "kind": "table", "columns": [
                { "name": "account_id", "type": "INTEGER", "primary_key": true, "nullable": false },
                { "name": "bio", "type": "TEXT", "primary_key": false, "nullable": true },
            ] },
            { "schema": null, "name": "regions", "kind": "table", "columns": [
                { "name": "code", "type": "TEXT", "primary_key": true, "nullable": true },
                { "name": "name", "type": "TEXT", "primary_key": false, "nullable": false },
            ] },
        ])
    );

    let edge = |name: &str,
                from: (&str, Vec<&str>),
                to: (&str, Vec<&str>),
                nullable: bool,
                unique: bool,
                on_delete: &str| {
        json!({
            "name": name,
            "from": { "schema": null, "table": from.0, "columns": from.1 },
            "to": { "schema": null, "table": to.0, "columns": to.1 },
            "nullable": nullable,
            "unique": unique,
            "on_delete": on_delete,
        })
    };
    assert_eq!(
        graph["edges"],
        json!([
            edge(
                "fk_account_coupons_account_id",
                ("account_coupons", vec!["account_id"]),
                ("accounts", vec!["id"]),
                false,
                false,
                "no action"
            ),
            edge(
                "fk_account_coupons_coupon_id",
                ("account_coupons", vec!["coupon_id"]),
                ("coupons", vec!["id"]),
                false,
                false,
                "no action"
            ),
            edge(
                "fk_accounts_region",
                ("accounts", vec!["region"]),
                ("regions", vec!["code"]),
                true,
                false,
                "set null"
            ),
            edge(
                "fk_employees_manager_id",
                ("employees", vec!["manager_id"]),
                ("employees", vec!["id"]),
                true,
                false,
                "no action"
            ),
            edge(
                "fk_ghosts_haunt_id",
                ("ghosts", vec!["haunt_id"]),
                ("missing", vec!["id"]),
                true,
                false,
                "no action"
            ),
            edge(
                "fk_order_items_order_id",
                ("order_items", vec!["order_id"]),
                ("orders", vec!["id"]),
                false,
                false,
                "cascade"
            ),
            edge(
                "fk_order_items_sku_version",
                ("order_items", vec!["sku", "version"]),
                ("products", vec!["sku", "version"]),
                false,
                false,
                "no action"
            ),
            edge(
                "fk_orders_account_id",
                ("orders", vec!["account_id"]),
                ("accounts", vec!["id"]),
                false,
                false,
                "restrict"
            ),
            edge(
                "fk_orders_coupon_id",
                ("orders", vec!["coupon_id"]),
                ("coupons", vec!["id"]),
                true,
                false,
                "no action"
            ),
            edge(
                "fk_passports_account_id",
                ("passports", vec!["account_id"]),
                ("accounts", vec!["id"]),
                false,
                true,
                "no action"
            ),
            edge(
                "fk_profiles_account_id",
                ("profiles", vec!["account_id"]),
                ("accounts", vec!["id"]),
                false,
                true,
                "cascade"
            ),
        ])
    );

    let again: Value = call(
        &state,
        "graph",
        json!({ "database": "main", "schema": "ignored" }),
    )
    .await
    .unwrap();
    assert_eq!(again, graph);
}

async fn explain(state: &State, statement: &str, analyze: bool) -> Result<Value, String> {
    call(
        state,
        "explain",
        json!({
            "database": "main",
            "session": null,
            "query_id": format!("{:016x}", RandomState::new().build_hasher().finish()),
            "statement": statement,
            "analyze": analyze,
        }),
    )
    .await
}

#[tokio::test]
async fn explain_statements() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;

    let plan: Value = explain(
        &state,
        "SELECT a.id FROM items a JOIN types b ON b.id = a.id WHERE a.id < 9 ORDER BY b.note",
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        plan,
        json!({
            "nodes": [
                {
                    "actual_rows": null,
                    "children": [],
                    "cost": null,
                    "details": [],
                    "rows": null,
                    "target": "b",
                    "time": null,
                    "title": "SCAN",
                },
                {
                    "actual_rows": null,
                    "children": [],
                    "cost": null,
                    "details": [{ "label": "Using", "value": "INTEGER PRIMARY KEY (rowid=?)" }],
                    "rows": null,
                    "target": "a",
                    "time": null,
                    "title": "SEARCH",
                },
                {
                    "actual_rows": null,
                    "children": [],
                    "cost": null,
                    "details": [],
                    "rows": null,
                    "target": null,
                    "time": null,
                    "title": "USE TEMP B-TREE FOR ORDER BY",
                },
            ],
            "text": "SCAN b\nSEARCH a USING INTEGER PRIMARY KEY (rowid=?)\nUSE TEMP B-TREE FOR ORDER BY",
        })
    );

    let plan: Value = explain(
        &state,
        "SELECT id FROM items UNION ALL SELECT id FROM types -- last",
        false,
    )
    .await
    .unwrap();
    let root: &Value = &plan["nodes"][0];
    assert_eq!(root["title"], "COMPOUND QUERY");
    assert_eq!(root["children"][0]["title"], "LEFT-MOST SUBQUERY");
    assert_eq!(root["children"][1]["children"][0]["target"], "types");
    assert_eq!(
        plan["text"],
        "COMPOUND QUERY\n  LEFT-MOST SUBQUERY\n    SCAN items\n  UNION ALL\n    SCAN types"
    );

    explain(&state, "DELETE FROM items WHERE id = 1", false)
        .await
        .unwrap();
    explain(&state, "SELECT 1; DELETE FROM items", false)
        .await
        .unwrap_err();
    let left: Value = execute(&state, "count", "SELECT count(*) FROM items", 1)
        .await
        .unwrap();
    assert_eq!(left["rows"], json!([["25"]]));

    let err: String = explain(&state, "EXPLAIN QUERY PLAN SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(err, "Remove EXPLAIN from the start of the statement first");
    let err: String = explain(&state, "SELECT 1", true).await.unwrap_err();
    assert_eq!(err, "SQLite can't analyze statements");
    let err: String = explain(&state, "SELECT * FROM nope", false)
        .await
        .unwrap_err();
    assert_eq!(err, "no such table: nope");
}

async fn import(
    state: &State,
    object: &str,
    columns: Value,
    rows: Value,
    extra: Value,
) -> Result<Value, String> {
    let mut params: Value = json!({
        "database": "main",
        "schema": null,
        "object": object,
        "columns": columns,
        "rows": rows,
    });
    for (key, value) in extra.as_object().expect("object") {
        params[key] = value.clone();
    }

    call(state, "import", params).await
}

fn numbered(range: std::ops::RangeInclusive<usize>) -> Value {
    range
        .map(|id| json!([id.to_string(), format!("row {}", id)]))
        .collect()
}

fn loads() -> Scratch {
    let scratch: Scratch = scratch();
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(
            "CREATE TABLE loads (id INTEGER PRIMARY KEY, name TEXT NOT NULL, flag BOOLEAN, \
                data BLOB, price REAL CHECK (price < 100), label TEXT DEFAULT 'none'); \
             CREATE TRIGGER stop BEFORE INSERT ON loads WHEN NEW.name = 'stop' \
                BEGIN SELECT RAISE(ROLLBACK, 'stopped'); END",
        )
        .expect("setup");

    scratch
}

#[tokio::test]
async fn import_rows() {
    let scratch: Scratch = loads();
    let state: State = connected(&scratch).await;

    let imported: Value = import(
        &state,
        "loads",
        json!(["name", "id", "flag", "data", "price"]),
        json!([
            ["it's", "1", "true", "\\xdeadbeef", "1.5"],
            ["two", "2", null, null, null]
        ]),
        json!({}),
    )
    .await
    .unwrap();
    assert_eq!(imported, json!({ "inserted": 2 }));
    let page: Value = rows(&state, "loads", "id").await;
    assert_eq!(
        page["rows"],
        json!([
            ["1", "it's", "true", "\\xdeadbeef", "1.5", "none"],
            ["2", "two", null, null, null, "none"],
        ])
    );

    let failures: [(Value, Value, &str); 7] = [
        (json!([]), json!([[]]), "Pick at least one column to import"),
        (
            json!(["id", "nope"]),
            json!([["3", "x"]]),
            "Unknown column: nope",
        ),
        (
            json!(["id", "id"]),
            json!([["3", "3"]]),
            "id is listed twice",
        ),
        (
            json!(["id", "name"]),
            json!([["3", "x"], ["4"]]),
            "Row 2 has 1 values for 2 columns",
        ),
        (
            json!(["id", "name"]),
            json!([["3", "x"], ["4", "y"], ["2", "z"], ["5", "w"]]),
            "Row 3: UNIQUE constraint failed: loads.id",
        ),
        (
            json!(["id", "name", "price"]),
            json!([["3", "x", "1"], ["4", "y", "200"]]),
            "Row 2: CHECK constraint failed: price < 100",
        ),
        (
            json!(["id", "name"]),
            json!([["3", "x"], ["4", "stop"], ["5", "y"]]),
            "stopped",
        ),
    ];
    for (columns, rows, expected) in failures {
        let err: String = import(&state, "loads", columns, rows, json!({}))
            .await
            .unwrap_err();
        assert_eq!(err, expected);
    }
    let page: Value = rows(&state, "loads", "id").await;
    assert_eq!(page["total"]["count"], 2);

    let imported: Value = import(
        &state,
        "items",
        json!(["name", "id"]),
        {
            (101..=5100)
                .map(|id| json!([format!("name {}", id), id.to_string()]))
                .collect()
        },
        json!({}),
    )
    .await
    .unwrap();
    assert_eq!(imported, json!({ "inserted": 5000 }));
    let wide: Value = (6000..8000)
        .map(|id| json!([id.to_string(), "x".repeat(2000)]))
        .collect();
    import(&state, "items", json!(["id", "name"]), wide, json!({}))
        .await
        .unwrap();
    let page: Value = rows(&state, "items", "id").await;
    assert_eq!(page["total"]["count"], 7025);

    let read_only: State = State::default();
    call(
        &read_only,
        "connect",
        json!({ "engine": "sqlite", "path": scratch.path, "read_only": true }),
    )
    .await
    .expect("connect");
    for transaction in [Value::Null, json!("t")] {
        let err: String = import(
            &read_only,
            "loads",
            json!(["id"]),
            json!([["9"]]),
            json!({ "transaction": transaction }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");
    }
}

#[tokio::test]
async fn import_transactions() {
    let scratch: Scratch = loads();
    let state: State = connected(&scratch).await;
    let count = async || -> Value { rows(&state, "loads", "id").await["total"]["count"].clone() };
    let load = async |rows: Value, transaction: &str, finish: Value| -> Result<Value, String> {
        let extra: Value = json!({ "transaction": transaction, "finish": finish });

        import(&state, "loads", json!(["id", "name"]), rows, extra).await
    };

    for start in 0..4 {
        let wide: Value = (start * 1000 + 1..=start * 1000 + 1000)
            .map(|id| json!([id.to_string(), "x".repeat(4000)]))
            .collect();
        let loaded: Value = load(wide, "t", Value::Null).await.unwrap();
        assert_eq!(loaded, json!({ "inserted": 1000 }));
        assert_eq!(count().await, 0);
    }
    let left: Value = execute(&state, "count", "SELECT count(*) FROM items", 1)
        .await
        .unwrap();
    assert_eq!(left["rows"], json!([["25"]]));
    load(numbered(4001..=4010), "t", json!("commit"))
        .await
        .unwrap();
    assert_eq!(count().await, 4010);

    load(numbered(5001..=5010), "t", Value::Null).await.unwrap();
    let discarded: Value = load(json!([]), "t", json!("rollback")).await.unwrap();
    assert_eq!(discarded, json!({ "inserted": 0 }));
    load(json!([]), "unknown", json!("rollback")).await.unwrap();
    assert_eq!(count().await, 4010);

    for clash in [
        json!([["5011", "new"], ["5005", "clash"]]),
        json!([["5011", "stop"]]),
    ] {
        load(numbered(5001..=5010), "t", Value::Null).await.unwrap();
        load(clash, "t", Value::Null).await.unwrap_err();
        assert_eq!(count().await, 4010);
        execute(
            &state,
            "free",
            "UPDATE items SET name = 'free' WHERE id = 1",
            1,
        )
        .await
        .unwrap();
    }
    let nothing: Value = load(json!([]), "t", json!("commit")).await.unwrap();
    assert_eq!(nothing, json!({ "inserted": 0 }));
    load(numbered(5001..=5001), "c", json!("commit"))
        .await
        .unwrap();
    assert_eq!(count().await, 4011);

    load(numbered(6001..=6010), "lost", Value::Null)
        .await
        .unwrap();
    call(
        &state,
        "connect",
        json!({ "engine": "sqlite", "path": scratch.path }),
    )
    .await
    .unwrap();
    load(json!([]), "lost", json!("commit")).await.unwrap();
    assert_eq!(count().await, 4011);
}

const SOURCE_SQL: &str = r#"
CREATE TABLE src (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL DEFAULT 'x' CHECK (name <> ''),
    n INTEGER,
    twice INTEGER GENERATED ALWAYS AS (n * 2) STORED
);
CREATE INDEX src_name ON src (name);
CREATE INDEX other_n ON src (n) WHERE n > 0;
INSERT INTO src (name, n) VALUES ('a', 1), ('b', 2);
CREATE VIEW src_view AS SELECT id, name FROM src;
"#;

async fn definition(state: &State, object: &str, kind: &str) -> Result<String, String> {
    let result: Value = call(
        state,
        "definition",
        json!({ "database": "main", "schema": null, "object": object, "kind": kind, "signature": null }),
    )
    .await?;

    Ok(result["ddl"].as_str().expect("ddl").to_string())
}

#[tokio::test]
async fn definitions_and_copies() {
    let scratch: Scratch = scratch();
    Connection::open(&scratch.path)
        .expect("open scratch file")
        .execute_batch(SOURCE_SQL)
        .expect("setup source");
    let state: State = connected(&scratch).await;

    let view: String = definition(&state, "src_view", "view").await.unwrap();
    assert_eq!(view, "CREATE VIEW src_view AS SELECT id, name FROM src");
    execute(&state, "a", "DROP VIEW src_view", 10)
        .await
        .unwrap();
    execute(&state, "b", &view, 10).await.unwrap();
    assert_eq!(definition(&state, "src_view", "view").await.unwrap(), view);
    let table: String = definition(&state, "src", "table").await.unwrap();
    assert!(table.starts_with("CREATE TABLE src ("), "{table}");
    let err: String = definition(&state, "src", "function").await.unwrap_err();
    assert_eq!(err, "SQLite has no function to show");
    let err: String = definition(&state, "nothing", "view").await.unwrap_err();
    assert_eq!(err, "No such view: nothing");

    let empty: Value = alter(
        &state,
        "src",
        json!([{ "op": "copy_table", "name": "empty", "data": false }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        empty["statements"],
        json!([
            "CREATE TABLE \"empty\" (\n    id INTEGER PRIMARY KEY AUTOINCREMENT,\n    name TEXT NOT NULL DEFAULT 'x' CHECK (name <> ''),\n    n INTEGER,\n    twice INTEGER GENERATED ALWAYS AS (n * 2) STORED\n)",
            "CREATE INDEX \"empty_other_n\" ON \"empty\" (n) WHERE n > 0",
            "CREATE INDEX \"empty_name\" ON \"empty\" (name)",
        ])
    );
    let original: Value = structure(&state, "src").await;
    let copy: Value = structure(&state, "empty").await;
    assert_eq!(copy["columns"], original["columns"]);
    assert_eq!(copy["checks"], original["checks"]);
    assert_eq!(names(&copy["indexes"]), ["empty_name", "empty_other_n"]);
    assert_eq!(rows(&state, "empty", "id").await["rows"], json!([]));

    let full: Value = alter(
        &state,
        "src",
        json!([{ "op": "copy_table", "name": "full", "data": true }]),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        full["statements"][3],
        "INSERT INTO \"full\" (\"id\", \"name\", \"n\") SELECT \"id\", \"name\", \"n\" FROM \"src\""
    );
    assert_eq!(
        rows(&state, "full", "id").await["rows"],
        json!([["1", "a", "1", "2"], ["2", "b", "2", "4"]])
    );
    execute(
        &state,
        "c",
        "INSERT INTO \"full\" (name, n) VALUES ('c', 3)",
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        rows(&state, "full", "id").await["rows"][2],
        json!(["3", "c", "3", "6"])
    );

    let rename: Value = json!([{ "op": "rename_table", "name": "moved" }]);
    let preview: Value = alter(&state, "src", rename.clone(), true).await.unwrap();
    assert_eq!(
        preview["statements"],
        json!(["ALTER TABLE \"src\" RENAME TO \"moved\""])
    );
    structure(&state, "src").await;
    alter(&state, "src", rename, false).await.unwrap();
    assert_eq!(
        rows(&state, "moved", "id").await["rows"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        definition(&state, "src_view", "view").await.unwrap(),
        "CREATE VIEW src_view AS SELECT id, name FROM \"moved\""
    );

    let read_only: State = State::default();
    call(
        &read_only,
        "connect",
        json!({ "engine": "sqlite", "path": scratch.path.to_str().unwrap(), "read_only": true }),
    )
    .await
    .expect("connect");
    let copy: Value = json!([{ "op": "copy_table", "name": "other", "data": true }]);
    let err: String = alter(&read_only, "moved", copy.clone(), false)
        .await
        .unwrap_err();
    assert_eq!(err, "This connection is read-only");
    let preview: Value = alter(&read_only, "moved", copy, true).await.unwrap();
    assert_eq!(preview["statements"].as_array().unwrap().len(), 4);
}

const CLOSED: &str = "This result is closed. Run the statement again.";

fn series(last: u32) -> String {
    format!(
        "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < {last}) \
         SELECT n, 'row ' || n AS label FROM s"
    )
}

async fn kept(
    state: &State,
    session: &str,
    query_id: &str,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": "main",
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

    let first: Value = kept(&state, "a", "pages", &series(2500), 1000)
        .await
        .unwrap();
    assert_eq!(first["more"], true);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["columns"][0]["name"], "n");
    assert_eq!(numbers(&first), (1..=1000).collect::<Vec<u32>>());
    let second: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(second["more"], true);
    assert_eq!(numbers(&second), (1001..=2000).collect::<Vec<u32>>());
    let last: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(last["more"], false);
    assert_eq!(numbers(&last), (2001..=2500).collect::<Vec<u32>>());
    assert_eq!(last["rows"][499], json!(["2500", "row 2500"]));
    assert_eq!(fetch(&state, "pages", 1000).await.unwrap_err(), CLOSED);

    let exact: Value = kept(&state, "a", "exact", &series(1000), 1000)
        .await
        .unwrap();
    assert_eq!(exact["more"], false);
    assert_eq!(exact["truncated"], false);
    assert_eq!(fetch(&state, "exact", 10).await.unwrap_err(), CLOSED);

    let unkept: Value = execute(&state, "unkept", &series(2500), 1000)
        .await
        .unwrap();
    assert_eq!(unkept["more"], false);
    assert_eq!(unkept["truncated"], true);

    let small: Value = kept(&state, "a", "small", &series(2500), 7).await.unwrap();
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
    let err: String = execute(&state, "over", "SELECT 1", 100_001)
        .await
        .unwrap_err();
    assert_eq!(err, "limit must be between 1 and 100000");
}

#[tokio::test]
async fn fetch_releases() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;
    let rows: String = series(1_000_000);
    let selects = |number: &'static str| {
        let state: State = Arc::clone(&state);
        async move {
            let result: Value = execute(&state, &random_id(), &format!("SELECT {}", number), 10)
                .await
                .unwrap();
            assert_eq!(result["rows"], json!([[number]]));
        }
    };

    kept(&state, "a", "closing", &rows, 10).await.unwrap();
    let closed: Value = call(&state, "close_result", json!({ "query_id": "closing" }))
        .await
        .unwrap();
    assert_eq!(closed, json!({}));
    assert_eq!(fetch(&state, "closing", 10).await.unwrap_err(), CLOSED);
    let unknown: Value = call(&state, "close_result", json!({ "query_id": "nothing" }))
        .await
        .unwrap();
    assert_eq!(unknown, json!({}));
    selects("1").await;

    kept(&state, "a", "replaced", &rows, 10).await.unwrap();
    selects("2").await;
    assert_eq!(fetch(&state, "replaced", 10).await.unwrap_err(), CLOSED);

    kept(&state, "b", "browsed", &rows, 10).await.unwrap();
    let page: Value = call(&state, "browse", browse("items", json!({})))
        .await
        .unwrap();
    assert!(!page["rows"].as_array().unwrap().is_empty());
    assert_eq!(fetch(&state, "browsed", 10).await.unwrap_err(), CLOSED);

    kept(&state, "b", "ending", &rows, 10).await.unwrap();
    call(&state, "end_session", json!({ "session": "b" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "ending", 10).await.unwrap_err(), CLOSED);
    selects("3").await;

    kept(&state, "b", "cancelled", &rows, 10).await.unwrap();
    call(&state, "cancel", json!({ "query_id": "cancelled" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "cancelled", 10).await.unwrap_err(), CLOSED);
    selects("4").await;
}

#[tokio::test]
async fn fetch_in_transaction() {
    let scratch: Scratch = scratch();
    let state: State = connected(&scratch).await;
    execute(&state, "begin", "BEGIN", 10).await.unwrap();
    execute(
        &state,
        "insert",
        "INSERT INTO items (id, name) VALUES (1000, 'pending')",
        10,
    )
    .await
    .unwrap();
    let first: Value = kept(&state, "a", "inside", &series(200_000), 100)
        .await
        .unwrap();
    assert_eq!(first["more"], true);
    let next: Value = fetch(&state, "inside", 100).await.unwrap();
    assert_eq!(numbers(&next), (101..=200).collect::<Vec<u32>>());

    let count: Value = execute(
        &state,
        "count",
        "SELECT count(*) FROM items WHERE id = 1000",
        10,
    )
    .await
    .unwrap();
    assert_eq!(count["rows"], json!([["1"]]));
    assert_eq!(fetch(&state, "inside", 100).await.unwrap_err(), CLOSED);
    execute(&state, "rollback", "ROLLBACK", 10).await.unwrap();
    let after: Value = execute(
        &state,
        "after",
        "SELECT count(*) FROM items WHERE id = 1000",
        10,
    )
    .await
    .unwrap();
    assert_eq!(after["rows"], json!([["0"]]));
}

fn random_id() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}
