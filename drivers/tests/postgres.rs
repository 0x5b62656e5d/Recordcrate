use drivers::engines::TlsMode;
use drivers::engines::postgres::tls;
use drivers::handler::{self, State};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::{Client, Config};

const GRAPH_LIMIT: Duration = Duration::from_secs(2);
const GRAPH_TABLES: usize = 300;
const SERVER_NAME: &str = "db.example.test";

const SETUP_SQL: &str = r#"
CREATE TABLE items (id int PRIMARY KEY, name text);
INSERT INTO items SELECT g, 'item ' || g FROM generate_series(1, 25) g;
CREATE VIEW items_view AS SELECT * FROM items;
CREATE MATERIALIZED VIEW items_mat AS SELECT * FROM items;
CREATE TABLE parted (id int) PARTITION BY RANGE (id);
CREATE TABLE parted_low PARTITION OF parted FOR VALUES FROM (0) TO (100);
CREATE TABLE "weird ""name""" ("odd ""col""" int, "select" text);
INSERT INTO "weird ""name""" VALUES (2, 'two'), (1, 'one');
CREATE TABLE types (
    id int,
    flag boolean,
    data bytea,
    note text,
    label varchar(10),
    created timestamp,
    created_tz timestamptz,
    day date,
    moment time,
    doc jsonb,
    raw json,
    uid uuid,
    price numeric(10, 2),
    big bigint,
    ratio double precision,
    tags int[]
);
INSERT INTO types VALUES
    (1, true, '\xdeadbeef', NULL, 'hi', '2026-11-10 10:00:12', '2026-11-10 10:00:12+00',
     '2026-11-10', '10:00:12', '{"a": 1}', '{"b":2}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11',
     12.50, 9007199254740993, 1.5, '{1,2}'),
    (2, false, '\x', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
"#;

struct Server {
    config: Config,
    database: String,
    host: String,
    mode: &'static str,
    password: String,
    port: u16,
    user: String,
}

fn server() -> Option<Server> {
    dotenv::dotenv().ok();
    let url: String = match std::env::var("POSTGRES_URL") {
        Ok(url) => url,
        Err(_) => {
            println!("skipping: POSTGRES_URL is not set");

            return None;
        }
    };

    let config: Config = Config::from_str(&url).expect("POSTGRES_URL is not a valid URL");
    let host: String = match config.get_hosts().first() {
        Some(Host::Tcp(host)) => host.clone(),
        _ => panic!("POSTGRES_URL needs a TCP host"),
    };
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1",
        "refusing to test against a local server"
    );
    let mode: &'static str = match config.get_ssl_mode() {
        SslMode::Disable => "disable",
        SslMode::Prefer => "prefer",
        _ => "require",
    };

    Some(Server {
        database: config.get_dbname().unwrap_or("postgres").to_string(),
        host,
        mode,
        password: String::from_utf8(config.get_password().unwrap_or_default().to_vec())
            .expect("password is not UTF-8"),
        port: config.get_ports().first().copied().unwrap_or(5432),
        user: config
            .get_user()
            .expect("POSTGRES_URL needs a user")
            .to_string(),
        config,
    })
}

fn connect_params(server: &Server, database: &str, mode: &str) -> Value {
    json!({
        "engine": "postgres",
        "host": server.host,
        "port": server.port,
        "user": server.user,
        "password": server.password,
        "database": database,
        "path": null,
        "tls": { "mode": mode, "ca_file": null, "cert_file": null, "key_file": null },
    })
}

fn random() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

async fn admin(server: &Server, database: &str) -> Client {
    let mut config: Config = server.config.clone();
    config.dbname(database);
    let connector = tls::connector(TlsMode::Prefer, &None).expect("TLS connector");
    let (client, connection) = config.connect(connector).await.expect("admin connect");
    tokio::spawn(connection);

    client
}

async fn call(state: &State, method: &str, params: Value) -> Result<Value, String> {
    match handler::handle(Arc::clone(state), method.to_string(), Some(params)).await {
        Some(Ok(value)) => Ok(value),
        Some(Err(err)) => Err(err.to_string()),
        None => panic!("unknown method {}", method),
    }
}

async fn connected(server: &Server) -> State {
    let state: State = State::default();
    call(
        &state,
        "connect",
        connect_params(server, &server.database, server.mode),
    )
    .await
    .expect("connect");

    state
}

