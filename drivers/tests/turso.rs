use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use drivers::engines::turso;
use drivers::handler::{self, State};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "fake-token";

const SETUP_SQL: &[&str] = &[
    "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE books (id INTEGER PRIMARY KEY, author_id INTEGER NOT NULL REFERENCES authors (id), title TEXT NOT NULL, price REAL, cover BLOB, available BOOLEAN DEFAULT 1)",
    "CREATE INDEX books_title ON books (title)",
    "CREATE VIEW cheap_books AS SELECT title, price FROM books WHERE price < 10",
    "CREATE TABLE items (n INTEGER PRIMARY KEY, label TEXT)",
    "INSERT INTO authors VALUES (1, 'Ursula'), (2, 'Iain')",
    "INSERT INTO books VALUES (1, 1, 'The Dispossessed', 9.5, x'00ff', 1), (2, 1, 'The Lathe of Heaven', 12.0, NULL, 0), (3, 2, 'Excession', 8.25, NULL, 1)",
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 25) INSERT INTO items SELECT i, 'item ' || i FROM n",
];

struct Fake {
    honours_query_only: bool,
    next: u64,
    path: PathBuf,
    streams: HashMap<String, Connection>,
}

type Shared = Arc<Mutex<Fake>>;

fn scratch_path() -> PathBuf {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(0);

    std::env::temp_dir().join(format!("recordcrate-turso-{:016x}.sqlite", hasher.finish()))
}

async fn fake(honours_query_only: bool) -> (u16, Shared) {
    let path: PathBuf = scratch_path();
    let connection: Connection = Connection::open(&path).expect("open scratch database");
    for sql in SETUP_SQL {
        connection.execute_batch(sql).expect("setup");
    }
    drop(connection);

    let shared: Shared = Arc::new(Mutex::new(Fake {
        honours_query_only,
        next: 0,
        path,
        streams: HashMap::new(),
    }));
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port: u16 = listener.local_addr().expect("local address").port();
    let server: Shared = Arc::clone(&shared);
    tokio::spawn(async move {
        loop {
            let (stream, _): (TcpStream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(_) => return,
            };
            let server: Shared = Arc::clone(&server);
            tokio::spawn(serve(stream, server));
        }
    });

    (port, shared)
}

async fn serve(mut stream: TcpStream, server: Shared) {
    let (head, body): (String, Vec<u8>) = match read_request(&mut stream).await {
        Some(request) => request,
        None => return,
    };
    let authorized: bool = head
        .lines()
        .any(|line| line.eq_ignore_ascii_case(&format!("authorization: Bearer {}", TOKEN)));
    let (status, reply): (&str, String) = if !head.starts_with("POST /v3/pipeline ") {
        ("404 Not Found", "not found".to_string())
    } else if !authorized {
        (
            "401 Unauthorized",
            json!({ "error": "Unauthorized: `The JWT is invalid`" }).to_string(),
        )
    } else {
        let request: Value = serde_json::from_slice(&body).expect("pipeline body");
        match pipeline(&server, &request) {
            Ok(reply) => ("200 OK", reply.to_string()),
            Err(reply) => ("400 Bad Request", reply.to_string()),
        }
    };

    let response: String = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        reply.len(),
        reply
    );
    stream.write_all(response.as_bytes()).await.ok();
    stream.shutdown().await.ok();
}

async fn read_request(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut request: Vec<u8> = Vec::new();
    let mut buffer: [u8; 8192] = [0; 8192];
    loop {
        let read: usize = stream.read(&mut buffer).await.unwrap_or_default();
        if read == 0 {
            return None;
        }
        request.extend_from_slice(&buffer[..read]);
        let end: usize = match request.windows(4).position(|window| window == b"\r\n\r\n") {
            Some(end) => end,
            None => continue,
        };
        let head: String = String::from_utf8_lossy(&request[..end]).into_owned();
        let length: usize = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|value| value.trim().parse::<usize>().unwrap_or_default())
            })
            .unwrap_or_default();
        if request.len() >= end + 4 + length {
            return Some((head, request[end + 4..end + 4 + length].to_vec()));
        }
    }
}

