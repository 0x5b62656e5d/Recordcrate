use drivers::engines::mysql::alter;
use drivers::handler::{self, State};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, Row};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SERVER_NAME: &str = "db.example.test";

const SETUP_SQL: &str = r#"
CREATE TABLE {p}items (id int PRIMARY KEY, name varchar(50));
CREATE VIEW {p}items_view AS SELECT * FROM {p}items;
CREATE TABLE `{p}weird ``name``` (`odd ``col``` int, `select` text);
INSERT INTO `{p}weird ``name``` VALUES (2, 'two'), (1, 'one');
CREATE TABLE {p}types (
    id int,
    flag tinyint(1),
    bits bit(12),
    data varbinary(10),
    note text,
    label varchar(10),
    created datetime,
    stamp timestamp NULL,
    day date,
    moment time,
    doc json,
    price decimal(10, 2),
    big bigint,
    ratio double,
    mood enum('happy', 'sad'),
    blobby blob,
    small float,
    born year
);
INSERT INTO {p}types VALUES
    (1, 1, b'101000000101', 0xdeadbeef, NULL, 'hi', '2026-11-10 10:00:12', '2026-11-10 10:00:12',
     '2026-11-10', '10:00:12', '{"a": 1}', 12.50, 9007199254740993, 1.5, 'happy', 'abc', 0.25,
     2026),
    (2, 0, NULL, '', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
     NULL);
"#;

const METADATA_SQL: &str = r#"
CREATE TABLE {p}owners (id int PRIMARY KEY);
CREATE TABLE {p}pairs (b int, a int, note text, PRIMARY KEY (a, b));
CREATE TABLE {p}meta (
    id int AUTO_INCREMENT PRIMARY KEY,
    owner_id int NOT NULL,
    label varchar(20) DEFAULT 'none',
    quoted varchar(20) DEFAULT 'it''s',
    mood enum('sad', 'ok', 'it''s'),
    a int,
    b int,
    created timestamp NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY (owner_id) REFERENCES {p}owners (id),
    FOREIGN KEY (a, b) REFERENCES {p}pairs (a, b)
);
CREATE VIEW {p}meta_view AS SELECT * FROM {p}meta;
CREATE TABLE {p}loose (x int, y text);
"#;

const EDITS_SQL: &str = r#"
CREATE TABLE {p}edits (
    id int PRIMARY KEY,
    name varchar(20) NOT NULL,
    note text,
    flag tinyint(1),
    bit1 bit(1),
    data varbinary(10),
    label varchar(3),
    created timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP,
    mood varchar(10) DEFAULT 'calm'
);
INSERT INTO {p}edits (id, name, note) VALUES (1, 'one', 'first'), (2, 'two', NULL), (3, 'three', 'x');
CREATE TABLE {p}logs (msg varchar(10), doc json, n int, ratio float);
INSERT INTO {p}logs VALUES ('a', '{"x": 1}', 1, 0.1), ('dup', NULL, 2, NULL), ('dup', NULL, 2, NULL);
CREATE TABLE {p}bare (n int);
"#;

struct Server {
    database: String,
    engine: &'static str,
    host: String,
    opts: Opts,
    password: String,
    port: u16,
    user: String,
}

struct Scratch {
    database: String,
    prefix: String,
}

impl Scratch {
    fn name(&self, table: &str) -> String {
        format!("{}{}", self.prefix, table)
    }
}

