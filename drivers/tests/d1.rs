use drivers::engines::{TlsMode, tls};
use drivers::handler::{self, State};
use futures_util::FutureExt;
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

const ENDPOINT: &str = "https://api.cloudflare.com/client/v4/accounts";

const SETUP_SQL: &str = r#"
CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, born DATE);
CREATE TABLE books (
    id INTEGER PRIMARY KEY,
    author_id INTEGER NOT NULL REFERENCES authors (id),
    title TEXT NOT NULL,
    price REAL,
    cover BLOB,
    available BOOLEAN DEFAULT 1
);
CREATE INDEX books_title ON books (title);
CREATE VIEW cheap_books AS SELECT title, price FROM books WHERE price < 10;
CREATE TABLE items (n INTEGER PRIMARY KEY, label TEXT);
INSERT INTO authors VALUES (1, 'Ursula', '1929-10-21'), (2, 'Iain', '1954-02-16');
INSERT INTO books VALUES
    (1, 1, 'The Dispossessed', 9.5, x'00ff', 1),
    (2, 1, 'The Lathe of Heaven', 12.0, NULL, 0),
    (3, 2, 'Excession', 8.25, NULL, 1);
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 25)
INSERT INTO items SELECT i, 'item ' || i FROM n;
"#;

struct Account {
    id: String,
    token: String,
}

struct Admin {
    base: String,
    client: Client,
    token: String,
}

fn account() -> Option<Account> {
    dotenv::dotenv().ok();
    let read = |name: &str| -> Option<String> {
        std::env::var(name)
            .ok()
            .map(|value| {
                value
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_string()
            })
            .filter(|value| !value.is_empty())
    };
    match (read("CLOUDFLARE_ACCOUNT_ID"), read("CLOUDFLARE_API_TOKEN")) {
        (Some(id), Some(token)) => Some(Account { id, token }),
        _ => {
            println!("skipping: CLOUDFLARE_ACCOUNT_ID or CLOUDFLARE_API_TOKEN is not set");

            None
        }
    }
}

impl Admin {
    fn new(account: &Account) -> Admin {
        let config = tls::config(TlsMode::VerifyFull, &None).expect("tls config");

        Admin {
            base: format!("{}/{}/d1/database", ENDPOINT, account.id),
            client: Client::builder()
                .tls_backend_preconfigured(config)
                .build()
                .expect("client"),
            token: account.token.clone(),
        }
    }

    async fn create(&self, name: &str) -> String {
        let request: Vec<u8> = serde_json::to_vec(&json!({ "name": name })).unwrap();
        let reply: Value = body(
            self.client
                .post(&self.base)
                .bearer_auth(&self.token)
                .header("content-type", "application/json")
                .body(request)
                .send()
                .await
                .expect("create database"),
        )
        .await;
        reply["result"]["uuid"]
            .as_str()
            .expect("created database uuid")
            .to_string()
    }

    async fn delete(&self, uuid: &str) {
        let reply: Value = body(
            self.client
                .delete(format!("{}/{}", self.base, uuid))
                .bearer_auth(&self.token)
                .send()
                .await
                .expect("delete database"),
        )
        .await;
        assert_eq!(reply["success"], true, "deleting the test database");
    }
}

async fn body(response: reqwest::Response) -> Value {
    let bytes = response.bytes().await.expect("response body");

    serde_json::from_slice(&bytes).expect("json response")
}

fn random() -> String {
    format!("{:08x}", RandomState::new().build_hasher().finish() as u32)
}

fn connect_params(account: &Account, database: Option<&str>, read_only: bool) -> Value {
    json!({
        "engine": "d1",
        "database": database,
        "fields": { "account_id": account.id, "api_token": account.token },
        "read_only": read_only,
    })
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

async fn connected(account: &Account, database: &str, read_only: bool) -> State {
    let state: State = State::default();
    let result: Value = call(
        &state,
        "connect",
        connect_params(account, Some(database), read_only),
    )
    .await
    .expect("connect");
    assert_eq!(result["database"], database);
    assert_eq!(result["server"], "Cloudflare D1");
    assert_eq!(result["import_limit"], Value::Null);

    state
}

async fn execute(state: &State, database: &str, statement: &str) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": database,
            "session": null,
            "query_id": random(),
            "statement": statement,
            "limit": 1000,
        }),
    )
    .await
}