fn pipeline(server: &Shared, request: &Value) -> Result<Value, Value> {
    let mut fake = server.lock().unwrap();
    let connection: Connection = match request["baton"].as_str() {
        Some(baton) => fake.streams.remove(baton).ok_or_else(|| {
            json!({ "message": "The stream has expired due to inactivity", "code": "STREAM_EXPIRED" })
        })?,
        None => {
            let connection: Connection = Connection::open(&fake.path).expect("open stream");
            connection
                .busy_timeout(Duration::from_secs(2))
                .expect("busy timeout");
            connection
        }
    };

    let honours: bool = fake.honours_query_only;
    let mut closed: bool = false;
    let mut results: Vec<Value> = Vec::new();
    for item in request["requests"].as_array().expect("requests") {
        let outcome: Result<Value, String> = match item["type"].as_str() {
            Some("execute") => statement(&connection, &item["stmt"], honours)
                .map(|result| json!({ "type": "execute", "result": result })),
            Some("batch") => Ok(
                json!({ "type": "batch", "result": batch(&connection, &item["batch"], honours) }),
            ),
            Some("get_autocommit") => {
                Ok(json!({ "type": "get_autocommit", "is_autocommit": connection.is_autocommit() }))
            }
            Some("close") => {
                closed = true;
                Ok(json!({ "type": "close" }))
            }
            other => panic!("unexpected request {:?}", other),
        };
        results.push(match outcome {
            Ok(response) => json!({ "type": "ok", "response": response }),
            Err(message) => json!({ "type": "error", "error": { "message": message, "code": "SQLITE_UNKNOWN" } }),
        });
    }

    let baton: Option<String> = if closed {
        None
    } else {
        fake.next += 1;
        let baton: String = format!("baton-{}", fake.next);
        fake.streams.insert(baton.clone(), connection);
        Some(baton)
    };

    Ok(json!({ "baton": baton, "base_url": null, "results": results }))
}

fn batch(connection: &Connection, batch: &Value, honours: bool) -> Value {
    let mut results: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    for step in batch["steps"].as_array().expect("steps") {
        if !step["condition"].is_null() && !condition(&step["condition"], &results, &errors) {
            results.push(Value::Null);
            errors.push(Value::Null);
            continue;
        }
        match statement(connection, &step["stmt"], honours) {
            Ok(result) => {
                results.push(result);
                errors.push(Value::Null);
            }
            Err(message) => {
                results.push(Value::Null);
                errors.push(json!({ "message": message }));
            }
        }
    }

    json!({ "step_results": results, "step_errors": errors })
}

fn condition(condition: &Value, results: &[Value], errors: &[Value]) -> bool {
    let step = |condition: &Value| condition["step"].as_u64().expect("step") as usize;
    match condition["type"].as_str() {
        Some("ok") => !results[step(condition)].is_null(),
        Some("error") => !errors[step(condition)].is_null(),
        Some("not") => !self::condition(&condition["cond"], results, errors),
        other => panic!("unexpected condition {:?}", other),
    }
}

fn statement(connection: &Connection, stmt: &Value, honours: bool) -> Result<Value, String> {
    let sql: &str = stmt["sql"].as_str().expect("sql");
    if !honours && sql.starts_with("PRAGMA query_only") {
        return Ok(
            json!({ "cols": [], "rows": [], "affected_row_count": 0, "last_insert_rowid": null }),
        );
    }

    let arguments: Vec<Sql> = stmt["args"]
        .as_array()
        .map(|arguments| arguments.iter().map(decoded).collect())
        .unwrap_or_default();
    let mut prepared = connection.prepare(sql).map_err(failure)?;
    let cols: Vec<Value> = prepared
        .columns()
        .map(|column| json!({ "name": column.name(), "decltype": column.decl_type() }))
        .collect();
    let width: usize = cols.len();
    let mut rows: Vec<Value> = Vec::new();
    let mut found = prepared
        .query(params_from_iter(arguments))
        .map_err(failure)?;
    while let Some(row) = found.next().map_err(failure)? {
        let values: Vec<Value> = (0..width)
            .map(|index| encoded(row.get::<_, Sql>(index).expect("cell")))
            .collect();
        rows.push(Value::Array(values));
    }
    drop(found);
    let affected: u64 = if width == 0 { connection.changes() } else { 0 };

    Ok(
        json!({ "cols": cols, "rows": rows, "affected_row_count": affected, "last_insert_rowid": null }),
    )
}

fn failure(err: rusqlite::Error) -> String {
    match err {
        rusqlite::Error::SqlInputError { msg, offset, .. } => {
            format!("SQL input error: {} (at offset {})", msg, offset)
        }
        rusqlite::Error::MultipleStatement => {
            "SQL string contains more than one statement".to_string()
        }
        rusqlite::Error::SqliteFailure(_, Some(message)) => format!("SQLite error: {}", message),
        err => format!("SQLite error: {}", err),
    }
}

fn decoded(value: &Value) -> Sql {
    match value["type"].as_str() {
        Some("integer") => Sql::Integer(value["value"].as_str().unwrap().parse().unwrap()),
        Some("float") => Sql::Real(value["value"].as_f64().unwrap()),
        Some("text") => Sql::Text(value["value"].as_str().unwrap().to_string()),
        Some("blob") => Sql::Blob(STANDARD.decode(value["base64"].as_str().unwrap()).unwrap()),
        _ => Sql::Null,
    }
}

