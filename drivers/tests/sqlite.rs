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
    match handler::handle(Arc::clone(state), method.to_string(), Some(params)).await {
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
            { "name": "items_view", "kind": "view" },
            { "name": "types", "kind": "table" },
            { "name": "weird \"name\"", "kind": "table" },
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
        json!({ "name": "id", "type": "INTEGER", "kind": "integer" })
    );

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