macro_rules! both {
    ($name:ident) => {
        mod $name {
            #[tokio::test]
            async fn mysql() {
                if let Some(server) = super::server("MYSQL_URL", "mysql") {
                    super::$name(server).await;
                }
            }

            #[tokio::test]
            async fn mariadb() {
                if let Some(server) = super::server("MARIADB_URL", "mariadb") {
                    super::$name(server).await;
                }
            }

            #[tokio::test]
            async fn tidb() {
                if let Some(server) = super::server("TIDB_URL", "tidb") {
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
    let rest: &str = match url.split_once("://") {
        Some((_, rest)) => rest,
        None => panic!("{} is not a URL", variable),
    };
    let opts: Opts = Opts::from_url(&format!("mysql://{}", rest))
        .ok()
        .unwrap_or_else(|| panic!("{} is not a valid URL", variable));
    let host: String = opts.ip_or_hostname().to_string();
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1" && host != "[::1]",
        "refusing to test against a local server"
    );

    Some(Server {
        database: opts.db_name().unwrap_or("railway").to_string(),
        engine,
        host,
        password: opts.pass().unwrap_or_default().to_string(),
        port: opts.tcp_port(),
        user: opts.user().expect("the URL needs a user").to_string(),
        opts,
    })
}

fn random() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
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

async fn admin(server: &Server, database: Option<&str>) -> Conn {
    let opts: OptsBuilder = OptsBuilder::from_opts(server.opts.clone())
        .prefer_socket(false)
        .db_name(database);

    Conn::new(opts).await.expect("admin connect")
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

async fn connected(server: &Server, scratch: &Scratch) -> State {
    let state: State = State::default();
    call(
        &state,
        "connect",
        connect_params(server, &scratch.database, "prefer"),
    )
    .await
    .expect("connect");

    state
}

async fn setup(server: &Server, scratch: &Scratch, sql: &str) {
    if sql.trim().is_empty() {
        return;
    }
    let mut conn: Conn = admin(server, Some(&scratch.database)).await;
    conn.query_drop(sql.replace("{p}", &scratch.prefix))
        .await
        .expect("setup");
}

async fn scratch(server: &Server) -> Scratch {
    if server.engine == "mysql" {
        let database: String = format!("recordcrate_test_{}", random());
        let mut conn: Conn = admin(server, None).await;
        conn.query_drop(format!("CREATE DATABASE `{}`", database))
            .await
            .expect("create scratch database");

        return Scratch {
            database,
            prefix: String::new(),
        };
    }

    Scratch {
        database: server.database.clone(),
        prefix: format!("rc{}_", &random()[..12]),
    }
}

async fn clean(server: &Server, scratch: &Scratch) {
    let mut conn: Conn = admin(server, Some(&scratch.database)).await;
    if scratch.prefix.is_empty() {
        conn.query_drop(format!("DROP DATABASE `{}`", scratch.database))
            .await
            .expect("drop scratch database");

        return;
    }

    let rows: Vec<Row> = conn
        .exec(
            "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?",
            (&scratch.database,),
        )
        .await
        .expect("list scratch tables");
    conn.query_drop("SET FOREIGN_KEY_CHECKS = 0")
        .await
        .expect("disable foreign key checks");
    for row in rows {
        let name: String = row.get(0).expect("name");
        let kind: String = row.get(1).expect("kind");
        if !name.starts_with(&scratch.prefix) {
            continue;
        }
        let what: &str = match kind.as_str() {
            "VIEW" => "VIEW",
            "SEQUENCE" => "SEQUENCE",
            _ => "TABLE",
        };
        conn.query_drop(format!("DROP {} `{}`", what, name.replace('`', "``")))
            .await
            .expect("drop scratch table");
    }
    let routines: Vec<Row> = conn
        .exec(
            "SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ?",
            (&scratch.database,),
        )
        .await
        .expect("list scratch routines");
    for row in routines {
        let name: String = row.get(0).expect("name");
        let kind: String = row.get(1).expect("kind");
        if !name.starts_with(&scratch.prefix) {
            continue;
        }
        conn.query_drop(format!("DROP {} `{}`", kind, name.replace('`', "``")))
            .await
            .expect("drop scratch routine");
    }
}

async fn with_scratch<F, Fut>(server: Server, sql: &str, body: F)
where
    F: FnOnce(Arc<Server>, Arc<Scratch>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let scratch: Arc<Scratch> = Arc::new(scratch(&server).await);
    let server: Arc<Server> = Arc::new(server);
    let prepared = {
        let server: Arc<Server> = Arc::clone(&server);
        let scratch: Arc<Scratch> = Arc::clone(&scratch);
        let sql: String = sql.to_string();
        tokio::spawn(async move { setup(&server, &scratch, &sql).await }).await
    };
    let outcome = match prepared {
        Ok(()) => tokio::spawn(body(Arc::clone(&server), Arc::clone(&scratch))).await,
        Err(err) => Err(err),
    };

    clean(&server, &scratch).await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

fn browse(scratch: &Scratch, object: &str, extra: Value) -> Value {
    let mut params: Value = json!({
        "database": scratch.database,
        "schema": null,
        "object": scratch.name(object),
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

fn described(page: &Value, name: &str) -> Value {
    page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .find(|column| column["name"] == name)
        .expect("column exists")
        .clone()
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

async fn fill_items(server: &Server, scratch: &Scratch) {
    let values: Vec<String> = (1..=25)
        .map(|id| format!("({}, 'item {}')", id, id))
        .collect();
    setup(
        server,
        scratch,
        &format!("INSERT INTO {{p}}items VALUES {}", values.join(", ")),
    )
    .await;
}

#[tokio::test]
async fn not_connected() {
    let state: State = State::default();
    let err: String = call(&state, "databases", json!({})).await.unwrap_err();
    assert_eq!(err, "Not connected");

    let scratch: Scratch = Scratch {
        database: "x".to_string(),
        prefix: String::new(),
    };
    let err: String = call(&state, "browse", browse(&scratch, "x", json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, "Not connected");

    let ping: Value = call(&state, "ping", json!({})).await.unwrap();
    assert_eq!(ping["protocol"], 11);
}

#[tokio::test]
async fn tls_server_name() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port: u16 = listener.local_addr().expect("local address").port();
    let hello = tokio::spawn(async move {
        let (mut stream, _): (TcpStream, _) = listener.accept().await.expect("accept");
        let mut greeting: Vec<u8> = vec![10];
        greeting.extend_from_slice(b"8.4.0\0");
        greeting.extend_from_slice(&1u32.to_le_bytes());
        greeting.extend_from_slice(b"abcdefgh\0");
        greeting.extend_from_slice(&0xaa00u16.to_le_bytes());
        greeting.push(45);
        greeting.extend_from_slice(&2u16.to_le_bytes());
        greeting.extend_from_slice(&0x0008u16.to_le_bytes());
        greeting.push(21);
        greeting.extend_from_slice(&[0; 10]);
        greeting.extend_from_slice(b"ijklmnopqrst\0");
        greeting.extend_from_slice(b"mysql_native_password\0");
        let mut packet: Vec<u8> = (greeting.len() as u32).to_le_bytes()[..3].to_vec();
        packet.push(0);
        packet.extend_from_slice(&greeting);
        stream.write_all(&packet).await.expect("greeting");

        let mut header: [u8; 4] = [0; 4];
        stream
            .read_exact(&mut header)
            .await
            .expect("SSL request header");
        let mut request: Vec<u8> =
            vec![0; u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize];
        stream.read_exact(&mut request).await.expect("SSL request");

        let mut record: [u8; 5] = [0; 5];
        stream.read_exact(&mut record).await.expect("record header");
        let mut hello: Vec<u8> = vec![0; u16::from_be_bytes([record[3], record[4]]) as usize];
        stream.read_exact(&mut hello).await.expect("client hello");

        hello
    });

    let params: Value = json!({
        "engine": "mysql",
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

both!(tls_modes);
async fn tls_modes(server: Server) {
    let database: String = server.database.clone();
    for (mode, secure) in [("disable", false), ("prefer", true), ("require", true)] {
        let state: State = State::default();
        call(&state, "connect", connect_params(&server, &database, mode))
            .await
            .unwrap_or_else(|err| panic!("{} failed: {}", mode, err));
        let status: Value = execute(
            &state,
            &database,
            None,
            "SHOW SESSION STATUS LIKE 'Ssl_version'",
            10,
        )
        .await
        .unwrap();
        println!("{} {}: {}", server.engine, mode, status["rows"]);
        let version: &str = status["rows"][0][1].as_str().unwrap_or_default();
        assert_eq!(version.starts_with("TLS"), secure, "{} {}", mode, version);
    }

    for mode in ["verify-ca", "verify-full"] {
        let result: Result<Value, String> = call(
            &State::default(),
            "connect",
            connect_params(&server, &database, mode),
        )
        .await;
        println!("{} {}: {:?}", server.engine, mode, result);
        let err: String = result.expect_err("Railway's certificate is self-signed");
        assert!(err.contains("invalid peer certificate"), "{}", err);
    }
}

both!(bad_password);
async fn bad_password(server: Server) {
    let mut params: Value = connect_params(&server, &server.database, "prefer");
    params["password"] = json!("definitely wrong");
    let err: String = call(&State::default(), "connect", params)
        .await
        .unwrap_err();
    assert!(err.starts_with("Access denied for user"), "{}", err);
}

both!(catalog_and_browse);
async fn catalog_and_browse(server: Server) {
    with_scratch(server, SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = State::default();
        let result: Value = call(
            &state,
            "connect",
            connect_params(&server, &scratch.database, "prefer"),
        )
        .await
        .expect("connect");
        let expected: &str = if server.engine == "mysql" {
            "MySQL "
        } else {
            "MariaDB "
        };
        let reported: &str = result["server"].as_str().unwrap();
        println!("server: {}", reported);
        assert!(reported.starts_with(expected), "{}", reported);
        assert!(!reported.contains('-'), "{}", reported);
        assert_eq!(result["database"], scratch.database.as_str());

        let databases: Value = call(&state, "databases", json!({})).await.unwrap();
        let databases: &Vec<Value> = databases.as_array().unwrap();
        assert!(databases.contains(&json!({ "name": scratch.database })));
        for system in ["information_schema", "mysql", "performance_schema", "sys"] {
            assert!(
                !databases.contains(&json!({ "name": system })),
                "{}",
                system
            );
        }

        let objects: Value = call(
            &state,
            "objects",
            json!({ "database": scratch.database, "schema": null }),
        )
        .await
        .unwrap();
        let ours: Vec<Value> = objects
            .as_array()
            .unwrap()
            .iter()
            .filter(|object| {
                object["name"]
                    .as_str()
                    .unwrap()
                    .starts_with(&scratch.prefix)
            })
            .cloned()
            .collect();
        assert_eq!(
            ours,
            vec![
                json!({ "name": scratch.name("items"), "kind": "table" }),
                json!({ "name": scratch.name("types"), "kind": "table" }),
                json!({ "name": scratch.name("weird `name`"), "kind": "table" }),
                json!({ "name": scratch.name("items_view"), "kind": "view" }),
            ]
        );

        let ascending: Value =
            json!({ "sort": [{ "column": "id", "descending": false }], "limit": 10 });
        let first: Value = call(
            &state,
            "browse",
            browse(&scratch, "items", ascending.clone()),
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
                "type": if server.engine == "mysql" { "int" } else { "int(11)" },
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
        let second: Value = call(&state, "browse", browse(&scratch, "items", extra))
            .await
            .unwrap();
        assert_eq!(second["rows"][0][0], "11");
        assert_eq!(second["next_page"], "20");

        let mut extra: Value = ascending.clone();
        extra["page"] = second["next_page"].clone();
        let last: Value = call(&state, "browse", browse(&scratch, "items", extra))
            .await
            .unwrap();
        assert_eq!(last["rows"].as_array().unwrap().len(), 5);
        assert_eq!(last["rows"][4][0], "25");
        assert_eq!(last["next_page"], Value::Null);

        let descending: Value = call(
            &state,
            "browse",
            browse(
                &scratch,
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
                &scratch,
                "items",
                json!({ "sort": [{ "column": "id`; DROP TABLE items", "descending": false }] }),
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Unknown sort column: id`; DROP TABLE items");

        let err: String = call(&state, "browse", browse(&scratch, "missing", json!({})))
            .await
            .unwrap_err();
        assert!(err.starts_with("No such table"), "{}", err);

        let err: String = call(
            &state,
            "browse",
            browse(&scratch, "items", json!({ "page": "x" })),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Invalid page: x");

        let view: Value = call(
            &state,
            "browse",
            browse(&scratch, "items_view", json!({ "limit": 5 })),
        )
        .await
        .unwrap();
        assert_eq!(view["rows"].as_array().unwrap().len(), 5);
        assert_eq!(view["total"], Value::Null);
        assert_eq!(view["primary_key"], json!([]));

        let weird: Value = call(
            &state,
            "browse",
            browse(
                &scratch,
                "weird `name`",
                json!({ "sort": [{ "column": "odd `col`", "descending": false }] }),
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
                &scratch,
                "types",
                json!({ "sort": [{ "column": "id", "descending": false }] }),
            ),
        )
        .await
        .unwrap();
        let expected: [(&str, &str, Value, Value); 17] = [
            ("flag", "boolean", json!("true"), json!("false")),
            ("bits", "bytes", json!("\\x0a05"), Value::Null),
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
                json!("2026-11-10 10:00:12"),
                Value::Null,
            ),
            ("day", "date", json!("2026-11-10"), Value::Null),
            ("moment", "time", json!("10:00:12"), Value::Null),
            ("doc", "json", json!("{\"a\": 1}"), Value::Null),
            ("price", "decimal", json!("12.50"), Value::Null),
            ("big", "integer", json!("9007199254740993"), Value::Null),
            ("ratio", "float", json!("1.5"), Value::Null),
            ("mood", "text", json!("happy"), Value::Null),
            ("blobby", "bytes", json!("\\x616263"), Value::Null),
            ("small", "float", json!("0.25"), Value::Null),
            ("born", "integer", json!("2026"), Value::Null),
        ];
        for (name, expected_kind, first, second) in expected {
            assert_eq!(
                described(&types, name)["kind"],
                expected_kind,
                "kind of {}",
                name
            );
            assert_eq!(column(&types, 0, name), first, "row 1 {}", name);
            assert_eq!(column(&types, 1, name), second, "row 2 {}", name);
        }
        assert_eq!(described(&types, "label")["type"], "varchar(10)");
        assert_eq!(described(&types, "price")["type"], "decimal(10,2)");
        assert_eq!(described(&types, "mood")["values"], json!(["happy", "sad"]));
    })
    .await;
}

both!(browse_metadata);
async fn browse_metadata(server: Server) {
    with_scratch(server, METADATA_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;

        let meta: Value = call(&state, "browse", browse(&scratch, "meta", json!({})))
            .await
            .unwrap();
        assert_eq!(meta["primary_key"], json!(["id"]));
        assert_eq!(described(&meta, "id")["nullable"], false);
        assert_eq!(described(&meta, "id")["default"], Value::Null);

        let owner: Value = described(&meta, "owner_id");
        assert_eq!(owner["nullable"], false);
        assert_eq!(
            owner["references"],
            json!({ "schema": null, "table": scratch.name("owners"), "column": "id" })
        );

        let label: Value = described(&meta, "label");
        assert_eq!(label["nullable"], true);
        assert_eq!(label["default"], "'none'");
        assert_eq!(label["references"], Value::Null);
        assert_eq!(label["values"], Value::Null);
        assert_eq!(described(&meta, "quoted")["default"], "'it''s'");
        assert_eq!(
            described(&meta, "created")["default"]
                .as_str()
                .unwrap()
                .to_lowercase(),
            if server.engine == "mysql" {
                "current_timestamp"
            } else {
                "current_timestamp()"
            }
        );
        assert_eq!(
            described(&meta, "mood")["values"],
            json!(["sad", "ok", "it's"])
        );
        assert_eq!(described(&meta, "a")["references"], Value::Null);
        assert_eq!(described(&meta, "b")["references"], Value::Null);

        let pairs: Value = call(&state, "browse", browse(&scratch, "pairs", json!({})))
            .await
            .unwrap();
        assert_eq!(pairs["primary_key"], json!(["a", "b"]));

        let view: Value = call(&state, "browse", browse(&scratch, "meta_view", json!({})))
            .await
            .unwrap();
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(view["total"], Value::Null);

        let loose: Value = call(&state, "browse", browse(&scratch, "loose", json!({})))
            .await
            .unwrap();
        assert_eq!(loose["primary_key"], json!([]));
        assert_eq!(described(&loose, "x")["nullable"], true);
        assert_eq!(loose["total"], json!({ "count": 0, "exact": true }));
    })
    .await;
}

both!(browse_filters);
async fn browse_filters(server: Server) {
    with_scratch(server, SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = connected(&server, &scratch).await;
        let filtered = |filter: &str| {
            browse(
                &scratch,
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

        for filter in ["id <= 3 -- the first few", "id <= 3 # the first few"] {
            let commented: Value = call(&state, "browse", filtered(filter)).await.unwrap();
            assert_eq!(
                commented["total"],
                json!({ "count": 3, "exact": true }),
                "{}",
                filter
            );
        }

        let quoted: Value = call(&state, "browse", filtered("name <> 'a;b' AND id = 1"))
            .await
            .unwrap();
        assert_eq!(quoted["total"], json!({ "count": 1, "exact": true }));

        let blank: Value = call(&state, "browse", filtered("  ")).await.unwrap();
        assert_eq!(blank["total"], json!({ "count": 25, "exact": true }));

        let err: String = call(&state, "browse", filtered("nope > 1"))
            .await
            .unwrap_err();
        assert!(err.starts_with("Unknown column 'nope'"), "{}", err);

        let items: String = format!("`{}`", scratch.name("items"));
        for filter in [
            format!("1=1; DROP TABLE {}", items),
            format!("1=1) LIMIT 1; DROP TABLE {}; SELECT (1", items),
            format!("1=1 /*! ) LIMIT 1; DROP TABLE {}; SELECT (1 */", items),
            format!("name = 'x\\'' ) LIMIT 1; DROP TABLE {}; SELECT ( '", items),
        ] {
            let err: String = call(&state, "browse", filtered(&filter)).await.unwrap_err();
            println!("{} -> {}", filter, err);
            assert!(err.contains("error in your SQL syntax"), "{}", err);
        }

        let survived: Value = call(&state, "browse", browse(&scratch, "items", json!({})))
            .await
            .unwrap();
        assert_eq!(survived["total"], json!({ "count": 25, "exact": true }));
    })
    .await;
}

both!(execute_statements);
async fn execute_statements(server: Server) {
    with_scratch(server, SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let items: String = format!("`{}`", scratch.name("items"));
        let types: String = format!("`{}`", scratch.name("types"));

        let select: Value = execute(
            &state,
            db,
            Some("a"),
            &format!(
                "SELECT i.id, i.name, t.flag, t.label, t.price, t.doc, t.created, t.data, \
                 t.bits, t.mood, t.ratio, CAST(i.id AS UNSIGNED) AS plain, NULL AS nothing \
                 FROM {items} i JOIN {types} t ON t.id = i.id ORDER BY i.id"
            ),
            100,
        )
        .await
        .unwrap();
        let json_type: Value = if server.engine == "mysql" {
            json!({ "name": "doc", "type": "json", "kind": "json" })
        } else {
            json!({ "name": "doc", "type": "text", "kind": "text" })
        };
        assert_eq!(
            select["columns"],
            json!([
                { "name": "id", "type": "int", "kind": "integer" },
                { "name": "name", "type": "varchar", "kind": "text" },
                { "name": "flag", "type": "tinyint(1)", "kind": "boolean" },
                { "name": "label", "type": "varchar", "kind": "text" },
                { "name": "price", "type": "decimal", "kind": "decimal" },
                json_type,
                { "name": "created", "type": "datetime", "kind": "timestamp" },
                { "name": "data", "type": "varbinary", "kind": "bytes" },
                { "name": "bits", "type": "bit", "kind": "bytes" },
                { "name": "mood", "type": "enum", "kind": "text" },
                { "name": "ratio", "type": "double", "kind": "float" },
                { "name": "plain", "type": "bigint unsigned", "kind": "integer" },
                { "name": "nothing", "type": "null", "kind": "other" },
            ])
        );
        assert_eq!(
            select["rows"],
            json!([
                [
                    "1",
                    "item 1",
                    "true",
                    "hi",
                    "12.50",
                    "{\"a\": 1}",
                    "2026-11-10 10:00:12",
                    "\\xdeadbeef",
                    "\\x0a05",
                    "happy",
                    "1.5",
                    "1",
                    null
                ],
                [
                    "2", "item 2", "false", null, null, null, null, "\\x", null, null, null, "2",
                    null
                ],
            ])
        );
        assert_eq!(select["affected"], Value::Null);
        assert_eq!(select["truncated"], false);

        let shared: Value = execute(&state, db, None, "SELECT 1 = 1 AS yes", 10)
            .await
            .unwrap();
        assert_eq!(shared["rows"], json!([["1"]]));

        let scratch_table: String = format!("`{}`", scratch.name("scratch"));
        let created: Value = execute(
            &state,
            db,
            Some("a"),
            &format!("CREATE TABLE {scratch_table} (id int, note text)"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            created,
            json!({ "columns": [], "rows": [], "affected": null, "truncated": false, "more": false })
        );

        let cases: [(String, Value); 6] = [
            (
                format!(
                    "INSERT INTO {scratch_table} VALUES (1, 'n'), (2, 'n'), (3, 'n'), (4, 'n'), \
                     (5, 'n')"
                ),
                json!(5),
            ),
            (
                format!("UPDATE {scratch_table} SET note = 'm' WHERE id > 3"),
                json!(2),
            ),
            (
                format!("UPDATE {scratch_table} SET note = 'm' WHERE id > 3"),
                json!(2),
            ),
            (
                format!("-- tidy up\nDELETE FROM {scratch_table} WHERE id = 1"),
                json!(1),
            ),
            (
                format!("REPLACE INTO {scratch_table} VALUES (9, 'r')"),
                json!(1),
            ),
            (
                format!("UPDATE {scratch_table} SET id = 0 WHERE false"),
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

        let explained: Value = execute(
            &state,
            db,
            Some("a"),
            &format!("EXPLAIN SELECT * FROM {items}"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(explained["columns"][0]["name"], "id");

        let set: Value = execute(&state, db, Some("a"), "SET @marker = 7", 10)
            .await
            .unwrap();
        assert_eq!(set["columns"], json!([]));
        assert_eq!(set["affected"], Value::Null);

        let err: String = execute(&state, db, Some("a"), "SELECT * FORM items", 10)
            .await
            .unwrap_err();
        assert!(
            err.starts_with("You have an error in your SQL syntax")
                && err.ends_with("(error 1064)"),
            "{}",
            err
        );

        let err: String = execute(&state, db, Some("a"), "SELECT * FROM nope_missing", 10)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            format!("Table '{}.nope_missing' doesn't exist (error 1146)", db)
        );
    })
    .await;
}

both!(execute_truncates);
async fn execute_truncates(server: Server) {
    with_scratch(server, SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let items: String = format!("`{}`", scratch.name("items"));
        let huge: String = format!(
            "SELECT a.id, REPEAT('x', 100) AS pad FROM {items} a, {items} b, {items} c, {items} d"
        );
        for session in [Some("a"), None] {
            let started: std::time::Instant = std::time::Instant::now();
            let result: Value = execute(&state, db, session, &huge, 10).await.unwrap();
            println!("{} truncated in {:?}", server.engine, started.elapsed());
            assert!(
                started.elapsed().as_secs() < 10,
                "took {:?}",
                started.elapsed()
            );
            assert_eq!(result["rows"].as_array().unwrap().len(), 10);
            assert_eq!(result["truncated"], true);

            let next: Value = execute(&state, db, session, "SELECT 1 AS one", 10)
                .await
                .unwrap();
            assert_eq!(next["rows"], json!([["1"]]));
            assert_eq!(next["truncated"], false);
        }

        let exact: Value = execute(
            &state,
            db,
            Some("a"),
            &format!("SELECT id FROM {items} WHERE id <= 3"),
            3,
        )
        .await
        .unwrap();
        assert_eq!(exact["rows"].as_array().unwrap().len(), 3);
        assert_eq!(exact["truncated"], false);

        execute(&state, db, Some("t"), "START TRANSACTION", 10)
            .await
            .unwrap();
        execute(
            &state,
            db,
            Some("t"),
            &format!("INSERT INTO {items} VALUES (100, 'pending')"),
            10,
        )
        .await
        .unwrap();
        let inside: Value = execute(&state, db, Some("t"), &huge, 5).await.unwrap();
        assert_eq!(inside["truncated"], true);
        let kept: Value = execute(
            &state,
            db,
            Some("t"),
            &format!("SELECT COUNT(*) FROM {items} WHERE id = 100"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(kept["rows"], json!([["1"]]));
        execute(&state, db, Some("t"), "ROLLBACK", 10)
            .await
            .unwrap();
    })
    .await;
}

both!(execute_sessions);
async fn execute_sessions(server: Server) {
    with_scratch(server, SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let count: String = format!(
            "SELECT COUNT(*) FROM `{}` WHERE id = 100",
            scratch.name("items")
        );

        execute(&state, db, Some("a"), "START TRANSACTION", 10)
            .await
            .unwrap();
        let inserted: Value = execute(
            &state,
            db,
            Some("a"),
            &format!(
                "INSERT INTO `{}` VALUES (100, 'pending')",
                scratch.name("items")
            ),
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

        execute(&state, db, Some("b"), "SET @marker = 'b'", 10)
            .await
            .unwrap();
        let marker: Value = execute(&state, db, Some("a"), "SELECT @marker", 10)
            .await
            .unwrap();
        assert_eq!(marker["rows"], json!([[null]]));

        let ended: Value = call(&state, "end_session", json!({ "session": "a" }))
            .await
            .unwrap();
        assert_eq!(ended, json!({}));

        let after: Value = execute(&state, db, Some("a"), &count, 10).await.unwrap();
        assert_eq!(after["rows"], json!([["0"]]));
        let other: Value = execute(&state, db, Some("b"), "SELECT @marker", 10)
            .await
            .unwrap();
        assert_eq!(other["rows"], json!([["b"]]));
    })
    .await;
}

both!(execute_cancel);
async fn execute_cancel(server: Server) {
    let state: State = State::default();
    call(
        &state,
        "connect",
        connect_params(&server, &server.database, "prefer"),
    )
    .await
    .expect("connect");
    let database: String = server.database.clone();
    let query_id: String = random();
    let running = tokio::spawn({
        let state: State = Arc::clone(&state);
        let query_id: String = query_id.clone();
        async move {
            call(
                &state,
                "execute",
                json!({
                    "database": database,
                    "session": "slow",
                    "query_id": query_id,
                    "statement": "SELECT SLEEP(30)",
                    "limit": 10,
                }),
            )
            .await
        }
    });

    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let started: std::time::Instant = std::time::Instant::now();
    let cancelled: Value = call(&state, "cancel", json!({ "query_id": query_id }))
        .await
        .unwrap();
    assert_eq!(cancelled, json!({}));
    let err: String = running.await.unwrap().unwrap_err();
    assert_eq!(err, "Query cancelled");
    assert!(
        started.elapsed().as_secs() < 5,
        "took {:?}",
        started.elapsed()
    );

    let next: Value = execute(&state, &server.database, Some("slow"), "SELECT 1", 10)
        .await
        .unwrap();
    assert_eq!(next["rows"], json!([["1"]]));

    let unknown: Value = call(&state, "cancel", json!({ "query_id": query_id }))
        .await
        .unwrap();
    assert_eq!(unknown, json!({}));
}

async fn apply(
    state: &State,
    scratch: &Scratch,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "apply",
        json!({
            "database": scratch.database,
            "schema": null,
            "object": scratch.name(object),
            "preview": preview,
            "changes": changes,
        }),
    )
    .await
}

async fn rows(state: &State, scratch: &Scratch, object: &str, sort: &str) -> Value {
    call(
        state,
        "browse",
        browse(
            scratch,
            object,
            json!({ "sort": [{ "column": sort, "descending": false }] }),
        ),
    )
    .await
    .unwrap()
}

both!(apply_changes);
async fn apply_changes(server: Server) {
    with_scratch(server, EDITS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;

        let applied: Value = apply(
            &state,
            &scratch,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "uno", "note": null }, "defaults": [] },
                { "op": "insert", "match": null, "values": { "id": "4", "name": "four" }, "defaults": ["created", "mood"] },
                { "op": "delete", "match": { "id": "3" }, "values": {}, "defaults": [] },
                { "op": "update", "match": { "id": "2", "note": null }, "values": { "note": "was null" }, "defaults": [] },
                { "op": "update", "match": { "id": "4" }, "values": { "name": "four" }, "defaults": [] },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 5);
        assert_eq!(applied["statements"].as_array().unwrap().len(), 5);

        let page: Value = rows(&state, &scratch, "edits", "id").await;
        assert_eq!(page["total"]["count"], 3);
        assert_eq!(column(&page, 0, "name"), "uno");
        assert_eq!(column(&page, 0, "note"), Value::Null);
        assert_eq!(column(&page, 1, "note"), "was null");
        assert_eq!(column(&page, 2, "id"), "4");
        assert_eq!(column(&page, 2, "mood"), "calm");
        assert!(column(&page, 2, "created").is_string());

        let applied: Value = apply(
            &state,
            &scratch,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "data": "\\xdeadbeef", "flag": "true", "bit1": "true" } },
                { "op": "update", "match": { "id": "2" }, "values": { "data": "\\x", "flag": "false", "bit1": "\\x00" }, "defaults": ["mood"] },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 2);
        let page: Value = rows(&state, &scratch, "edits", "id").await;
        assert_eq!(column(&page, 0, "data"), "\\xdeadbeef");
        assert_eq!(column(&page, 0, "flag"), "true");
        assert_eq!(column(&page, 0, "bit1"), "\\x01");
        assert_eq!(column(&page, 1, "data"), "\\x");
        assert_eq!(column(&page, 1, "flag"), "false");
        assert_eq!(column(&page, 1, "bit1"), "\\x00");

        let applied: Value = apply(
            &state,
            &scratch,
            "logs",
            json!([
                { "op": "update", "match": { "msg": "a", "doc": "{\"x\": 1}", "n": "1", "ratio": "0.1" }, "values": { "n": "10" } },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 1);

        let err: String = apply(
            &state,
            &scratch,
            "logs",
            json!([
                { "op": "update", "match": { "msg": "a", "doc": "{\"x\": 1}", "n": "10", "ratio": "0.1" }, "values": { "n": "99" } },
                { "op": "delete", "match": { "msg": "dup", "doc": null, "n": "2", "ratio": null } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 2 matched 2 rows");
        let page: Value = rows(&state, &scratch, "logs", "msg").await;
        assert_eq!(page["rows"][0], json!(["a", "{\"x\": 1}", "10", "0.1"]));
        assert_eq!(page["total"]["count"], 3);

        let err: String = apply(
            &state,
            &scratch,
            "edits",
            json!([{ "op": "update", "match": { "id": "99" }, "values": { "name": "x" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1 matched 0 rows");

        let err: String = apply(
            &state,
            &scratch,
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
            &scratch,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "kept?" } },
                { "op": "insert", "values": { "id": "2", "name": "again" } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.starts_with("Change 2: Duplicate entry '2' for key"),
            "{}",
            err
        );
        let err: String = apply(
            &state,
            &scratch,
            "edits",
            json!([{ "op": "update", "match": { "id": "1" }, "values": { "label": "toolong" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1: Data too long for column 'label' at row 1");
        let page: Value = rows(&state, &scratch, "edits", "id").await;
        assert_eq!(column(&page, 0, "name"), "uno");

        let applied: Value = apply(
            &state,
            &scratch,
            "bare",
            json!([{ "op": "insert", "values": {}, "defaults": [] }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 1);
        let table: String = format!("`{}`.`{}`", scratch.database, scratch.name("bare"));
        assert_eq!(
            applied["statements"],
            json!([format!("INSERT INTO {table} () VALUES ()")])
        );

        let preview: Value = apply(
            &state,
            &scratch,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "it's \\ back", "note": null, "flag": "true" } },
                { "op": "insert", "values": { "id": "5", "name": "five", "data": "\\x00ff", "bit1": "false" }, "defaults": ["mood"] },
                { "op": "delete", "match": { "id": "2" } },
            ]),
            true,
        )
        .await
        .unwrap();
        let table: String = format!("`{}`.`{}`", scratch.database, scratch.name("edits"));
        assert_eq!(
            preview,
            json!({
                "affected": null,
                "statements": [
                    format!("UPDATE {table} SET `name` = 'it''s \\\\ back', `note` = NULL, `flag` = 1 WHERE `id` = 1"),
                    format!("INSERT INTO {table} (`id`, `name`, `bit1`, `data`, `mood`) VALUES (5, 'five', 0, X'00ff', DEFAULT)"),
                    format!("DELETE FROM {table} WHERE `id` = 2"),
                ],
            })
        );
        let preview: Value = apply(
            &state,
            &scratch,
            "logs",
            json!([{ "op": "delete", "match": { "msg": "dup", "doc": null, "n": "2", "ratio": "0.5" } }]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            preview["statements"][0],
            format!(
                "DELETE FROM `{}`.`{}` WHERE `msg` = 'dup' AND CAST(`doc` AS CHAR) IS NULL AND `n` = 2 AND CAST(`ratio` AS CHAR) = '0.5'",
                scratch.database,
                scratch.name("logs")
            )
        );
        let page: Value = rows(&state, &scratch, "edits", "id").await;
        assert_eq!(column(&page, 0, "name"), "uno");
        assert_eq!(page["total"]["count"], 3);
    })
    .await;
}

both!(read_only);
async fn read_only(server: Server) {
    with_scratch(server, SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, "prefer");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: &str = &scratch.database;
        let items: String = format!("`{}`", scratch.name("items"));

        let err: String = apply(
            &state,
            &scratch,
            "items",
            json!([{ "op": "delete", "match": { "id": "1" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");

        let preview: Value = apply(
            &state,
            &scratch,
            "items",
            json!([{ "op": "delete", "match": { "id": "1" } }]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(preview["statements"].as_array().unwrap().len(), 1);

        for session in [Some("a"), None] {
            for statement in [
                format!("INSERT INTO {items} VALUES (100, 'nope')"),
                format!("CREATE TABLE `{}` (id int)", scratch.name("nope")),
            ] {
                let err: String = execute(&state, db, session, &statement, 10)
                    .await
                    .unwrap_err();
                assert!(
                    err.starts_with("Cannot execute statement in a READ ONLY transaction"),
                    "{}",
                    err
                );
            }

            let select: Value = execute(
                &state,
                db,
                session,
                &format!("SELECT COUNT(*) FROM {items}"),
                10,
            )
            .await
            .unwrap();
            assert_eq!(select["rows"], json!([["25"]]));
        }

        let page: Value = call(&state, "browse", browse(&scratch, "items", json!({})))
            .await
            .unwrap();
        assert_eq!(page["total"]["count"], 25);
    })
    .await;
}

const SHAPES_SQL: &str = r#"
CREATE TABLE {p}parents (pa int, pb varchar(10), PRIMARY KEY (pa, pb));
INSERT INTO {p}parents VALUES (1, 'x'), (2, 'y');
CREATE TABLE {p}shapes (
    a int,
    b varchar(10),
    label varchar(40) NOT NULL DEFAULT 'none' COMMENT 'What it''s called',
    size decimal(10, 2),
    pa int,
    pb varchar(10),
    PRIMARY KEY (a, b),
    CONSTRAINT {p}size_check CHECK (size >= 0),
    CONSTRAINT {p}parent_fkey FOREIGN KEY (pa, pb) REFERENCES {p}parents (pa, pb)
        ON UPDATE NO ACTION ON DELETE CASCADE,
    UNIQUE INDEX {p}label_idx (label),
    INDEX {p}multi_idx (size, a) USING BTREE
) COMMENT = 'All the shapes';
INSERT INTO {p}shapes VALUES (1, 'one', 'first', 1.5, 1, 'x'), (2, 'two', 'second', NULL, 2, 'y');
CREATE TRIGGER {p}shapes_touch BEFORE UPDATE ON {p}shapes FOR EACH ROW SET NEW.label = NEW.label;
CREATE VIEW {p}shapes_view AS SELECT a, label FROM {p}shapes;
"#;

const GADGETS_SQL: &str = r#"
CREATE TABLE {p}owners (id int PRIMARY KEY, code varchar(10) UNIQUE);
INSERT INTO {p}owners VALUES (1, 'a'), (2, 'b');
CREATE TABLE {p}gadgets (
    id int AUTO_INCREMENT PRIMARY KEY,
    name varchar(20) NOT NULL,
    amount varchar(10),
    note text,
    owner int,
    made timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP
);
INSERT INTO {p}gadgets (id, name, amount, note, owner) VALUES (1, 'one', '10', NULL, 1), (2, 'two', '20', 'x', 2);
CREATE TRIGGER {p}gadget_touch BEFORE UPDATE ON {p}gadgets FOR EACH ROW SET NEW.name = NEW.name;
CREATE INDEX {p}gadgets_name_idx ON {p}gadgets (name);
"#;

async fn structure(state: &State, scratch: &Scratch, object: &str) -> Value {
    call(
        state,
        "structure",
        json!({ "database": scratch.database, "schema": null, "object": scratch.name(object) }),
    )
    .await
    .unwrap()
}

async fn alter(
    state: &State,
    scratch: &Scratch,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "alter",
        json!({
            "database": scratch.database,
            "schema": null,
            "object": scratch.name(object),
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

fn int(server: &Server) -> &'static str {
    if server.engine == "mysql" {
        "int"
    } else {
        "int(11)"
    }
}

both!(structure_of_table_and_view);
async fn structure_of_table_and_view(server: Server) {
    with_scratch(server, SHAPES_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let p: &str = &scratch.prefix;

        let shape: Value = structure(&state, &scratch, "shapes").await;
        assert_eq!(shape["kind"], "table");
        assert_eq!(shape["comment"], "All the shapes");
        assert_eq!(
            shape["columns"],
            json!([
                { "name": "a", "type": int(&server), "nullable": false, "default": null, "comment": null },
                { "name": "b", "type": "varchar(10)", "nullable": false, "default": null, "comment": null },
                { "name": "label", "type": "varchar(40)", "nullable": false, "default": "'none'", "comment": "What it's called" },
                { "name": "size", "type": "decimal(10,2)", "nullable": true, "default": null, "comment": null },
                { "name": "pa", "type": int(&server), "nullable": true, "default": null, "comment": null },
                { "name": "pb", "type": "varchar(10)", "nullable": true, "default": null, "comment": null },
            ])
        );
        assert_eq!(shape["primary_key"], json!(["a", "b"]));
        let indexes: &Vec<Value> = shape["indexes"].as_array().unwrap();
        assert_eq!(
            indexes[0],
            json!({ "name": "PRIMARY", "columns": ["a", "b"], "unique": true, "primary": true, "method": "btree", "condition": null })
        );
        assert!(indexes.contains(&json!({
            "name": format!("{p}label_idx"), "columns": ["label"], "unique": true, "primary": false, "method": "btree", "condition": null
        })), "{:?}", indexes);
        assert!(indexes.contains(&json!({
            "name": format!("{p}multi_idx"), "columns": ["size", "a"], "unique": false, "primary": false, "method": "btree", "condition": null
        })), "{:?}", indexes);
        let fkey: &Value = &shape["foreign_keys"][0];
        assert_eq!(shape["foreign_keys"].as_array().unwrap().len(), 1);
        assert_eq!(fkey["name"], format!("{p}parent_fkey"));
        assert_eq!(fkey["columns"], json!(["pa", "pb"]));
        assert_eq!(
            fkey["references"],
            json!({ "schema": null, "table": scratch.name("parents"), "columns": ["pa", "pb"] })
        );
        assert_eq!(fkey["on_delete"], "cascade");
        assert_eq!(fkey["on_update"], "no action");
        assert_eq!(shape["checks"].as_array().unwrap().len(), 1);
        assert_eq!(shape["checks"][0]["name"], format!("{p}size_check"));
        assert!(
            shape["checks"][0]["expression"].as_str().unwrap().contains("`size` >= 0"),
            "{}",
            shape["checks"][0]["expression"]
        );
        assert_eq!(shape["referenced_by"], json!([]));

        let parents: Value = structure(&state, &scratch, "parents").await;
        assert_eq!(parents["referenced_by"].as_array().unwrap().len(), 1);
        let reference: &Value = &parents["referenced_by"][0];
        assert_eq!(reference["name"], format!("{p}parent_fkey"));
        assert_eq!(reference["schema"], Value::Null);
        assert_eq!(reference["table"], scratch.name("shapes"));
        assert_eq!(reference["columns"], json!(["pa", "pb"]));
        assert_eq!(reference["references"], json!(["pa", "pb"]));
        assert_eq!(reference["on_delete"], "cascade");

        assert_eq!(shape["triggers"].as_array().unwrap().len(), 1);
        let trigger: &Value = &shape["triggers"][0];
        assert_eq!(trigger["name"], format!("{p}shapes_touch"));
        assert_eq!(trigger["timing"], "before");
        assert_eq!(trigger["events"], json!(["update"]));
        assert_eq!(trigger["enabled"], true);
        let definition: &str = trigger["definition"].as_str().unwrap();
        assert!(definition.starts_with("CREATE "), "{}", definition);
        assert!(definition.contains(&format!("{p}shapes_touch")), "{}", definition);
        assert!(definition.contains("BEFORE UPDATE ON"), "{}", definition);

        let ddl: &str = shape["ddl"].as_str().unwrap();
        for part in [
            format!("CREATE TABLE `{p}shapes` ("),
            "`label` varchar(40) NOT NULL DEFAULT 'none' COMMENT 'What it''s called'".to_string(),
            "PRIMARY KEY (`a`,`b`)".to_string(),
            format!("CONSTRAINT `{p}parent_fkey` FOREIGN KEY (`pa`, `pb`) REFERENCES `{p}parents` (`pa`, `pb`)"),
            "ON DELETE CASCADE".to_string(),
            format!("CONSTRAINT `{p}size_check` CHECK"),
            "COMMENT='All the shapes';".to_string(),
            "FOR EACH ROW SET NEW.label = NEW.label;".to_string(),
        ] {
            assert!(ddl.contains(&part), "ddl is missing {}:\n{}", part, ddl);
        }

        let size: &Value = &shape["size"];
        assert!(size["data"].as_i64().unwrap() > 0);
        assert_eq!(
            size["total"].as_i64().unwrap(),
            size["data"].as_i64().unwrap() + size["indexes"].as_i64().unwrap()
        );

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
            json!(["no action", "restrict", "cascade", "set null"])
        );
        assert_eq!(
            options["index_methods"],
            json!(["btree", "hash", "fulltext", "spatial"])
        );
        let types: &Vec<Value> = options["types"].as_array().unwrap();
        for name in ["int", "varchar(255)", "datetime", "json"] {
            assert!(types.contains(&json!(name)), "{:?}", types);
        }

        let view: Value = structure(&state, &scratch, "shapes_view").await;
        assert_eq!(view["kind"], "view");
        assert_eq!(view["comment"], Value::Null);
        assert_eq!(names(&view["columns"]), ["a", "label"]);
        assert_eq!(view["columns"][1]["type"], "varchar(40)");
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(view["indexes"], json!([]));
        assert_eq!(view["foreign_keys"], json!([]));
        assert_eq!(view["checks"], json!([]));
        assert_eq!(view["referenced_by"], json!([]));
        assert_eq!(view["triggers"], json!([]));
        assert_eq!(view["size"], Value::Null);
        let ddl: &str = view["ddl"].as_str().unwrap();
        assert!(ddl.starts_with("CREATE "), "{}", ddl);
        assert!(ddl.contains(&format!("VIEW `{p}shapes_view` AS")), "{}", ddl);

        let err: String = call(
            &state,
            "structure",
            json!({ "database": scratch.database, "schema": null, "object": "nope" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("No such table: {}.nope", scratch.database));
    })
    .await;
}

both!(alter_every_op);
async fn alter_every_op(server: Server) {
    with_scratch(server, GADGETS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let p: &str = &scratch.prefix;
        let db: &str = &scratch.database;
        let table: String = format!("`{db}`.`{p}gadgets`");
        let int: &str = int(&server);
        let now: &str = if server.engine == "mysql" {
            "CURRENT_TIMESTAMP"
        } else {
            "current_timestamp()"
        };

        let altered: Value = alter(
            &state,
            &scratch,
            "gadgets",
            json!([
                { "op": "add_column", "column": { "name": "size", "type": "bigint", "nullable": true, "default": "0", "comment": "Bytes" } },
                { "op": "alter_column", "name": "amount", "rename": "price", "type": "int", "nullable": false, "default": "1", "comment": "Cost" },
                { "op": "drop_column", "name": "note" },
                { "op": "set_primary_key", "columns": ["id", "name"] },
                { "op": "add_index", "index": { "name": format!("{p}price_idx"), "columns": ["price"], "unique": true, "method": "btree", "condition": null } },
                { "op": "drop_index", "name": format!("{p}gadgets_name_idx") },
                { "op": "add_foreign_key", "foreign_key": { "name": format!("{p}owner_fkey"), "columns": ["owner"], "references": { "schema": null, "table": scratch.name("owners"), "columns": ["id"] }, "on_update": "no action", "on_delete": "cascade" } },
                { "op": "add_check", "check": { "name": format!("{p}price_positive"), "expression": "price >= 0" } },
                { "op": "drop_trigger", "name": format!("{p}gadget_touch") },
                { "op": "set_comment", "comment": "Gadgets" },
                { "op": "alter_column", "name": "id", "rename": null, "type": null, "nullable": null, "default": null, "comment": "Key" },
                { "op": "alter_column", "name": "made", "rename": null, "type": null, "nullable": null, "default": null, "comment": "Touched" },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([
                format!(
                    "ALTER TABLE {table}\n    \
                     ADD COLUMN `size` bigint DEFAULT 0 COMMENT 'Bytes',\n    \
                     CHANGE COLUMN `amount` `price` int NOT NULL DEFAULT 1 COMMENT 'Cost',\n    \
                     DROP COLUMN `note`,\n    \
                     DROP PRIMARY KEY,\n    \
                     ADD PRIMARY KEY (`id`, `name`),\n    \
                     ADD UNIQUE INDEX `{p}price_idx` (`price`) USING BTREE,\n    \
                     DROP INDEX `{p}gadgets_name_idx`,\n    \
                     ADD CONSTRAINT `{p}owner_fkey` FOREIGN KEY (`owner`) REFERENCES `{db}`.`{p}owners` (`id`) ON UPDATE NO ACTION ON DELETE CASCADE,\n    \
                     ADD CONSTRAINT `{p}price_positive` CHECK (price >= 0),\n    \
                     COMMENT = 'Gadgets',\n    \
                     CHANGE COLUMN `id` `id` {int} NOT NULL AUTO_INCREMENT COMMENT 'Key',\n    \
                     CHANGE COLUMN `made` `made` timestamp NOT NULL DEFAULT {now} ON UPDATE {now} COMMENT 'Touched'"
                ),
                format!("DROP TRIGGER `{db}`.`{p}gadget_touch`"),
            ])
        );

        let shape: Value = structure(&state, &scratch, "gadgets").await;
        assert_eq!(names(&shape["columns"]), ["id", "name", "price", "owner", "made", "size"]);
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": int, "nullable": false, "default": "1", "comment": "Cost" })
        );
        assert_eq!(shape["columns"][0]["comment"], "Key");
        assert_eq!(shape["columns"][4]["comment"], "Touched");
        assert_eq!(shape["columns"][5]["comment"], "Bytes");
        assert_eq!(shape["primary_key"], json!(["id", "name"]));
        let indexes: Vec<String> = names(&shape["indexes"]);
        assert!(indexes.contains(&format!("{p}price_idx")), "{:?}", indexes);
        assert!(!indexes.contains(&format!("{p}gadgets_name_idx")), "{:?}", indexes);
        assert_eq!(shape["foreign_keys"][0]["on_delete"], "cascade");
        assert_eq!(names(&shape["checks"]), [format!("{p}price_positive")]);
        assert_eq!(shape["triggers"], json!([]));
        assert_eq!(shape["comment"], "Gadgets");
        let ddl: String = shape["ddl"].as_str().unwrap().to_lowercase();
        assert!(ddl.contains("auto_increment comment 'key'"), "{}", ddl);
        assert!(ddl.contains("on update current_timestamp"), "{}", ddl);
        let page: Value = rows(&state, &scratch, "gadgets", "id").await;
        assert_eq!(column(&page, 0, "price"), "10");
        assert_eq!(column(&page, 1, "size"), "0");

        let drop_check: &str = if server.engine == "mysql" {
            "CHECK"
        } else {
            "CONSTRAINT"
        };
        let altered: Value = alter(
            &state,
            &scratch,
            "gadgets",
            json!([
                { "op": "alter_column", "name": "price", "rename": null, "type": null, "nullable": true, "default": "", "comment": "" },
                { "op": "drop_foreign_key", "name": format!("{p}owner_fkey") },
                { "op": "drop_check", "name": format!("{p}price_positive") },
                { "op": "set_primary_key", "columns": ["id"] },
                { "op": "set_comment", "comment": "" },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([format!(
                "ALTER TABLE {table}\n    \
                 CHANGE COLUMN `price` `price` {int},\n    \
                 DROP FOREIGN KEY `{p}owner_fkey`,\n    \
                 DROP {drop_check} `{p}price_positive`,\n    \
                 DROP PRIMARY KEY,\n    \
                 ADD PRIMARY KEY (`id`),\n    \
                 COMMENT = ''"
            )])
        );
        let shape: Value = structure(&state, &scratch, "gadgets").await;
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": int, "nullable": true, "default": null, "comment": null })
        );
        assert_eq!(shape["primary_key"], json!(["id"]));
        assert_eq!(shape["foreign_keys"], json!([]));
        assert_eq!(shape["checks"], json!([]));
        assert_eq!(shape["comment"], Value::Null);

        let altered: Value = alter(
            &state,
            &scratch,
            "owners",
            json!([{ "op": "drop_index", "name": "code" }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([format!("ALTER TABLE `{db}`.`{p}owners`\n    DROP INDEX `code`")])
        );
        let owners: Value = structure(&state, &scratch, "owners").await;
        assert_eq!(names(&owners["indexes"]), ["PRIMARY"]);
    })
    .await;
}

both!(alter_rolls_back);
async fn alter_rolls_back(server: Server) {
    with_scratch(server, GADGETS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let p: &str = &scratch.prefix;
        let db: &str = &scratch.database;
        let original: [&str; 6] = ["id", "name", "amount", "note", "owner", "made"];

        let err: String = alter(
            &state,
            &scratch,
            "gadgets",
            json!([
                { "op": "add_column", "column": { "name": "extra", "type": "text", "nullable": true, "default": null, "comment": null } },
                { "op": "alter_column", "name": "note", "rename": null, "type": null, "nullable": false, "default": null, "comment": null },
            ]),
            false,
        )
        .await
        .unwrap_err();
        println!("{} rollback: {}", server.engine, err);
        assert!(err.starts_with("Changes 1, 2: "), "{}", err);
        let shape: Value = structure(&state, &scratch, "gadgets").await;
        assert_eq!(names(&shape["columns"]), original);

        let preview: Value = alter(
            &state,
            &scratch,
            "gadgets",
            json!([
                { "op": "drop_column", "name": "note" },
                { "op": "add_column", "column": { "name": "kind", "type": "enum('a','it''s')", "nullable": true, "default": null, "comment": null } },
            ]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            preview["statements"],
            json!([format!(
                "ALTER TABLE `{db}`.`{p}gadgets`\n    DROP COLUMN `note`,\n    ADD COLUMN `kind` enum('a','it''s')"
            )])
        );
        let shape: Value = structure(&state, &scratch, "gadgets").await;
        assert_eq!(names(&shape["columns"]), original);

        let owners: String = scratch.name("owners");
        let cases: [(Value, String); 12] = [
            (
                json!([{ "op": "add_column", "column": { "name": "x", "type": "text; DROP TABLE owners", "nullable": true, "default": null, "comment": null } }]),
                "Change 1: Invalid type: text; DROP TABLE owners".to_string(),
            ),
            (
                json!([{ "op": "alter_column", "name": "amount", "type": "int --", "rename": null, "nullable": null, "default": null, "comment": null }]),
                "Change 1: Invalid type: int --".to_string(),
            ),
            (
                json!([{ "op": "add_column", "column": { "name": "x", "type": "enum('a)", "nullable": true, "default": null, "comment": null } }]),
                "Change 1: Invalid type: enum('a)".to_string(),
            ),
            (
                json!([
                    { "op": "drop_column", "name": "note" },
                    { "op": "drop_column", "name": "nope" },
                ]),
                "Change 2: No such column: nope".to_string(),
            ),
            (
                json!([{ "op": "add_index", "index": { "name": "i", "columns": ["name"], "unique": false, "method": "zigzag", "condition": null } }]),
                "Change 1: Unknown index method: zigzag".to_string(),
            ),
            (
                json!([{ "op": "add_index", "index": { "name": "i", "columns": ["name"], "unique": false, "method": "btree", "condition": "id > 0" } }]),
                "Change 1: MySQL indexes can't have a WHERE condition".to_string(),
            ),
            (
                json!([{ "op": "add_foreign_key", "foreign_key": { "name": "f", "columns": ["owner"], "references": { "schema": null, "table": owners, "columns": ["id"] }, "on_update": "explode", "on_delete": "cascade" } }]),
                "Change 1: Invalid action: explode".to_string(),
            ),
            (
                json!([{ "op": "add_foreign_key", "foreign_key": { "name": "f", "columns": ["owner"], "references": { "schema": null, "table": owners, "columns": ["id"] }, "on_update": "no action", "on_delete": "set default" } }]),
                "Change 1: Invalid action: set default".to_string(),
            ),
            (
                json!([{ "op": "drop_check", "name": "nope" }]),
                "Change 1: No such check: nope".to_string(),
            ),
            (
                json!([{ "op": "add_index", "index": { "name": format!("{p}gadgets_name_idx"), "columns": ["name"], "unique": false, "method": null, "condition": null } }]),
                format!("Change 1: The index {p}gadgets_name_idx already exists"),
            ),
            (
                json!([{ "op": "drop_column", "name": "note" }, { "op": "truncate_table" }]),
                "truncate_table must be the only change".to_string(),
            ),
            (json!([{ "op": "explode" }]), "Change 1: Unknown op: explode".to_string()),
        ];
        for (changes, expected) in cases {
            let err: String = alter(&state, &scratch, "gadgets", changes, false)
                .await
                .unwrap_err();
            assert_eq!(err, expected);
        }
        let shape: Value = structure(&state, &scratch, "gadgets").await;
        assert_eq!(names(&shape["columns"]), original);

        let steps: Vec<alter::Step> = vec![
            alter::Step {
                changes: vec![1, 2],
                prepared: true,
                sql: format!("ALTER TABLE `{db}`.`{p}gadgets` ADD COLUMN `later` int, COMMENT = 'x'"),
            },
            alter::Step {
                changes: vec![3],
                prepared: false,
                sql: format!("DROP TRIGGER `{db}`.`{p}missing`"),
            },
        ];
        let mut conn: Conn = admin(&server, Some(db)).await;
        let err: String = alter::run(&mut conn, &steps).await.unwrap_err().to_string();
        assert_eq!(err, "Change 3: Trigger does not exist (changes 1, 2 already applied)");
        let shape: Value = structure(&state, &scratch, "gadgets").await;
        assert_eq!(names(&shape["columns"]).last().unwrap(), "later");
    })
    .await;
}

both!(alter_trigger_drop);
async fn alter_trigger_drop(server: Server) {
    with_scratch(server, GADGETS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let p: &str = &scratch.prefix;
        let db: &str = &scratch.database;

        let altered: Value = alter(
            &state,
            &scratch,
            "gadgets",
            json!([{ "op": "drop_trigger", "name": format!("{p}gadget_touch") }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([format!("DROP TRIGGER `{db}`.`{p}gadget_touch`")])
        );
        let shape: Value = structure(&state, &scratch, "gadgets").await;
        assert_eq!(shape["triggers"], json!([]));

        let err: String = alter(
            &state,
            &scratch,
            "gadgets",
            json!([{ "op": "drop_trigger", "name": format!("{p}gadget_touch") }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("Change 1: No such trigger: {p}gadget_touch"));
    })
    .await;
}

both!(alter_whole_tables);
async fn alter_whole_tables(server: Server) {
    with_scratch(server, "", |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let table: String = format!("`{db}`.`{}`", scratch.name("fresh"));

        let altered: Value = alter(
            &state,
            &scratch,
            "fresh",
            json!([{
                "op": "create_table",
                "columns": [
                    { "name": "id", "type": "int", "nullable": false, "default": null, "comment": null },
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
            json!([format!(
                "CREATE TABLE {table} (\n    `id` int NOT NULL,\n    `label` varchar(20) DEFAULT 'x' COMMENT 'Label',\n    PRIMARY KEY (`id`)\n)"
            )])
        );
        let shape: Value = structure(&state, &scratch, "fresh").await;
        assert_eq!(shape["primary_key"], json!(["id"]));
        assert_eq!(shape["columns"][1]["type"], "varchar(20)");
        assert_eq!(shape["columns"][1]["default"], "'x'");
        assert_eq!(shape["columns"][1]["comment"], "Label");

        execute(
            &state,
            db,
            None,
            &format!("INSERT INTO {table} (id) VALUES (1), (2)"),
            10,
        )
        .await
        .unwrap();
        let altered: Value = alter(
            &state,
            &scratch,
            "fresh",
            json!([{ "op": "truncate_table" }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([format!("TRUNCATE TABLE {table}")])
        );
        let page: Value = rows(&state, &scratch, "fresh", "id").await;
        assert_eq!(page["total"]["count"], 0);

        let altered: Value = alter(&state, &scratch, "fresh", json!([{ "op": "drop_table" }]), false)
            .await
            .unwrap();
        assert_eq!(altered["statements"], json!([format!("DROP TABLE {table}")]));
        let err: String = call(
            &state,
            "structure",
            json!({ "database": db, "schema": null, "object": scratch.name("fresh") }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("No such table: {db}.{}", scratch.name("fresh")));
    })
    .await;
}

both!(alter_read_only);
async fn alter_read_only(server: Server) {
    with_scratch(server, SETUP_SQL, |server, scratch| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, "prefer");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let changes: Value = json!([{ "op": "drop_column", "name": "name" }]);

        let err: String = alter(&state, &scratch, "items", changes.clone(), false)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");

        let preview: Value = alter(&state, &scratch, "items", changes, true)
            .await
            .unwrap();
        assert_eq!(
            preview["statements"],
            json!([format!(
                "ALTER TABLE `{}`.`{}`\n    DROP COLUMN `name`",
                scratch.database,
                scratch.name("items")
            )])
        );
        let shape: Value = structure(&state, &scratch, "items").await;
        assert_eq!(names(&shape["columns"]), ["id", "name"]);
    })
    .await;
}

const GRAPH_SQL: &str = r#"
CREATE TABLE {p}accounts (id int PRIMARY KEY, email varchar(50) NOT NULL UNIQUE);
CREATE TABLE {p}profiles (
    account_id int PRIMARY KEY,
    bio text,
    CONSTRAINT {p}profiles_account FOREIGN KEY (account_id) REFERENCES {p}accounts (id)
        ON DELETE CASCADE
);
CREATE TABLE {p}posts (
    id int PRIMARY KEY,
    author_id int,
    editor_id int NOT NULL,
    CONSTRAINT {p}posts_author FOREIGN KEY (author_id) REFERENCES {p}accounts (id) ON DELETE SET NULL,
    CONSTRAINT {p}posts_editor FOREIGN KEY (editor_id) REFERENCES {p}accounts (id) ON DELETE RESTRICT
);
CREATE TABLE {p}pairs (a int, b int, PRIMARY KEY (a, b));
CREATE TABLE {p}links (
    a int NOT NULL,
    b int NOT NULL,
    note text,
    UNIQUE KEY (b, a),
    CONSTRAINT {p}links_pair FOREIGN KEY (a, b) REFERENCES {p}pairs (a, b) ON DELETE NO ACTION
);
CREATE VIEW {p}post_view AS SELECT id FROM {p}posts;
"#;

both!(graph_of_database);
async fn graph_of_database(server: Server) {
    with_scratch(server, GRAPH_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let p: &str = &scratch.prefix;
        let int: &str = int(&server);

        let graph: Value = call(
            &state,
            "graph",
            json!({ "database": scratch.database, "schema": null }),
        )
        .await
        .unwrap();
        let ours = |list: &Value, key: &str| -> Vec<Value> {
            list.as_array()
                .unwrap()
                .iter()
                .filter(|item| {
                    let name: &Value = if key == "name" {
                        &item["name"]
                    } else {
                        &item["from"]["table"]
                    };
                    name.as_str().unwrap().starts_with(p)
                })
                .cloned()
                .collect()
        };

        let tables: Vec<Value> = ours(&graph["tables"], "name");
        let listed: Vec<(String, String)> = tables
            .iter()
            .map(|table| {
                (
                    table["name"].as_str().unwrap().to_string(),
                    table["kind"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("accounts", "table"),
                ("links", "table"),
                ("pairs", "table"),
                ("post_view", "view"),
                ("posts", "table"),
                ("profiles", "table"),
            ]
            .map(|(name, kind)| (format!("{p}{name}"), kind.to_string()))
        );
        assert!(tables.iter().all(|table| table["schema"].is_null()));
        assert_eq!(
            tables[0]["columns"],
            json!([
                { "name": "id", "type": int, "primary_key": true, "nullable": false },
                { "name": "email", "type": "varchar(50)", "primary_key": false, "nullable": false },
            ])
        );
        assert_eq!(tables[2]["columns"][0]["primary_key"], true);
        assert_eq!(tables[2]["columns"][1]["primary_key"], true);
        assert_eq!(tables[3]["columns"][0]["primary_key"], false);

        let edges: Vec<Value> = ours(&graph["edges"], "from");
        let end = |table: &str, columns: Value| {
            json!({ "schema": null, "table": format!("{p}{table}"), "columns": columns })
        };
        assert_eq!(
            edges,
            vec![
                json!({
                    "name": format!("{p}links_pair"),
                    "from": end("links", json!(["a", "b"])),
                    "to": end("pairs", json!(["a", "b"])),
                    "nullable": false,
                    "unique": true,
                    "on_delete": "no action",
                }),
                json!({
                    "name": format!("{p}posts_author"),
                    "from": end("posts", json!(["author_id"])),
                    "to": end("accounts", json!(["id"])),
                    "nullable": true,
                    "unique": false,
                    "on_delete": "set null",
                }),
                json!({
                    "name": format!("{p}posts_editor"),
                    "from": end("posts", json!(["editor_id"])),
                    "to": end("accounts", json!(["id"])),
                    "nullable": false,
                    "unique": false,
                    "on_delete": "restrict",
                }),
                json!({
                    "name": format!("{p}profiles_account"),
                    "from": end("profiles", json!(["account_id"])),
                    "to": end("accounts", json!(["id"])),
                    "nullable": false,
                    "unique": true,
                    "on_delete": "cascade",
                }),
            ]
        );
    })
    .await;
}

const PLANS_SQL: &str = r#"
CREATE TABLE {p}authors (id int PRIMARY KEY, name varchar(50));
CREATE TABLE {p}books (id int PRIMARY KEY, author_id int, price int, KEY author (author_id));
INSERT INTO {p}authors VALUES (0, 'zero'), (1, 'one'), (2, 'two'), (3, 'three');
INSERT INTO {p}books WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
    SELECT i, i % 4, i % 7 FROM n;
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

both!(explain_statements);

async fn explain_statements(server: Server) {
    let setup: &str = match server.engine {
        "mysql" => PLANS_SQL,
        _ => &PLANS_SQL.replace("{p}books WITH", "{p}books (id, author_id, price) WITH"),
    };
    with_scratch(server, setup, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let (authors, books): (String, String) = (scratch.name("authors"), scratch.name("books"));
        let count: String = format!("SELECT COUNT(*) FROM {books}");
        let join: String = format!(
            "SELECT b.id, a.name FROM {books} b JOIN {authors} a ON a.id = b.author_id \
             WHERE b.price = 3 ORDER BY a.name"
        );

        let plan: Value = explain(&state, db, Some("a"), &join, false).await.unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        assert!(nodes.iter().all(|node| node["actual_rows"].is_null()));
        assert!(nodes.iter().any(|node| node["rows"].as_f64() > Some(0.0)));
        assert!(nodes.iter().any(|node| node["cost"].as_f64() > Some(0.0)));
        for table in ["a", "b"] {
            assert!(nodes.iter().any(|node| {
                node["target"]
                    .as_str()
                    .is_some_and(|target| target.split(' ').next() == Some(table))
            }));
        }

        let plan: Value = explain(&state, db, None, &join, true).await.unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        let found: f64 = match server.engine {
            "mysql" => 72.0,
            _ => 500.0,
        };
        assert!(nodes.iter().any(|node| node["actual_rows"] == found));
        assert!(nodes.iter().any(|node| node["time"].as_f64() > Some(0.0)));

        let union: String = format!("SELECT id FROM {books} UNION SELECT id FROM {authors}");
        let plan: Value = explain(&state, db, None, &union, false).await.unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        for table in [&authors, &books] {
            assert!(nodes.iter().any(|node| {
                node["target"]
                    .as_str()
                    .is_some_and(|target| target.starts_with(table.as_str()))
            }));
        }

        for write in [
            format!("DELETE FROM {books} WHERE id = 1"),
            format!("UPDATE {books} SET price = 1 WHERE author_id = 1"),
            format!("INSERT INTO {books} SELECT id + 1000, author_id, price FROM {books}"),
        ] {
            let plan: Value = explain(&state, db, Some("a"), &write, false).await.unwrap();
            assert!(!plan["nodes"].as_array().unwrap().is_empty());
        }
        let left: Value = execute(&state, db, None, &count, 1).await.unwrap();
        assert_eq!(left["rows"], json!([["500"]]));
        let several: String = format!("SELECT 1; DELETE FROM {books}");
        for analyze in [false, true] {
            explain(&state, db, Some("a"), &several, analyze)
                .await
                .unwrap_err();
        }
        let left: Value = execute(&state, db, None, &count, 1).await.unwrap();
        assert_eq!(left["rows"], json!([["500"]]));
        let deleted: Result<Value, String> = explain(
            &state,
            db,
            Some("a"),
            &format!("DELETE FROM {books} WHERE id = 1"),
            true,
        )
        .await;
        let remaining: &str = match server.engine {
            "mysql" => {
                assert_eq!(deleted.unwrap_err(), "MySQL can't analyze this statement");
                "500"
            }
            _ => {
                deleted.unwrap();
                "499"
            }
        };
        let left: Value = execute(&state, db, None, &count, 1).await.unwrap();
        assert_eq!(left["rows"], json!([[remaining]]));

        for already in ["EXPLAIN SELECT 1", "analyze select 1", "DESCRIBE x"] {
            let err: String = explain(&state, db, None, already, false).await.unwrap_err();
            assert!(
                err.ends_with(" from the start of the statement first"),
                "{}",
                err
            );
        }
        let err: String = explain(&state, db, None, &format!("DROP TABLE {books}"), false)
            .await
            .unwrap_err();
        assert!(err.contains("SQL syntax"), "{}", err);
        let err: String = explain(&state, db, None, "SELECT * FROM nope", false)
            .await
            .unwrap_err();
        assert!(err.ends_with("doesn't exist"), "{}", err);

        let after: Value = execute(&state, db, Some("a"), &count, 1).await.unwrap();
        assert_eq!(after["rows"], json!([[remaining]]));
    })
    .await;
}

both!(explain_read_only);

async fn explain_read_only(server: Server) {
    with_scratch(server, PLANS_SQL, |server, scratch| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, "prefer");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: &str = &scratch.database;
        let (authors, books): (String, String) = (scratch.name("authors"), scratch.name("books"));

        explain(
            &state,
            db,
            Some("a"),
            &format!("SELECT * FROM {books}"),
            true,
        )
        .await
        .unwrap();
        for write in [
            format!("DELETE FROM {books}"),
            format!("DELETE b FROM {books} b JOIN {authors} a ON a.id = b.author_id"),
        ] {
            let err: String = explain(&state, db, Some("a"), &write, true)
                .await
                .unwrap_err();
            assert!(
                err.starts_with("Cannot execute statement in a READ ONLY transaction"),
                "{}",
                err
            );
        }
        let left: Value = execute(
            &state,
            db,
            None,
            &format!("SELECT COUNT(*) FROM {books}"),
            1,
        )
        .await
        .unwrap();
        assert_eq!(left["rows"], json!([["500"]]));
    })
    .await;
}

both!(explain_cancel);

async fn explain_cancel(server: Server) {
    with_scratch(server, PLANS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let database: String = scratch.database.clone();
        let statement: String = format!("SELECT SUM(SLEEP(0.1)) FROM {}", scratch.name("books"));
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
                        "statement": statement,
                        "analyze": true,
                    }),
                )
                .await
            }
        });

        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let started: std::time::Instant = std::time::Instant::now();
        call(&state, "cancel", json!({ "query_id": "planner" }))
            .await
            .unwrap();
        let err: String = running.await.unwrap().unwrap_err();
        assert_eq!(err, "Query cancelled");
        assert!(started.elapsed().as_secs() < 3);
    })
    .await;
}

const IMPORT_SQL: &str = r#"
CREATE TABLE {p}loads (
    id int PRIMARY KEY,
    name varchar(20) NOT NULL,
    note text,
    flag tinyint(1),
    data varbinary(10),
    price decimal(10, 2),
    stamp datetime,
    doc json,
    mood enum('sad', 'ok'),
    label varchar(10) DEFAULT 'none'
);
CREATE TABLE {p}items (id int PRIMARY KEY, name varchar(50));
CREATE TABLE {p}many (id int PRIMARY KEY, a text, b text, c decimal(10, 2), d datetime);
CREATE TABLE {p}loose (id int PRIMARY KEY, name varchar(20)) ENGINE=MyISAM;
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
        "schema": null,
        "object": scratch.name(object),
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

async fn counted(state: &State, scratch: &Scratch, object: &str) -> Value {
    rows(state, scratch, object, "id").await["total"]["count"].clone()
}

both!(import_rows);

async fn import_rows(server: Server) {
    with_scratch(server, IMPORT_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let imported: Value = import(
            &state,
            &scratch,
            "loads",
            json!([
                "name", "id", "note", "flag", "data", "price", "stamp", "doc", "mood"
            ]),
            json!([
                [
                    "it's",
                    "1",
                    null,
                    "true",
                    "\\xdeadbeef",
                    "12.5",
                    "2026-11-10 10:00:12",
                    "{\"a\": 1}",
                    "ok"
                ],
                ["two", "2", "", null, null, null, null, null, null],
            ]),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(imported, json!({ "inserted": 2 }));
        let page: Value = rows(&state, &scratch, "loads", "id").await;
        assert_eq!(column(&page, 0, "name"), "it's");
        assert_eq!(column(&page, 0, "note"), Value::Null);
        assert_eq!(column(&page, 0, "flag"), "true");
        assert_eq!(column(&page, 0, "data"), "\\xdeadbeef");
        assert_eq!(column(&page, 0, "price"), "12.50");
        assert_eq!(column(&page, 0, "doc"), "{\"a\": 1}");
        assert_eq!(column(&page, 0, "mood"), "ok");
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
                "Row 3: Duplicate entry '2' for key",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], ["4", null]]),
                "Row 2: Column 'name' cannot be null",
            ),
        ];
        for (columns, rows, expected) in failures {
            let err: String = import(&state, &scratch, "loads", columns, rows, json!({}))
                .await
                .unwrap_err();
            assert!(err.starts_with(expected), "{}", err);
        }
        let mut bad: Value = numbered(10..=1000);
        bad[36] = json!(["37x", "row"]);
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
        assert_eq!(err, "Row 37: Data truncated for column 'id'");
        assert_eq!(counted(&state, &scratch, "loads").await, 2);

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
                    "2026-11-10 10:00:12",
                ])
            })
            .collect();
        let started: std::time::Instant = std::time::Instant::now();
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
        import(
            &state,
            &scratch,
            "many",
            json!(["id", "a"]),
            wide,
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(counted(&state, &scratch, "many").await, 7000);

        let failed: Value = import(
            &state,
            &scratch,
            "loose",
            json!(["id", "name"]),
            json!([["1", "x"], ["2", "y"], ["1", "z"]]),
            json!({}),
        )
        .await
        .unwrap();
        let err: &str = failed["error"].as_str().unwrap();
        assert!(err.starts_with("Rows 1–3: Duplicate entry '1'"), "{}", err);
        assert_eq!(failed["inserted"], Value::Null);
        let err: String = import(
            &state,
            &scratch,
            "loose",
            json!(["id", "name"]),
            json!([["9", "x"]]),
            json!({ "transaction": "t" }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            format!("{} doesn't support transactions", scratch.name("loose"))
        );

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, "prefer");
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
    with_scratch(server, IMPORT_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let count = async || -> Value { counted(&state, &scratch, "loads").await };
        let load = async |rows: Value, transaction: &str, finish: Value| -> Result<Value, String> {
            let extra: Value = json!({ "transaction": transaction, "finish": finish });

            import(
                &state,
                &scratch,
                "loads",
                json!(["id", "name"]),
                rows,
                extra,
            )
            .await
        };

        let first: Value = load(numbered(1..=500), "t", Value::Null).await.unwrap();
        assert_eq!(first, json!({ "inserted": 500 }));
        assert_eq!(count().await, 0);
        load(numbered(501..=1000), "t", Value::Null).await.unwrap();
        execute(
            &state,
            &scratch.database,
            None,
            &format!(
                "INSERT INTO {} VALUES (99, 'meanwhile')",
                scratch.name("items")
            ),
            1,
        )
        .await
        .unwrap();
        assert_eq!(counted(&state, &scratch, "items").await, 1);
        let last: Value = load(numbered(1001..=1010), "t", json!("commit"))
            .await
            .unwrap();
        assert_eq!(last, json!({ "inserted": 10 }));
        assert_eq!(count().await, 1010);

        load(numbered(2001..=2010), "t", Value::Null).await.unwrap();
        let discarded: Value = load(json!([]), "t", json!("rollback")).await.unwrap();
        assert_eq!(discarded, json!({ "inserted": 0 }));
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
        assert!(err.starts_with("Row 2: Duplicate entry"), "{}", err);
        let nothing: Value = load(json!([]), "t", json!("commit")).await.unwrap();
        assert_eq!(nothing, json!({ "inserted": 0 }));
        assert_eq!(count().await, 1010);

        load(numbered(2001..=2010), "a", Value::Null).await.unwrap();
        load(numbered(2011..=2020), "b", Value::Null).await.unwrap();
        load(json!([]), "b", json!("rollback")).await.unwrap();
        load(json!([]), "a", json!("commit")).await.unwrap();
        assert_eq!(count().await, 1020);

        load(numbered(3001..=3010), "lost", Value::Null)
            .await
            .unwrap();
        call(
            &state,
            "connect",
            connect_params(&server, &scratch.database, "prefer"),
        )
        .await
        .unwrap();
        assert_eq!(count().await, 1020);
    })
    .await;
}

const SOURCE_SQL: &str = r#"
CREATE TABLE {p}src (
    id int AUTO_INCREMENT PRIMARY KEY,
    name varchar(20) NOT NULL DEFAULT 'x',
    n int NOT NULL DEFAULT 1,
    twice int GENERATED ALWAYS AS (n * 2) STORED,
    KEY {p}src_name (name)
);
INSERT INTO {p}src (name, n) VALUES ('a', 1), ('b', 2);
"#;

const OBJECTS_SQL: &str = r#"
CREATE VIEW {p}src_view AS SELECT id, name FROM {p}src WHERE id > 0;
CREATE FUNCTION {p}plus(a int, b int) RETURNS int DETERMINISTIC RETURN a + b;
CREATE PROCEDURE {p}touch(IN n int, OUT m int) BEGIN SET m = n; END;
"#;

async fn definition(
    state: &State,
    scratch: &Scratch,
    object: &str,
    kind: &str,
) -> Result<String, String> {
    let result: Value = call(
        state,
        "definition",
        json!({
            "database": scratch.database,
            "schema": null,
            "object": scratch.name(object),
            "kind": kind,
            "signature": null,
        }),
    )
    .await?;

    Ok(result["ddl"].as_str().expect("ddl").to_string())
}

both!(objects_and_definitions);
async fn objects_and_definitions(server: Server) {
    let sql: String = if server.engine == "mariadb" {
        format!(
            "{SOURCE_SQL}{OBJECTS_SQL}CREATE SEQUENCE {{p}}counter START WITH 5 INCREMENT BY 2;"
        )
    } else {
        format!("{SOURCE_SQL}{OBJECTS_SQL}")
    };
    with_scratch(server, &sql, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let mariadb: bool = server.engine == "mariadb";

        let objects: Value = call(&state, "objects", json!({ "database": db, "schema": null }))
            .await
            .unwrap();
        let ours: Vec<Value> = objects
            .as_array()
            .unwrap()
            .iter()
            .filter(|object| object["name"].as_str().unwrap().starts_with(&scratch.prefix))
            .cloned()
            .collect();
        let int: &str = int(&server);
        let mut expected: Vec<Value> = vec![
            json!({ "name": scratch.name("src"), "kind": "table" }),
            json!({ "name": scratch.name("src_view"), "kind": "view" }),
            json!({ "name": scratch.name("plus"), "kind": "function", "signature": format!("{int}, {int}") }),
            json!({ "name": scratch.name("touch"), "kind": "procedure", "signature": format!("{int}, OUT {int}") }),
        ];
        if mariadb {
            expected.push(json!({ "name": scratch.name("counter"), "kind": "sequence" }));
        }
        assert_eq!(ours, expected);

        let view: String = definition(&state, &scratch, "src_view", "view").await.unwrap();
        assert!(view.starts_with("CREATE OR REPLACE "), "{view}");
        assert!(view.contains(&format!("VIEW `{}`", scratch.name("src_view"))), "{view}");
        execute(&state, db, None, &view, 10).await.unwrap();
        assert_eq!(definition(&state, &scratch, "src_view", "view").await.unwrap(), view);

        let mut recreated: Vec<(&str, &str, &str)> = vec![("plus", "function", "FUNCTION"), ("touch", "procedure", "PROCEDURE")];
        if mariadb {
            recreated.push(("counter", "sequence", "SEQUENCE"));
        }
        for (object, kind, noun) in recreated {
            let ddl: String = definition(&state, &scratch, object, kind).await.unwrap();
            let replaces: bool = mariadb && kind != "sequence";
            assert_eq!(ddl.starts_with("CREATE OR REPLACE "), replaces, "{ddl}");
            assert!(ddl.contains(&format!("{noun} `{}`", scratch.name(object))), "{ddl}");
            if !replaces {
                execute(&state, db, None, &format!("DROP {noun} `{}`", scratch.name(object)), 10)
                    .await
                    .unwrap();
            }
            execute(&state, db, None, &ddl, 10).await.unwrap();
            assert_eq!(definition(&state, &scratch, object, kind).await.unwrap(), ddl);
        }

        let table: String = definition(&state, &scratch, "src", "table").await.unwrap();
        assert!(table.starts_with("CREATE TABLE "), "{table}");
        let product: &str = if mariadb { "MariaDB" } else { "MySQL" };
        let err: String = definition(&state, &scratch, "src", "materialized_view").await.unwrap_err();
        assert_eq!(err, format!("{product} has no materialized view to show"));
        if !mariadb {
            let err: String = definition(&state, &scratch, "src", "sequence").await.unwrap_err();
            assert_eq!(err, "MySQL has no sequence to show");
        }
    })
    .await;
}

both!(alter_rename_and_copy);
async fn alter_rename_and_copy(server: Server) {
    with_scratch(server, SOURCE_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let table = |name: &str| format!("`{}`.`{}`", db, scratch.name(name));
        let rename: Value = json!([{ "op": "rename_table", "name": scratch.name("moved") }]);

        let preview: Value = alter(&state, &scratch, "src", rename.clone(), true)
            .await
            .unwrap();
        assert_eq!(
            preview["statements"],
            json!([format!(
                "RENAME TABLE {} TO {}",
                table("src"),
                table("moved")
            )])
        );
        structure(&state, &scratch, "src").await;
        alter(&state, &scratch, "src", rename, false).await.unwrap();
        let original: Value = structure(&state, &scratch, "moved").await;

        let empty: Value = alter(
            &state,
            &scratch,
            "moved",
            json!([{ "op": "copy_table", "name": scratch.name("empty"), "data": false }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            empty["statements"],
            json!([format!(
                "CREATE TABLE {} LIKE {}",
                table("empty"),
                table("moved")
            )])
        );
        let copy: Value = structure(&state, &scratch, "empty").await;
        assert_eq!(copy["columns"], original["columns"]);
        assert_eq!(names(&copy["indexes"]), names(&original["indexes"]));
        assert_eq!(
            rows(&state, &scratch, "empty", "id").await["rows"],
            json!([])
        );

        let full: Value = alter(
            &state,
            &scratch,
            "moved",
            json!([{ "op": "copy_table", "name": scratch.name("full"), "data": true }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            full["statements"],
            json!([
                format!("CREATE TABLE {} LIKE {}", table("full"), table("moved")),
                format!(
                    "INSERT INTO {} (`id`, `name`, `n`) SELECT `id`, `name`, `n` FROM {}",
                    table("full"),
                    table("moved")
                ),
            ])
        );
        assert_eq!(
            rows(&state, &scratch, "full", "id").await["rows"],
            json!([["1", "a", "1", "2"], ["2", "b", "2", "4"]])
        );
        execute(
            &state,
            db,
            None,
            &format!("INSERT INTO {} (name, n) VALUES ('c', 3)", table("full")),
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            rows(&state, &scratch, "full", "id").await["rows"][2],
            json!(["3", "c", "3", "6"])
        );

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, db, "prefer");
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        let copy: Value =
            json!([{ "op": "copy_table", "name": scratch.name("other"), "data": true }]);
        let err: String = alter(&read_only, &scratch, "moved", copy.clone(), false)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let preview: Value = alter(&read_only, &scratch, "moved", copy, true)
            .await
            .unwrap();
        assert_eq!(preview["statements"].as_array().unwrap().len(), 2);
        let err: String = alter(
            &read_only,
            &scratch,
            "moved",
            json!([{ "op": "rename_table", "name": scratch.name("x") }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");
    })
    .await;
}

const CLOSED: &str = "This result is closed. Run the statement again.";

const DIGITS_SQL: &str = r#"
CREATE TABLE {p}digits (d int PRIMARY KEY);
INSERT INTO {p}digits VALUES (0), (1), (2), (3), (4), (5), (6), (7), (8), (9);
CREATE TABLE {p}notes (id int PRIMARY KEY);
"#;

fn series(scratch: &Scratch, last: u32) -> String {
    let digits: String = format!("`{}`", scratch.name("digits"));

    format!(
        "SELECT n, CONCAT('row ', n) AS label FROM (\
         SELECT a.d * 100000 + b.d * 10000 + c.d * 1000 + e.d * 100 + f.d * 10 + g.d + 1 AS n \
         FROM {digits} a, {digits} b, {digits} c, {digits} e, {digits} f, {digits} g) s \
         WHERE n <= {last} ORDER BY n"
    )
}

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
    with_scratch(server, DIGITS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let rows: String = series(&scratch, 2500);

        let first: Value = kept(&state, db, Some("k"), "pages", &rows, 1000)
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

        let stretched: Value = execute(
            &state,
            db,
            Some("k"),
            "SELECT @@SESSION.net_write_timeout >= 630",
            10,
        )
        .await
        .unwrap();
        assert_eq!(stretched["rows"], json!([["1"]]));

        let exact: Value = kept(
            &state,
            db,
            Some("k"),
            "exact",
            &series(&scratch, 1000),
            1000,
        )
        .await
        .unwrap();
        assert_eq!(exact["more"], false);
        assert_eq!(exact["truncated"], false);
        assert_eq!(fetch(&state, "exact", 10).await.unwrap_err(), CLOSED);

        let unkept: Value = execute(&state, db, Some("k"), &rows, 1000).await.unwrap();
        assert_eq!(unkept["more"], false);
        assert_eq!(unkept["truncated"], true);
        let shared: Value = kept(&state, db, None, "shared", &rows, 1000).await.unwrap();
        assert_eq!(shared["more"], false);

        let small: Value = kept(&state, db, Some("k"), "small", &rows, 7)
            .await
            .unwrap();
        assert_eq!(small["more"], true);
        let page: Value = fetch(&state, "small", 3).await.unwrap();
        assert_eq!(numbers(&page), vec![8, 9, 10]);
        let rest: Value = fetch(&state, "small", 100_000).await.unwrap();
        assert_eq!(rest["more"], false);
        assert_eq!(numbers(&rest), (11..=2500).collect::<Vec<u32>>());
    })
    .await;
}

both!(fetch_releases);
async fn fetch_releases(server: Server) {
    with_scratch(server, DIGITS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let rows: String = series(&scratch, 200_000);

        let closing: Value = kept(&state, db, Some("k"), "closing", &rows, 10)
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

        kept(&state, db, Some("k"), "replaced", &rows, 10)
            .await
            .unwrap();
        kept(&state, db, Some("o"), "other", &rows, 10)
            .await
            .unwrap();
        selects(&state, db, "k", "2").await;
        assert_eq!(fetch(&state, "replaced", 10).await.unwrap_err(), CLOSED);
        let other: Value = fetch(&state, "other", 10).await.unwrap();
        assert_eq!(numbers(&other), (11..=20).collect::<Vec<u32>>());

        kept(&state, db, Some("k"), "explained", &rows, 10)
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

        kept(&state, db, Some("k"), "ending", &rows, 10)
            .await
            .unwrap();
        call(&state, "end_session", json!({ "session": "k" }))
            .await
            .unwrap();
        assert_eq!(fetch(&state, "ending", 10).await.unwrap_err(), CLOSED);
        selects(&state, db, "k", "3").await;

        kept(&state, db, Some("k"), "cancelled", &rows, 10)
            .await
            .unwrap();
        call(&state, "cancel", json!({ "query_id": "cancelled" }))
            .await
            .unwrap();
        assert_eq!(fetch(&state, "cancelled", 10).await.unwrap_err(), CLOSED);
        selects(&state, db, "k", "4").await;
        selects(&state, db, "o", "5").await;
        assert_eq!(fetch(&state, "other", 10).await.unwrap_err(), CLOSED);
    })
    .await;
}

both!(fetch_in_transaction);
async fn fetch_in_transaction(server: Server) {
    with_scratch(server, DIGITS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let notes: String = format!("`{}`", scratch.name("notes"));
        execute(&state, db, Some("t"), "START TRANSACTION", 10)
            .await
            .unwrap();
        execute(
            &state,
            db,
            Some("t"),
            &format!("INSERT INTO {notes} VALUES (1)"),
            10,
        )
        .await
        .unwrap();
        let first: Value = kept(
            &state,
            db,
            Some("t"),
            "inside",
            &series(&scratch, 200_000),
            100,
        )
        .await
        .unwrap();
        assert_eq!(first["more"], true);
        let next: Value = fetch(&state, "inside", 100).await.unwrap();
        assert_eq!(numbers(&next), (101..=200).collect::<Vec<u32>>());

        let count: Value = execute(
            &state,
            db,
            Some("t"),
            &format!("SELECT COUNT(*) FROM {notes}"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(count["rows"], json!([["1"]]));
        assert_eq!(fetch(&state, "inside", 100).await.unwrap_err(), CLOSED);
        execute(&state, db, Some("t"), "ROLLBACK", 10)
            .await
            .unwrap();
        let after: Value = execute(
            &state,
            db,
            Some("t"),
            &format!("SELECT COUNT(*) FROM {notes}"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(after["rows"], json!([["0"]]));
    })
    .await;
}

both!(execute_limit);
async fn execute_limit(server: Server) {
    with_scratch(server, DIGITS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let result: Value = execute(&state, db, Some("l"), &series(&scratch, 100_001), 100_000)
            .await
            .unwrap();
        assert_eq!(result["rows"].as_array().unwrap().len(), 100_000);
        assert_eq!(result["rows"][99_999], json!(["100000", "row 100000"]));
        assert_eq!(result["truncated"], true);

        let err: String = execute(&state, db, Some("l"), "SELECT 1", 100_001)
            .await
            .unwrap_err();
        assert_eq!(err, "limit must be between 1 and 100000");
    })
    .await;
}

const RELEASE_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

fn millions(scratch: &Scratch) -> String {
    let digits: String = format!("`{}`", scratch.name("digits"));

    format!(
        "SELECT a.d * 1000000 + b.d * 100000 + c.d * 10000 + e.d * 1000 + f.d * 100 + g.d * 10 \
         + h.d AS n, MD5(a.d + b.d + c.d + e.d + f.d + g.d + h.d) AS hash \
         FROM {digits} a, {digits} b, {digits} c, {digits} e, {digits} f, {digits} g, \
         {digits} h LIMIT 2000000"
    )
}

async fn released(state: &State, database: &str, session: &str, statement: &str) -> Value {
    let started: std::time::Instant = std::time::Instant::now();
    let result: Value = execute(state, database, Some(session), statement, 10)
        .await
        .unwrap();
    println!("released in {:?}", started.elapsed());
    assert!(
        started.elapsed() < RELEASE_LIMIT,
        "took {:?}",
        started.elapsed()
    );

    result
}

both!(release_kept);
async fn release_kept(server: Server) {
    with_scratch(server, DIGITS_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;
        let notes: String = format!("`{}`", scratch.name("notes"));
        let count: String = format!("SELECT COUNT(*) FROM {notes}");
        let rows: String = millions(&scratch);
        execute(
            &state,
            db,
            Some("r"),
            "CREATE TEMPORARY TABLE before_kept (id int)",
            10,
        )
        .await
        .unwrap();
        execute(&state, db, Some("r"), "SET @kept = 'released'", 10)
            .await
            .unwrap();

        let outside: Value = kept(&state, db, Some("r"), "outside", &rows, 100)
            .await
            .unwrap();
        assert_eq!(outside["more"], true);
        let next: Value = fetch(&state, "outside", 100).await.unwrap();
        assert_eq!(next["rows"].as_array().unwrap().len(), 100);
        let inserted: Value =
            released(&state, db, "r", &format!("INSERT INTO {notes} VALUES (1)")).await;
        assert_eq!(inserted["affected"], 1);
        assert_eq!(fetch(&state, "outside", 100).await.unwrap_err(), CLOSED);
        let shared: Value = execute(&state, db, None, &count, 10).await.unwrap();
        assert_eq!(shared["rows"], json!([["1"]]));
        let variable: Value = execute(&state, db, Some("r"), "SELECT @kept", 10)
            .await
            .unwrap();
        assert_eq!(variable["rows"], json!([["released"]]));

        execute(&state, db, Some("r"), "START TRANSACTION", 10)
            .await
            .unwrap();
        execute(
            &state,
            db,
            Some("r"),
            &format!("INSERT INTO {notes} VALUES (2)"),
            10,
        )
        .await
        .unwrap();
        let inside: Value = kept(&state, db, Some("r"), "inside", &rows, 100)
            .await
            .unwrap();
        assert_eq!(inside["more"], true);
        let seen: Value = released(&state, db, "r", &count).await;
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
            "SELECT COUNT(*) FROM before_kept",
            10,
        )
        .await
        .unwrap();
        assert_eq!(temp["rows"], json!([["0"]]));
    })
    .await;
}
