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
    match handler::handle(Arc::clone(state), method.to_string(), Some(params)).await {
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
        let what: &str = if kind == "VIEW" { "VIEW" } else { "TABLE" };
        conn.query_drop(format!("DROP {} `{}`", what, name.replace('`', "``")))
            .await
            .expect("drop scratch table");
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
    assert_eq!(ping["protocol"], 6);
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
                json!({ "name": scratch.name("items_view"), "kind": "view" }),
                json!({ "name": scratch.name("types"), "kind": "table" }),
                json!({ "name": scratch.name("weird `name`"), "kind": "table" }),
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
            json!({ "columns": [], "rows": [], "affected": null, "truncated": false })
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