fn encoded(value: Sql) -> Value {
    match value {
        Sql::Null => json!({ "type": "null" }),
        Sql::Integer(number) => json!({ "type": "integer", "value": number.to_string() }),
        Sql::Real(number) => json!({ "type": "float", "value": number }),
        Sql::Text(text) => json!({ "type": "text", "value": text }),
        Sql::Blob(bytes) => json!({ "type": "blob", "base64": STANDARD_NO_PAD.encode(bytes) }),
    }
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

async fn connected(port: u16, read_only: bool) -> State {
    let state: State = State::default();
    let result: Value = call(
        &state,
        "connect",
        json!({
            "engine": "turso",
            "fields": { "url": format!("http://127.0.0.1:{}", port), "auth_token": TOKEN },
            "read_only": read_only,
        }),
    )
    .await
    .unwrap();
    assert_eq!(result["database"], "127");
    assert!(
        result["server"]
            .as_str()
            .unwrap()
            .starts_with("Turso (SQLite 3.")
    );

    state
}

async fn execute(state: &State, session: Option<&str>, statement: &str) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({ "database": "127", "session": session, "query_id": "q", "statement": statement, "limit": 100 }),
    )
    .await
}

#[test]
fn endpoints() {
    assert_eq!(
        turso::endpoint("libsql://shop-acme.turso.io").unwrap(),
        (
            "https://shop-acme.turso.io".to_string(),
            "shop-acme".to_string()
        )
    );
    assert_eq!(
        turso::endpoint("https://shop-acme.aws-us-east-1.turso.io/?authToken=x").unwrap(),
        (
            "https://shop-acme.aws-us-east-1.turso.io".to_string(),
            "shop-acme".to_string()
        )
    );
    assert_eq!(
        turso::endpoint("http://db.internal:8080/base/").unwrap().0,
        "http://db.internal:8080/base"
    );
    assert_eq!(
        turso::endpoint("postgres://x").unwrap_err().to_string(),
        "Turso URLs start with libsql://, https:// or http://, not postgres://"
    );
}

