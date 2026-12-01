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

const COCKROACH_ADMIN_SQL: &str = "SET default_int_size = 4; \
    SET enable_implicit_transaction_for_batch_statements = false";

const COCKROACH_TEMP_SQL: &str =
    "SET experimental_enable_temp_tables = on; SET autocommit_before_ddl = off";

const PARTITIONS_SQL: &str = r#"
CREATE TABLE parted (id int) PARTITION BY RANGE (id);
CREATE TABLE parted_low PARTITION OF parted FOR VALUES FROM (0) TO (100);
"#;

struct Server {
    config: Config,
    database: String,
    engine: &'static str,
    host: String,
    mode: &'static str,
    password: String,
    port: u16,
    user: String,
}

struct Scratch {
    database: String,
    schema: String,
}

impl Server {
    fn cockroach(&self) -> bool {
        self.engine == "cockroachdb"
    }

    fn yugabyte(&self) -> bool {
        self.engine == "yugabytedb"
    }

    fn product(&self) -> &'static str {
        if self.cockroach() {
            "CockroachDB "
        } else if self.yugabyte() {
            "YugabyteDB "
        } else {
            "PostgreSQL "
        }
    }

    fn pick<'a>(&self, postgres: &'a str, cockroach: &'a str) -> &'a str {
        if self.cockroach() {
            cockroach
        } else {
            postgres
        }
    }

    fn at(&self, position: usize) -> String {
        if self.cockroach() {
            String::new()
        } else {
            format!(" (at character {})", position)
        }
    }
}

macro_rules! both {
    ($name:ident) => {
        mod $name {
            #[tokio::test]
            async fn postgres() {
                if let Some(server) = super::server("POSTGRES_URL", "postgres") {
                    super::$name(server).await;
                }
            }

            #[tokio::test]
            async fn cockroachdb() {
                if let Some(server) = super::server("COCKROACH_URL", "cockroachdb") {
                    super::$name(server).await;
                }
            }

            #[tokio::test]
            async fn yugabytedb() {
                if let Some(server) = super::server("YUGABYTE_URL", "yugabytedb") {
                    super::$name(server).await;
                }
            }
        }
    };
}

fn server(variable: &str, engine: &'static str) -> Option<Server> {
    dotenv::dotenv().ok();
    let url: String = match std::env::var(variable) {
        Ok(url) => url,
        Err(_) => {
            println!("skipping: {} is not set", variable);

            return None;
        }
    };

    let url: &str = url.trim().trim_matches('"').trim_matches('\'');
    let config: Config =
        Config::from_str(url).unwrap_or_else(|_| panic!("{} is not a valid URL", variable));
    let host: String = match config.get_hosts().first() {
        Some(Host::Tcp(host)) => host.clone(),
        _ => panic!("{} needs a TCP host", variable),
    };
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1" && host != "[::1]",
        "refusing to test against a local server"
    );
    let mode: &'static str = match config.get_ssl_mode() {
        SslMode::Disable => "disable",
        SslMode::Prefer => "prefer",
        _ => "require",
    };

    Some(Server {
        database: config.get_dbname().unwrap_or("postgres").to_string(),
        engine,
        host,
        mode,
        password: String::from_utf8(config.get_password().unwrap_or_default().to_vec())
            .expect("password is not UTF-8"),
        port: config.get_ports().first().copied().unwrap_or(5432),
        user: config
            .get_user()
            .unwrap_or_else(|| panic!("{} needs a user", variable))
            .to_string(),
        config,
    })
}