fn browse(database: &str, schema: &str, object: &str, extra: Value) -> Value {
    let mut params: Value = json!({
        "database": database,
        "schema": schema,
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

async fn with_schema<F, Fut>(server: Server, body: F)
where
    F: FnOnce(Arc<Server>, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let schema: String = format!("recordcrate_test_{}", random());
    let client: Client = admin(&server, &server.database).await;
    client
        .batch_execute(&format!(
            "CREATE SCHEMA {schema}; SET search_path TO {schema}; {SETUP_SQL}"
        ))
        .await
        .expect("setup");

    let server: Arc<Server> = Arc::new(server);
    let outcome = tokio::spawn(body(Arc::clone(&server), schema.clone())).await;

    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .expect("drop scratch schema");
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

#[tokio::test]
async fn not_connected() {
    let state: State = State::default();
    let err: String = call(&state, "databases", json!({})).await.unwrap_err();
    assert_eq!(err, "Not connected");

    let err: String = call(&state, "browse", browse("x", "public", "x", json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, "Not connected");
}

#[tokio::test]
async fn catalog_and_browse() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let state: State = State::default();
        let result: Value = call(
            &state,
            "connect",
            connect_params(&server, &server.database, server.mode),
        )
        .await
        .expect("connect");
        assert!(
            result["server"]
                .as_str()
                .unwrap()
                .starts_with("PostgreSQL ")
        );
        assert_eq!(result["database"], server.database.as_str());

        let databases: Value = call(&state, "databases", json!({})).await.unwrap();
        assert!(
            databases
                .as_array()
                .unwrap()
                .contains(&json!({ "name": server.database }))
        );
        assert!(
            !databases
                .as_array()
                .unwrap()
                .contains(&json!({ "name": "template0" }))
        );

        let schemas: Value = call(&state, "schemas", json!({ "database": server.database }))
            .await
            .unwrap();
        let schemas: &Vec<Value> = schemas.as_array().unwrap();
        assert!(schemas.contains(&json!({ "name": schema })));
        assert!(!schemas.contains(&json!({ "name": "pg_catalog" })));
        assert!(!schemas.contains(&json!({ "name": "information_schema" })));

        let objects: Value = call(
            &state,
            "objects",
            json!({ "database": server.database, "schema": schema }),
        )
        .await
        .unwrap();
        assert_eq!(
            objects,
            json!([
                { "name": "items", "kind": "table" },
                { "name": "items_mat", "kind": "view" },
                { "name": "items_view", "kind": "view" },
                { "name": "parted", "kind": "table" },
                { "name": "types", "kind": "table" },
                { "name": "weird \"name\"", "kind": "table" },
            ])
        );

        let db: &str = &server.database;
        let ascending: Value =
            json!({ "sort": [{ "column": "id", "descending": false }], "limit": 10 });
        let first: Value = call(
            &state,
            "browse",
            browse(db, &schema, "items", ascending.clone()),
        )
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
                "type": "integer",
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
        let second: Value = call(&state, "browse", browse(db, &schema, "items", extra))
            .await
            .unwrap();
        assert_eq!(second["rows"][0][0], "11");
        assert_eq!(second["next_page"], "20");

        let mut extra: Value = ascending.clone();
        extra["page"] = second["next_page"].clone();
        let last: Value = call(&state, "browse", browse(db, &schema, "items", extra))
            .await
            .unwrap();
        assert_eq!(last["rows"].as_array().unwrap().len(), 5);
        assert_eq!(last["rows"][4][0], "25");
        assert_eq!(last["next_page"], Value::Null);

        let descending: Value = call(
            &state,
            "browse",
            browse(
                db,
                &schema,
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
                db,
                &schema,
                "items",
                json!({ "sort": [{ "column": "id; DROP TABLE items", "descending": false }] }),
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Unknown sort column: id; DROP TABLE items");

        let err: String = call(&state, "browse", browse(db, &schema, "missing", json!({})))
            .await
            .unwrap_err();
        assert!(err.starts_with("No such table"), "{}", err);

        let err: String = call(
            &state,
            "browse",
            browse(db, &schema, "items", json!({ "page": "x" })),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Invalid page: x");

        let view: Value = call(
            &state,
            "browse",
            browse(db, &schema, "items_view", json!({ "limit": 5 })),
        )
        .await
        .unwrap();
        assert_eq!(view["rows"].as_array().unwrap().len(), 5);
        assert_eq!(view["total"], Value::Null);

        let weird: Value = call(
            &state,
            "browse",
            browse(
                db,
                &schema,
                "weird \"name\"",
                json!({ "sort": [{ "column": "odd \"col\"", "descending": false }] }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(weird["rows"], json!([["1", "one"], ["2", "two"]]));
        assert_eq!(weird["columns"][1]["name"], "select");

        let types: Value = call(
            &state,
            "browse",
            browse(
                db,
                &schema,
                "types",
                json!({ "sort": [{ "column": "id", "descending": false }] }),
            ),
        )
        .await
        .unwrap();
        let expected: [(&str, &str, Value, Value); 15] = [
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
            ("created_tz", "timestamp", Value::Null, Value::Null),
            ("day", "date", json!("2026-11-10"), Value::Null),
            ("moment", "time", json!("10:00:12"), Value::Null),
            ("doc", "json", json!("{\"a\": 1}"), Value::Null),
            ("raw", "json", json!("{\"b\":2}"), Value::Null),
            (
                "uid",
                "uuid",
                json!("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
                Value::Null,
            ),
            ("price", "decimal", json!("12.50"), Value::Null),
            ("big", "integer", json!("9007199254740993"), Value::Null),
            ("ratio", "float", json!("1.5"), Value::Null),
            ("tags", "other", json!("{1,2}"), Value::Null),
        ];
        for (name, expected_kind, first, second) in expected {
            assert_eq!(kind(&types, name), expected_kind, "kind of {}", name);
            if name != "created_tz" {
                assert_eq!(column(&types, 0, name), first, "row 1 {}", name);
            }
            assert_eq!(column(&types, 1, name), second, "row 2 {}", name);
        }
        assert!(
            column(&types, 0, "created_tz")
                .as_str()
                .unwrap()
                .starts_with("2026-11-10")
        );
        assert_eq!(types["columns"][4]["type"], "character varying(10)");
        assert_eq!(types["columns"][12]["type"], "numeric(10,2)");
    })
    .await;
}

#[tokio::test]
async fn switches_database() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let scratch: String = format!("recordcrate_test_{}", random());
    let client: Client = admin(&server, &server.database).await;
    client
        .batch_execute(&format!("CREATE DATABASE {}", scratch))
        .await
        .expect("create scratch database");

    let server: Arc<Server> = Arc::new(server);
    let outcome = tokio::spawn({
        let server: Arc<Server> = Arc::clone(&server);
        let scratch: String = scratch.clone();
        async move {
            let setup: Client = admin(&server, &scratch).await;
            setup
                .batch_execute(
                    "CREATE TABLE notes (body text); INSERT INTO notes VALUES ('elsewhere')",
                )
                .await
                .expect("setup scratch database");

            let state: State = connected(&server).await;
            let databases: Value = call(&state, "databases", json!({})).await.unwrap();
            assert!(
                databases
                    .as_array()
                    .unwrap()
                    .contains(&json!({ "name": scratch }))
            );

            let schemas: Value = call(&state, "schemas", json!({ "database": scratch }))
                .await
                .unwrap();
            assert!(
                schemas
                    .as_array()
                    .unwrap()
                    .contains(&json!({ "name": "public" }))
            );

            let objects: Value = call(
                &state,
                "objects",
                json!({ "database": scratch, "schema": "public" }),
            )
            .await
            .unwrap();
            assert_eq!(objects, json!([{ "name": "notes", "kind": "table" }]));

            let page: Value = call(
                &state,
                "browse",
                browse(&scratch, "public", "notes", json!({})),
            )
            .await
            .unwrap();
            assert_eq!(page["rows"], json!([["elsewhere"]]));

            let home: Value = call(&state, "schemas", json!({ "database": server.database }))
                .await
                .unwrap();
            assert!(
                home.as_array()
                    .unwrap()
                    .contains(&json!({ "name": "public" }))
            );
        }
    })
    .await;

    client
        .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", scratch))
        .await
        .expect("drop scratch database");
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

#[tokio::test]
async fn tls_require() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = State::default();
    let result: Result<Value, String> = call(
        &state,
        "connect",
        connect_params(&server, &server.database, "require"),
    )
    .await;
    match result {
        Ok(result) => assert!(
            result["server"]
                .as_str()
                .unwrap()
                .starts_with("PostgreSQL ")
        ),
        Err(err) if err.contains("does not support TLS") => {
            println!("skipping: server does not support TLS ({})", err)
        }
        Err(err) => panic!("require failed: {}", err),
    }

    let verified: Result<Value, String> = call(
        &state,
        "connect",
        connect_params(&server, &server.database, "verify-full"),
    )
    .await;
    println!(
        "verify-full: {:?}",
        verified.map(|result| result["server"].clone())
    );
}

#[tokio::test]
async fn tls_server_name() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port: u16 = listener.local_addr().expect("local address").port();
    let hello = tokio::spawn(async move {
        let (mut stream, _): (TcpStream, _) = listener.accept().await.expect("accept");
        let mut request: [u8; 8] = [0; 8];
        stream.read_exact(&mut request).await.expect("SSL request");
        stream.write_all(b"S").await.expect("SSL reply");

        let mut header: [u8; 5] = [0; 5];
        stream.read_exact(&mut header).await.expect("record header");
        let mut hello: Vec<u8> = vec![0; u16::from_be_bytes([header[3], header[4]]) as usize];
        stream.read_exact(&mut hello).await.expect("client hello");

        hello
    });

    let params: Value = json!({
        "engine": "postgres",
        "host": "127.0.0.1",
        "port": port,
        "user": "nobody",
        "tls": { "mode": "verify-full", "server_name": SERVER_NAME },
    });
    let err: String = call(&State::default(), "connect", params)
        .await
        .unwrap_err();
    println!("handshake: {}", err);

    let hello: Vec<u8> = hello.await.expect("listener");
    assert!(
        hello
            .windows(SERVER_NAME.len())
            .any(|window| window == SERVER_NAME.as_bytes()),
        "the client hello has no SNI for {}",
        SERVER_NAME
    );
}

#[tokio::test]
async fn bad_params() {
    let state: State = State::default();
    let err: String = call(&state, "connect", json!({ "engine": "oracle" }))
        .await
        .unwrap_err();
    assert_eq!(err, "Unknown engine: oracle");

    let err: String = call(&state, "connect", json!({ "host": "x" }))
        .await
        .unwrap_err();
    assert!(
        err.starts_with("Invalid params: missing field `engine`"),
        "{}",
        err
    );

    let err: String = call(
        &state,
        "connect",
        json!({ "engine": "postgres", "host": "x", "user": "x", "tls": { "mode": "maybe" } }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Unknown TLS mode: maybe");
}

#[tokio::test]
async fn bad_password() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let mut params: Value = connect_params(&server, &server.database, server.mode);
    params["password"] = json!("definitely wrong");
    let err: String = call(&State::default(), "connect", params)
        .await
        .unwrap_err();
    println!("bad password: {}", err);
    assert!(err.starts_with("password authentication failed"), "{}", err);
}

async fn execute(
    state: &State,
    database: &str,
    session: Option<&str>,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": database,
            "session": session,
            "query_id": random(),
            "statement": statement,
            "limit": limit,
        }),
    )
    .await
}

#[tokio::test]
async fn execute_statements() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let state: State = connected(&server).await;
        let db: &str = &server.database;

        let select: Value = execute(
            &state,
            db,
            Some("a"),
            &format!(
                "SELECT id, name, id > 1 AS later, NOT id > 1 AS first, label, price, doc, \
                 created, data FROM {schema}.items JOIN {schema}.types USING (id) ORDER BY id"
            ),
            100,
        )
        .await
        .unwrap();
        assert_eq!(
            select["columns"],
            json!([
                { "name": "id", "type": "integer", "kind": "integer" },
                { "name": "name", "type": "text", "kind": "text" },
                { "name": "later", "type": "boolean", "kind": "boolean" },
                { "name": "first", "type": "boolean", "kind": "boolean" },
                { "name": "label", "type": "character varying(10)", "kind": "text" },
                { "name": "price", "type": "numeric(10,2)", "kind": "decimal" },
                { "name": "doc", "type": "jsonb", "kind": "json" },
                { "name": "created", "type": "timestamp without time zone", "kind": "timestamp" },
                { "name": "data", "type": "bytea", "kind": "bytes" },
            ])
        );
        assert_eq!(
            select["rows"],
            json!([
                [
                    "1",
                    "item 1",
                    "false",
                    "true",
                    "hi",
                    "12.50",
                    "{\"a\": 1}",
                    "2026-11-10 10:00:12",
                    "\\xdeadbeef"
                ],
                [
                    "2", "item 2", "true", "false", null, null, null, null, "\\x"
                ],
            ])
        );
        assert_eq!(select["affected"], Value::Null);
        assert_eq!(select["truncated"], false);

        let shared: Value = execute(&state, db, None, "SELECT true AS yes", 10)
            .await
            .unwrap();
        assert_eq!(shared["rows"], json!([["true"]]));

        let created: Value = execute(
            &state,
            db,
            Some("a"),
            &format!("CREATE TABLE {schema}.scratch (id int, note text)"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            created,
            json!({ "columns": [], "rows": [], "affected": null, "truncated": false })
        );

        let cases: [(String, Value); 4] = [
            (
                format!("INSERT INTO {schema}.scratch SELECT g, 'n' FROM generate_series(1, 5) g"),
                json!(5),
            ),
            (
                format!("UPDATE {schema}.scratch SET note = 'm' WHERE id > 3"),
                json!(2),
            ),
            (
                format!("-- tidy up\nDELETE FROM {schema}.scratch WHERE id = 1"),
                json!(1),
            ),
            (
                format!("UPDATE {schema}.scratch SET id = 0 WHERE false"),
                json!(0),
            ),
        ];
        for (statement, affected) in cases {
            let result: Value = execute(&state, db, Some("a"), &statement, 10)
                .await
                .unwrap();
            assert_eq!(result["affected"], affected, "{}", statement);
            assert_eq!(result["columns"], json!([]), "{}", statement);
        }

        let returning: Value = execute(
            &state,
            db,
            Some("a"),
            &format!("DELETE FROM {schema}.scratch WHERE id = 2 RETURNING id"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(returning["rows"], json!([["2"]]));
        assert_eq!(returning["affected"], Value::Null);

        let explained: Value = execute(
            &state,
            db,
            Some("a"),
            &format!("EXPLAIN SELECT * FROM {schema}.items"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(explained["columns"][0]["name"], "QUERY PLAN");
        assert_eq!(explained["columns"][0]["kind"], "text");

        let done: Value = execute(&state, db, Some("a"), "DO $$ BEGIN PERFORM 1; END $$", 10)
            .await
            .unwrap();
        assert_eq!(done["columns"], json!([]));
        assert_eq!(done["affected"], Value::Null);

        let err: String = execute(&state, db, Some("a"), "SELECT * FORM items", 10)
            .await
            .unwrap_err();
        assert_eq!(err, "syntax error at or near \"FORM\" (at character 10)");

        let err: String = execute(&state, db, Some("a"), "SELECT nope FROM pg_class", 10)
            .await
            .unwrap_err();
        assert_eq!(err, "column \"nope\" does not exist (at character 8)");
    })
    .await;
}

#[tokio::test]
async fn execute_without_types() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = connected(&server).await;
    let result: Value = execute(
        &state,
        &server.database,
        Some("a"),
        "SELECT 1 AS one; SELECT true AS yes, 'x' AS letter",
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        result["columns"],
        json!([
            { "name": "yes", "type": "unknown", "kind": "other" },
            { "name": "letter", "type": "unknown", "kind": "other" },
        ])
    );
    assert_eq!(result["rows"], json!([["t", "x"]]));
}

#[tokio::test]
async fn execute_truncates() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = connected(&server).await;
    let db: &str = &server.database;
    for session in [Some("a"), None] {
        let started: std::time::Instant = std::time::Instant::now();
        let result: Value = execute(
            &state,
            db,
            session,
            "SELECT generate_series(1, 100000000) AS g, repeat('x', 100) AS pad",
            10,
        )
        .await
        .unwrap();
        assert!(
            started.elapsed().as_secs() < 10,
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(result["rows"].as_array().unwrap().len(), 10);
        assert_eq!(result["rows"][9][0], "10");
        assert_eq!(result["truncated"], true);

        let next: Value = execute(&state, db, session, "SELECT 1 AS one", 10)
            .await
            .unwrap();
        assert_eq!(next["rows"], json!([["1"]]));
        assert_eq!(next["truncated"], false);
    }

    let exact: Value = execute(&state, db, Some("a"), "SELECT generate_series(1, 3)", 3)
        .await
        .unwrap();
    assert_eq!(exact["rows"].as_array().unwrap().len(), 3);
    assert_eq!(exact["truncated"], false);
}

#[tokio::test]
async fn execute_truncates_in_transaction() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = connected(&server).await;
    let db: &str = &server.database;
    execute(&state, db, Some("a"), "BEGIN", 10).await.unwrap();
    execute(&state, db, Some("a"), "CREATE TEMP TABLE kept (id int)", 10)
        .await
        .unwrap();
    let result: Value = execute(
        &state,
        db,
        Some("a"),
        "SELECT generate_series(1, 2000000) AS g",
        5,
    )
    .await
    .unwrap();
    assert_eq!(result["truncated"], true);

    let kept: Value = execute(&state, db, Some("a"), "SELECT count(*) FROM kept", 10)
        .await
        .unwrap();
    assert_eq!(kept["rows"], json!([["0"]]));
    execute(&state, db, Some("a"), "ROLLBACK", 10)
        .await
        .unwrap();
}

#[tokio::test]
async fn execute_sessions() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let state: State = connected(&server).await;
        let db: &str = &server.database;
        let count: String = format!("SELECT count(*) FROM {schema}.items WHERE id = 100");

        execute(&state, db, Some("a"), "BEGIN", 10).await.unwrap();
        let inserted: Value = execute(
            &state,
            db,
            Some("a"),
            &format!("INSERT INTO {schema}.items VALUES (100, 'pending')"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(inserted["affected"], 1);

        let inside: Value = execute(&state, db, Some("a"), &count, 10).await.unwrap();
        assert_eq!(inside["rows"], json!([["1"]]));
        let outside: Value = execute(&state, db, Some("b"), &count, 10).await.unwrap();
        assert_eq!(outside["rows"], json!([["0"]]));
        let shared: Value = execute(&state, db, None, &count, 10).await.unwrap();
        assert_eq!(shared["rows"], json!([["0"]]));

        let ended: Value = call(&state, "end_session", json!({ "session": "a" }))
            .await
            .unwrap();
        assert_eq!(ended, json!({}));

        let after: Value = execute(&state, db, Some("a"), &count, 10).await.unwrap();
        assert_eq!(after["rows"], json!([["0"]]));
        let other: Value = execute(&state, db, Some("b"), &count, 10).await.unwrap();
        assert_eq!(other["rows"], json!([["0"]]));
    })
    .await;
}

#[tokio::test]
async fn execute_cancel() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = connected(&server).await;
    let database: String = server.database.clone();
    let running = tokio::spawn({
        let state: State = Arc::clone(&state);
        async move {
            call(
                &state,
                "execute",
                json!({
                    "database": database,
                    "session": "slow",
                    "query_id": "sleeper",
                    "statement": "SELECT pg_sleep(30)",
                    "limit": 10,
                }),
            )
            .await
        }
    });

    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let started: std::time::Instant = std::time::Instant::now();
    let cancelled: Value = call(&state, "cancel", json!({ "query_id": "sleeper" }))
        .await
        .unwrap();
    assert_eq!(cancelled, json!({}));
    let err: String = running.await.unwrap().unwrap_err();
    assert_eq!(err, "Query cancelled");
    assert!(
        started.elapsed().as_secs() < 3,
        "took {:?}",
        started.elapsed()
    );

    let next: Value = execute(&state, &server.database, Some("slow"), "SELECT 1", 10)
        .await
        .unwrap();
    assert_eq!(next["rows"], json!([["1"]]));

    let unknown: Value = call(&state, "cancel", json!({ "query_id": "sleeper" }))
        .await
        .unwrap();
    assert_eq!(unknown, json!({}));
}

const METADATA_SQL: &str = r#"
CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE DOMAIN feeling AS mood;
CREATE TABLE owners (id int PRIMARY KEY);
CREATE TABLE pairs (b int, a int, note text, PRIMARY KEY (a, b));
CREATE TABLE meta (
    id serial PRIMARY KEY,
    owner_id int NOT NULL REFERENCES owners (id),
    label text DEFAULT 'none',
    mood mood,
    feeling feeling,
    a int,
    b int,
    FOREIGN KEY (a, b) REFERENCES pairs (a, b)
);
CREATE VIEW meta_view AS SELECT * FROM meta;
CREATE TABLE loose (x int, y text);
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
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let setup: Client = admin(&server, &server.database).await;
        setup
            .batch_execute(&format!("SET search_path TO {schema}; {METADATA_SQL}"))
            .await
            .expect("setup metadata");
        let state: State = connected(&server).await;
        let db: &str = &server.database;

        let meta: Value = call(&state, "browse", browse(db, &schema, "meta", json!({})))
            .await
            .unwrap();
        assert_eq!(meta["primary_key"], json!(["id"]));

        let id: Value = described(&meta, "id");
        assert_eq!(id["nullable"], false);
        assert!(
            id["default"].as_str().unwrap().starts_with("nextval("),
            "{}",
            id["default"]
        );

        assert_eq!(
            described(&meta, "owner_id"),
            json!({
                "name": "owner_id",
                "type": "integer",
                "kind": "integer",
                "nullable": false,
                "default": null,
                "values": null,
                "references": { "schema": schema, "table": "owners", "column": "id" },
            })
        );

        let label: Value = described(&meta, "label");
        assert_eq!(label["nullable"], true);
        assert_eq!(label["default"], "'none'::text");
        assert_eq!(label["references"], Value::Null);

        for name in ["mood", "feeling"] {
            let column: Value = described(&meta, name);
            assert_eq!(column["values"], json!(["sad", "ok", "happy"]), "{}", name);
            assert_eq!(column["kind"], "text", "{}", name);
        }
        assert_eq!(described(&meta, "label")["values"], Value::Null);

        assert_eq!(described(&meta, "a")["references"], Value::Null);
        assert_eq!(described(&meta, "b")["references"], Value::Null);

        let pairs: Value = call(&state, "browse", browse(db, &schema, "pairs", json!({})))
            .await
            .unwrap();
        assert_eq!(pairs["primary_key"], json!(["a", "b"]));

        let view: Value = call(
            &state,
            "browse",
            browse(db, &schema, "meta_view", json!({})),
        )
        .await
        .unwrap();
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(
            described(&view, "mood")["values"],
            json!(["sad", "ok", "happy"])
        );

        let loose: Value = call(&state, "browse", browse(db, &schema, "loose", json!({})))
            .await
            .unwrap();
        assert_eq!(loose["primary_key"], json!([]));
        assert_eq!(described(&loose, "x")["nullable"], true);
    })
    .await;
}