async fn browse(state: &State, database: &str, object: &str, extra: Value) -> Value {
    let mut params: Value = json!({
        "database": database,
        "schema": null,
        "object": object,
        "sort": [],
        "filter": null,
        "limit": 50,
        "page": null,
    });
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }

    call(state, "browse", params).await.expect("browse")
}

fn column(page: &Value, row: usize, name: &str) -> Value {
    let index: usize = page["columns"]
        .as_array()
        .unwrap()
        .iter()
        .position(|column| column["name"] == name)
        .expect("column");

    page["rows"][row][index].clone()
}

fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn d1() {
    let account: Account = match account() {
        Some(account) => account,
        None => return,
    };
    let admin: Admin = Admin::new(&account);
    let name: String = format!("recordcrate-test-{}", random());
    let uuid: String = admin.create(&name).await;

    let outcome = AssertUnwindSafe(scenario(&account, &name))
        .catch_unwind()
        .await;
    admin.delete(&uuid).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

async fn scenario(account: &Account, name: &str) {
    let state: State = connected(account, name, false).await;
    execute(&state, name, SETUP_SQL).await.expect("setup");

    catalog(account, &state, name).await;
    paging(&state, name).await;
    statements(&state, name).await;
    applying(&state, name).await;
    explaining(&state, name).await;
    importing(account, &state, name).await;
    structure(&state, name).await;
    altering(&state, name).await;
    graph(&state, name).await;
    read_only(account, name).await;
    copying(account, &state, name).await;
}

async fn catalog(account: &Account, state: &State, name: &str) {
    let databases: Value = call(state, "databases", json!(null)).await.unwrap();
    assert!(names(&databases).contains(&name.to_string()));

    let objects: Value = call(
        state,
        "objects",
        json!({ "database": name, "schema": null }),
    )
    .await
    .unwrap();
    assert_eq!(
        objects,
        json!([
            { "name": "authors", "kind": "table" },
            { "name": "books", "kind": "table" },
            { "name": "items", "kind": "table" },
            { "name": "cheap_books", "kind": "view" },
        ])
    );

    let other: State = State::default();
    let landed: Value = call(&other, "connect", connect_params(account, None, false))
        .await
        .expect("connect without a database");
    assert!(names(&databases).contains(&landed["database"].as_str().unwrap().to_string()));

    let missing: String = call(
        &other,
        "connect",
        connect_params(account, Some("recordcrate-test-missing"), false),
    )
    .await
    .unwrap_err();
    assert_eq!(missing, "No such database: recordcrate-test-missing");
}

async fn paging(state: &State, name: &str) {
    let first: Value = browse(
        state,
        name,
        "items",
        json!({ "sort": [{ "column": "n", "descending": true }], "filter": "n > 5", "limit": 10 }),
    )
    .await;
    assert_eq!(first["total"], json!({ "count": 20, "exact": true }));
    assert_eq!(first["next_page"], "10");
    assert_eq!(first["primary_key"], json!(["n"]));
    assert_eq!(first["rows"][0], json!(["25", "item 25"]));
    assert_eq!(first["rows"].as_array().unwrap().len(), 10);

    let last: Value = browse(
        state,
        name,
        "items",
        json!({ "sort": [{ "column": "n", "descending": true }], "filter": "n > 5", "limit": 10, "page": "10" }),
    )
    .await;
    assert_eq!(last["next_page"], Value::Null);
    assert_eq!(last["rows"].as_array().unwrap().len(), 10);
    assert_eq!(last["rows"][9], json!(["6", "item 6"]));

    let books: Value = browse(
        state,
        name,
        "books",
        json!({ "sort": [{ "column": "id", "descending": false }] }),
    )
    .await;
    let kinds: Vec<(String, String)> = books["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| {
            (
                column["name"].as_str().unwrap().to_string(),
                column["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("id", "integer"),
            ("author_id", "integer"),
            ("title", "text"),
            ("price", "float"),
            ("cover", "bytes"),
            ("available", "boolean"),
        ]
        .map(|(name, kind)| (name.to_string(), kind.to_string()))
    );
    assert_eq!(
        books["columns"][1]["references"],
        json!({ "column": "id", "schema": null, "table": "authors" })
    );
    assert_eq!(column(&books, 0, "cover"), "\\x00ff");
    assert_eq!(column(&books, 0, "available"), "true");
    assert_eq!(column(&books, 1, "available"), "false");
    assert_eq!(column(&books, 2, "price"), "8.25");

    let error: String = call(
        state,
        "browse",
        json!({ "database": name, "schema": null, "object": "items", "sort": [], "filter": "1); DELETE FROM items; SELECT (1", "limit": 5, "page": null }),
    )
    .await
    .unwrap_err();
    assert_eq!(error, "A filter can't end the statement");

    let error: String = call(
        state,
        "browse",
        json!({ "database": name, "schema": null, "object": "items", "sort": [], "filter": "nope = 1", "limit": 5, "page": null }),
    )
    .await
    .unwrap_err();
    assert_eq!(error, "no such column: nope");
}

async fn statements(state: &State, name: &str) {
    let result: Value = execute(
        state,
        name,
        "SELECT n, label, n * 1.5 AS half FROM items WHERE n <= 2 ORDER BY n",
    )
    .await
    .unwrap();
    assert_eq!(
        result["rows"],
        json!([["1", "item 1", "1.5"], ["2", "item 2", "3.0"]])
    );
    assert_eq!(result["columns"][0]["kind"], "integer");
    assert_eq!(result["columns"][1]["kind"], "text");
    assert_eq!(result["columns"][2]["type"], "REAL");
    assert_eq!(result["affected"], Value::Null);
    assert_eq!(result["truncated"], false);

    let inserted: Value = execute(
        state,
        name,
        "INSERT INTO items VALUES (100, 'extra'), (101, 'more')",
    )
    .await
    .unwrap();
    assert_eq!(inserted["affected"], 2);
    assert_eq!(inserted["columns"], json!([]));

    let script: Value = execute(
        state,
        name,
        "DELETE FROM items WHERE n >= 100; SELECT count(*) AS total FROM items",
    )
    .await
    .unwrap();
    assert_eq!(script["rows"], json!([["25"]]));

    let limited: Value = call(
        state,
        "execute",
        json!({ "database": name, "session": null, "query_id": random(), "statement": "SELECT n FROM items", "limit": 3 }),
    )
    .await
    .unwrap();
    assert_eq!(limited["rows"].as_array().unwrap().len(), 3);
    assert_eq!(limited["truncated"], true);

    let error: String = execute(state, name, "SELEC 1").await.unwrap_err();
    assert_eq!(error, "near \"SELEC\": syntax error");

    let cancel: String = call(state, "cancel", json!({ "query_id": "x" }))
        .await
        .unwrap_err();
    assert_eq!(cancel, "Cloudflare D1 can't cancel queries");
}

async fn apply(state: &State, name: &str, preview: bool, changes: Value) -> Result<Value, String> {
    call(
        state,
        "apply",
        json!({ "database": name, "schema": null, "object": "books", "preview": preview, "changes": changes }),
    )
    .await
}

async fn applying(state: &State, name: &str) {
    let changes: Value = json!([
        { "op": "update", "match": { "id": "1" }, "values": { "title": "The Dispossessed (2nd)", "available": "false", "cover": "\\xbeef" }, "defaults": [] },
        { "op": "insert", "match": null, "values": { "id": "4", "author_id": "2", "title": "Use of Weapons", "price": null }, "defaults": ["available"] },
        { "op": "delete", "match": { "id": "2" }, "values": {}, "defaults": [] },
    ]);

    let preview: Value = apply(state, name, true, changes.clone()).await.unwrap();
    assert_eq!(preview["affected"], Value::Null);
    assert_eq!(preview["statements"].as_array().unwrap().len(), 3);
    assert!(
        preview["statements"][0]
            .as_str()
            .unwrap()
            .starts_with("UPDATE \"books\" SET")
    );

    let applied: Value = apply(state, name, false, changes).await.unwrap();
    assert_eq!(applied["affected"], 3);

    let books: Value = browse(
        state,
        name,
        "books",
        json!({ "sort": [{ "column": "id", "descending": false }] }),
    )
    .await;
    assert_eq!(books["total"]["count"], 3);
    assert_eq!(column(&books, 0, "title"), "The Dispossessed (2nd)");
    assert_eq!(column(&books, 0, "available"), "false");
    assert_eq!(column(&books, 0, "cover"), "\\xbeef");
    assert_eq!(column(&books, 2, "title"), "Use of Weapons");
    assert_eq!(column(&books, 2, "available"), "true");

    let failed: String = apply(
        state,
        name,
        false,
        json!([
            { "op": "update", "match": { "id": "1" }, "values": { "title": "Changed" }, "defaults": [] },
            { "op": "delete", "match": { "id": "99" }, "values": {}, "defaults": [] },
        ]),
    )
    .await
    .unwrap_err();
    assert_eq!(failed, "Change 2 matched 0 rows");

    let violated: String = apply(
        state,
        name,
        false,
        json!([{ "op": "insert", "match": null, "values": { "id": "5", "author_id": "1", "title": null }, "defaults": [] }]),
    )
    .await
    .unwrap_err();
    assert_eq!(violated, "NOT NULL constraint failed: books.title");

    let books: Value = browse(
        state,
        name,
        "books",
        json!({ "sort": [{ "column": "id", "descending": false }] }),
    )
    .await;
    assert_eq!(column(&books, 0, "title"), "The Dispossessed (2nd)");
}

async fn explain(
    state: &State,
    name: &str,
    statement: &str,
    analyze: bool,
) -> Result<Value, String> {
    call(
        state,
        "explain",
        json!({
            "database": name,
            "session": null,
            "query_id": random(),
            "statement": statement,
            "analyze": analyze,
        }),
    )
    .await
}

async fn explaining(state: &State, name: &str) {
    let plan: Value = explain(
        state,
        name,
        "SELECT b.title, a.name FROM books b JOIN authors a ON a.id = b.author_id ORDER BY a.name",
        false,
    )
    .await
    .unwrap();
    let nodes: &Vec<Value> = plan["nodes"].as_array().unwrap();
    assert!(nodes.iter().any(|node| node["title"] == "SCAN"));
    assert!(
        nodes
            .iter()
            .any(|node| node["title"] == "SEARCH" && node["target"] == "a")
    );

    explain(state, name, "DELETE FROM items", false)
        .await
        .unwrap();
    let err: String = explain(state, name, "SELECT 1; DELETE FROM items", false)
        .await
        .unwrap_err();
    assert_eq!(err, "Only one statement can be explained at a time");
    let left: Value = execute(state, name, "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(left["rows"], json!([["25"]]));
    let err: String = explain(state, name, "SELECT 1", true).await.unwrap_err();
    assert_eq!(err, "Cloudflare D1 can't analyze statements");
    let err: String = explain(state, name, "EXPLAIN SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(err, "Remove EXPLAIN from the start of the statement first");
    let err: String = explain(state, name, "SELECT * FROM nope", false)
        .await
        .unwrap_err();
    assert_eq!(err, "no such table: nope");
}

async fn import(
    state: &State,
    name: &str,
    object: &str,
    columns: Value,
    rows: Value,
    transaction: Option<&str>,
) -> Result<Value, String> {
    call(
        state,
        "import",
        json!({
            "database": name,
            "schema": null,
            "object": object,
            "columns": columns,
            "rows": rows,
            "transaction": transaction,
        }),
    )
    .await
}

async fn importing(account: &Account, state: &State, name: &str) {
    execute(
        state,
        name,
        "CREATE TABLE loads (id INTEGER PRIMARY KEY, title TEXT NOT NULL, price REAL, cover BLOB, \
            available BOOLEAN DEFAULT 1)",
    )
    .await
    .unwrap();
    let imported: Value = import(
        state,
        name,
        "loads",
        json!(["title", "id", "price", "cover"]),
        json!([["it's", "1", "1.5", "\\x00ff"], ["two", "2", null, null]]),
        None,
    )
    .await
    .unwrap();
    assert_eq!(imported, json!({ "inserted": 2 }));
    let page: Value = browse(state, name, "loads", json!({})).await;
    assert_eq!(
        page["rows"],
        json!([
            ["1", "it's", "1.5", "\\x00ff", "true"],
            ["2", "two", null, null, "true"],
        ])
    );

    for (columns, rows, expected) in [
        (json!([]), json!([[]]), "Pick at least one column to import"),
        (
            json!(["id", "nope"]),
            json!([["3", "x"]]),
            "Unknown column: nope",
        ),
        (
            json!(["id", "title"]),
            json!([["3", "x"], ["4"]]),
            "Row 2 has 1 values for 2 columns",
        ),
        (
            json!(["id", "title"]),
            json!([["3", "x"], ["1", "again"]]),
            "UNIQUE constraint failed: loads.id",
        ),
    ] {
        let err: String = import(state, name, "loads", columns, rows, None)
            .await
            .unwrap_err();
        assert_eq!(err, expected);
    }
    let many: Vec<Value> = (101..=5100)
        .map(|id| {
            json!([
                id.to_string(),
                format!("title {}", id),
                "2.5",
                null,
                "false"
            ])
        })
        .collect();
    let mut clashing: Vec<Value> = many.clone();
    clashing[4000] = json!(["1", "again", null, null, null]);
    let columns: Value = json!(["id", "title", "price", "cover", "available"]);
    import(state, name, "loads", columns.clone(), json!(clashing), None)
        .await
        .unwrap_err();
    let left: Value = execute(state, name, "SELECT count(*) FROM loads")
        .await
        .unwrap();
    assert_eq!(left["rows"], json!([["2"]]));

    let started: std::time::Instant = std::time::Instant::now();
    let imported: Value = import(state, name, "loads", columns, json!(many), None)
        .await
        .unwrap();
    println!("d1 imported 5000 rows in {:?}", started.elapsed());
    assert_eq!(imported, json!({ "inserted": 5000 }));
    let left: Value = execute(state, name, "SELECT count(*) FROM loads")
        .await
        .unwrap();
    assert_eq!(left["rows"], json!([["5002"]]));

    let err: String = import(
        state,
        name,
        "loads",
        json!(["id"]),
        json!([["9"]]),
        Some("t"),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "This database can't keep a transaction open between imports"
    );
    let read_only: State = connected(account, name, true).await;
    let err: String = import(
        &read_only,
        name,
        "loads",
        json!(["id"]),
        json!([["9"]]),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "This connection is read-only");
    execute(state, name, "DROP TABLE loads").await.unwrap();
}

async fn structure(state: &State, name: &str) {
    let books: Value = call(
        state,
        "structure",
        json!({ "database": name, "schema": null, "object": "books" }),
    )
    .await
    .unwrap();
    assert_eq!(books["kind"], "table");
    assert_eq!(books["primary_key"], json!(["id"]));
    assert_eq!(books["size"], Value::Null);
    assert_eq!(
        names(&books["columns"]),
        ["id", "author_id", "title", "price", "cover", "available"]
    );
    assert_eq!(books["columns"][5]["default"], "1");
    assert_eq!(books["foreign_keys"][0]["references"]["table"], "authors");
    assert!(names(&books["indexes"]).contains(&"books_title".to_string()));
    assert!(
        books["ddl"]
            .as_str()
            .unwrap()
            .contains("CREATE INDEX books_title")
    );

    let authors: Value = call(
        state,
        "structure",
        json!({ "database": name, "schema": null, "object": "authors" }),
    )
    .await
    .unwrap();
    assert_eq!(authors["referenced_by"][0]["table"], "books");

    let view: Value = call(
        state,
        "structure",
        json!({ "database": name, "schema": null, "object": "cheap_books" }),
    )
    .await
    .unwrap();
    assert_eq!(view["kind"], "view");
}

async fn alter(
    state: &State,
    name: &str,
    object: &str,
    preview: bool,
    changes: Value,
) -> Result<Value, String> {
    call(
        state,
        "alter",
        json!({ "database": name, "schema": null, "object": object, "preview": preview, "changes": changes }),
    )
    .await
}

async fn altering(state: &State, name: &str) {
    let native: Value = alter(
        state,
        name,
        "items",
        false,
        json!([
            { "op": "add_column", "column": { "name": "weight", "type": "REAL", "nullable": true, "default": "0", "comment": null } },
            { "op": "add_index", "index": { "name": "items_label", "columns": ["label"], "unique": false, "method": null, "condition": null } },
        ]),
    )
    .await
    .unwrap();
    assert_eq!(native["statements"].as_array().unwrap().len(), 2);

    let rebuild: Value = json!([
        { "op": "alter_column", "name": "price", "rename": null, "type": "NUMERIC", "nullable": false, "default": "0", "comment": null },
        { "op": "drop_column", "name": "cover" },
    ]);
    let preview: Value = alter(state, name, "books", true, rebuild.clone())
        .await
        .unwrap();
    let statements: Vec<String> = preview["statements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sql| sql.as_str().unwrap().to_string())
        .collect();
    assert_eq!(statements[0], "PRAGMA defer_foreign_keys = ON");
    assert!(!statements.contains(&"BEGIN".to_string()));
    assert!(!statements.contains(&"PRAGMA foreign_keys = OFF".to_string()));

    let failed: String = alter(state, name, "books", false, rebuild.clone())
        .await
        .unwrap_err();
    assert_eq!(
        failed,
        "Rebuilding books: NOT NULL constraint failed: recordcrate_rebuild_books.price"
    );

    execute(
        state,
        name,
        "UPDATE books SET price = 15 WHERE price IS NULL",
    )
    .await
    .unwrap();
    alter(state, name, "books", false, rebuild).await.unwrap();

    let books: Value = call(
        state,
        "structure",
        json!({ "database": name, "schema": null, "object": "books" }),
    )
    .await
    .unwrap();
    assert_eq!(
        names(&books["columns"]),
        ["id", "author_id", "title", "price", "available"]
    );
    assert_eq!(books["columns"][3]["nullable"], false);
    assert!(names(&books["indexes"]).contains(&"books_title".to_string()));
    assert_eq!(books["foreign_keys"][0]["references"]["table"], "authors");
    let rows: Value = browse(
        state,
        name,
        "books",
        json!({ "sort": [{ "column": "id", "descending": false }] }),
    )
    .await;
    assert_eq!(rows["total"]["count"], 3);
    assert_eq!(column(&rows, 0, "price"), "9.5");

    let refused: String = alter(
        state,
        name,
        "authors",
        false,
        json!([{ "op": "alter_column", "name": "born", "rename": null, "type": "TEXT", "nullable": null, "default": null, "comment": null }]),
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("authors can't be rebuilt while foreign keys reference it"),
        "{}",
        refused
    );
    let refused_preview: String = alter(
        state,
        name,
        "authors",
        true,
        json!([{ "op": "alter_column", "name": "name", "rename": null, "type": "VARCHAR(80)", "nullable": null, "default": null, "comment": null }]),
    )
    .await
    .unwrap_err();
    assert!(refused_preview.contains("can't be rebuilt"));

    let authors: Value = browse(state, name, "authors", json!({})).await;
    assert_eq!(authors["total"]["count"], 2);
    let books: Value = browse(state, name, "books", json!({})).await;
    assert_eq!(books["total"]["count"], 3);
}

async fn graph(state: &State, name: &str) {
    let diagram: Value = call(state, "graph", json!({ "database": name, "schema": null }))
        .await
        .unwrap();
    let tables: Vec<String> = names(&diagram["tables"]);
    assert!(tables.contains(&"authors".to_string()));
    assert!(tables.contains(&"books".to_string()));
    assert!(tables.contains(&"cheap_books".to_string()));
    assert_eq!(diagram["edges"].as_array().unwrap().len(), 1);
    assert_eq!(diagram["edges"][0]["from"]["table"], "books");
    assert_eq!(diagram["edges"][0]["to"]["table"], "authors");
    assert_eq!(diagram["edges"][0]["to"]["columns"], json!(["id"]));
}

async fn read_only(account: &Account, name: &str) {
    let state: State = connected(account, name, true).await;

    let read: Value = execute(&state, name, "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(read["rows"], json!([["25"]]));
    execute(&state, name, "EXPLAIN QUERY PLAN SELECT * FROM items")
        .await
        .unwrap();

    for statement in [
        "DELETE FROM items",
        "UPDATE items SET label = 'x'",
        "CREATE TABLE sneaky (id INTEGER)",
        "DROP TABLE items",
        "WITH gone AS (SELECT 1) DELETE FROM items",
    ] {
        let error: String = execute(&state, name, statement).await.unwrap_err();
        assert_eq!(error, "This connection is read-only", "{}", statement);
    }
    let several: String = execute(&state, name, "SELECT 1; DELETE FROM items")
        .await
        .unwrap_err();
    assert_eq!(several, "Read-only connections run one statement at a time");
    execute(&state, name, "SELECT 1;").await.unwrap();

    let applied: String = apply(
        &state,
        name,
        false,
        json!([{ "op": "delete", "match": { "id": "1" }, "values": {}, "defaults": [] }]),
    )
    .await
    .unwrap_err();
    assert_eq!(applied, "This connection is read-only");
    apply(
        &state,
        name,
        true,
        json!([{ "op": "delete", "match": { "id": "1" }, "values": {}, "defaults": [] }]),
    )
    .await
    .unwrap();

    let altered: String = alter(
        &state,
        name,
        "items",
        false,
        json!([{ "op": "drop_column", "name": "weight" }]),
    )
    .await
    .unwrap_err();
    assert_eq!(altered, "This connection is read-only");

    let items: Value = browse(&state, name, "items", json!({})).await;
    assert_eq!(items["total"]["count"], 25);
}

#[tokio::test]
async fn bad_token() {
    let account: Account = match account() {
        Some(account) => account,
        None => return,
    };
    let state: State = State::default();
    let error: String = call(
        &state,
        "connect",
        json!({ "engine": "d1", "fields": { "account_id": account.id, "api_token": "not-a-real-token" } }),
    )
    .await
    .unwrap_err();
    assert_eq!(error, "Authentication error");

    let missing: String = call(
        &state,
        "connect",
        json!({ "engine": "d1", "fields": { "account_id": account.id } }),
    )
    .await
    .unwrap_err();
    assert_eq!(missing, "Missing API Token");
}

async fn copying(account: &Account, state: &State, name: &str) {
    let view: Value = call(
        state,
        "definition",
        json!({ "database": name, "schema": null, "object": "cheap_books", "kind": "view", "signature": null }),
    )
    .await
    .unwrap();
    assert_eq!(
        view["ddl"],
        "CREATE VIEW cheap_books AS SELECT title, price FROM books WHERE price < 10"
    );
    let err: String = call(
        state,
        "definition",
        json!({ "database": name, "schema": null, "object": "items", "kind": "sequence", "signature": null }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Cloudflare D1 has no sequence to show");

    let copied: Value = alter(
        state,
        name,
        "items",
        false,
        json!([{ "op": "copy_table", "name": "items_copy", "data": true }]),
    )
    .await
    .unwrap();
    let statements: &Vec<Value> = copied["statements"].as_array().unwrap();
    assert!(
        statements[0]
            .as_str()
            .unwrap()
            .starts_with("CREATE TABLE \"items_copy\" (")
    );
    assert_eq!(
        statements[1],
        "CREATE INDEX \"items_copy_label\" ON \"items_copy\" (\"label\")"
    );
    assert_eq!(
        statements[2],
        "INSERT INTO \"items_copy\" (\"n\", \"label\", \"weight\") SELECT \"n\", \"label\", \"weight\" FROM \"items\""
    );
    let copy: Value = browse(state, name, "items_copy", json!({})).await;
    assert_eq!(copy["total"]["count"], 25);

    let renamed: Value = alter(
        state,
        name,
        "items_copy",
        false,
        json!([{ "op": "rename_table", "name": "items_moved" }]),
    )
    .await
    .unwrap();
    assert_eq!(
        renamed["statements"],
        json!(["ALTER TABLE \"items_copy\" RENAME TO \"items_moved\""])
    );
    let moved: Value = browse(state, name, "items_moved", json!({})).await;
    assert_eq!(moved["total"]["count"], 25);

    let reader: State = connected(account, name, true).await;
    let err: String = alter(
        &reader,
        name,
        "items",
        false,
        json!([{ "op": "copy_table", "name": "sneaky", "data": false }]),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "This connection is read-only");
}