fn connect_params(server: &Server, database: &str, mode: &str) -> Value {
    json!({
        "engine": server.engine,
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
    if server.cockroach() {
        client
            .batch_execute(COCKROACH_ADMIN_SQL)
            .await
            .expect("admin settings");
    }

    client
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

async fn connected(server: &Server, database: &str) -> State {
    let state: State = State::default();
    call(
        &state,
        "connect",
        connect_params(server, database, server.mode),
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

async fn create_database(server: &Server, name: &str) {
    admin(server, &server.database)
        .await
        .batch_execute(&format!("CREATE DATABASE {}", name))
        .await
        .expect("create scratch database");
}

async fn drop_database(server: &Server, name: &str) {
    let sql: String = if server.cockroach() {
        format!("DROP DATABASE IF EXISTS {} CASCADE", name)
    } else {
        format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", name)
    };
    admin(server, &server.database)
        .await
        .batch_execute(&sql)
        .await
        .expect("drop scratch database");
}

async fn scratch(server: &Server) -> Scratch {
    let name: String = format!("recordcrate_test_{}", random());
    let database: String = if server.cockroach() {
        create_database(server, &name).await;
        name.clone()
    } else {
        server.database.clone()
    };

    Scratch {
        database,
        schema: name,
    }
}

async fn clean(server: &Server, scratch: &Scratch, schemas: &[&str]) {
    if server.cockroach() {
        drop_database(server, &scratch.database).await;

        return;
    }

    admin(server, &scratch.database)
        .await
        .batch_execute(
            &schemas
                .iter()
                .map(|schema| format!("DROP SCHEMA IF EXISTS {} CASCADE;", schema))
                .collect::<String>(),
        )
        .await
        .expect("drop scratch schemas");
}

async fn setup(server: &Server, scratch: &Scratch, sql: &str) {
    let client: Client = admin(server, &scratch.database).await;
    if !server.yugabyte() {
        client
            .batch_execute(&format!("SET search_path TO {}; {}", scratch.schema, sql))
            .await
            .expect("setup");

        return;
    }

    // YugabyteDB runs a multi-statement string as one transaction, and building an index on a filled table aborts it.
    client
        .batch_execute(&format!("SET search_path TO {}", scratch.schema))
        .await
        .expect("setup");
    for statement in sql
        .split(";\n")
        .filter(|statement| !statement.trim().is_empty())
    {
        client.batch_execute(statement).await.expect("setup");
    }
}

async fn with_database<F, Fut>(server: Server, body: F)
where
    F: FnOnce(Arc<Server>, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let name: String = format!("recordcrate_test_{}", random());
    create_database(&server, &name).await;
    let server: Arc<Server> = Arc::new(server);
    let outcome = tokio::spawn(body(Arc::clone(&server), name.clone())).await;

    drop_database(&server, &name).await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

async fn with_scratch<F, Fut>(server: Server, body: F)
where
    F: FnOnce(Arc<Server>, Arc<Scratch>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let scratch: Scratch = scratch(&server).await;
    let partitions: &str = server.pick(PARTITIONS_SQL, "");
    let created: Result<(), tokio_postgres::Error> = admin(&server, &scratch.database)
        .await
        .batch_execute(&format!(
            "CREATE SCHEMA {schema}; SET search_path TO {schema}; {SETUP_SQL}{partitions}",
            schema = scratch.schema
        ))
        .await;

    let server: Arc<Server> = Arc::new(server);
    let scratch: Arc<Scratch> = Arc::new(scratch);
    let outcome = match created {
        Ok(()) => Some(tokio::spawn(body(Arc::clone(&server), Arc::clone(&scratch))).await),
        Err(_) => None,
    };

    clean(&server, &scratch, &[&scratch.schema]).await;
    match outcome {
        Some(Ok(())) => {}
        Some(Err(err)) => std::panic::resume_unwind(err.into_panic()),
        None => panic!("setup failed: {:?}", created.err()),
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

both!(catalog_and_browse);

async fn catalog_and_browse(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = State::default();
        let result: Value = call(
            &state,
            "connect",
            connect_params(&server, &scratch.database, server.mode),
        )
        .await
        .expect("connect");
        assert!(
            result["server"]
                .as_str()
                .unwrap()
                .starts_with(server.product())
        );
        assert_eq!(result["database"], scratch.database.as_str());

        let databases: Value = call(&state, "databases", json!({})).await.unwrap();
        assert!(
            databases
                .as_array()
                .unwrap()
                .contains(&json!({ "name": scratch.database }))
        );
        assert!(
            !databases
                .as_array()
                .unwrap()
                .contains(&json!({ "name": "template0" }))
        );

        let schemas: Value = call(&state, "schemas", json!({ "database": scratch.database }))
            .await
            .unwrap();
        let schemas: &Vec<Value> = schemas.as_array().unwrap();
        assert!(schemas.contains(&json!({ "name": schema })));
        assert!(!schemas.contains(&json!({ "name": "pg_catalog" })));
        assert!(!schemas.contains(&json!({ "name": "information_schema" })));
        assert!(!schemas.contains(&json!({ "name": "crdb_internal" })));

        let objects: Value = call(
            &state,
            "objects",
            json!({ "database": scratch.database, "schema": schema }),
        )
        .await
        .unwrap();
        let mut expected: Vec<Value> = vec![
            json!({ "name": "items", "kind": "table" }),
            json!({ "name": "parted", "kind": "table" }),
            json!({ "name": "types", "kind": "table" }),
            json!({ "name": "weird \"name\"", "kind": "table" }),
            json!({ "name": "items_view", "kind": "view" }),
            json!({ "name": "items_mat", "kind": "materialized_view" }),
        ];
        if server.cockroach() {
            expected.remove(1);
        }
        assert_eq!(objects, json!(expected));

        let db: &str = &scratch.database;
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
        let raw: &str = server.pick("{\"b\":2}", "{\"b\": 2}");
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
            ("raw", "json", json!(raw), Value::Null),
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
        assert_eq!(types["columns"].as_array().unwrap().len(), 16);
        assert_eq!(types["primary_key"], json!([]));
        assert_eq!(names(&weird["columns"]), ["odd \"col\"", "select"]);
        assert_eq!(weird["primary_key"], json!([]));
    })
    .await;
}

both!(switches_database);

async fn switches_database(server: Server) {
    with_database(server, |server, scratch| async move {
        let setup: Client = admin(&server, &scratch).await;
        setup
            .batch_execute("CREATE TABLE notes (body text); INSERT INTO notes VALUES ('elsewhere')")
            .await
            .expect("setup scratch database");

        let state: State = connected(&server, &server.database).await;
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
    })
    .await;
}

both!(tls_require);

async fn tls_require(server: Server) {
    let state: State = State::default();
    let modes: &[&str] = if server.mode == "disable" {
        &["disable", "prefer"]
    } else {
        &["prefer"]
    };
    for mode in modes {
        let result: Value = call(
            &state,
            "connect",
            connect_params(&server, &server.database, mode),
        )
        .await
        .unwrap_or_else(|err| panic!("{} failed: {}", mode, err));
        assert!(
            result["server"]
                .as_str()
                .unwrap()
                .starts_with(server.product())
        );
    }

    let result: Result<Value, String> = call(
        &state,
        "connect",
        connect_params(&server, &server.database, "require"),
    )
    .await;
    match result {
        Ok(result) => {
            assert_ne!(
                server.mode, "disable",
                "require connected to a plain server"
            );
            assert!(
                result["server"]
                    .as_str()
                    .unwrap()
                    .starts_with(server.product())
            )
        }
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
    let err: String = call(&state, "connect", json!({ "engine": "db2" }))
        .await
        .unwrap_err();
    assert_eq!(err, "Unknown engine: db2");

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

both!(bad_password);

async fn bad_password(server: Server) {
    let mut params: Value = connect_params(&server, &server.database, server.mode);
    params["password"] = json!("definitely wrong");
    if server.password.is_empty() {
        params["user"] = json!(format!("nobody_{}", random()));
    }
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

both!(execute_statements);

async fn execute_statements(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;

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
            json!({ "columns": [], "rows": [], "affected": null, "truncated": false, "more": false })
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
        let plan: &str = server.pick("QUERY PLAN", "info");
        assert_eq!(explained["columns"][0]["name"], plan);
        assert_eq!(explained["columns"][0]["kind"], "text");

        let done: Value = execute(
            &state,
            db,
            Some("a"),
            "DO $$ DECLARE n int; BEGIN SELECT 1 INTO n; END $$",
            10,
        )
        .await
        .unwrap();
        assert_eq!(done["columns"], json!([]));
        assert_eq!(done["affected"], Value::Null);

        let err: String = execute(&state, db, Some("a"), "SELECT * FORM items", 10)
            .await
            .unwrap_err();
        let expected: &str = server.pick(
            "syntax error at or near \"FORM\" (at character 10)",
            "at or near \"form\": syntax error",
        );
        assert_eq!(err, expected);

        let err: String = execute(&state, db, Some("a"), "SELECT nope FROM pg_class", 10)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            format!("column \"nope\" does not exist{}", server.at(8))
        );
    })
    .await;
}

both!(execute_without_types);

async fn execute_without_types(server: Server) {
    let state: State = connected(&server, &server.database).await;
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

both!(execute_truncates);

async fn execute_truncates(server: Server) {
    let state: State = connected(&server, &server.database).await;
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

both!(execute_truncates_in_transaction);

async fn execute_truncates_in_transaction(server: Server) {
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;
    if server.cockroach() {
        execute(&state, db, Some("a"), COCKROACH_TEMP_SQL, 10)
            .await
            .unwrap();
    }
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

both!(execute_sessions);

async fn execute_sessions(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let count: String = format!("SELECT count(*) FROM {schema}.items WHERE id = 100");
        if server.cockroach() {
            for session in [Some("b"), None] {
                execute(
                    &state,
                    db,
                    session,
                    "SET default_transaction_priority = 'high'",
                    10,
                )
                .await
                .unwrap();
            }
        }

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

both!(execute_cancel);

async fn execute_cancel(server: Server) {
    for keep in [false, true] {
        cancel_running(&server, keep).await;
    }
}

async fn cancel_running(server: &Server, keep: bool) {
    let state: State = connected(server, &server.database).await;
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
                    "keep": keep,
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

both!(browse_metadata);

async fn browse_metadata(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        setup(&server, &scratch, METADATA_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;

        let meta: Value = call(&state, "browse", browse(db, &schema, "meta", json!({})))
            .await
            .unwrap();
        assert_eq!(meta["primary_key"], json!(["id"]));

        let id: Value = described(&meta, "id");
        assert_eq!(id["nullable"], false);
        let serial: &str = server.pick("nextval(", "unique_rowid()");
        assert!(
            id["default"].as_str().unwrap().starts_with(serial),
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
        assert_eq!(names(&loose["columns"]), ["x", "y"]);
    })
    .await;
}

both!(browse_filters);

async fn browse_filters(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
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
        let expected: &str = server.pick(
            "cannot insert multiple commands into a prepared statement",
            "prepared statement had 3 statements, expected 1",
        );
        assert_eq!(err, expected);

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
INSERT INTO logs VALUES ('a', '{"x": 1}', 1), ('dup', NULL, 2), ('dup', NULL, 2);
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

both!(apply_changes);

async fn apply_changes(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        setup(&server, &scratch, EDITS_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;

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
                { "op": "update", "match": { "msg": "a", "doc": "{\"x\": 1}", "n": "1" }, "values": { "n": "10" } },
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
                { "op": "update", "match": { "msg": "a", "doc": "{\"x\": 1}", "n": "10" }, "values": { "n": "99" } },
                { "op": "delete", "match": { "msg": "dup", "doc": null, "n": "2" } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 2 matched 2 rows");
        let page: Value = rows(&state, db, &schema, "logs", "msg").await;
        assert_eq!(page["rows"][0], json!(["a", "{\"x\": 1}", "10"]));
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
        let expected: String = format!(
            "Change 1: value too long for type {}",
            server.pick("character varying(3)", "VARCHAR(3)")
        );
        assert_eq!(err, expected);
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

both!(read_only);

async fn read_only(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, server.mode);
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: &str = &scratch.database;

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

both!(unquoted_name_hint);

async fn unquoted_name_hint(server: Server) {
    with_database(server, |server, scratch| async move {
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
                    "relation \"john\" does not exist{} Did you mean \"John\"? {hint}",
                    server.at(15)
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
                "relation \"crm.john\" does not exist{} Did you mean \"crm\".\"John\"? {hint}",
                server.at(15)
            )
        );

        let err: String = execute(&state, &scratch, Some("a"), "SELECT * FROM John", 10)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            format!("relation \"john\" does not exist{}", server.at(15))
        );

        let err: String = execute(&state, &scratch, Some("a"), "SELECT * FROM nobody", 10)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            format!("relation \"nobody\" does not exist{}", server.at(15))
        );
    })
    .await;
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
CREATE TABLE notes (body text);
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

both!(structure_of_table_and_view);

async fn structure_of_table_and_view(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        setup(&server, &scratch, SHAPES_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;

        let shape: Value = structure(&state, db, &schema, "shapes").await;
        assert_eq!(shape["kind"], "table");
        assert_eq!(shape["comment"], "All the shapes");
        assert_eq!(
            shape["columns"],
            json!([
                { "name": "a", "type": "integer", "nullable": false, "default": null, "comment": null },
                { "name": "b", "type": "text", "nullable": false, "default": null, "comment": null },
                { "name": "label", "type": "character varying(40)", "nullable": false, "default": server.pick("'none'::character varying", "'none'::text"), "comment": "What it's called" },
                { "name": "size", "type": "numeric(10,2)", "nullable": true, "default": null, "comment": null },
                { "name": "pa", "type": "integer", "nullable": true, "default": null, "comment": null },
                { "name": "pb", "type": "text", "nullable": true, "default": null, "comment": null },
                { "name": "feel", "type": format!("{schema}.mood"), "nullable": true, "default": null, "comment": null },
            ])
        );
        assert_eq!(shape["primary_key"], json!(["a", "b"]));
        let method: &str = if server.yugabyte() { "lsm" } else { "btree" };
        assert_eq!(
            shape["indexes"],
            json!([
                { "name": "shapes_pkey", "columns": ["a", "b"], "unique": true, "primary": true, "method": method, "condition": null },
                { "name": "shapes_label_idx", "columns": ["label"], "unique": true, "primary": false, "method": method, "condition": server.pick("size > 0::numeric", "size > 0") },
                { "name": "shapes_lower_idx", "columns": [server.pick("lower(label::text)", "(lower(label::text))"), "a"], "unique": false, "primary": false, "method": method, "condition": null },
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
            json!([{ "name": "shapes_size_check", "expression": server.pick("size >= 0::numeric", "size >= 0") }])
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
        let engine_parts: [&str; 4] = if server.cockroach() {
            [
                "\"label\" character varying(40) DEFAULT 'none'::text NOT NULL",
                "CONSTRAINT \"shapes_pkey\" PRIMARY KEY (a ASC, b ASC)",
                "CONSTRAINT \"shapes_size_check\" CHECK ((size >= 0))",
                "CONSTRAINT \"shapes_label_idx\" UNIQUE (label ASC) WHERE (size > 0)",
            ]
        } else {
            [
                "\"label\" character varying(40) DEFAULT 'none'::character varying NOT NULL",
                "CONSTRAINT \"shapes_pkey\" PRIMARY KEY (a, b)",
                "CONSTRAINT \"shapes_size_check\" CHECK (size >= 0::numeric)",
                "CREATE UNIQUE INDEX shapes_label_idx ON",
            ]
        };
        for part in engine_parts.into_iter().chain([
            format!("CREATE TABLE \"{schema}\".\"shapes\" (").as_str(),
            "CONSTRAINT \"shapes_parent_fkey\" FOREIGN KEY (pa, pb) REFERENCES",
            "ON DELETE CASCADE",
            "CREATE INDEX shapes_lower_idx ON",
            "CREATE TRIGGER shapes_touch BEFORE INSERT OR UPDATE",
            format!("COMMENT ON TABLE \"{schema}\".\"shapes\" IS 'All the shapes';").as_str(),
            format!("COMMENT ON COLUMN \"{schema}\".\"shapes\".\"label\" IS 'What it''s called';").as_str(),
        ]) {
            assert!(ddl.contains(part), "ddl is missing {}:\n{}", part, ddl);
        }
        assert!(!ddl.contains("CREATE UNIQUE INDEX shapes_pkey"), "{}", ddl);

        let size: &Value = &shape["size"];
        if server.cockroach() {
            assert_eq!(*size, Value::Null);
        } else {
            assert!(size["data"].as_i64().unwrap() > 0);
            assert!(size["indexes"].as_i64().unwrap() > 0);
            assert!(size["total"].as_i64().unwrap() >= size["data"].as_i64().unwrap() + size["indexes"].as_i64().unwrap());
        }

        let options: &Value = &shape["options"];
        assert_eq!(options["comments"], true);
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
        assert_eq!(
            options["actions"],
            json!(["no action", "restrict", "cascade", "set null", "set default"])
        );
        let methods: &Vec<Value> = options["index_methods"].as_array().unwrap();
        if server.cockroach() {
            assert_eq!(*methods, [json!("btree"), json!("gin")]);
        } else {
            for method in ["btree", "hash", "gin", "gist", "brin", "spgist"] {
                assert!(methods.contains(&json!(method)), "{:?}", methods);
            }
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
        assert!(ddl.contains(&format!("{schema}.shapes;")), "{}", ddl);
        assert!(
            ddl.contains(&format!("COMMENT ON VIEW \"{schema}\".\"shapes_view\" IS 'Labels';")),
            "{}",
            ddl
        );

        let notes: Value = structure(&state, db, &schema, "notes").await;
        assert_eq!(names(&notes["columns"]), ["body"]);
        assert_eq!(notes["primary_key"], json!([]));
        assert_eq!(notes["indexes"], json!([]));
        assert!(!notes["ddl"].as_str().unwrap().contains("rowid"), "{}", notes["ddl"]);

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

both!(alter_every_op);

async fn alter_every_op(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        setup(&server, &scratch, GADGETS_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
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
        let mut expected: Vec<String> = vec![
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
        ];
        if server.cockroach() {
            expected.splice(
                8..10,
                [format!("ALTER TABLE {table} ALTER PRIMARY KEY USING COLUMNS (\"id\", \"name\")")],
            );
        }
        assert_eq!(altered["statements"], json!(expected));

        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(names(&shape["columns"]), ["id", "name", "price", "owner", "size"]);
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": server.pick("integer", "bigint"), "nullable": false, "default": "1", "comment": "Cost" })
        );
        assert_eq!(shape["columns"][4]["comment"], "Bytes");
        assert_eq!(shape["primary_key"], json!(["id", "name"]));
        let mut indexes: Vec<&str> = vec!["gadgets_pkey", "gadgets_price_idx"];
        if server.cockroach() {
            indexes.insert(1, "gadgets_id_key");
        }
        assert_eq!(names(&shape["indexes"]), indexes);
        assert_eq!(shape["indexes"][indexes.len() - 1]["condition"], "price > 0");
        assert_eq!(shape["foreign_keys"][0]["on_delete"], "cascade");
        assert_eq!(shape["checks"], json!([{ "name": "price_positive", "expression": "price >= 0" }]));
        assert_eq!(shape["triggers"], json!([]));
        assert_eq!(shape["comment"], "Gadgets");
        let page: Value = rows(&state, db, &schema, "gadgets", "id").await;
        assert_eq!(column(&page, 0, "price"), "10");
        assert_eq!(column(&page, 1, "size"), "0");

        let mut changes: Vec<Value> = vec![
            json!({ "op": "alter_column", "name": "price", "rename": null, "type": null, "nullable": true, "default": "", "comment": "" }),
            json!({ "op": "drop_foreign_key", "name": "gadgets_owner_fkey" }),
            json!({ "op": "drop_check", "name": "price_positive" }),
            json!({ "op": "set_primary_key", "columns": [] }),
            json!({ "op": "set_comment", "comment": "" }),
        ];
        let mut expected: Vec<String> = vec![
            format!("ALTER TABLE {table} ALTER COLUMN \"price\" DROP NOT NULL"),
            format!("ALTER TABLE {table} ALTER COLUMN \"price\" DROP DEFAULT"),
            format!("COMMENT ON COLUMN {table}.\"price\" IS NULL"),
            format!("ALTER TABLE {table} DROP CONSTRAINT \"gadgets_owner_fkey\""),
            format!("ALTER TABLE {table} DROP CONSTRAINT \"price_positive\""),
            format!("ALTER TABLE {table} DROP CONSTRAINT \"gadgets_pkey\""),
            format!("COMMENT ON TABLE {table} IS NULL"),
        ];
        let mut primary_key: Value = json!([]);
        if server.cockroach() {
            let err: String = alter(&state, db, &schema, "gadgets", json!([changes.remove(3)]), false)
                .await
                .unwrap_err();
            assert_eq!(err, "Change 1: CockroachDB tables always have a primary key");
            expected.remove(5);
            primary_key = json!(["id", "name"]);
        }
        let altered: Value = alter(&state, db, &schema, "gadgets", json!(changes), false)
            .await
            .unwrap();
        assert_eq!(altered["statements"], json!(expected));
        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": server.pick("integer", "bigint"), "nullable": true, "default": null, "comment": null })
        );
        assert_eq!(shape["primary_key"], primary_key);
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

both!(alter_rolls_back);

async fn alter_rolls_back(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        setup(&server, &scratch, GADGETS_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;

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
        let mut columns: Vec<&str> = vec!["id", "name", "amount", "note", "owner"];
        if server.cockroach() {
            assert!(err.contains("NOT NULL failed"), "{}", err);
        } else {
            assert!(err.contains("contains null values"), "{}", err);
        }
        if server.cockroach() || server.yugabyte() {
            assert!(err.ends_with(" (change 1 already applied)"), "{}", err);
            columns.push("extra");
        }
        let shape: Value = structure(&state, db, &schema, "gadgets").await;
        assert_eq!(names(&shape["columns"]), columns);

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
        assert_eq!(names(&shape["columns"]), columns);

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
        assert_eq!(names(&shape["columns"]), columns);
    })
    .await;
}

both!(alter_whole_tables);

async fn alter_whole_tables(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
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

both!(alter_keyless_primary_key);

async fn alter_keyless_primary_key(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        setup(
            &server,
            &scratch,
            "CREATE TABLE bare (id int NOT NULL, note text); \
             INSERT INTO bare VALUES (1, 'one'), (2, 'two');",
        )
        .await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let table: String = format!("\"{schema}\".\"bare\"");

        let before: Value = structure(&state, db, &schema, "bare").await;
        assert_eq!(names(&before["columns"]), ["id", "note"]);
        assert_eq!(before["primary_key"], json!([]));
        assert_eq!(before["indexes"], json!([]));
        let diagram: Value = graph(&state, db, Some(&schema)).await;
        assert_eq!(names(&diagram["tables"][0]["columns"]), ["id", "note"]);

        let applied: Value = apply(
            &state,
            db,
            &schema,
            "bare",
            json!([{ "op": "update", "match": { "id": "1", "note": "one" }, "values": { "note": "uno" } }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 1);

        let altered: Value = alter(
            &state,
            db,
            &schema,
            "bare",
            json!([{ "op": "set_primary_key", "columns": ["id"] }]),
            false,
        )
        .await
        .unwrap();
        let expected: String = if server.cockroach() {
            format!("ALTER TABLE {table} ALTER PRIMARY KEY USING COLUMNS (\"id\")")
        } else {
            format!("ALTER TABLE {table} ADD PRIMARY KEY (\"id\")")
        };
        assert_eq!(altered["statements"], json!([expected]));

        let after: Value = structure(&state, db, &schema, "bare").await;
        assert_eq!(names(&after["columns"]), ["id", "note"]);
        assert_eq!(after["primary_key"], json!(["id"]));
        assert_eq!(names(&after["indexes"]), ["bare_pkey"]);
        let page: Value = rows(&state, db, &schema, "bare", "id").await;
        assert_eq!(page["primary_key"], json!(["id"]));
        assert_eq!(page["rows"], json!([["1", "uno"], ["2", "two"]]));
    })
    .await;
}

both!(alter_read_only);

async fn alter_read_only(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, server.mode);
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: &str = &scratch.database;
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
CREATE VIEW big_orders AS SELECT id, account_id FROM orders;
CREATE MATERIALIZED VIEW account_counts AS SELECT region, count(*) AS total FROM accounts GROUP BY region;
"#;

const GRAPH_PARTITIONS_SQL: &str = r#"
CREATE TABLE events (id int) PARTITION BY RANGE (id);
CREATE TABLE events_low PARTITION OF events FOR VALUES FROM (0) TO (100);
"#;

async fn with_graph_schemas<F, Fut>(server: Server, setup: String, body: F)
where
    F: FnOnce(Arc<Server>, Arc<Scratch>, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let scratch: Scratch = scratch(&server).await;
    let schema: String = scratch.schema.clone();
    let far: String = format!("{schema}_far");
    let created: Result<(), tokio_postgres::Error> = admin(&server, &scratch.database)
        .await
        .batch_execute(&format!(
            "CREATE SCHEMA {schema}; CREATE SCHEMA {far}; SET search_path TO {schema}; {}",
            setup.replace("{far}", &far)
        ))
        .await;

    let server: Arc<Server> = Arc::new(server);
    let scratch: Arc<Scratch> = Arc::new(scratch);
    let outcome = match created {
        Ok(()) => {
            Some(tokio::spawn(body(Arc::clone(&server), Arc::clone(&scratch), far.clone())).await)
        }
        Err(_) => None,
    };

    clean(&server, &scratch, &[&schema, &far]).await;
    match outcome {
        Some(Ok(())) => {}
        Some(Err(err)) => std::panic::resume_unwind(err.into_panic()),
        None => panic!("graph setup failed: {:?}", created.err()),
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

both!(graph_of_schema);

async fn graph_of_schema(server: Server) {
    let partitions: &str = server.pick(GRAPH_PARTITIONS_SQL, "");
    let setup: String = format!("{GRAPH_SQL}{partitions}");
    with_graph_schemas(server, setup, |server, scratch, far| async move {
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let s: &str = &scratch.schema;
        let f: &str = &far;

        let scoped: Value = graph(&state, db, Some(s)).await;
        let mut tables: Value = json!([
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
                    { "name": "id", "type": server.pick("integer", "bigint"), "primary_key": true, "nullable": false },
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
        ]);
        if server.cockroach() {
            tables.as_array_mut().unwrap().retain(|table| table["name"] != "events");
        }
        assert_eq!(scoped["tables"], tables);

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

both!(graph_of_many_tables);

async fn graph_of_many_tables(server: Server) {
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

    with_graph_schemas(server, setup, |server, scratch, _far| async move {
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let started: Instant = Instant::now();
        let result: Value = graph(&state, db, Some(&scratch.schema)).await;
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

const PLANS_SQL: &str = r#"
CREATE TABLE authors (id int PRIMARY KEY, name text);
CREATE TABLE books (id int PRIMARY KEY, author_id int, price int);
INSERT INTO authors SELECT g, 'author ' || g FROM generate_series(1, 50) g;
INSERT INTO books SELECT g, g % 50 + 1, g % 7 FROM generate_series(1, 500) g;
"#;

async fn explain(
    state: &State,
    database: &str,
    session: Option<&str>,
    statement: &str,
    analyze: bool,
) -> Result<Value, String> {
    call(
        state,
        "explain",
        json!({
            "database": database,
            "session": session,
            "query_id": random(),
            "statement": statement,
            "analyze": analyze,
        }),
    )
    .await
}

fn flattened(nodes: &Value) -> Vec<Value> {
    nodes
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|node| {
            let mut found: Vec<Value> = vec![node.clone()];
            found.extend(flattened(&node["children"]));

            found
        })
        .collect()
}

fn detail(node: &Value, label: &str) -> Value {
    node["details"]
        .as_array()
        .unwrap()
        .iter()
        .find(|detail| detail["label"] == label)
        .map_or(Value::Null, |detail| detail["value"].clone())
}

both!(explain_statements);

async fn explain_statements(server: Server) {
    with_scratch(server, |server, scratch| async move {
        setup(&server, &scratch, PLANS_SQL).await;
        let s: &str = &scratch.schema;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let count: String = format!("SELECT count(*) FROM {s}.books");
        let join: String = format!(
            "SELECT b.id, a.name FROM {s}.books b JOIN {s}.authors a ON a.id = b.author_id \
             WHERE b.price = 3 ORDER BY a.name -- last"
        );

        let plan: Value = explain(&state, db, Some("a"), &join, false).await.unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        assert!(nodes.iter().all(|node| node["actual_rows"].is_null()));
        if server.cockroach() {
            assert!(nodes.iter().any(|node| node["title"] == "sort"));
            assert!(
                nodes
                    .iter()
                    .any(|node| node["target"] == "books using books_pkey")
            );
        } else {
            let root: &Value = &plan["nodes"][0];
            assert_eq!(root["title"], "Sort");
            assert_eq!(detail(root, "Sort Key"), "a.name");
            assert!(root["cost"].as_f64().unwrap() > 0.0);
            assert!(root["rows"].as_f64().unwrap() > 0.0);
            let scan: &Value = nodes
                .iter()
                .find(|node| node["target"] == "books b")
                .unwrap();
            assert_eq!(scan["title"], "Seq Scan");
            let filter: &str = if server.yugabyte() {
                "Storage Filter"
            } else {
                "Filter"
            };
            assert_eq!(detail(scan, filter), "(price = 3)");
            serde_json::from_str::<Value>(plan["text"].as_str().unwrap()).unwrap();
        }

        let plan: Value = explain(&state, db, None, &join, true).await.unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        assert!(
            nodes
                .iter()
                .any(|node| node["actual_rows"] == 71.0 || node["actual_rows"] == 72.0)
        );
        if !server.cockroach() {
            assert!(plan["nodes"][0]["time"].as_f64().unwrap() > 0.0);
            assert!(detail(&plan["nodes"][0], "Execution Time").is_string());
            let scan: &Value = nodes
                .iter()
                .find(|node| node["target"] == "books b")
                .unwrap();
            if !server.yugabyte() {
                assert!(detail(scan, "Rows Removed by Filter").is_string());
            }
        }

        let delete: String = format!("DELETE FROM {s}.books WHERE id = 1");
        let plan: Value = explain(&state, db, Some("a"), &delete, false)
            .await
            .unwrap();
        if !server.cockroach() {
            assert_eq!(plan["nodes"][0]["title"], "Delete");
            assert_eq!(plan["nodes"][0]["target"], "books");
            if !server.yugabyte() {
                assert_eq!(
                    plan["nodes"][0]["children"][0]["target"],
                    "books using books_pkey"
                );
            }
        }
        let left: Value = execute(&state, db, None, &count, 1).await.unwrap();
        assert_eq!(left["rows"], json!([["500"]]));
        explain(&state, db, Some("a"), &delete, true).await.unwrap();
        let left: Value = execute(&state, db, None, &count, 1).await.unwrap();
        assert_eq!(left["rows"], json!([["499"]]));

        let several: String = format!("SELECT 1; DELETE FROM {s}.books");
        for analyze in [false, true] {
            explain(&state, db, Some("a"), &several, analyze)
                .await
                .unwrap_err();
        }
        let left: Value = execute(&state, db, None, &count, 1).await.unwrap();
        assert_eq!(left["rows"], json!([["499"]]));

        let already: String = explain(&state, db, None, "/* x */ explain SELECT 1", false)
            .await
            .unwrap_err();
        assert_eq!(
            already,
            "Remove EXPLAIN from the start of the statement first"
        );
        let dropping: Result<Value, String> =
            explain(&state, db, None, &format!("DROP TABLE {s}.books"), false).await;
        assert_eq!(dropping.is_ok(), server.cockroach());
        if let Err(err) = dropping {
            assert_eq!(err, "syntax error at or near \"DROP\"");
        }
        let missing: String = explain(&state, db, None, "SELECT * FROM nope", false)
            .await
            .unwrap_err();
        assert_eq!(
            missing,
            format!("relation \"nope\" does not exist{}", server.at(15))
        );
        explain(&state, db, None, "SELECT $1::int", false)
            .await
            .unwrap_err();

        execute(&state, db, Some("a"), &format!("SET search_path TO {s}"), 1)
            .await
            .unwrap();
        explain(&state, db, Some("a"), "(SELECT * FROM books)", false)
            .await
            .unwrap();
        let after: Value = execute(&state, db, Some("a"), "SELECT count(*) FROM books", 1)
            .await
            .unwrap();
        assert_eq!(after["rows"], json!([["499"]]));
    })
    .await;
}

both!(explain_read_only);

async fn explain_read_only(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let s: &str = &scratch.schema;
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, server.mode);
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: &str = &scratch.database;

        explain(
            &state,
            db,
            Some("a"),
            &format!("SELECT * FROM {s}.items"),
            true,
        )
        .await
        .unwrap();
        let refused: String = explain(
            &state,
            db,
            Some("a"),
            &format!("DELETE FROM {s}.items"),
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(refused, "cannot execute DELETE in a read-only transaction");
        let left: Value = execute(
            &state,
            db,
            None,
            &format!("SELECT count(*) FROM {s}.items"),
            1,
        )
        .await
        .unwrap();
        assert_eq!(left["rows"], json!([["25"]]));
    })
    .await;
}

both!(explain_cancel);

async fn explain_cancel(server: Server) {
    let state: State = connected(&server, &server.database).await;
    let database: String = server.database.clone();
    let running = tokio::spawn({
        let state: State = Arc::clone(&state);
        async move {
            call(
                &state,
                "explain",
                json!({
                    "database": database,
                    "session": "slow",
                    "query_id": "planner",
                    "statement": "SELECT pg_sleep(30)",
                    "analyze": true,
                }),
            )
            .await
        }
    });

    tokio::time::sleep(Duration::from_secs(2)).await;
    let started: Instant = Instant::now();
    call(&state, "cancel", json!({ "query_id": "planner" }))
        .await
        .unwrap();
    let err: String = running.await.unwrap().unwrap_err();
    assert_eq!(err, "Query cancelled");
    assert!(started.elapsed() < Duration::from_secs(3));
}

const IMPORT_SQL: &str = r#"
CREATE TYPE mood AS ENUM ('sad', 'ok');
CREATE TABLE loads (
    id int PRIMARY KEY,
    name text NOT NULL,
    note text,
    flag boolean,
    data bytea,
    price numeric(10, 2),
    stamp timestamptz,
    doc jsonb,
    tags int[],
    mood mood,
    code char(3),
    label text DEFAULT 'none'
);
CREATE TABLE many (id int PRIMARY KEY, a text, b text, c numeric, d timestamptz);
"#;

async fn import(
    state: &State,
    scratch: &Scratch,
    object: &str,
    columns: Value,
    rows: Value,
    extra: Value,
) -> Result<Value, String> {
    let mut params: Value = json!({
        "database": scratch.database,
        "schema": scratch.schema,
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

both!(import_rows);

async fn import_rows(server: Server) {
    with_scratch(server, |server, scratch| async move {
        setup(&server, &scratch, IMPORT_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let columns: Value = json!([
            "name", "id", "note", "flag", "data", "price", "stamp", "doc", "tags", "mood", "code"
        ]);
        let imported: Value = import(
            &state,
            &scratch,
            "loads",
            columns,
            json!([
                [
                    "it's",
                    "1",
                    null,
                    "true",
                    "\\xdeadbeef",
                    "12.5",
                    "2026-11-10 10:00:12+00",
                    "{\"a\": 1}",
                    "{1,2}",
                    "ok",
                    "abc"
                ],
                [
                    "two", "2", "", null, null, null, null, null, null, null, null
                ],
            ]),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(imported, json!({ "inserted": 2 }));
        let page: Value = rows(&state, &scratch.database, &scratch.schema, "loads", "id").await;
        assert_eq!(column(&page, 0, "name"), "it's");
        assert_eq!(column(&page, 0, "note"), Value::Null);
        assert_eq!(column(&page, 0, "flag"), "true");
        assert_eq!(column(&page, 0, "data"), "\\xdeadbeef");
        assert_eq!(column(&page, 0, "price"), "12.50");
        assert_eq!(column(&page, 0, "doc"), "{\"a\": 1}");
        assert_eq!(column(&page, 0, "tags"), "{1,2}");
        assert_eq!(column(&page, 0, "mood"), "ok");
        assert_eq!(column(&page, 0, "code"), "abc");
        assert_eq!(column(&page, 0, "label"), "none");
        assert_eq!(column(&page, 1, "note"), "");
        assert_eq!(column(&page, 1, "price"), Value::Null);

        let failures: [(Value, Value, &str); 6] = [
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
                "Row 3: duplicate key value violates unique constraint \"loads_pkey\"",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], ["4", null]]),
                "Row 2: null value in column \"name\"",
            ),
        ];
        for (columns, rows, expected) in failures {
            let err: String = import(&state, &scratch, "loads", columns, rows, json!({}))
                .await
                .unwrap_err();
            assert!(err.starts_with(expected), "{}", err);
        }
        let mut bad: Value = numbered(10..=1000);
        bad[36] = json!(["many", "row"]);
        bad[700] = json!(["x", "row"]);
        let err: String = import(
            &state,
            &scratch,
            "loads",
            json!(["id", "name"]),
            bad,
            json!({}),
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Row 37: "), "{}", err);
        let page: Value = rows(&state, &scratch.database, &scratch.schema, "loads", "id").await;
        assert_eq!(page["total"]["count"], 2);

        let empty: Value = import(
            &state,
            &scratch,
            "loads",
            json!(["id"]),
            json!([]),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(empty, json!({ "inserted": 0 }));

        let many: Value = (1..=5000)
            .map(|id| {
                json!([
                    id.to_string(),
                    format!("name {}", id),
                    if id % 3 == 0 {
                        None
                    } else {
                        Some("a longer note about this row")
                    },
                    format!("{}.25", id),
                    "2026-11-10 10:00:12+00",
                ])
            })
            .collect();
        let started: Instant = Instant::now();
        let imported: Value = import(
            &state,
            &scratch,
            "many",
            json!(["id", "a", "b", "c", "d"]),
            many,
            json!({}),
        )
        .await
        .unwrap();
        println!(
            "{} imported 5000 rows in {:?}",
            server.engine,
            started.elapsed()
        );
        assert_eq!(imported, json!({ "inserted": 5000 }));

        let wide: Value = (6000..8000)
            .map(|id| json!([id.to_string(), "x".repeat(2000)]))
            .collect();
        let imported: Value = import(
            &state,
            &scratch,
            "many",
            json!(["id", "a"]),
            wide,
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(imported, json!({ "inserted": 2000 }));
        let page: Value = rows(&state, &scratch.database, &scratch.schema, "many", "id").await;
        assert_eq!(page["total"]["count"], 7000);

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, server.mode);
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        for transaction in [Value::Null, json!("t")] {
            let err: String = import(
                &read_only,
                &scratch,
                "loads",
                json!(["id"]),
                json!([["9"]]),
                json!({ "transaction": transaction }),
            )
            .await
            .unwrap_err();
            assert_eq!(err, "This connection is read-only");
        }
    })
    .await;
}

both!(import_transactions);

async fn import_transactions(server: Server) {
    with_scratch(server, |server, scratch| async move {
        setup(&server, &scratch, IMPORT_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let columns: Value = json!(["id", "name"]);
        let count = async || -> Value {
            let page: Value = rows(&state, &scratch.database, &scratch.schema, "loads", "id").await;

            page["total"]["count"].clone()
        };
        let load = async |rows: Value, transaction: &str, finish: Value| -> Result<Value, String> {
            let extra: Value = json!({ "transaction": transaction, "finish": finish });

            import(&state, &scratch, "loads", columns.clone(), rows, extra).await
        };

        let first: Value = load(numbered(1..=500), "t", Value::Null).await.unwrap();
        assert_eq!(first, json!({ "inserted": 500 }));
        assert_eq!(count().await, 0);
        load(numbered(501..=1000), "t", Value::Null).await.unwrap();
        let page: Value = rows(&state, &scratch.database, &scratch.schema, "items", "id").await;
        assert_eq!(page["total"]["count"], 25);
        execute(
            &state,
            &scratch.database,
            None,
            &format!(
                "INSERT INTO {}.items VALUES (99, 'meanwhile')",
                scratch.schema
            ),
            1,
        )
        .await
        .unwrap();
        let last: Value = load(numbered(1001..=1010), "t", json!("commit"))
            .await
            .unwrap();
        assert_eq!(last, json!({ "inserted": 10 }));
        assert_eq!(count().await, 1010);

        load(numbered(2001..=2010), "t", Value::Null).await.unwrap();
        let discarded: Value = load(json!([]), "t", json!("rollback")).await.unwrap();
        assert_eq!(discarded, json!({ "inserted": 0 }));
        load(json!([]), "t", json!("rollback")).await.unwrap();
        load(json!([]), "unknown", json!("rollback")).await.unwrap();
        assert_eq!(count().await, 1010);

        load(numbered(2001..=2010), "t", Value::Null).await.unwrap();
        let err: String = load(
            json!([["2011", "new"], ["2005", "clash"]]),
            "t",
            Value::Null,
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Row 2: duplicate key value"), "{}", err);
        let nothing: Value = load(json!([]), "t", json!("commit")).await.unwrap();
        assert_eq!(nothing, json!({ "inserted": 0 }));
        assert_eq!(count().await, 1010);

        load(numbered(2001..=2010), "a", Value::Null).await.unwrap();
        load(numbered(2011..=2020), "b", Value::Null).await.unwrap();
        load(json!([]), "b", json!("rollback")).await.unwrap();
        load(json!([]), "a", json!("commit")).await.unwrap();
        assert_eq!(count().await, 1020);
        load(numbered(2021..=2021), "c", json!("commit"))
            .await
            .unwrap();
        assert_eq!(count().await, 1021);

        load(numbered(3001..=3010), "lost", Value::Null)
            .await
            .unwrap();
        call(
            &state,
            "connect",
            connect_params(&server, &scratch.database, server.mode),
        )
        .await
        .unwrap();
        load(json!([]), "lost", json!("commit")).await.unwrap();
        assert_eq!(count().await, 1021);

        let err: String = import(
            &state,
            &scratch,
            "loads",
            columns.clone(),
            json!([]),
            json!({ "finish": "commit" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Finishing an import needs its transaction");
    })
    .await;
}

const SOURCE_SQL: &str = r#"
CREATE TABLE src (
    id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    name text NOT NULL DEFAULT 'x',
    twice int GENERATED ALWAYS AS (id * 2) STORED,
    CONSTRAINT src_name_check CHECK (name <> '')
);
CREATE INDEX src_name_idx ON src (name);
INSERT INTO src (name) VALUES ('a'), ('b');
"#;

const OBJECTS_SQL: &str = r#"
CREATE VIEW src_view AS SELECT id, name FROM src WHERE id > 0;
CREATE MATERIALIZED VIEW src_mat AS SELECT id FROM src;
CREATE SEQUENCE counter START 5 INCREMENT 2;
CREATE TYPE mood AS ENUM ('sad', 'happy');
CREATE TYPE pair AS (x bigint, y text);
CREATE FUNCTION add(a integer, b integer) RETURNS integer LANGUAGE sql AS 'SELECT a + b';
CREATE FUNCTION add(a integer, b text) RETURNS text LANGUAGE sql AS 'SELECT a || b';
CREATE PROCEDURE touch(n integer) LANGUAGE sql AS 'SELECT 1';
"#;

const POSTGRES_OBJECTS_SQL: &str = r#"
CREATE DOMAIN positive AS integer DEFAULT 1 NOT NULL CONSTRAINT positive_check CHECK (VALUE > 0);
CREATE AGGREGATE total(integer) (SFUNC = int4pl, STYPE = integer);
"#;

async fn definition(
    state: &State,
    database: &str,
    schema: &str,
    object: &str,
    kind: &str,
    signature: Option<&str>,
) -> Result<String, String> {
    let result: Value = call(
        state,
        "definition",
        json!({
            "database": database,
            "schema": schema,
            "object": object,
            "kind": kind,
            "signature": signature,
        }),
    )
    .await?;

    Ok(result["ddl"].as_str().expect("ddl").to_string())
}

both!(objects_and_definitions);

async fn objects_and_definitions(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let extra: &str = server.pick(POSTGRES_OBJECTS_SQL, "");
        setup(&server, &scratch, &format!("{SOURCE_SQL}{OBJECTS_SQL}{extra}")).await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let s: &str = &schema;

        let objects: Value = call(&state, "objects", json!({ "database": db, "schema": s }))
            .await
            .unwrap();
        let listed: Vec<Value> = objects
            .as_array()
            .unwrap()
            .iter()
            .filter(|object| {
                !["items", "parted", "types", "weird \"name\"", "items_view", "items_mat"]
                    .contains(&object["name"].as_str().unwrap())
            })
            .cloned()
            .collect();
        let two: &str = server.pick("integer, integer", "int4, int4");
        let text: &str = server.pick("integer, text", "int4, string");
        let mut expected: Vec<Value> = vec![
            json!({ "name": "src", "kind": "table" }),
            json!({ "name": "src_view", "kind": "view" }),
            json!({ "name": "src_mat", "kind": "materialized_view" }),
            json!({ "name": "add", "kind": "function", "signature": two }),
            json!({ "name": "add", "kind": "function", "signature": text }),
            json!({ "name": "touch", "kind": "procedure", "signature": server.pick("integer", "int4") }),
            json!({ "name": "counter", "kind": "sequence" }),
            json!({ "name": "mood", "kind": "type" }),
            json!({ "name": "pair", "kind": "type" }),
        ];
        if !server.cockroach() {
            expected.push(json!({ "name": "positive", "kind": "type" }));
        }
        assert_eq!(listed, expected);

        let view: String = definition(&state, db, s, "src_view", "view", None).await.unwrap();
        assert!(view.starts_with(&format!("CREATE OR REPLACE VIEW \"{s}\".\"src_view\" AS\n")), "{view}");
        execute(&state, db, None, &view, 10).await.unwrap();
        assert_eq!(definition(&state, db, s, "src_view", "view", None).await.unwrap(), view);

        let err: String = definition(&state, db, s, "add", "function", None).await.unwrap_err();
        assert_eq!(err, "Several functions are named add, so a signature is needed");
        let err: String = definition(&state, db, s, "add", "function", Some("text")).await.unwrap_err();
        assert_eq!(err, "No function add(text)");
        for signature in [two, text] {
            let function: String = definition(&state, db, s, "add", "function", Some(signature)).await.unwrap();
            assert!(function.starts_with("CREATE OR REPLACE FUNCTION "), "{function}");
            execute(&state, db, None, &function, 10).await.unwrap();
            assert_eq!(definition(&state, db, s, "add", "function", Some(signature)).await.unwrap(), function);
        }
        let procedure: String = definition(&state, db, s, "touch", "procedure", None).await.unwrap();
        assert!(procedure.starts_with("CREATE OR REPLACE PROCEDURE "), "{procedure}");
        execute(&state, db, None, &procedure, 10).await.unwrap();

        let mut recreated: Vec<(&str, &str, &str)> = vec![
            ("src_mat", "materialized_view", "MATERIALIZED VIEW"),
            ("counter", "sequence", "SEQUENCE"),
            ("mood", "type", "TYPE"),
            ("pair", "type", "TYPE"),
        ];
        if !server.cockroach() {
            recreated.push(("positive", "type", "DOMAIN"));
        }
        for (object, kind, noun) in recreated {
            let ddl: String = definition(&state, db, s, object, kind, None).await.unwrap();
            assert!(ddl.starts_with(&format!("CREATE {noun} \"{s}\".\"{object}\"")), "{ddl}");
            execute(&state, db, None, &format!("DROP {noun} \"{s}\".\"{object}\""), 10)
                .await
                .unwrap();
            execute(&state, db, None, &ddl, 10).await.unwrap();
            assert_eq!(definition(&state, db, s, object, kind, None).await.unwrap(), ddl);
        }
        let mood: String = definition(&state, db, s, "mood", "type", None).await.unwrap();
        assert_eq!(mood, format!("CREATE TYPE \"{s}\".\"mood\" AS ENUM ('sad', 'happy')"));
        if !server.cockroach() {
            let counter: String = definition(&state, db, s, "counter", "sequence", None).await.unwrap();
            assert_eq!(
                counter,
                format!(
                    "CREATE SEQUENCE \"{s}\".\"counter\" AS bigint INCREMENT BY 2 MINVALUE 1 MAXVALUE 9223372036854775807 START WITH 5 CACHE {}",
                    if server.yugabyte() { 100 } else { 1 }
                )
            );
            let positive: String = definition(&state, db, s, "positive", "type", None).await.unwrap();
            assert_eq!(
                positive,
                format!("CREATE DOMAIN \"{s}\".\"positive\" AS integer DEFAULT 1 NOT NULL CONSTRAINT \"positive_check\" CHECK (VALUE > 0)")
            );
        }

        let table: String = definition(&state, db, s, "src", "table", None).await.unwrap();
        assert!(table.starts_with(&format!("CREATE TABLE \"{s}\".\"src\" (")), "{table}");
        let err: String = definition(&state, db, s, "nothing", "view", None).await.unwrap_err();
        assert_eq!(err, format!("No such view: {s}.nothing"));
        let err: String = definition(&state, db, s, "src", "trigger", None).await.unwrap_err();
        assert_eq!(err, "Unknown kind: trigger");
    })
    .await;
}

both!(alter_rename_and_copy);

async fn alter_rename_and_copy(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        setup(&server, &scratch, SOURCE_SQL).await;
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let s: &str = &schema;
        let rename: Value = json!([{ "op": "rename_table", "name": "moved" }]);

        let preview: Value = alter(&state, db, s, "src", rename.clone(), true).await.unwrap();
        assert_eq!(
            preview["statements"],
            json!([format!("ALTER TABLE \"{s}\".\"src\" RENAME TO \"moved\"")])
        );
        structure(&state, db, s, "src").await;

        alter(&state, db, s, "src", rename, false).await.unwrap();
        let err: String = call(&state, "structure", json!({ "database": db, "schema": s, "object": "src" }))
            .await
            .unwrap_err();
        assert_eq!(err, format!("No such table: {s}.src"));
        let original: Value = structure(&state, db, s, "moved").await;

        let empty: Value = alter(&state, db, s, "moved", json!([{ "op": "copy_table", "name": "empty", "data": false }]), false)
            .await
            .unwrap();
        assert_eq!(
            empty["statements"],
            json!([format!("CREATE TABLE \"{s}\".\"empty\" (LIKE \"{s}\".\"moved\" INCLUDING ALL)")])
        );
        let copy: Value = structure(&state, db, s, "empty").await;
        assert_eq!(names(&copy["columns"]), names(&original["columns"]));
        assert_eq!(copy["primary_key"], json!(["id"]));
        assert_eq!(copy["indexes"].as_array().unwrap().len(), original["indexes"].as_array().unwrap().len());
        assert_eq!(copy["checks"].as_array().unwrap().len(), 1);
        assert_eq!(rows(&state, db, s, "empty", "id").await["rows"], json!([]));

        let full: Value = alter(&state, db, s, "moved", json!([{ "op": "copy_table", "name": "full", "data": true }]), false)
            .await
            .unwrap();
        let mut expected: Vec<String> = vec![
            format!("CREATE TABLE \"{s}\".\"full\" (LIKE \"{s}\".\"moved\" INCLUDING ALL)"),
            format!("INSERT INTO \"{s}\".\"full\" (\"id\", \"name\") OVERRIDING SYSTEM VALUE SELECT \"id\", \"name\" FROM \"{s}\".\"moved\""),
        ];
        if !server.cockroach() {
            expected.push(format!(
                "SELECT setval(pg_get_serial_sequence('\"{s}\".\"full\"', 'id'), max(\"id\")) FROM \"{s}\".\"full\""
            ));
        }
        assert_eq!(full["statements"], json!(expected));
        let page: Value = rows(&state, db, s, "full", "id").await;
        assert_eq!(page["rows"], json!([["1", "a", "2"], ["2", "b", "4"]]));
        if !server.cockroach() {
            execute(&state, db, None, &format!("INSERT INTO \"{s}\".\"full\" (name) VALUES ('c')"), 10)
                .await
                .unwrap();
            let page: Value = rows(&state, db, s, "full", "id").await;
            assert_eq!(page["rows"][2], json!(["3", "c", "6"]));

            let serial: String = format!(
                "CREATE TABLE \"{s}\".\"ser\" (id serial PRIMARY KEY, v text); INSERT INTO \"{s}\".\"ser\" (v) VALUES ('a'), ('b')"
            );
            execute(&state, db, None, &serial, 10).await.unwrap();
            let copied: Value = alter(&state, db, s, "ser", json!([{ "op": "copy_table", "name": "ser_copy", "data": true }]), false)
                .await
                .unwrap();
            assert_eq!(
                copied["statements"][1],
                json!(format!("CREATE SEQUENCE \"{s}\".\"ser_copy_id_seq\" OWNED BY \"{s}\".\"ser_copy\".\"id\""))
            );
            execute(&state, db, None, &format!("DROP TABLE \"{s}\".\"ser\""), 10).await.unwrap();
            execute(&state, db, None, &format!("INSERT INTO \"{s}\".\"ser_copy\" (v) VALUES ('c')"), 10)
                .await
                .unwrap();
            let page: Value = rows(&state, db, s, "ser_copy", "id").await;
            assert_eq!(page["rows"][2], json!(["3", "c"]));
        }

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, db, server.mode);
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        let copy: Value = json!([{ "op": "copy_table", "name": "other", "data": true }]);
        let err: String = alter(&read_only, db, s, "moved", copy.clone(), false).await.unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let preview: Value = alter(&read_only, db, s, "moved", copy, true).await.unwrap();
        assert_eq!(preview["statements"].as_array().unwrap().len(), expected.len());
        let err: String = alter(&read_only, db, s, "moved", json!([{ "op": "rename_table", "name": "x" }]), false)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let err: String = alter(
            &state,
            db,
            s,
            "moved",
            json!([{ "op": "rename_table", "name": "x" }, { "op": "drop_column", "name": "name" }]),
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "rename_table must be the only change");
    })
    .await;
}

const CLOSED: &str = "This result is closed. Run the statement again.";
const SERIES_SQL: &str = "SELECT g, 'row ' || g AS label FROM generate_series(1, 2500) g";

async fn kept(
    state: &State,
    database: &str,
    session: Option<&str>,
    query_id: &str,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": database,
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

async fn selects(state: &State, database: &str, session: &str, number: &str) {
    let result: Value = execute(
        state,
        database,
        Some(session),
        &format!("SELECT {}", number),
        10,
    )
    .await
    .unwrap();
    assert_eq!(result["rows"], json!([[number]]));
}

both!(fetch_pages);

async fn fetch_pages(server: Server) {
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;

    let first: Value = kept(&state, db, Some("k"), "pages", SERIES_SQL, 1000)
        .await
        .unwrap();
    assert_eq!(first["more"], true);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["columns"][0]["name"], "g");
    assert_eq!(numbers(&first), (1..=1000).collect::<Vec<u32>>());
    let second: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(second["more"], true);
    assert_eq!(numbers(&second), (1001..=2000).collect::<Vec<u32>>());
    let last: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(last["more"], false);
    assert_eq!(numbers(&last), (2001..=2500).collect::<Vec<u32>>());
    assert_eq!(last["rows"][499], json!(["2500", "row 2500"]));
    assert_eq!(fetch(&state, "pages", 1000).await.unwrap_err(), CLOSED);

    let exact: Value = kept(
        &state,
        db,
        Some("k"),
        "exact",
        "SELECT generate_series(1, 1000)",
        1000,
    )
    .await
    .unwrap();
    assert_eq!(exact["more"], false);
    assert_eq!(exact["truncated"], false);
    assert_eq!(fetch(&state, "exact", 10).await.unwrap_err(), CLOSED);

    let unkept: Value = execute(&state, db, Some("k"), SERIES_SQL, 1000)
        .await
        .unwrap();
    assert_eq!(unkept["more"], false);
    assert_eq!(unkept["truncated"], true);
    let shared: Value = kept(&state, db, None, "shared", SERIES_SQL, 1000)
        .await
        .unwrap();
    assert_eq!(shared["more"], false);

    let small: Value = kept(&state, db, Some("k"), "small", SERIES_SQL, 7)
        .await
        .unwrap();
    assert_eq!(small["more"], true);
    let page: Value = fetch(&state, "small", 3).await.unwrap();
    assert_eq!(numbers(&page), vec![8, 9, 10]);
    let rest: Value = fetch(&state, "small", 100_000).await.unwrap();
    assert_eq!(rest["more"], false);
    assert_eq!(numbers(&rest), (11..=2500).collect::<Vec<u32>>());
}

both!(fetch_releases);

async fn fetch_releases(server: Server) {
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;

    let closing: Value = kept(&state, db, Some("k"), "closing", SERIES_SQL, 10)
        .await
        .unwrap();
    assert_eq!(closing["more"], true);
    let closed: Value = call(&state, "close_result", json!({ "query_id": "closing" }))
        .await
        .unwrap();
    assert_eq!(closed, json!({}));
    assert_eq!(fetch(&state, "closing", 10).await.unwrap_err(), CLOSED);
    let unknown: Value = call(&state, "close_result", json!({ "query_id": "nothing" }))
        .await
        .unwrap();
    assert_eq!(unknown, json!({}));
    selects(&state, db, "k", "1").await;

    kept(&state, db, Some("k"), "replaced", SERIES_SQL, 10)
        .await
        .unwrap();
    kept(&state, db, Some("o"), "other", SERIES_SQL, 10)
        .await
        .unwrap();
    selects(&state, db, "k", "2").await;
    assert_eq!(fetch(&state, "replaced", 10).await.unwrap_err(), CLOSED);
    let other: Value = fetch(&state, "other", 10).await.unwrap();
    assert_eq!(numbers(&other), (11..=20).collect::<Vec<u32>>());

    kept(&state, db, Some("k"), "explained", SERIES_SQL, 10)
        .await
        .unwrap();
    call(
        &state,
        "explain",
        json!({
            "database": db,
            "session": "k",
            "query_id": random(),
            "statement": "SELECT 1",
            "analyze": false,
        }),
    )
    .await
    .unwrap();
    assert_eq!(fetch(&state, "explained", 10).await.unwrap_err(), CLOSED);

    kept(&state, db, Some("k"), "ending", SERIES_SQL, 10)
        .await
        .unwrap();
    call(&state, "end_session", json!({ "session": "k" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "ending", 10).await.unwrap_err(), CLOSED);
    selects(&state, db, "k", "3").await;

    kept(&state, db, Some("k"), "cancelled", SERIES_SQL, 10)
        .await
        .unwrap();
    call(&state, "cancel", json!({ "query_id": "cancelled" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "cancelled", 10).await.unwrap_err(), CLOSED);
    selects(&state, db, "k", "4").await;
    selects(&state, db, "o", "5").await;
    assert_eq!(fetch(&state, "other", 10).await.unwrap_err(), CLOSED);
}

both!(fetch_in_transaction);

async fn fetch_in_transaction(server: Server) {
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;
    execute(&state, db, Some("t"), "BEGIN", 10).await.unwrap();
    execute(
        &state,
        db,
        Some("t"),
        "SET LOCAL application_name = 'kept'",
        10,
    )
    .await
    .unwrap();
    let first: Value = kept(
        &state,
        db,
        Some("t"),
        "inside",
        "SELECT generate_series(1, 200000)",
        100,
    )
    .await
    .unwrap();
    assert_eq!(first["more"], true);
    let next: Value = fetch(&state, "inside", 100).await.unwrap();
    assert_eq!(numbers(&next), (101..=200).collect::<Vec<u32>>());

    let setting: Value = execute(
        &state,
        db,
        Some("t"),
        "SELECT current_setting('application_name')",
        10,
    )
    .await
    .unwrap();
    assert_eq!(setting["rows"], json!([["kept"]]));
    assert_eq!(fetch(&state, "inside", 100).await.unwrap_err(), CLOSED);
    execute(&state, db, Some("t"), "COMMIT", 10).await.unwrap();
}

both!(execute_limit);

async fn execute_limit(server: Server) {
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;
    let result: Value = execute(
        &state,
        db,
        Some("l"),
        "SELECT generate_series(1, 100001)",
        100_000,
    )
    .await
    .unwrap();
    assert_eq!(result["rows"].as_array().unwrap().len(), 100_000);
    assert_eq!(result["rows"][99_999], json!(["100000"]));
    assert_eq!(result["truncated"], true);

    let err: String = execute(&state, db, Some("l"), "SELECT 1", 100_001)
        .await
        .unwrap_err();
    assert_eq!(err, "limit must be between 1 and 100000");
    let err: String = fetch(&state, "anything", 100_001).await.unwrap_err();
    assert_eq!(err, "limit must be between 1 and 100000");
}

const KEPT_SQL: &str = "SELECT g, md5(g::text) AS hash FROM generate_series(1, 2000000) g";
const RELEASE_LIMIT: Duration = Duration::from_secs(5);
const DRAIN_LIMIT: Duration = Duration::from_secs(60);

async fn released(
    state: &State,
    database: &str,
    session: &str,
    statement: &str,
    limit: Duration,
) -> Value {
    let started: Instant = Instant::now();
    let result: Value = execute(state, database, Some(session), statement, 10)
        .await
        .unwrap();
    println!("released in {:?}", started.elapsed());
    assert!(started.elapsed() < limit, "took {:?}", started.elapsed());

    result
}

both!(release_kept);

async fn release_kept(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let count: String = format!("SELECT count(*) FROM {schema}.items WHERE id > 25");
        if server.cockroach() {
            execute(&state, db, Some("r"), COCKROACH_TEMP_SQL, 10)
                .await
                .unwrap();
        }
        execute(
            &state,
            db,
            Some("r"),
            "CREATE TEMP TABLE before_kept (id int)",
            10,
        )
        .await
        .unwrap();
        execute(
            &state,
            db,
            Some("r"),
            "SET application_name = 'released'",
            10,
        )
        .await
        .unwrap();

        if !server.cockroach() && !server.yugabyte() {
            execute(&state, db, Some("r"), "SET transaction_timeout = '1s'", 10)
                .await
                .unwrap();
            kept(&state, db, Some("r"), "timeout", KEPT_SQL, 100)
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            let next: Value = fetch(&state, "timeout", 100).await.unwrap();
            assert_eq!(numbers(&next), (101..=200).collect::<Vec<u32>>());
            execute(&state, db, Some("r"), "RESET transaction_timeout", 10)
                .await
                .unwrap();
        }

        let outside: Value = kept(&state, db, Some("r"), "outside", KEPT_SQL, 100)
            .await
            .unwrap();
        assert_eq!(outside["more"], true);
        assert_eq!(numbers(&outside), (1..=100).collect::<Vec<u32>>());
        let next: Value = fetch(&state, "outside", 100).await.unwrap();
        assert_eq!(numbers(&next), (101..=200).collect::<Vec<u32>>());
        let inserted: Value = released(
            &state,
            db,
            "r",
            &format!("INSERT INTO {schema}.items VALUES (101, 'committed')"),
            RELEASE_LIMIT,
        )
        .await;
        assert_eq!(inserted["affected"], 1);
        assert_eq!(fetch(&state, "outside", 100).await.unwrap_err(), CLOSED);
        let shared: Value = execute(&state, db, None, &count, 10).await.unwrap();
        assert_eq!(shared["rows"], json!([["1"]]));
        let setting: Value = execute(
            &state,
            db,
            Some("r"),
            "SELECT current_setting('application_name')",
            10,
        )
        .await
        .unwrap();
        assert_eq!(setting["rows"], json!([["released"]]));

        execute(&state, db, Some("r"), "BEGIN", 10).await.unwrap();
        execute(
            &state,
            db,
            Some("r"),
            &format!("INSERT INTO {schema}.items VALUES (102, 'pending')"),
            10,
        )
        .await
        .unwrap();
        let inside: Value = kept(&state, db, Some("r"), "inside", KEPT_SQL, 100)
            .await
            .unwrap();
        assert_eq!(inside["more"], true);
        let drained: Duration = if server.cockroach() {
            DRAIN_LIMIT
        } else {
            RELEASE_LIMIT
        };
        let seen: Value = released(&state, db, "r", &count, drained).await;
        assert_eq!(seen["rows"], json!([["2"]]));
        assert_eq!(fetch(&state, "inside", 100).await.unwrap_err(), CLOSED);
        execute(
            &state,
            db,
            Some("r"),
            "INSERT INTO before_kept VALUES (1)",
            10,
        )
        .await
        .unwrap();
        execute(&state, db, Some("r"), "ROLLBACK", 10)
            .await
            .unwrap();

        let after: Value = execute(&state, db, Some("r"), &count, 10).await.unwrap();
        assert_eq!(after["rows"], json!([["1"]]));
        let temp: Value = execute(
            &state,
            db,
            Some("r"),
            "SELECT count(*) FROM before_kept",
            10,
        )
        .await
        .unwrap();
        assert_eq!(temp["rows"], json!([["0"]]));
    })
    .await;
}

both!(fetch_failures);

async fn fetch_failures(server: Server) {
    with_scratch(server, |server, scratch| async move {
        let schema: String = scratch.schema.clone();
        let state: State = connected(&server, &scratch.database).await;
        let db: &str = &scratch.database;
        let low: String = format!("SELECT count(*) FROM {schema}.items WHERE id <= 3");

        let first: Value = kept(
            &state,
            db,
            Some("e"),
            "failing",
            "SELECT 10 / (50000 - g) AS q FROM generate_series(1, 100000) g",
            100,
        )
        .await
        .unwrap();
        assert_eq!(first["more"], true);
        let err: String = fetch(&state, "failing", 100_000).await.unwrap_err();
        assert!(err.contains("division by zero"), "{}", err);
        assert_eq!(fetch(&state, "failing", 10).await.unwrap_err(), CLOSED);
        execute(
            &state,
            db,
            Some("e"),
            &format!("DELETE FROM {schema}.items WHERE id = 25"),
            10,
        )
        .await
        .unwrap();
        let shared: Value = execute(
            &state,
            db,
            None,
            &format!("SELECT count(*) FROM {schema}.items"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(shared["rows"], json!([["24"]]));

        execute(&state, db, Some("e"), "BEGIN", 10).await.unwrap();
        let deleted: Value = kept(
            &state,
            db,
            Some("e"),
            "modifying",
            &format!(
                "WITH gone AS (DELETE FROM {schema}.items WHERE id <= 3 RETURNING id) \
                 SELECT id FROM gone ORDER BY id"
            ),
            2,
        )
        .await
        .unwrap();
        assert_eq!(numbers(&deleted), vec![1, 2]);
        assert_eq!(deleted["more"], true);
        let rest: Value = fetch(&state, "modifying", 10).await.unwrap();
        assert_eq!(numbers(&rest), vec![3]);
        assert_eq!(rest["more"], false);
        let inside: Value = execute(&state, db, Some("e"), &low, 10).await.unwrap();
        assert_eq!(inside["rows"], json!([["0"]]));
        execute(&state, db, Some("e"), "ROLLBACK", 10)
            .await
            .unwrap();
        let after: Value = execute(&state, db, Some("e"), &low, 10).await.unwrap();
        assert_eq!(after["rows"], json!([["3"]]));
    })
    .await;
}