#[tokio::test]
async fn browse_filters() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let state: State = connected(&server).await;
        let db: &str = &server.database;
        let filtered = |filter: &str| {
            browse(
                db,
                &schema,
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

        let blank: Value = call(&state, "browse", filtered("  ")).await.unwrap();
        assert_eq!(blank["total"], json!({ "count": 25, "exact": true }));

        let err: String = call(&state, "browse", filtered("nope > 1"))
            .await
            .unwrap_err();
        assert_eq!(err, "column \"nope\" does not exist");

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
            filtered("1=1) LIMIT 1; DROP TABLE items; SELECT (1"),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            "cannot insert multiple commands into a prepared statement"
        );

        let survived: Value = call(&state, "browse", browse(db, &schema, "items", json!({})))
            .await
            .unwrap();
        assert_eq!(survived["total"], json!({ "count": 25, "exact": true }));
    })
    .await;
}

const EDITS_SQL: &str = r#"
CREATE TABLE edits (
    id int PRIMARY KEY,
    name text NOT NULL,
    note text,
    flag boolean,
    data bytea,
    label varchar(3),
    created timestamptz NOT NULL DEFAULT now(),
    mood text DEFAULT 'calm'
);
INSERT INTO edits (id, name, note) VALUES (1, 'one', 'first'), (2, 'two', NULL), (3, 'three', 'x');
CREATE TABLE logs (msg text, doc json, n int);
INSERT INTO logs VALUES ('a', '{"x":1}', 1), ('dup', NULL, 2), ('dup', NULL, 2);
"#;