#[tokio::test]
async fn connect_errors() {
    let (port, _): (u16, Shared) = fake(true).await;
    let state: State = State::default();

    let err: String = call(
        &state,
        "connect",
        json!({ "engine": "turso", "fields": { "auth_token": TOKEN } }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Missing URL");

    let err: String = call(
        &state,
        "connect",
        json!({ "engine": "turso", "fields": { "url": format!("http://127.0.0.1:{}", port), "auth_token": "wrong" } }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Unauthorized: The JWT is invalid");
}

#[tokio::test]
async fn browse_and_structure() {
    let (port, _): (u16, Shared) = fake(true).await;
    let state: State = connected(port, false).await;

    let databases: Value = call(&state, "databases", json!({})).await.unwrap();
    assert_eq!(databases, json!([{ "name": "127" }]));
    let objects: Value = call(
        &state,
        "objects",
        json!({ "database": "127", "schema": null }),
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

    let first: Value = call(
        &state,
        "browse",
        json!({ "database": "127", "object": "items", "limit": 10, "page": null, "filter": null, "sort": [{ "column": "n", "descending": true }] }),
    )
    .await
    .unwrap();
    assert_eq!(first["rows"][0], json!(["25", "item 25"]));
    assert_eq!(first["rows"].as_array().unwrap().len(), 10);
    assert_eq!(first["next_page"], "10");
    assert_eq!(first["total"], json!({ "count": 25, "exact": true }));
    assert_eq!(first["primary_key"], json!(["n"]));

    let last: Value = call(
        &state,
        "browse",
        json!({ "database": "127", "object": "items", "limit": 10, "page": "20", "filter": "n % 2 = 0", "sort": [] }),
    )
    .await
    .unwrap();
    assert_eq!(last["rows"], json!([]));
    assert_eq!(last["next_page"], Value::Null);
    assert_eq!(last["total"]["count"], 12);

    let books: Value = call(
        &state,
        "browse",
        json!({ "database": "127", "object": "books", "limit": 10, "page": null, "filter": null, "sort": [] }),
    )
    .await
    .unwrap();
    assert_eq!(
        books["rows"][0],
        json!(["1", "1", "The Dispossessed", "9.5", "\\x00ff", "true"])
    );
    assert_eq!(books["columns"][1]["references"]["table"], "authors");

    let err: String = call(
        &state,
        "browse",
        json!({ "database": "127", "object": "items", "limit": 10, "filter": "1); DROP TABLE items; --", "sort": [] }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "A filter can't end the statement");

    let structure: Value = call(
        &state,
        "structure",
        json!({ "database": "127", "object": "books" }),
    )
    .await
    .unwrap();
    assert_eq!(
        structure["foreign_keys"][0]["references"]["table"],
        "authors"
    );
    assert_eq!(structure["size"], Value::Null);

    let graph: Value = call(
        &state,
        "graph",
        json!({ "database": "127", "schema": null }),
    )
    .await
    .unwrap();
    assert_eq!(graph["edges"][0]["to"]["table"], "authors");

    let err: String = call(&state, "objects", json!({ "database": "other" }))
        .await
        .unwrap_err();
    assert_eq!(err, "No such database: other");
}

#[tokio::test]
async fn execute_and_explain() {
    let (port, _): (u16, Shared) = fake(true).await;
    let state: State = connected(port, false).await;

    let result: Value = execute(
        &state,
        None,
        "SELECT id, price, count(*) OVER () AS total, 9007199254740993 AS big FROM books ORDER BY id",
    )
    .await
    .unwrap();
    assert_eq!(result["columns"][0]["type"], "INTEGER");
    assert_eq!(result["columns"][1]["kind"], "float");
    assert_eq!(result["columns"][3]["type"], "INTEGER");
    assert_eq!(
        result["rows"][1],
        json!(["2", "12.0", "3", "9007199254740993"])
    );

    let updated: Value = execute(&state, None, "UPDATE items SET label = 'x' WHERE n <= 3")
        .await
        .unwrap();
    assert_eq!(updated["affected"], 3);

    let err: String = execute(&state, None, "SELEC 1").await.unwrap_err();
    assert_eq!(err, "near \"SELEC\": syntax error");
    let err: String = execute(&state, None, "SELECT 1; SELECT 2")
        .await
        .unwrap_err();
    assert_eq!(err, "SQL string contains more than one statement");

    let plan: Value = call(
        &state,
        "explain",
        json!({ "database": "127", "session": null, "query_id": "q", "statement": "SELECT * FROM books WHERE title = 'x'", "analyze": false }),
    )
    .await
    .unwrap();
    assert_eq!(plan["nodes"][0]["title"], "SEARCH");
    let err: String = call(
        &state,
        "explain",
        json!({ "database": "127", "query_id": "q", "statement": "SELECT 1", "analyze": true }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Turso can't analyze statements");
    let err: String = call(&state, "cancel", json!({ "query_id": "q" }))
        .await
        .unwrap_err();
    assert_eq!(err, "Turso can't cancel queries");
}

#[tokio::test]
async fn apply_and_import() {
    let (port, _): (u16, Shared) = fake(true).await;
    let state: State = connected(port, false).await;

    let changes: Value = json!([
        { "op": "update", "match": { "id": "1" }, "values": { "price": "10.5", "cover": "\\x0102" } },
        { "op": "insert", "values": { "id": "4", "author_id": "2", "title": "Matter" }, "defaults": ["available"] },
        { "op": "delete", "match": { "id": "2" } },
    ]);
    let preview: Value = call(
        &state,
        "apply",
        json!({ "database": "127", "object": "books", "preview": true, "changes": changes }),
    )
    .await
    .unwrap();
    assert_eq!(preview["affected"], Value::Null);
    assert_eq!(preview["statements"].as_array().unwrap().len(), 3);

    let applied: Value = call(
        &state,
        "apply",
        json!({ "database": "127", "object": "books", "changes": changes }),
    )
    .await
    .unwrap();
    assert_eq!(applied["affected"], 3);
    let rows: Value = execute(
        &state,
        None,
        "SELECT id, price, hex(cover), available FROM books ORDER BY id",
    )
    .await
    .unwrap();
    assert_eq!(
        rows["rows"],
        json!([
            ["1", "10.5", "0102", "true"],
            ["3", "8.25", "", "true"],
            ["4", null, "", "true"]
        ])
    );

    let err: String = call(
        &state,
        "apply",
        json!({ "database": "127", "object": "books", "changes": [
            { "op": "update", "match": { "id": "1" }, "values": { "title": "Changed" } },
            { "op": "delete", "match": { "id": "99" } },
        ] }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 2 matched 0 rows");
    let err: String = call(
        &state,
        "apply",
        json!({ "database": "127", "object": "books", "changes": [
            { "op": "insert", "values": { "id": "1", "author_id": "1", "title": "Twice" } },
        ] }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 1: UNIQUE constraint failed: books.id");
    let title: Value = execute(&state, None, "SELECT title FROM books WHERE id = 1")
        .await
        .unwrap();
    assert_eq!(title["rows"], json!([["The Dispossessed"]]));

    let imported: Value = call(
        &state,
        "import",
        json!({ "database": "127", "object": "items", "columns": ["n", "label"], "rows": [["100", "a"], ["101", null]] }),
    )
    .await
    .unwrap();
    assert_eq!(imported, json!({ "inserted": 2 }));
    let err: String = call(
        &state,
        "import",
        json!({ "database": "127", "object": "items", "columns": ["n", "label"], "rows": [["102", "b"], ["1", "dup"]] }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "UNIQUE constraint failed: items.n");
    let count: Value = execute(&state, None, "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(count["rows"], json!([["27"]]));
    let err: String = call(
        &state,
        "import",
        json!({ "database": "127", "object": "items", "columns": ["n"], "rows": [["1"]], "transaction": "t" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "This database can't keep a transaction open between imports"
    );
}

#[tokio::test]
async fn alter_tables() {
    let (port, _): (u16, Shared) = fake(true).await;
    let state: State = connected(port, false).await;

    let altered: Value = call(
        &state,
        "alter",
        json!({ "database": "127", "object": "items", "changes": [
            { "op": "add_column", "column": { "name": "size", "type": "INTEGER", "nullable": true, "default": "0", "comment": null } },
            { "op": "add_index", "index": { "name": "items_label", "columns": ["label"], "unique": false, "method": null, "condition": null } },
        ] }),
    )
    .await
    .unwrap();
    assert_eq!(altered["statements"].as_array().unwrap().len(), 2);

    call(
        &state,
        "alter",
        json!({ "database": "127", "object": "items", "changes": [
            { "op": "alter_column", "name": "label", "rename": null, "type": "TEXT", "nullable": false, "default": "''", "comment": null },
        ] }),
    )
    .await
    .unwrap();
    let structure: Value = call(
        &state,
        "structure",
        json!({ "database": "127", "object": "items" }),
    )
    .await
    .unwrap();
    assert_eq!(structure["columns"][1]["nullable"], false);
    assert_eq!(structure["columns"][2]["name"], "size");
    assert_eq!(structure["indexes"][0]["name"], "items_label");

    let err: String = call(
        &state,
        "alter",
        json!({ "database": "127", "object": "items", "changes": [
            { "op": "add_column", "column": { "name": "n", "type": "INTEGER", "nullable": true, "default": null, "comment": null } },
        ] }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Change 1: The column n already exists");

    let err: String = call(
        &state,
        "alter",
        json!({ "database": "127", "object": "items", "changes": [
            { "op": "add_check", "check": { "name": "small", "expression": "n < 5" } },
        ] }),
    )
    .await
    .unwrap_err();
    assert!(
        err.starts_with("Rebuilding items: CHECK constraint failed"),
        "{}",
        err
    );
    let count: Value = execute(&state, None, "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(count["rows"], json!([["25"]]));

    let err: String = call(
        &state,
        "alter",
        json!({ "database": "127", "object": "books", "changes": [
            { "op": "add_check", "check": { "name": "priced", "expression": "price >= 0" } },
        ] }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "Rebuilding books: error in view cheap_books: no such table: main.books"
    );
}

#[tokio::test]
async fn sessions() {
    let (port, shared): (u16, Shared) = fake(true).await;
    let state: State = connected(port, false).await;

    execute(&state, Some("tab"), "CREATE TEMP TABLE scratch (x)")
        .await
        .unwrap();
    execute(&state, Some("tab"), "INSERT INTO scratch VALUES (1)")
        .await
        .unwrap();
    let kept: Value = execute(&state, Some("tab"), "SELECT x FROM scratch")
        .await
        .unwrap();
    assert_eq!(kept["rows"], json!([["1"]]));
    let err: String = execute(&state, None, "SELECT x FROM scratch")
        .await
        .unwrap_err();
    assert_eq!(err, "no such table: scratch");

    execute(&state, Some("tab"), "BEGIN").await.unwrap();
    execute(&state, Some("tab"), "DELETE FROM items")
        .await
        .unwrap();
    let outside: Value = execute(&state, None, "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(outside["rows"], json!([["25"]]));
    execute(&state, Some("tab"), "ROLLBACK").await.unwrap();

    shared.lock().unwrap().streams.clear();
    let fresh: Value = execute(&state, Some("tab"), "SELECT count(*) FROM items")
        .await
        .unwrap();
    assert_eq!(fresh["rows"], json!([["25"]]));

    execute(&state, Some("tab"), "BEGIN").await.unwrap();
    shared.lock().unwrap().streams.clear();
    let err: String = execute(&state, Some("tab"), "SELECT 1").await.unwrap_err();
    assert_eq!(
        err,
        "Turso closed this session after it sat idle, rolling back its transaction"
    );
    execute(&state, Some("tab"), "SELECT 1").await.unwrap();

    call(&state, "end_session", json!({ "session": "tab" }))
        .await
        .unwrap();
    assert!(shared.lock().unwrap().streams.is_empty());
}

#[tokio::test]
async fn read_only() {
    for honours in [true, false] {
        let (port, _): (u16, Shared) = fake(honours).await;
        let state: State = connected(port, true).await;

        let rows: Value = execute(&state, None, "SELECT count(*) FROM items")
            .await
            .unwrap();
        assert_eq!(rows["rows"], json!([["25"]]));
        let err: String = execute(&state, None, "DELETE FROM items")
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let err: String = execute(&state, Some("tab"), "CREATE TABLE t (x)")
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let rows: Value = execute(&state, Some("tab"), "SELECT count(*) FROM items")
            .await
            .unwrap();
        assert_eq!(rows["rows"], json!([["25"]]));

        let err: String = call(
            &state,
            "apply",
            json!({ "database": "127", "object": "items", "changes": [{ "op": "delete", "match": { "n": "1" } }] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let err: String = call(
            &state,
            "import",
            json!({ "database": "127", "object": "items", "columns": ["n"], "rows": [["500"]] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let err: String = call(
            &state,
            "alter",
            json!({ "database": "127", "object": "items", "changes": [{ "op": "drop_table" }] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");
    }

    let (port, _): (u16, Shared) = fake(false).await;
    let state: State = connected(port, true).await;
    let err: String = execute(&state, None, "SELECT 1; DELETE FROM items")
        .await
        .unwrap_err();
    assert_eq!(err, "Read-only connections run one statement at a time");
}

struct Live {
    token: String,
    url: String,
}

fn live() -> Option<Live> {
    dotenv::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/../.env")).ok();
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
    let (url, token): (String, String) = match (read("TURSO_URL"), read("TURSO_AUTH_TOKEN")) {
        (Some(url), Some(token)) => (url, token),
        _ => {
            println!("skipping: TURSO_URL or TURSO_AUTH_TOKEN is not set");

            return None;
        }
    };
    let host: String = reqwest::Url::parse(&url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string))
        .unwrap_or_default();
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1" && host != "[::1]",
        "refusing to test against a local server"
    );

    Some(Live { token, url })
}

#[tokio::test]
async fn live_round_trip() {
    let live: Live = match live() {
        Some(live) => live,
        None => return,
    };
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(1);
    let suffix: String = format!("{:08x}", hasher.finish() as u32);
    let parent: String = format!("recordcrate_test_{}_authors", suffix);
    let table: String = format!("recordcrate_test_{}_books", suffix);

    let state: State = State::default();
    let connected: Value = call(
        &state,
        "connect",
        json!({ "engine": "turso", "fields": { "url": live.url, "auth_token": live.token } }),
    )
    .await
    .unwrap();
    assert!(
        connected["server"]
            .as_str()
            .unwrap()
            .starts_with("Turso (SQLite 3.")
    );
    let database: String = connected["database"].as_str().unwrap().to_string();
    let run = |statement: String, session: Option<&'static str>| {
        let state: State = Arc::clone(&state);
        let database: String = database.clone();
        async move {
            call(
                &state,
                "execute",
                json!({ "database": database, "session": session, "query_id": "q", "statement": statement, "limit": 100 }),
            )
            .await
        }
    };

    run(
        format!(
            "CREATE TABLE {} (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
            parent
        ),
        None,
    )
    .await
    .unwrap();
    run(
        format!(
            "CREATE TABLE {} (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES {} (id), title TEXT, price REAL, cover BLOB)",
            table, parent
        ),
        None,
    )
    .await
    .unwrap();
    let outcome: Result<(), String> = async {
        run(format!("INSERT INTO {} VALUES (1, 'Ursula')", parent), None).await?;
        let inserted: Value = run(
            format!("INSERT INTO {} VALUES (1, 1, 'a', 9.5, x'00ff'), (2, 1, 'b', NULL, NULL)", table),
            None,
        )
        .await?;
        assert_eq!(inserted["affected"], 2);
        let selected: Value = run(format!("SELECT id, price, cover, 9007199254740993 AS big FROM {} ORDER BY id", table), None).await?;
        assert_eq!(selected["rows"][0], json!(["1", "9.5", "\\x00ff", "9007199254740993"]));
        assert_eq!(selected["columns"][1]["type"], "REAL");
        let err: String = run("SELEC 1".to_string(), None).await.unwrap_err();
        assert_eq!(err, "syntax error around L1:6: `SELEC`");

        let objects: Value = call(&state, "objects", json!({ "database": database })).await?;
        assert!(objects.as_array().unwrap().iter().any(|object| object["name"] == table));
        let page: Value = call(
            &state,
            "browse",
            json!({ "database": database, "object": table, "limit": 1, "filter": "id > 0", "sort": [{ "column": "id", "descending": false }] }),
        )
        .await?;
        assert_eq!(page["rows"], json!([["1", "1", "a", "9.5", "\\x00ff"]]));
        assert_eq!(page["next_page"], "1");
        assert_eq!(page["total"]["count"], 2);
        assert_eq!(page["columns"][1]["references"]["table"], parent);

        let structure: Value = call(&state, "structure", json!({ "database": database, "object": table })).await?;
        assert_eq!(structure["foreign_keys"][0]["references"]["table"], parent);
        let graph: Value = call(&state, "graph", json!({ "database": database, "schema": null })).await?;
        assert!(graph["edges"].as_array().unwrap().iter().any(|edge| edge["from"]["table"] == table));
        let plan: Value = call(
            &state,
            "explain",
            json!({ "database": database, "query_id": "q", "statement": format!("SELECT * FROM {} WHERE id = 1", table) }),
        )
        .await?;
        assert_eq!(plan["nodes"][0]["title"], "SEARCH");

        let applied: Value = call(
            &state,
            "apply",
            json!({ "database": database, "object": table, "changes": [
                { "op": "update", "match": { "id": "2" }, "values": { "title": "c", "cover": "\\x0102" } },
                { "op": "insert", "values": { "id": "3", "author_id": "1", "title": "d" } },
                { "op": "delete", "match": { "id": "1" } },
            ] }),
        )
        .await?;
        assert_eq!(applied["affected"], 3);
        let err: String = call(
            &state,
            "apply",
            json!({ "database": database, "object": table, "changes": [
                { "op": "update", "match": { "id": "2" }, "values": { "title": "lost" } },
                { "op": "delete", "match": { "id": "9" } },
            ] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 2 matched 0 rows");
        let err: String = call(
            &state,
            "apply",
            json!({ "database": database, "object": table, "changes": [{ "op": "insert", "values": { "id": "2", "title": "dup" } }] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("Change 1: UNIQUE constraint failed: {}.id", table));
        let rows: Value = run(format!("SELECT id, title, hex(cover) FROM {} ORDER BY id", table), None).await?;
        assert_eq!(rows["rows"], json!([["2", "c", "0102"], ["3", "d", ""]]));

        let imported: Value = call(
            &state,
            "import",
            json!({ "database": database, "object": table, "columns": ["id", "title"], "rows": [["10", "x"], ["11", null]] }),
        )
        .await?;
        assert_eq!(imported, json!({ "inserted": 2 }));
        let err: String = call(
            &state,
            "import",
            json!({ "database": database, "object": table, "columns": ["id", "title"], "rows": [["12", "y"], ["2", "dup"]] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("UNIQUE constraint failed: {}.id", table));

        call(
            &state,
            "alter",
            json!({ "database": database, "object": table, "changes": [
                { "op": "add_column", "column": { "name": "pages", "type": "INTEGER", "nullable": true, "default": "0", "comment": null } },
                { "op": "add_index", "index": { "name": format!("{}_title", table), "columns": ["title"], "unique": false, "method": null, "condition": null } },
            ] }),
        )
        .await?;
        call(
            &state,
            "alter",
            json!({ "database": database, "object": table, "changes": [
                { "op": "drop_column", "name": "price" },
                { "op": "add_check", "check": { "name": "positive", "expression": "pages >= 0" } },
            ] }),
        )
        .await?;
        let err: String = call(
            &state,
            "alter",
            json!({ "database": database, "object": table, "changes": [
                { "op": "add_check", "check": { "name": "small", "expression": "id < 5" } },
            ] }),
        )
        .await
        .unwrap_err();
        assert!(err.starts_with(&format!("Rebuilding {}: CHECK constraint failed", table)), "{}", err);
        let structure: Value = call(&state, "structure", json!({ "database": database, "object": table })).await?;
        let names: Vec<&str> = structure["columns"].as_array().unwrap().iter().map(|column| column["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["id", "author_id", "title", "cover", "pages"]);
        assert_eq!(structure["checks"][0]["name"], "positive");
        let count: Value = run(format!("SELECT count(*) FROM {}", table), None).await?;
        assert_eq!(count["rows"], json!([["4"]]));

        run("BEGIN".to_string(), Some("live")).await?;
        run(format!("DELETE FROM {}", table), Some("live")).await?;
        let inside: Value = run(format!("SELECT count(*) FROM {}", table), Some("live")).await?;
        assert_eq!(inside["rows"], json!([["0"]]));
        let outside: Value = run(format!("SELECT count(*) FROM {}", table), None).await?;
        assert_eq!(outside["rows"], json!([["4"]]));
        run("ROLLBACK".to_string(), Some("live")).await?;
        call(&state, "end_session", json!({ "session": "live" })).await?;

        run("SELECT 1".to_string(), Some("idle")).await?;
        tokio::time::sleep(Duration::from_secs(12)).await;
        run("SELECT 1".to_string(), Some("idle")).await?;
        run("BEGIN".to_string(), Some("idle")).await?;
        tokio::time::sleep(Duration::from_secs(12)).await;
        let err: String = run("SELECT 1".to_string(), Some("idle")).await.unwrap_err();
        assert_eq!(
            err,
            "Turso closed this session after it sat idle, rolling back its transaction"
        );
        run("SELECT 1".to_string(), Some("idle")).await?;

        let reader: State = State::default();
        call(
            &reader,
            "connect",
            json!({ "engine": "turso", "fields": { "url": live.url, "auth_token": live.token }, "read_only": true }),
        )
        .await?;
        for statement in [format!("DELETE FROM {}", table), format!("CREATE TABLE {}_x (a)", table)] {
            let err: String = call(
                &reader,
                "execute",
                json!({ "database": database, "query_id": "q", "statement": statement, "limit": 10 }),
            )
            .await
            .unwrap_err();
            assert_eq!(err, "This connection is read-only");
        }
        let read: Value = call(
            &reader,
            "execute",
            json!({ "database": database, "session": "r", "query_id": "q", "statement": format!("SELECT count(*) FROM {}", table), "limit": 10 }),
        )
        .await?;
        assert_eq!(read["rows"], json!([["4"]]));

        Ok(())
    }
    .await;
    run(format!("DROP TABLE {}", table), None).await.unwrap();
    run(format!("DROP TABLE {}", parent), None).await.unwrap();
    outcome.unwrap();
}

#[tokio::test]
async fn live_definitions_and_copies() {
    let live: Live = match live() {
        Some(live) => live,
        None => return,
    };
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(2);
    let prefix: String = format!("recordcrate_test_{:08x}", hasher.finish() as u32);
    let table: String = format!("{}_src", prefix);
    let view: String = format!("{}_view", prefix);
    let copy: String = format!("{}_copy", prefix);
    let moved: String = format!("{}_moved", prefix);

    let state: State = State::default();
    let connected: Value = call(
        &state,
        "connect",
        json!({ "engine": "turso", "fields": { "url": live.url, "auth_token": live.token } }),
    )
    .await
    .unwrap();
    let database: String = connected["database"].as_str().unwrap().to_string();
    let run = |statement: String| {
        let state: State = Arc::clone(&state);
        let database: String = database.clone();
        async move {
            call(
                &state,
                "execute",
                json!({ "database": database, "session": null, "query_id": "q", "statement": statement, "limit": 100 }),
            )
            .await
        }
    };
    let alter = |object: &str, changes: Value| {
        let state: State = Arc::clone(&state);
        let params: Value = json!({ "database": database, "object": object, "changes": changes });
        async move { call(&state, "alter", params).await }
    };

    run(format!(
        "CREATE TABLE {} (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        table
    ))
    .await
    .unwrap();
    let outcome: Result<(), String> = async {
        run(format!("CREATE INDEX {}_name ON {} (name)", table, table)).await?;
        run(format!("INSERT INTO {} VALUES (1, 'a'), (2, 'b')", table)).await?;
        run(format!(
            "CREATE VIEW {} AS SELECT name FROM {}",
            view, table
        ))
        .await?;

        let defined: Value = call(
            &state,
            "definition",
            json!({ "database": database, "object": view, "kind": "view" }),
        )
        .await?;
        assert_eq!(
            defined["ddl"],
            format!("CREATE VIEW {} AS SELECT name FROM {}", view, table)
        );
        let err: String = call(
            &state,
            "definition",
            json!({ "database": database, "object": table, "kind": "function" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Turso has no function to show");

        let copied: Value = alter(
            &table,
            json!([{ "op": "copy_table", "name": copy, "data": true }]),
        )
        .await?;
        assert_eq!(
            copied["statements"][1],
            format!("CREATE INDEX \"{}_name\" ON \"{}\" (name)", copy, copy)
        );
        let count: Value = run(format!("SELECT count(*) FROM \"{}\"", copy)).await?;
        assert_eq!(count["rows"], json!([["2"]]));
        let structure: Value = call(
            &state,
            "structure",
            json!({ "database": database, "object": copy }),
        )
        .await?;
        assert_eq!(structure["indexes"][0]["name"], format!("{}_name", copy));

        let renamed: Value = alter(&copy, json!([{ "op": "rename_table", "name": moved }])).await?;
        assert_eq!(
            renamed["statements"],
            json!([format!("ALTER TABLE \"{}\" RENAME TO \"{}\"", copy, moved)])
        );
        let count: Value = run(format!("SELECT count(*) FROM \"{}\"", moved)).await?;
        assert_eq!(count["rows"], json!([["2"]]));

        Ok(())
    }
    .await;
    for statement in [
        format!("DROP VIEW IF EXISTS {}", view),
        format!("DROP TABLE IF EXISTS {}", moved),
        format!("DROP TABLE IF EXISTS {}", copy),
        format!("DROP TABLE IF EXISTS {}", table),
    ] {
        run(statement).await.unwrap();
    }
    outcome.unwrap();
}