async fn apply(
    state: &State,
    database: &str,
    schema: &str,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "apply",
        json!({
            "database": database,
            "schema": schema,
            "object": object,
            "preview": preview,
            "changes": changes,
        }),
    )
    .await
}

async fn rows(state: &State, database: &str, schema: &str, object: &str, sort: &str) -> Value {
    call(
        state,
        "browse",
        browse(
            database,
            schema,
            object,
            json!({ "sort": [{ "column": sort, "descending": false }] }),
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn apply_changes() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let setup: Client = admin(&server, &server.database).await;
        setup
            .batch_execute(&format!("SET search_path TO {schema}; {EDITS_SQL}"))
            .await
            .expect("setup edits");
        let state: State = connected(&server).await;
        let db: &str = &server.database;

        let applied: Value = apply(
            &state,
            db,
            &schema,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "uno", "note": null }, "defaults": [] },
                { "op": "insert", "match": null, "values": { "id": "4", "name": "four" }, "defaults": ["created", "mood"] },
                { "op": "delete", "match": { "id": "3" }, "values": {}, "defaults": [] },
                { "op": "update", "match": { "id": "2", "note": null }, "values": { "note": "was null" }, "defaults": [] },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 4);
        assert_eq!(applied["statements"].as_array().unwrap().len(), 4);

        let page: Value = rows(&state, db, &schema, "edits", "id").await;
        assert_eq!(page["total"]["count"], 3);
        assert_eq!(column(&page, 0, "name"), "uno");
        assert_eq!(column(&page, 0, "note"), Value::Null);
        assert_eq!(column(&page, 1, "note"), "was null");
        assert_eq!(column(&page, 2, "id"), "4");
        assert_eq!(column(&page, 2, "mood"), "calm");
        assert!(column(&page, 2, "created").is_string());

        let applied: Value = apply(
            &state,
            db,
            &schema,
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
        let page: Value = rows(&state, db, &schema, "edits", "id").await;
        assert_eq!(column(&page, 0, "data"), "\\xdeadbeef");
        assert_eq!(column(&page, 0, "flag"), "true");
        assert_eq!(column(&page, 1, "data"), "\\x");
        assert_eq!(column(&page, 1, "flag"), "false");

        let applied: Value = apply(
            &state,
            db,
            &schema,
            "logs",
            json!([
                { "op": "update", "match": { "msg": "a", "doc": "{\"x\":1}", "n": "1" }, "values": { "n": "10" } },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 1);

        let err: String = apply(
            &state,
            db,
            &schema,
            "logs",
            json!([
                { "op": "update", "match": { "msg": "a", "doc": "{\"x\":1}", "n": "10" }, "values": { "n": "99" } },
                { "op": "delete", "match": { "msg": "dup", "doc": null, "n": "2" } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 2 matched 2 rows");
        let page: Value = rows(&state, db, &schema, "logs", "msg").await;
        assert_eq!(page["rows"][0], json!(["a", "{\"x\":1}", "10"]));
        assert_eq!(page["total"]["count"], 3);

        let err: String = apply(
            &state,
            db,
            &schema,
            "edits",
            json!([{ "op": "update", "match": { "id": "99" }, "values": { "name": "x" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1 matched 0 rows");

        let err: String = apply(
            &state,
            db,
            &schema,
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
            db,
            &schema,
            "edits",
            json!([{ "op": "delete", "match": { "nope": "1" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1: Unknown column: nope");

        let err: String = apply(
            &state,
            db,
            &schema,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "kept?" } },
                { "op": "insert", "values": { "id": "2", "name": "again" } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            "Change 2: duplicate key value violates unique constraint \"edits_pkey\""
        );
        let err: String = apply(
            &state,
            db,
            &schema,
            "edits",
            json!([{ "op": "update", "match": { "id": "1" }, "values": { "label": "toolong" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            "Change 1: value too long for type character varying(3)"
        );
        let page: Value = rows(&state, db, &schema, "edits", "id").await;
        assert_eq!(column(&page, 0, "name"), "uno");

        let preview: Value = apply(
            &state,
            db,
            &schema,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "it's", "note": null } },
                { "op": "insert", "values": { "id": "5", "name": "five", "data": "\\x00ff" }, "defaults": ["mood"] },
                { "op": "delete", "match": { "id": "2" } },
            ]),
            true,
        )
        .await
        .unwrap();
        let table: String = format!("\"{schema}\".\"edits\"");
        assert_eq!(
            preview,
            json!({
                "affected": null,
                "statements": [
                    format!("UPDATE {table} SET \"name\" = 'it''s'::text, \"note\" = NULL WHERE \"id\" = '1'::integer"),
                    format!("INSERT INTO {table} (\"id\", \"name\", \"data\", \"mood\") VALUES ('5'::integer, 'five'::text, '\\x00ff'::bytea, DEFAULT)"),
                    format!("DELETE FROM {table} WHERE \"id\" = '2'::integer"),
                ],
            })
        );
        let preview: Value = apply(
            &state,
            db,
            &schema,
            "logs",
            json!([{ "op": "delete", "match": { "msg": "dup", "doc": null, "n": "2" } }]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            preview["statements"][0],
            format!(
                "DELETE FROM \"{schema}\".\"logs\" WHERE \"msg\"::text = 'dup' AND \"doc\"::text IS NULL AND \"n\"::text = '2'"
            )
        );
        let page: Value = rows(&state, db, &schema, "edits", "id").await;
        assert_eq!(column(&page, 0, "name"), "uno");
        assert_eq!(page["total"]["count"], 3);
    })
    .await;
}

#[tokio::test]
async fn read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &server.database, server.mode);
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: &str = &server.database;

        let err: String = apply(
            &state,
            db,
            &schema,
            "items",
            json!([{ "op": "delete", "match": { "id": "1" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");

        for session in [Some("a"), None] {
            let err: String = execute(
                &state,
                db,
                session,
                &format!("INSERT INTO {schema}.items VALUES (100, 'nope')"),
                10,
            )
            .await
            .unwrap_err();
            assert_eq!(err, "cannot execute INSERT in a read-only transaction");

            let select: Value = execute(
                &state,
                db,
                session,
                &format!("SELECT count(*) FROM {schema}.items"),
                10,
            )
            .await
            .unwrap();
            assert_eq!(select["rows"], json!([["25"]]));
        }

        let page: Value = call(&state, "browse", browse(db, &schema, "items", json!({})))
            .await
            .unwrap();
        assert_eq!(page["total"]["count"], 25);
    })
    .await;
}

#[tokio::test]
async fn unquoted_name_hint() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let scratch: String = format!("recordcrate_test_{}", random());
    let client: Client = admin(&server, &server.database).await;
    client
        .batch_execute(&format!("CREATE DATABASE {}", scratch))
        .await
        .expect("create scratch database");

    let server: Arc<Server> = Arc::new(server);
    let outcome = tokio::spawn({
        let server: Arc<Server> = Arc::clone(&server);
        let scratch: String = scratch.clone();
        async move {
            let setup: Client = admin(&server, &scratch).await;
            setup
                .batch_execute("CREATE TABLE \"John\" (id int); INSERT INTO \"John\" VALUES (1)")
                .await
                .expect("setup scratch database");

            let state: State = State::default();
            call(
                &state,
                "connect",
                connect_params(&server, &scratch, server.mode),
            )
            .await
            .expect("connect");
            let hint: &str = "Postgres lowercases names that aren't in double quotes.";

            for session in [Some("a"), None] {
                let err: String = execute(&state, &scratch, session, "SELECT * FROM John", 10)
                    .await
                    .unwrap_err();
                assert_eq!(
                    err,
                    format!(
                        "relation \"john\" does not exist (at character 15) Did you mean \"John\"? {hint}"
                    )
                );
            }
            let found: Value = execute(&state, &scratch, None, "SELECT * FROM \"John\"", 10)
                .await
                .unwrap();
            assert_eq!(found["rows"], json!([["1"]]));

            let err: String = call(
                &state,
                "browse",
                browse(
                    &scratch,
                    "public",
                    "John",
                    json!({ "filter": "id IN (SELECT id FROM John)" }),
                ),
            )
            .await
            .unwrap_err();
            assert_eq!(
                err,
                format!("relation \"john\" does not exist Did you mean \"John\"? {hint}")
            );

            setup
                .batch_execute("CREATE SCHEMA crm; CREATE TABLE crm.\"John\" (id int)")
                .await
                .expect("setup crm schema");
            let err: String = execute(&state, &scratch, Some("a"), "SELECT * FROM crm.John", 10)
                .await
                .unwrap_err();
            assert_eq!(
                err,
                format!(
                    "relation \"crm.john\" does not exist (at character 15) Did you mean \"crm\".\"John\"? {hint}"
                )
            );

            let err: String = execute(&state, &scratch, Some("a"), "SELECT * FROM John", 10)
                .await
                .unwrap_err();
            assert_eq!(err, "relation \"john\" does not exist (at character 15)");

            let err: String = execute(&state, &scratch, Some("a"), "SELECT * FROM nobody", 10)
                .await
                .unwrap_err();
            assert_eq!(err, "relation \"nobody\" does not exist (at character 15)");
        }
    })
    .await;

    client
        .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", scratch))
        .await
        .expect("drop scratch database");
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

const SHAPES_SQL: &str = r#"
CREATE TYPE mood AS ENUM ('calm', 'busy');
CREATE TABLE parents (pa int, pb text, PRIMARY KEY (pa, pb));
INSERT INTO parents VALUES (1, 'x'), (2, 'y');
CREATE TABLE shapes (
    a int,
    b text,
    label varchar(40) NOT NULL DEFAULT 'none',
    size numeric(10, 2),
    pa int,
    pb text,
    feel mood,
    PRIMARY KEY (a, b),
    CONSTRAINT shapes_size_check CHECK (size >= 0),
    CONSTRAINT shapes_parent_fkey FOREIGN KEY (pa, pb) REFERENCES parents (pa, pb)
        ON UPDATE NO ACTION ON DELETE CASCADE
);
INSERT INTO shapes VALUES (1, 'one', 'first', 1.5, 1, 'x', 'calm'), (2, 'two', 'second', NULL, 2, 'y', NULL);
CREATE UNIQUE INDEX shapes_label_idx ON shapes (label) WHERE size > 0;
CREATE INDEX shapes_lower_idx ON shapes (lower(label::text), a);
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER shapes_touch BEFORE INSERT OR UPDATE ON shapes
    FOR EACH ROW EXECUTE FUNCTION touch();
COMMENT ON TABLE shapes IS 'All the shapes';
COMMENT ON COLUMN shapes.label IS 'What it''s called';
CREATE VIEW shapes_view AS SELECT a, label FROM shapes;
COMMENT ON VIEW shapes_view IS 'Labels';
"#;

async fn structure(state: &State, database: &str, schema: &str, object: &str) -> Value {
    call(
        state,
        "structure",
        json!({ "database": database, "schema": schema, "object": object }),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn structure_of_table_and_view() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let setup: Client = admin(&server, &server.database).await;
        setup
            .batch_execute(&format!("SET search_path TO {schema}; {SHAPES_SQL}"))
            .await
            .expect("setup shapes");
        let state: State = connected(&server).await;
        let db: &str = &server.database;

        let shape: Value = structure(&state, db, &schema, "shapes").await;
        assert_eq!(shape["kind"], "table");
        assert_eq!(shape["comment"], "All the shapes");
        assert_eq!(
            shape["columns"],
            json!([
                { "name": "a", "type": "integer", "nullable": false, "default": null, "comment": null },
                { "name": "b", "type": "text", "nullable": false, "default": null, "comment": null },
                { "name": "label", "type": "character varying(40)", "nullable": false, "default": "'none'::character varying", "comment": "What it's called" },
                { "name": "size", "type": "numeric(10,2)", "nullable": true, "default": null, "comment": null },
                { "name": "pa", "type": "integer", "nullable": true, "default": null, "comment": null },
                { "name": "pb", "type": "text", "nullable": true, "default": null, "comment": null },
                { "name": "feel", "type": format!("{schema}.mood"), "nullable": true, "default": null, "comment": null },
            ])
        );
        assert_eq!(shape["primary_key"], json!(["a", "b"]));
        assert_eq!(
            shape["indexes"],
            json!([
                { "name": "shapes_pkey", "columns": ["a", "b"], "unique": true, "primary": true, "method": "btree", "condition": null },
                { "name": "shapes_label_idx", "columns": ["label"], "unique": true, "primary": false, "method": "btree", "condition": "size > 0::numeric" },
                { "name": "shapes_lower_idx", "columns": ["lower(label::text)", "a"], "unique": false, "primary": false, "method": "btree", "condition": null },
            ])
        );
        assert_eq!(
            shape["foreign_keys"],
            json!([{
                "name": "shapes_parent_fkey",
                "columns": ["pa", "pb"],
                "references": { "schema": schema, "table": "parents", "columns": ["pa", "pb"] },
                "on_update": "no action",
                "on_delete": "cascade",
            }])
        );
        assert_eq!(
            shape["checks"],
            json!([{ "name": "shapes_size_check", "expression": "size >= 0::numeric" }])
        );
        assert_eq!(shape["referenced_by"], json!([]));
        let parents: Value = structure(&state, db, &schema, "parents").await;
        assert_eq!(
            parents["referenced_by"],
            json!([{
                "name": "shapes_parent_fkey",
                "schema": schema,
                "table": "shapes",
                "columns": ["pa", "pb"],
                "references": ["pa", "pb"],
                "on_update": "no action",
                "on_delete": "cascade",
            }])
        );
        let trigger: &Value = &shape["triggers"][0];
        assert_eq!(shape["triggers"].as_array().unwrap().len(), 1);
        assert_eq!(trigger["name"], "shapes_touch");
        assert_eq!(trigger["timing"], "before");
        assert_eq!(trigger["events"], json!(["insert", "update"]));
        assert_eq!(trigger["enabled"], true);
        assert!(trigger["definition"].as_str().unwrap().starts_with("CREATE TRIGGER shapes_touch BEFORE INSERT OR UPDATE"));

        let ddl: &str = shape["ddl"].as_str().unwrap();
        for part in [
            &format!("CREATE TABLE \"{schema}\".\"shapes\" ("),
            "\"label\" character varying(40) DEFAULT 'none'::character varying NOT NULL",
            "CONSTRAINT \"shapes_pkey\" PRIMARY KEY (a, b)",
            "CONSTRAINT \"shapes_size_check\" CHECK (size >= 0::numeric)",
            "CONSTRAINT \"shapes_parent_fkey\" FOREIGN KEY (pa, pb) REFERENCES",
            "ON DELETE CASCADE",
            "CREATE UNIQUE INDEX shapes_label_idx ON",
            "WHERE (size > (0)::numeric);",
            "CREATE INDEX shapes_lower_idx ON",
            "CREATE TRIGGER shapes_touch BEFORE INSERT OR UPDATE",
            &format!("COMMENT ON TABLE \"{schema}\".\"shapes\" IS 'All the shapes';"),
            &format!("COMMENT ON COLUMN \"{schema}\".\"shapes\".\"label\" IS 'What it''s called';"),
        ] {
            assert!(ddl.contains(part), "ddl is missing {}:\n{}", part, ddl);
        }
        assert!(!ddl.contains("CREATE UNIQUE INDEX shapes_pkey"), "{}", ddl);

        let size: &Value = &shape["size"];
        assert!(size["data"].as_i64().unwrap() > 0);
        assert!(size["indexes"].as_i64().unwrap() > 0);
        assert!(size["total"].as_i64().unwrap() >= size["data"].as_i64().unwrap() + size["indexes"].as_i64().unwrap());

        let options: &Value = &shape["options"];
        assert_eq!(options["comments"], true);
        assert_eq!(
            options["actions"],
            json!(["no action", "restrict", "cascade", "set null", "set default"])
        );
        let methods: &Vec<Value> = options["index_methods"].as_array().unwrap();
        for method in ["btree", "hash", "gin", "gist", "brin", "spgist"] {
            assert!(methods.contains(&json!(method)), "{:?}", methods);
        }
        let types: &Vec<Value> = options["types"].as_array().unwrap();
        for name in ["integer", "text", "timestamp with time zone", "jsonb"] {
            assert!(types.contains(&json!(name)), "{:?}", types);
        }
        assert!(types.contains(&json!(format!("{schema}.mood"))), "{:?}", types);

        let view: Value = structure(&state, db, &schema, "shapes_view").await;
        assert_eq!(view["kind"], "view");
        assert_eq!(view["comment"], "Labels");
        assert_eq!(view["columns"][0]["name"], "a");
        assert_eq!(view["columns"][1]["type"], "character varying(40)");
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(view["indexes"], json!([]));
        assert_eq!(view["foreign_keys"], json!([]));
        assert_eq!(view["checks"], json!([]));
        assert_eq!(view["referenced_by"], json!([]));
        assert_eq!(view["size"], Value::Null);
        let ddl: &str = view["ddl"].as_str().unwrap();
        assert!(ddl.starts_with(&format!("CREATE VIEW \"{schema}\".\"shapes_view\" AS\n")), "{}", ddl);
        assert!(ddl.contains(&format!("FROM {schema}.shapes;")), "{}", ddl);
        assert!(
            ddl.contains(&format!("COMMENT ON VIEW \"{schema}\".\"shapes_view\" IS 'Labels';")),
            "{}",
            ddl
        );

        let err: String = call(
            &state,
            "structure",
            json!({ "database": db, "schema": schema, "object": "nope" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("No such table: {schema}.nope"));
    })
    .await;
}

const GADGETS_SQL: &str = r#"
CREATE TABLE owners (id int PRIMARY KEY, code text UNIQUE);
INSERT INTO owners VALUES (1, 'a'), (2, 'b');
CREATE TABLE gadgets (id int PRIMARY KEY, name text NOT NULL, amount text, note text, owner int);
INSERT INTO gadgets VALUES (1, 'one', '10', NULL, 1), (2, 'two', '20', 'x', 2);
CREATE FUNCTION gadget_touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER gadget_touch BEFORE UPDATE ON gadgets FOR EACH ROW EXECUTE FUNCTION gadget_touch();
CREATE INDEX gadgets_name_idx ON gadgets (name);
"#;

async fn alter(
    state: &State,
    database: &str,
    schema: &str,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "alter",
        json!({
            "database": database,
            "schema": schema,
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

async fn gadgets(server: &Server, schema: &str) {
    admin(server, &server.database)
        .await
        .batch_execute(&format!("SET search_path TO {schema}; {GADGETS_SQL}"))
        .await
        .expect("setup gadgets");
}

#[tokio::test]
async fn alter_every_op() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        gadgets(&server, &schema).await;
        let state: State = connected(&server).await;
        let db: &str = &server.database;
        let table: String = format!("\"{schema}\".\"gadgets\"");

        let altered: Value = alter(
            &state,
            db,
            &schema,
            "gadgets",
            json!([
                { "op": "add_column", "column": { "name": "size", "type": "bigint", "nullable": true, "default": "0", "comment": "Bytes" } },
                { "op": "alter_column", "name": "amount", "rename": "price", "type": "integer", "nullable": false, "default": "1", "comment": "Cost" },
                { "op": "drop_column", "name": "note" },
                { "op": "set_primary_key", "columns": ["id", "name"] },
                { "op": "add_index", "index": { "name": "gadgets_price_idx", "columns": ["price"], "unique": true, "method": "btree", "condition": "price > 0" } },
                { "op": "drop_index", "name": "gadgets_name_idx" },
                { "op": "add_foreign_key", "foreign_key": { "name": "gadgets_owner_fkey", "columns": ["owner"], "references": { "schema": null, "table": "owners", "columns": ["id"] }, "on_update": "no action", "on_delete": "cascade" } },
                { "op": "add_check", "check": { "name": "price_positive", "expression": "price >= 0" } },
                { "op": "drop_trigger", "name": "gadget_touch" },
                { "op": "set_comment", "comment": "Gadgets" },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([
                format!("ALTER TABLE {table} ADD COLUMN \"size\" bigint DEFAULT 0"),
                format!("COMMENT ON COLUMN {table}.\"size\" IS 'Bytes'"),
                format!("ALTER TABLE {table} RENAME COLUMN \"amount\" TO \"price\""),
                format!("ALTER TABLE {table} ALTER COLUMN \"price\" TYPE integer USING \"price\"::integer"),
                format!("ALTER TABLE {table} ALTER COLUMN \"price\" SET NOT NULL"),
                format!("ALTER TABLE {table} ALTER COLUMN \"price\" SET DEFAULT 1"),
                format!("COMMENT ON COLUMN {table}.\"price\" IS 'Cost'"),
                format!("ALTER TABLE {table} DROP COLUMN \"note\""),
                format!("ALTER TABLE {table} DROP CONSTRAINT \"gadgets_pkey\""),
                format!("ALTER TABLE {table} ADD PRIMARY KEY (\"id\", \"name\")"),
                format!("CREATE UNIQUE INDEX \"gadgets_price_idx\" ON {table} USING btree (\"price\") WHERE (price > 0)"),
                format!("DROP INDEX \"{schema}\".\"gadgets_name_idx\""),
                format!("ALTER TABLE {table} ADD CONSTRAINT \"gadgets_owner_fkey\" FOREIGN KEY (\"owner\") REFERENCES \"{schema}\".\"owners\" (\"id\") ON UPDATE NO ACTION ON DELETE CASCADE"),
                format!("ALTER TABLE {table} ADD CONSTRAINT \"price_positive\" CHECK (price >= 0)"),
                format!("DROP TRIGGER \"gadget_touch\" ON {table}"),
                format!("COMMENT ON TABLE {table} IS 'Gadgets'"),
            ])
        );

        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(names(&shape["columns"]), ["id", "name", "price", "owner", "size"]);
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": "integer", "nullable": false, "default": "1", "comment": "Cost" })
        );
        assert_eq!(shape["columns"][4]["comment"], "Bytes");
        assert_eq!(shape["primary_key"], json!(["id", "name"]));
        assert_eq!(names(&shape["indexes"]), ["gadgets_pkey", "gadgets_price_idx"]);
        assert_eq!(shape["indexes"][1]["condition"], "price > 0");
        assert_eq!(shape["foreign_keys"][0]["on_delete"], "cascade");
        assert_eq!(shape["checks"], json!([{ "name": "price_positive", "expression": "price >= 0" }]));
        assert_eq!(shape["triggers"], json!([]));
        assert_eq!(shape["comment"], "Gadgets");
        let page: Value = rows(&state, db, &schema, "gadgets", "id").await;
        assert_eq!(column(&page, 0, "price"), "10");
        assert_eq!(column(&page, 1, "size"), "0");

        let altered: Value = alter(
            &state,
            db,
            &schema,
            "gadgets",
            json!([
                { "op": "alter_column", "name": "price", "rename": null, "type": null, "nullable": true, "default": "", "comment": "" },
                { "op": "drop_foreign_key", "name": "gadgets_owner_fkey" },
                { "op": "drop_check", "name": "price_positive" },
                { "op": "set_primary_key", "columns": [] },
                { "op": "set_comment", "comment": "" },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([
                format!("ALTER TABLE {table} ALTER COLUMN \"price\" DROP NOT NULL"),
                format!("ALTER TABLE {table} ALTER COLUMN \"price\" DROP DEFAULT"),
                format!("COMMENT ON COLUMN {table}.\"price\" IS NULL"),
                format!("ALTER TABLE {table} DROP CONSTRAINT \"gadgets_owner_fkey\""),
                format!("ALTER TABLE {table} DROP CONSTRAINT \"price_positive\""),
                format!("ALTER TABLE {table} DROP CONSTRAINT \"gadgets_pkey\""),
                format!("COMMENT ON TABLE {table} IS NULL"),
            ])
        );
        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": "integer", "nullable": true, "default": null, "comment": null })
        );
        assert_eq!(shape["primary_key"], json!([]));
        assert_eq!(shape["foreign_keys"], json!([]));
        assert_eq!(shape["checks"], json!([]));
        assert_eq!(shape["comment"], Value::Null);

        let altered: Value = alter(
            &state,
            db,
            &schema,
            "owners",
            json!([{ "op": "drop_index", "name": "owners_code_key" }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([format!("ALTER TABLE \"{schema}\".\"owners\" DROP CONSTRAINT \"owners_code_key\"")])
        );
        let owners: Value = structure(&state, db, &schema, "owners").await;
        assert_eq!(names(&owners["indexes"]), ["owners_pkey"]);
    })
    .await;
}

#[tokio::test]
async fn alter_rolls_back() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        gadgets(&server, &schema).await;
        let state: State = connected(&server).await;
        let db: &str = &server.database;

        let err: String = alter(
            &state,
            db,
            &schema,
            "gadgets",
            json!([
                { "op": "add_column", "column": { "name": "extra", "type": "text", "nullable": true, "default": null, "comment": null } },
                { "op": "alter_column", "name": "note", "rename": null, "type": null, "nullable": false, "default": null, "comment": null },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Change 2: "), "{}", err);
        assert!(err.contains("contains null values"), "{}", err);
        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(names(&shape["columns"]), ["id", "name", "amount", "note", "owner"]);

        let preview: Value = alter(
            &state,
            db,
            &schema,
            "gadgets",
            json!([{ "op": "drop_column", "name": "note" }]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            preview["statements"],
            json!([format!("ALTER TABLE \"{schema}\".\"gadgets\" DROP COLUMN \"note\"")])
        );
        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(names(&shape["columns"]), ["id", "name", "amount", "note", "owner"]);

        let cases: [(Value, &str); 9] = [
            (
                json!([{ "op": "add_column", "column": { "name": "x", "type": "text; DROP TABLE owners", "nullable": true, "default": null, "comment": null } }]),
                "Change 1: Invalid type: text; DROP TABLE owners",
            ),
            (
                json!([{ "op": "alter_column", "name": "amount", "type": "int --", "rename": null, "nullable": null, "default": null, "comment": null }]),
                "Change 1: Invalid type: int --",
            ),
            (
                json!([
                    { "op": "drop_column", "name": "note" },
                    { "op": "drop_column", "name": "nope" },
                ]),
                "Change 2: No such column: nope",
            ),
            (
                json!([{ "op": "add_index", "index": { "name": "i", "columns": ["name"], "unique": false, "method": "zigzag", "condition": null } }]),
                "Change 1: Unknown index method: zigzag",
            ),
            (
                json!([{ "op": "add_foreign_key", "foreign_key": { "name": "f", "columns": ["owner"], "references": { "schema": null, "table": "owners", "columns": ["id"] }, "on_update": "explode", "on_delete": "cascade" } }]),
                "Change 1: Invalid action: explode",
            ),
            (
                json!([{ "op": "drop_check", "name": "nope" }]),
                "Change 1: No such check: nope",
            ),
            (
                json!([{ "op": "add_index", "index": { "name": "gadgets_name_idx", "columns": ["name"], "unique": false, "method": null, "condition": null } }]),
                "Change 1: The index gadgets_name_idx already exists",
            ),
            (
                json!([{ "op": "drop_column", "name": "note" }, { "op": "truncate_table" }]),
                "truncate_table must be the only change",
            ),
            (json!([{ "op": "explode" }]), "Change 1: Unknown op: explode"),
        ];
        for (changes, expected) in cases {
            let err: String = alter(&state, db, &schema, "gadgets", changes, false)
                .await
                .unwrap_err();
            assert_eq!(err, expected);
        }
        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(names(&shape["columns"]), ["id", "name", "amount", "note", "owner"]);
    })
    .await;
}

#[tokio::test]
async fn alter_whole_tables() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let state: State = connected(&server).await;
        let db: &str = &server.database;
        let table: String = format!("\"{schema}\".\"fresh\"");

        let altered: Value = alter(
            &state,
            db,
            &schema,
            "fresh",
            json!([{
                "op": "create_table",
                "columns": [
                    { "name": "id", "type": "integer", "nullable": false, "default": null, "comment": null },
                    { "name": "label", "type": "varchar(20)", "nullable": true, "default": "'x'", "comment": "Label" },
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
                format!("CREATE TABLE {table} (\n    \"id\" integer NOT NULL,\n    \"label\" varchar(20) DEFAULT 'x',\n    PRIMARY KEY (\"id\")\n)"),
                format!("COMMENT ON COLUMN {table}.\"label\" IS 'Label'"),
            ])
        );
        let shape: Value = structure(&state, db, &schema, "fresh").await;
        assert_eq!(shape["primary_key"], json!(["id"]));
        assert_eq!(shape["columns"][1]["type"], "character varying(20)");
        assert_eq!(shape["columns"][1]["comment"], "Label");

        execute(&state, db, None, &format!("INSERT INTO {table} (id) VALUES (1), (2)"), 10)
            .await
            .unwrap();
        let altered: Value = alter(&state, db, &schema, "fresh", json!([{ "op": "truncate_table" }]), false)
            .await
            .unwrap();
        assert_eq!(altered["statements"], json!([format!("TRUNCATE TABLE {table}")]));
        let page: Value = rows(&state, db, &schema, "fresh", "id").await;
        assert_eq!(page["total"]["count"], 0);

        let altered: Value = alter(&state, db, &schema, "fresh", json!([{ "op": "drop_table" }]), false)
            .await
            .unwrap();
        assert_eq!(altered["statements"], json!([format!("DROP TABLE {table}")]));
        let err: String = call(
            &state,
            "structure",
            json!({ "database": db, "schema": schema, "object": "fresh" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("No such table: {schema}.fresh"));
    })
    .await;
}

#[tokio::test]
async fn alter_read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_schema(server, |server, schema| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &server.database, server.mode);
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: &str = &server.database;
        let changes: Value = json!([{ "op": "drop_column", "name": "name" }]);

        let err: String = alter(&state, db, &schema, "items", changes.clone(), false)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");

        let preview: Value = alter(&state, db, &schema, "items", changes, true)
            .await
            .unwrap();
        assert_eq!(
            preview["statements"],
            json!([format!(
                "ALTER TABLE \"{schema}\".\"items\" DROP COLUMN \"name\""
            )])
        );
        let shape: Value = structure(&state, db, &schema, "items").await;
        assert_eq!(names(&shape["columns"]), ["id", "name"]);
    })
    .await;
}

const GRAPH_SQL: &str = r#"
CREATE TABLE {far}.regions (code text PRIMARY KEY, name text NOT NULL);
CREATE TABLE accounts (
    id bigint PRIMARY KEY,
    email text NOT NULL UNIQUE,
    region text REFERENCES {far}.regions ON DELETE SET NULL
);
CREATE TABLE profiles (account_id bigint PRIMARY KEY REFERENCES accounts ON DELETE CASCADE, bio text);
CREATE TABLE passports (
    id serial PRIMARY KEY,
    account_id bigint NOT NULL UNIQUE REFERENCES accounts,
    issued_in text NOT NULL REFERENCES {far}.regions
);
CREATE TABLE employees (id int PRIMARY KEY, manager_id int REFERENCES employees);
CREATE TABLE coupons (id int PRIMARY KEY);
CREATE TABLE orders (
    id int PRIMARY KEY,
    account_id bigint NOT NULL REFERENCES accounts ON DELETE RESTRICT,
    coupon_id int REFERENCES coupons
);
CREATE UNIQUE INDEX orders_coupon_idx ON orders (coupon_id) WHERE coupon_id > 0;
CREATE TABLE products (sku text, version int, title varchar(40), PRIMARY KEY (sku, version));
CREATE TABLE order_items (
    order_id int REFERENCES orders ON DELETE CASCADE,
    sku text,
    version int,
    PRIMARY KEY (order_id, sku, version),
    CONSTRAINT order_items_product_fkey FOREIGN KEY (sku, version) REFERENCES products
);
CREATE TABLE account_coupons (
    account_id bigint REFERENCES accounts,
    coupon_id int REFERENCES coupons,
    PRIMARY KEY (account_id, coupon_id)
);
CREATE TABLE events (id int) PARTITION BY RANGE (id);
CREATE TABLE events_low PARTITION OF events FOR VALUES FROM (0) TO (100);
CREATE VIEW big_orders AS SELECT id, account_id FROM orders;
CREATE MATERIALIZED VIEW account_counts AS SELECT region, count(*) AS total FROM accounts GROUP BY region;
"#;

async fn with_graph_schemas<F, Fut>(server: Server, setup: String, body: F)
where
    F: FnOnce(Arc<Server>, String, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let schema: String = format!("recordcrate_test_{}", random());
    let far: String = format!("{schema}_far");
    let client: Client = admin(&server, &server.database).await;
    let created: Result<(), tokio_postgres::Error> = client
        .batch_execute(&format!(
            "CREATE SCHEMA {schema}; CREATE SCHEMA {far}; SET search_path TO {schema}; {}",
            setup.replace("{far}", &far)
        ))
        .await;

    let server: Arc<Server> = Arc::new(server);
    let outcome = match created {
        Ok(()) => Some(tokio::spawn(body(Arc::clone(&server), schema.clone(), far.clone())).await),
        Err(_) => None,
    };

    client
        .batch_execute(&format!("DROP SCHEMA IF EXISTS {schema}, {far} CASCADE"))
        .await
        .expect("drop scratch schemas");
    match outcome {
        Some(Ok(())) => {}
        Some(Err(err)) => std::panic::resume_unwind(err.into_panic()),
        None => panic!("graph setup failed"),
    }
}

async fn graph(state: &State, database: &str, schema: Option<&str>) -> Value {
    call(
        state,
        "graph",
        json!({ "database": database, "schema": schema }),
    )
    .await
    .unwrap()
}

fn table_names(graph: &Value) -> Vec<String> {
    graph["tables"]
        .as_array()
        .expect("tables")
        .iter()
        .map(|table| {
            format!(
                "{}.{}",
                table["schema"].as_str().unwrap(),
                table["name"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn graph_of_schema() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_graph_schemas(server, GRAPH_SQL.to_string(), |server, schema, far| async move {
        let state: State = connected(&server).await;
        let db: &str = &server.database;
        let s: &str = &schema;
        let f: &str = &far;

        let scoped: Value = graph(&state, db, Some(s)).await;
        assert_eq!(
            scoped["tables"],
            json!([
                { "schema": s, "name": "account_counts", "kind": "view", "columns": [
                    { "name": "region", "type": "text", "primary_key": false, "nullable": true },
                    { "name": "total", "type": "bigint", "primary_key": false, "nullable": true },
                ] },
                { "schema": s, "name": "account_coupons", "kind": "table", "columns": [
                    { "name": "account_id", "type": "bigint", "primary_key": true, "nullable": false },
                    { "name": "coupon_id", "type": "integer", "primary_key": true, "nullable": false },
                ] },
                { "schema": s, "name": "accounts", "kind": "table", "columns": [
                    { "name": "id", "type": "bigint", "primary_key": true, "nullable": false },
                    { "name": "email", "type": "text", "primary_key": false, "nullable": false },
                    { "name": "region", "type": "text", "primary_key": false, "nullable": true },
                ] },
                { "schema": s, "name": "big_orders", "kind": "view", "columns": [
                    { "name": "id", "type": "integer", "primary_key": false, "nullable": true },
                    { "name": "account_id", "type": "bigint", "primary_key": false, "nullable": true },
                ] },
                { "schema": s, "name": "coupons", "kind": "table", "columns": [
                    { "name": "id", "type": "integer", "primary_key": true, "nullable": false },
                ] },
                { "schema": s, "name": "employees", "kind": "table", "columns": [
                    { "name": "id", "type": "integer", "primary_key": true, "nullable": false },
                    { "name": "manager_id", "type": "integer", "primary_key": false, "nullable": true },
                ] },
                { "schema": s, "name": "events", "kind": "table", "columns": [
                    { "name": "id", "type": "integer", "primary_key": false, "nullable": true },
                ] },
                { "schema": s, "name": "order_items", "kind": "table", "columns": [
                    { "name": "order_id", "type": "integer", "primary_key": true, "nullable": false },
                    { "name": "sku", "type": "text", "primary_key": true, "nullable": false },
                    { "name": "version", "type": "integer", "primary_key": true, "nullable": false },
                ] },
                { "schema": s, "name": "orders", "kind": "table", "columns": [
                    { "name": "id", "type": "integer", "primary_key": true, "nullable": false },
                    { "name": "account_id", "type": "bigint", "primary_key": false, "nullable": false },
                    { "name": "coupon_id", "type": "integer", "primary_key": false, "nullable": true },
                ] },
                { "schema": s, "name": "passports", "kind": "table", "columns": [
                    { "name": "id", "type": "integer", "primary_key": true, "nullable": false },
                    { "name": "account_id", "type": "bigint", "primary_key": false, "nullable": false },
                    { "name": "issued_in", "type": "text", "primary_key": false, "nullable": false },
                ] },
                { "schema": s, "name": "products", "kind": "table", "columns": [
                    { "name": "sku", "type": "text", "primary_key": true, "nullable": false },
                    { "name": "version", "type": "integer", "primary_key": true, "nullable": false },
                    { "name": "title", "type": "character varying(40)", "primary_key": false, "nullable": true },
                ] },
                { "schema": s, "name": "profiles", "kind": "table", "columns": [
                    { "name": "account_id", "type": "bigint", "primary_key": true, "nullable": false },
                    { "name": "bio", "type": "text", "primary_key": false, "nullable": true },
                ] },
                { "schema": f, "name": "regions", "kind": "table", "columns": [] },
            ])
        );

        let edge = |name: &str, from: (&str, &str, Vec<&str>), to: (&str, &str, Vec<&str>), nullable: bool, unique: bool, on_delete: &str| {
            json!({
                "name": name,
                "from": { "schema": from.0, "table": from.1, "columns": from.2 },
                "to": { "schema": to.0, "table": to.1, "columns": to.2 },
                "nullable": nullable,
                "unique": unique,
                "on_delete": on_delete,
            })
        };
        let edges: Value = json!([
            edge("account_coupons_account_id_fkey", (s, "account_coupons", vec!["account_id"]), (s, "accounts", vec!["id"]), false, false, "no action"),
            edge("account_coupons_coupon_id_fkey", (s, "account_coupons", vec!["coupon_id"]), (s, "coupons", vec!["id"]), false, false, "no action"),
            edge("accounts_region_fkey", (s, "accounts", vec!["region"]), (f, "regions", vec!["code"]), true, false, "set null"),
            edge("employees_manager_id_fkey", (s, "employees", vec!["manager_id"]), (s, "employees", vec!["id"]), true, false, "no action"),
            edge("order_items_order_id_fkey", (s, "order_items", vec!["order_id"]), (s, "orders", vec!["id"]), false, false, "cascade"),
            edge("order_items_product_fkey", (s, "order_items", vec!["sku", "version"]), (s, "products", vec!["sku", "version"]), false, false, "no action"),
            edge("orders_account_id_fkey", (s, "orders", vec!["account_id"]), (s, "accounts", vec!["id"]), false, false, "restrict"),
            edge("orders_coupon_id_fkey", (s, "orders", vec!["coupon_id"]), (s, "coupons", vec!["id"]), true, false, "no action"),
            edge("passports_account_id_fkey", (s, "passports", vec!["account_id"]), (s, "accounts", vec!["id"]), false, true, "no action"),
            edge("passports_issued_in_fkey", (s, "passports", vec!["issued_in"]), (f, "regions", vec!["code"]), false, false, "no action"),
            edge("profiles_account_id_fkey", (s, "profiles", vec!["account_id"]), (s, "accounts", vec!["id"]), false, true, "cascade"),
        ]);
        assert_eq!(scoped["edges"], edges);
        assert_eq!(graph(&state, db, Some(s)).await, scoped);

        let everything: Value = graph(&state, db, None).await;
        let names: Vec<String> = table_names(&everything);
        assert!(names.iter().all(|name| !name.starts_with("pg_") && !name.starts_with("information_schema.")));
        let ours: Vec<&Value> = everything["tables"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|table| table["schema"] == s || table["schema"] == f)
            .collect();
        let mut expected: Vec<Value> = scoped["tables"].as_array().unwrap().clone();
        expected.pop();
        expected.push(json!({ "schema": f, "name": "regions", "kind": "table", "columns": [
            { "name": "code", "type": "text", "primary_key": true, "nullable": false },
            { "name": "name", "type": "text", "primary_key": false, "nullable": false },
        ] }));
        assert_eq!(ours, expected.iter().collect::<Vec<&Value>>());
        let mut sorted: Vec<String> = names.clone();
        sorted.sort_by(|left, right| left.split_once('.').cmp(&right.split_once('.')));
        assert_eq!(names, sorted);

        let theirs: Vec<&Value> = everything["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|edge| edge["from"]["schema"] == s || edge["from"]["schema"] == f)
            .collect();
        assert_eq!(theirs, edges.as_array().unwrap().iter().collect::<Vec<&Value>>());

        let far_only: Value = graph(&state, db, Some(f)).await;
        assert_eq!(table_names(&far_only), [format!("{f}.regions")]);
        assert_eq!(far_only["edges"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn graph_of_many_tables() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let mut setup: String = "CREATE TABLE t0 (id int PRIMARY KEY);".to_string();
    for index in 1..GRAPH_TABLES {
        let second: String = if index % 2 == 0 {
            format!(", b int REFERENCES t{}", index / 2)
        } else {
            String::new()
        };
        setup.push_str(&format!(
            "CREATE TABLE t{index} (id int PRIMARY KEY, a int REFERENCES t{}{second});",
            index - 1
        ));
    }

    with_graph_schemas(server, setup, |server, schema, _far| async move {
        let state: State = connected(&server).await;
        let db: &str = &server.database;
        let started: Instant = Instant::now();
        let result: Value = graph(&state, db, Some(&schema)).await;
        let elapsed: Duration = started.elapsed();
        println!("graph of {GRAPH_TABLES} tables took {elapsed:?}");

        assert_eq!(result["tables"].as_array().unwrap().len(), GRAPH_TABLES);
        assert_eq!(
            result["edges"].as_array().unwrap().len(),
            GRAPH_TABLES - 1 + (GRAPH_TABLES - 1) / 2
        );
        assert!(elapsed < GRAPH_LIMIT, "graph took {elapsed:?}");
    })
    .await;
}
