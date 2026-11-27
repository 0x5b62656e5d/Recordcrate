use drivers::engines::clickhouse;
use drivers::handler::{self, State};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SERVER_NAME: &str = "db.example.test";

const RESULT_HEADERS: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\
    X-ClickHouse-Format: JSONCompactEachRowWithNamesAndTypes\r\n\
    X-ClickHouse-Exception-Tag: abcdefgh\r\nConnection: close\r\n";

const SETUP_SQL: &[&str] = &[
    "CREATE TABLE {db}.items (id UInt32, name String) ENGINE = MergeTree ORDER BY id",
    "CREATE VIEW {db}.items_view AS SELECT * FROM {db}.items",
    "CREATE MATERIALIZED VIEW {db}.items_mv ENGINE = MergeTree ORDER BY id AS SELECT id FROM {db}.items",
    "CREATE TABLE {db}.`weird ``name``` (`odd ``col``` Int32, `select` String) ENGINE = Memory",
    "INSERT INTO {db}.`weird ``name``` VALUES (2, 'two'), (1, 'one')",
    "CREATE TABLE {db}.loose (x Int32, y String) ENGINE = Log",
    "INSERT INTO {db}.loose VALUES (1, 'a'), (2, 'b'), (3, 'c')",
];

const TYPES_SQL: &[&str] = &[
    "CREATE TABLE {db}.types (
        id UInt8,
        big Int64,
        huge UInt256,
        ratio Float64,
        price Decimal(18, 4),
        flag Bool,
        note Nullable(String),
        label LowCardinality(String),
        fixed FixedString(3),
        uid UUID,
        day Date,
        wide Date32,
        stamp DateTime,
        precise DateTime64(3),
        tags Array(String),
        attrs Map(String, UInt32),
        pair Tuple(UInt8, String),
        doc JSON,
        mood Enum8('happy' = 1, 'it''s' = 2),
        address IPv4,
        derived String MATERIALIZED upper(label),
        alias_of String ALIAS concat(label, '!'),
        counted UInt32 DEFAULT 7
    ) ENGINE = MergeTree ORDER BY id",
    "INSERT INTO {db}.types (id, big, huge, ratio, price, flag, note, label, fixed, uid, day, wide, stamp, precise, tags, attrs, pair, doc, mood, address) VALUES
        (1, -9007199254740993, 115792089237316195423570985008687907853269984665640564039457584007913129639935, 1.5, 12.5, true, NULL, 'lc', 'abc',
         '0f66e2da-a90f-4542-be55-4ceaa8118ad5', '2026-11-10', '1950-01-01', '2026-11-10 10:00:12', '2026-11-10 10:00:12.345',
         ['a', 'b\"c'], map('k', 1), (7, 'x'), '{\"a\": {\"b\": 1}}', 'it''s', '1.2.3.4'),
        (2, 0, 0, 0, 0, false, 'text', '', 'xyz', '00000000-0000-0000-0000-000000000000', '1970-01-01', '1970-01-01',
         '1970-01-01 00:00:00', '1970-01-01 00:00:00.000', [], map(), (0, ''), '{}', 'happy', '0.0.0.0')",
];

struct Server {
    database: String,
    host: String,
    password: String,
    port: u16,
    secure: bool,
    user: String,
}

struct Scratch {
    database: String,
}

fn server() -> Option<Server> {
    dotenv::dotenv().ok();
    let url: String = match std::env::var("CLICKHOUSE_URL") {
        Ok(url) => url,
        Err(_) => {
            println!("skipping: CLICKHOUSE_URL is not set");

            return None;
        }
    };

    let url: &str = url.trim().trim_matches('"').trim_matches('\'');
    let parsed: Url = Url::parse(url).unwrap_or_else(|_| panic!("CLICKHOUSE_URL is not a URL"));
    let host: String = parsed.host_str().expect("the URL needs a host").to_string();
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1" && host != "[::1]",
        "refusing to test against a local server"
    );
    let secure: bool = matches!(parsed.scheme(), "https" | "clickhouses");

    Some(Server {
        database: parsed.path().trim_start_matches('/').to_string(),
        host,
        password: decoded(parsed.password().unwrap_or_default()),
        port: parsed.port().unwrap_or(if secure {
            443
        } else {
            clickhouse::DEFAULT_PORT
        }),
        secure,
        user: decoded(parsed.username()),
    })
}

fn decoded(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut index: usize = 0;
    while index < bytes.len() {
        let pair: Option<u8> = text
            .get(index + 1..index + 3)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (bytes[index], pair) {
            (b'%', Some(byte)) => {
                out.push(byte);
                index += 3;
            }
            (byte, _) => {
                out.push(byte);
                index += 1;
            }
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn random() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

fn mode(server: &Server) -> &'static str {
    if server.secure { "require" } else { "disable" }
}

fn connect_params(server: &Server, database: &str, mode: &str) -> Value {
    json!({
        "engine": "clickhouse",
        "host": server.host,
        "port": server.port,
        "user": server.user,
        "password": server.password,
        "database": database,
        "path": null,
        "tls": { "mode": mode, "ca_file": null, "cert_file": null, "key_file": null },
    })
}

async fn admin(server: &Server, sql: &str) -> Result<String, String> {
    let scheme: &str = if server.secure { "https" } else { "http" };
    let response = Client::new()
        .post(format!("{}://{}:{}/", scheme, server.host, server.port))
        .header("X-ClickHouse-User", &server.user)
        .header("X-ClickHouse-Key", &server.password)
        .body(sql.to_string())
        .send()
        .await
        .map_err(|err| err.to_string())?;
    let ok: bool = response.status().is_success();
    let body: String = response.text().await.map_err(|err| err.to_string())?;
    if !ok {
        return Err(body);
    }

    Ok(body)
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
        connect_params(server, &scratch.database, mode(server)),
    )
    .await
    .expect("connect");

    state
}

async fn setup(server: &Server, scratch: &Scratch, statements: &[&str]) {
    for statement in statements {
        admin(
            server,
            &statement.replace("{db}", &format!("`{}`", scratch.database)),
        )
        .await
        .expect("setup");
    }
}

async fn with_scratch<F, Fut>(statements: &[&str], body: F)
where
    F: FnOnce(Arc<Server>, Arc<Scratch>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let server: Arc<Server> = match server() {
        Some(server) => Arc::new(server),
        None => return,
    };
    let scratch: Arc<Scratch> = Arc::new(Scratch {
        database: format!("recordcrate_test_{}", random()),
    });
    admin(&server, &format!("CREATE DATABASE `{}`", scratch.database))
        .await
        .expect("create scratch database");

    let prepared = {
        let server: Arc<Server> = Arc::clone(&server);
        let scratch: Arc<Scratch> = Arc::clone(&scratch);
        let statements: Vec<String> = statements.iter().map(|sql| sql.to_string()).collect();
        tokio::spawn(async move {
            let statements: Vec<&str> = statements.iter().map(String::as_str).collect();
            setup(&server, &scratch, &statements).await
        })
        .await
    };
    let outcome = match prepared {
        Ok(()) => tokio::spawn(body(Arc::clone(&server), Arc::clone(&scratch))).await,
        Err(err) => Err(err),
    };

    admin(
        &server,
        &format!("DROP DATABASE IF EXISTS `{}` SYNC", scratch.database),
    )
    .await
    .expect("drop scratch database");
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

fn browse(scratch: &Scratch, object: &str, extra: Value) -> Value {
    let mut params: Value = json!({
        "database": scratch.database,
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

fn described(page: &Value, name: &str) -> Value {
    page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .find(|column| column["name"] == name)
        .unwrap_or_else(|| panic!("column {} exists", name))
        .clone()
}

fn column(page: &Value, row: usize, name: &str) -> Value {
    let index: usize = page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .position(|column| column["name"] == name)
        .unwrap_or_else(|| panic!("column {} exists", name));

    page["rows"][row][index].clone()
}

async fn fill_items(server: &Server, scratch: &Scratch) {
    let values: Vec<String> = (1..=25)
        .map(|id| format!("({}, 'item {}')", id, id))
        .collect();
    setup(
        server,
        scratch,
        &[&format!(
            "INSERT INTO {{db}}.items VALUES {}",
            values.join(", ")
        )],
    )
    .await;
}

#[tokio::test]
async fn not_connected() {
    let state: State = State::default();
    let err: String = call(&state, "databases", json!({})).await.unwrap_err();
    assert_eq!(err, "Not connected");
}

#[tokio::test]
async fn tls_server_name() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port: u16 = listener.local_addr().expect("local address").port();
    let hello = tokio::spawn(async move {
        let (mut stream, _): (TcpStream, _) = listener.accept().await.expect("accept");
        let mut record: [u8; 5] = [0; 5];
        stream.read_exact(&mut record).await.expect("record header");
        let mut hello: Vec<u8> = vec![0; u16::from_be_bytes([record[3], record[4]]) as usize];
        stream.read_exact(&mut hello).await.expect("client hello");

        hello
    });

    let params: Value = json!({
        "engine": "clickhouse",
        "host": "127.0.0.1",
        "port": port,
        "user": "nobody",
        "tls": { "mode": "require", "server_name": SERVER_NAME },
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

    let url: Url = clickhouse::endpoint("https", SERVER_NAME, port).expect("endpoint");
    assert_eq!(url.as_str(), format!("https://{}:{}/", SERVER_NAME, port));
    let url: Url = clickhouse::endpoint("http", "::1", 8123).expect("endpoint");
    assert_eq!(url.as_str(), "http://[::1]:8123/");
}

#[tokio::test]
async fn tls_modes() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    if !server.secure {
        println!("skipping: CLICKHOUSE_URL is not https");

        return;
    }

    let database: String = server.database.clone();
    for mode in ["prefer", "require", "verify-ca", "verify-full"] {
        let result: Result<Value, String> = call(
            &State::default(),
            "connect",
            connect_params(&server, &database, mode),
        )
        .await;
        println!(
            "{}: {:?}",
            mode,
            result.as_ref().map(|value| &value["server"])
        );
        let connected: Value = result.unwrap_or_else(|err| panic!("{} failed: {}", mode, err));
        assert!(
            connected["server"]
                .as_str()
                .unwrap()
                .starts_with("ClickHouse ")
        );
    }

    let plain: Result<Value, String> = call(
        &State::default(),
        "connect",
        connect_params(&server, &database, "disable"),
    )
    .await;
    println!("disable: {:?}", plain);
    assert!(plain.is_err());

    let address: std::net::SocketAddr =
        tokio::net::lookup_host((server.host.as_str(), server.port))
            .await
            .expect("resolve")
            .next()
            .expect("an address");
    let mut tunnelled: Value = connect_params(&server, &database, "verify-full");
    tunnelled["host"] = json!(address.ip().to_string());
    tunnelled["tls"]["server_name"] = json!(server.host);
    let result: Value = call(&State::default(), "connect", tunnelled)
        .await
        .expect("connect by address with server_name");
    assert_eq!(result["database"], database);

    let mut wrong: Value = connect_params(&server, &database, "verify-full");
    wrong["host"] = json!(address.ip().to_string());
    let err: String = call(&State::default(), "connect", wrong).await.unwrap_err();
    println!("verify-full by address: {}", err);
    assert!(err.contains("certificate"), "{}", err);
}

#[tokio::test]
async fn bad_password() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let mut params: Value = connect_params(&server, &server.database, mode(&server));
    params["password"] = json!("definitely wrong");
    let err: String = call(&State::default(), "connect", params)
        .await
        .unwrap_err();
    println!("bad password: {}", err);
    assert!(err.starts_with("Code: 516. DB::Exception:"), "{}", err);
    assert!(!err.contains("(version"), "{}", err);
}

#[tokio::test]
async fn catalog_and_browse() {
    with_scratch(SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = State::default();
        let connected: Value = call(
            &state,
            "connect",
            connect_params(&server, &scratch.database, mode(&server)),
        )
        .await
        .expect("connect");
        println!("server: {}", connected["server"]);
        assert!(connected["server"].as_str().unwrap().starts_with("ClickHouse 2"));
        assert_eq!(connected["database"], scratch.database);

        let databases: Value = call(&state, "databases", json!({})).await.unwrap();
        let names: Vec<&str> = databases
            .as_array()
            .unwrap()
            .iter()
            .map(|database| database["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&scratch.database.as_str()), "{:?}", names);
        for system in ["system", "INFORMATION_SCHEMA", "information_schema"] {
            assert!(!names.contains(&system), "{:?}", names);
        }

        let objects: Value = call(
            &state,
            "objects",
            json!({ "database": scratch.database, "schema": null }),
        )
        .await
        .unwrap();
        let kinds: Vec<(String, String)> = objects
            .as_array()
            .unwrap()
            .iter()
            .map(|object| {
                (
                    object["name"].as_str().unwrap().to_string(),
                    object["kind"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        for (name, kind) in [
            ("items", "table"),
            ("items_view", "view"),
            ("items_mv", "materialized_view"),
            ("weird `name`", "table"),
            ("loose", "table"),
        ] {
            assert!(
                kinds.contains(&(name.to_string(), kind.to_string())),
                "{} {:?}",
                name,
                kinds
            );
        }

        let first: Value = call(
            &state,
            "browse",
            browse(&scratch, "items", json!({ "limit": 10 })),
        )
        .await
        .unwrap();
        assert_eq!(first["rows"].as_array().unwrap().len(), 10);
        assert_eq!(first["next_page"], "10");
        assert_eq!(first["total"], json!({ "count": 25, "exact": true }));
        assert_eq!(first["primary_key"], json!(["id"]));
        assert_eq!(
            described(&first, "id"),
            json!({
                "name": "id",
                "type": "UInt32",
                "kind": "integer",
                "nullable": false,
                "default": null,
                "values": null,
                "references": null,
            })
        );

        let last: Value = call(
            &state,
            "browse",
            browse(&scratch, "items", json!({ "limit": 10, "page": "20" })),
        )
        .await
        .unwrap();
        assert_eq!(last["rows"].as_array().unwrap().len(), 5);
        assert_eq!(last["next_page"], Value::Null);

        let sorted: Value = call(
            &state,
            "browse",
            browse(
                &scratch,
                "items",
                json!({ "limit": 3, "sort": [{ "column": "id", "descending": true }] }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            sorted["rows"],
            json!([["25", "item 25"], ["24", "item 24"], ["23", "item 23"]])
        );

        let err: String = call(
            &state,
            "browse",
            browse(
                &scratch,
                "items",
                json!({ "sort": [{ "column": "nope", "descending": false }] }),
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Unknown sort column: nope");

        let filtered: Value = call(
            &state,
            "browse",
            browse(
                &scratch,
                "items",
                json!({ "filter": "id > 20 AND name LIKE 'item%'", "sort": [{ "column": "id", "descending": false }] }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(filtered["rows"].as_array().unwrap().len(), 5);
        assert_eq!(filtered["total"], json!({ "count": 5, "exact": true }));

        let commented: Value = call(
            &state,
            "browse",
            browse(&scratch, "items", json!({ "filter": "id = 3 -- trailing comment" })),
        )
        .await
        .unwrap();
        assert_eq!(commented["rows"], json!([["3", "item 3"]]));

        for filter in [
            "1); DROP TABLE items; --",
            "1) FORMAT TabSeparated; SELECT (1",
            "1); SELECT 1 --",
        ] {
            let err: String = call(
                &state,
                "browse",
                browse(&scratch, "items", json!({ "filter": filter })),
            )
            .await
            .unwrap_err();
            println!("chained filter: {}", err);
            assert!(err.starts_with("Code: 62."), "{}", err);
        }
        let still: Value = call(&state, "browse", browse(&scratch, "items", json!({})))
            .await
            .unwrap();
        assert_eq!(still["total"]["count"], 25);

        let view: Value = call(&state, "browse", browse(&scratch, "items_view", json!({})))
            .await
            .unwrap();
        assert_eq!(view["rows"].as_array().unwrap().len(), 25);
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
        assert_eq!(weird["total"], json!({ "count": 2, "exact": true }));

        let loose: Value = call(&state, "browse", browse(&scratch, "loose", json!({})))
            .await
            .unwrap();
        assert_eq!(loose["total"], json!({ "count": 3, "exact": true }));
        assert_eq!(loose["primary_key"], json!([]));

        let err: String = call(&state, "browse", browse(&scratch, "missing", json!({})))
            .await
            .unwrap_err();
        assert_eq!(err, format!("No such table: {}.missing", scratch.database));

        let err: String = call(
            &state,
            "schemas",
            json!({ "database": scratch.database }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "ClickHouse has no schemas");
        let err: String = call(
            &state,
            "graph",
            json!({ "database": scratch.database, "schema": null }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "ClickHouse has no relationship graph");
    })
    .await;
}

#[tokio::test]
async fn browse_types() {
    with_scratch(TYPES_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let page: Value = call(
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

        let expected: [(&str, &str, &str, Value); 23] = [
            ("id", "UInt8", "integer", json!("1")),
            ("big", "Int64", "integer", json!("-9007199254740993")),
            (
                "huge",
                "UInt256",
                "integer",
                json!(
                    "115792089237316195423570985008687907853269984665640564039457584007913129639935"
                ),
            ),
            ("ratio", "Float64", "float", json!("1.5")),
            ("price", "Decimal(18, 4)", "decimal", json!("12.5")),
            ("flag", "Bool", "boolean", json!("true")),
            ("note", "Nullable(String)", "text", Value::Null),
            ("label", "LowCardinality(String)", "text", json!("lc")),
            ("fixed", "FixedString(3)", "text", json!("abc")),
            (
                "uid",
                "UUID",
                "uuid",
                json!("0f66e2da-a90f-4542-be55-4ceaa8118ad5"),
            ),
            ("day", "Date", "date", json!("2026-11-10")),
            ("wide", "Date32", "date", json!("1950-01-01")),
            (
                "stamp",
                "DateTime",
                "timestamp",
                json!("2026-11-10 10:00:12"),
            ),
            (
                "precise",
                "DateTime64(3)",
                "timestamp",
                json!("2026-11-10 10:00:12.345"),
            ),
            ("tags", "Array(String)", "json", json!(r#"["a","b\"c"]"#)),
            ("attrs", "Map(String, UInt32)", "json", json!(r#"{"k":1}"#)),
            ("pair", "Tuple(UInt8, String)", "json", json!(r#"[7,"x"]"#)),
            ("doc", "JSON", "json", json!(r#"{"a":{"b":1}}"#)),
            (
                "mood",
                "Enum8('happy' = 1, 'it\\'s' = 2)",
                "other",
                json!("it's"),
            ),
            ("address", "IPv4", "other", json!("1.2.3.4")),
            ("derived", "String", "text", json!("LC")),
            ("alias_of", "String", "text", json!("lc!")),
            ("counted", "UInt32", "integer", json!("7")),
        ];
        for (name, r#type, kind, value) in expected {
            let info: Value = described(&page, name);
            assert_eq!(info["type"], r#type, "{}", name);
            assert_eq!(info["kind"], kind, "{}", name);
            assert_eq!(column(&page, 0, name), value, "{}", name);
        }

        assert_eq!(column(&page, 1, "flag"), json!("false"));
        assert_eq!(column(&page, 1, "note"), json!("text"));
        assert_eq!(column(&page, 1, "tags"), json!("[]"));
        assert_eq!(column(&page, 1, "attrs"), json!("{}"));
        assert_eq!(described(&page, "note")["nullable"], true);
        assert_eq!(described(&page, "label")["nullable"], false);
        assert_eq!(described(&page, "counted")["default"], "7");
        assert_eq!(
            described(&page, "derived")["default"],
            "MATERIALIZED upper(label)"
        );
        assert_eq!(
            described(&page, "alias_of")["default"],
            "ALIAS concat(label, '!')"
        );
        assert_eq!(described(&page, "mood")["values"], json!(["happy", "it's"]));
        assert_eq!(page["total"], json!({ "count": 2, "exact": true }));
    })
    .await;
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

async fn running(server: &Server, query_id: &str) -> String {
    admin(
        server,
        &format!(
            "SELECT count() FROM system.processes WHERE query_id = '{}'",
            query_id
        ),
    )
    .await
    .expect("processes")
    .trim()
    .to_string()
}

#[tokio::test]
async fn execute_statements() {
    with_scratch(&[], |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let database: &str = &scratch.database;

        let selected: Value = execute(
            &state,
            database,
            None,
            "SELECT 1 AS one, 'two' AS two, NULL AS nothing, [1, 2] AS list",
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            selected,
            json!({
                "columns": [
                    { "name": "one", "type": "UInt8", "kind": "integer" },
                    { "name": "two", "type": "String", "kind": "text" },
                    { "name": "nothing", "type": "Nullable(Nothing)", "kind": "other" },
                    { "name": "list", "type": "Array(UInt8)", "kind": "json" },
                ],
                "rows": [["1", "two", null, "[1,2]"]],
                "affected": null,
                "truncated": false,
                "more": false,
            })
        );

        let created: Value = execute(
            &state,
            database,
            None,
            "CREATE TABLE notes (id UInt32, body String) ENGINE = MergeTree ORDER BY id",
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            created,
            json!({ "columns": [], "rows": [], "affected": null, "truncated": false, "more": false })
        );

        let inserted: Value = execute(
            &state,
            database,
            None,
            "INSERT INTO notes VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            10,
        )
        .await
        .unwrap();
        assert_eq!(inserted["affected"], 3);
        assert_eq!(inserted["columns"], json!([]));

        let copied: Value = execute(
            &state,
            database,
            None,
            "INSERT INTO notes SELECT number + 10, 'n' FROM numbers(4)",
            10,
        )
        .await
        .unwrap();
        assert_eq!(copied["affected"], 4);

        let empty: Value = execute(&state, database, None, "SELECT * FROM notes WHERE 0", 10)
            .await
            .unwrap();
        assert_eq!(empty["rows"], json!([]));
        assert_eq!(empty["columns"].as_array().unwrap().len(), 2);

        let shown: Value = execute(&state, database, None, "SHOW TABLES", 10)
            .await
            .unwrap();
        assert_eq!(shown["rows"], json!([["notes"]]));

        let missing: String = execute(&state, database, None, "SELECT * FROM missing", 10)
            .await
            .unwrap_err();
        println!("missing table: {}", missing);
        assert!(
            missing.starts_with("Code: 60. DB::Exception:"),
            "{}",
            missing
        );
        assert!(missing.contains("missing"), "{}", missing);
        assert!(!missing.contains("(version"), "{}", missing);

        let formatted: String = execute(&state, database, None, "SELECT 1 FORMAT CSV", 10)
            .await
            .unwrap_err();
        assert!(
            formatted.contains("remove the FORMAT clause"),
            "{}",
            formatted
        );

        let err: String = call(
            &state,
            "execute",
            json!({
                "database": database,
                "session": null,
                "query_id": "x' OR 1 --",
                "statement": "SELECT 1",
                "limit": 10,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Invalid query_id: x' OR 1 --");
    })
    .await;
}

#[tokio::test]
async fn execute_errors_mid_stream() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let scratch: Scratch = Scratch {
        database: server.database.clone(),
    };
    let state: State = connected(&server, &scratch).await;
    let err: String = execute(
        &state,
        &scratch.database,
        None,
        "SELECT number, repeat('x', 20000) FROM numbers(1000) \
         WHERE throwIf(number = 500, 'boom mid-stream') = 0 SETTINGS max_block_size = 10",
        10_000,
    )
    .await
    .unwrap_err();
    println!("mid-stream: {}", err);
    assert!(
        err.starts_with("Code: 395. DB::Exception: boom mid-stream"),
        "{}",
        err
    );
    assert!(!err.contains("__exception__"), "{}", err);
    assert!(!err.contains("(version"), "{}", err);

    let next: Value = execute(&state, &scratch.database, None, "SELECT 2", 10)
        .await
        .unwrap();
    assert_eq!(next["rows"], json!([["2"]]));
}

#[tokio::test]
async fn execute_truncates() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let scratch: Scratch = Scratch {
        database: server.database.clone(),
    };
    let state: State = connected(&server, &scratch).await;
    let query_id: String = random();
    let started: std::time::Instant = std::time::Instant::now();
    let result: Value = call(
        &state,
        "execute",
        json!({
            "database": scratch.database,
            "session": "paged",
            "query_id": query_id,
            "statement": "SELECT number FROM system.numbers",
            "limit": 5,
        }),
    )
    .await
    .unwrap();
    assert!(
        started.elapsed().as_secs() < 10,
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(result["truncated"], true);
    assert_eq!(result["rows"], json!([["0"], ["1"], ["2"], ["3"], ["4"]]));
    assert_eq!(running(&server, &query_id).await, "0");

    let next: Value = execute(&state, &scratch.database, Some("paged"), "SELECT 1", 10)
        .await
        .unwrap();
    assert_eq!(next["rows"], json!([["1"]]));
    assert_eq!(next["truncated"], false);

    let exact: Value = execute(
        &state,
        &scratch.database,
        None,
        "SELECT number FROM numbers(5)",
        5,
    )
    .await
    .unwrap();
    assert_eq!(exact["truncated"], false);
    assert_eq!(exact["rows"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn execute_sessions() {
    with_scratch(&[], |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let database: &str = &scratch.database;
        execute(
            &state,
            database,
            Some("a"),
            "CREATE TEMPORARY TABLE scratchpad (x UInt8)",
            10,
        )
        .await
        .unwrap();
        execute(
            &state,
            database,
            Some("a"),
            "INSERT INTO scratchpad VALUES (1), (2)",
            10,
        )
        .await
        .unwrap();

        let mine: Value = execute(
            &state,
            database,
            Some("a"),
            "SELECT count() FROM scratchpad",
            10,
        )
        .await
        .unwrap();
        assert_eq!(mine["rows"], json!([["2"]]));

        for session in [Some("b"), None] {
            let err: String = execute(&state, database, session, "SELECT * FROM scratchpad", 10)
                .await
                .unwrap_err();
            assert!(err.starts_with("Code: 60."), "{:?}: {}", session, err);
        }

        let together = futures_util::future::join_all((0..4).map(|index| {
            let state: State = Arc::clone(&state);
            let database: String = database.to_string();
            async move {
                execute(
                    &state,
                    &database,
                    Some("a"),
                    &format!(
                        "SELECT {} FROM scratchpad LIMIT 1 SETTINGS max_block_size = 1",
                        index
                    ),
                    10,
                )
                .await
            }
        }))
        .await;
        for result in together {
            result.expect("statements in one session take turns");
        }

        let ended: Value = call(&state, "end_session", json!({ "session": "a" }))
            .await
            .unwrap();
        assert_eq!(ended, json!({}));
        let err: String = execute(&state, database, Some("a"), "SELECT * FROM scratchpad", 10)
            .await
            .unwrap_err();
        assert!(err.starts_with("Code: 60."), "{}", err);
    })
    .await;
}

#[tokio::test]
async fn execute_cancel() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let scratch: Scratch = Scratch {
        database: server.database.clone(),
    };
    let state: State = connected(&server, &scratch).await;
    let database: String = scratch.database.clone();
    let query_id: String = random();
    let slow = tokio::spawn({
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
                    "statement": "SELECT sleepEachRow(1) FROM numbers(30) SETTINGS max_block_size = 1",
                    "limit": 100,
                }),
            )
            .await
        }
    });

    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(running(&server, &query_id).await, "1");
    let started: std::time::Instant = std::time::Instant::now();
    let cancelled: Value = call(&state, "cancel", json!({ "query_id": query_id }))
        .await
        .unwrap();
    assert_eq!(cancelled, json!({}));
    let err: String = slow.await.unwrap().unwrap_err();
    assert_eq!(err, "Query cancelled");
    assert!(
        started.elapsed().as_secs() < 5,
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(running(&server, &query_id).await, "0");

    let next: Value = execute(&state, &scratch.database, Some("slow"), "SELECT 1", 10)
        .await
        .unwrap();
    assert_eq!(next["rows"], json!([["1"]]));

    let again: Value = call(&state, "cancel", json!({ "query_id": query_id }))
        .await
        .unwrap();
    assert_eq!(again, json!({}));
}

async fn fake(replies: Vec<(&'static str, String)>) -> u16 {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port: u16 = listener.local_addr().expect("local address").port();
    tokio::spawn(async move {
        loop {
            let (mut stream, _): (TcpStream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(_) => return,
            };
            let mut request: Vec<u8> = Vec::new();
            let mut buffer: [u8; 4096] = [0; 4096];
            let body: String = loop {
                let read: usize = stream.read(&mut buffer).await.unwrap_or_default();
                if read == 0 {
                    break String::new();
                }
                request.extend_from_slice(&buffer[..read]);
                let text: String = String::from_utf8_lossy(&request).into_owned();
                let (head, body) = match text.split_once("\r\n\r\n") {
                    Some(parts) => parts,
                    None => continue,
                };
                let length: usize = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse::<usize>().unwrap_or_default())
                    })
                    .unwrap_or_default();
                if body.len() >= length {
                    break body.to_string();
                }
            };
            let reply: String = replies
                .iter()
                .find(|(needle, _)| body.contains(needle))
                .map(|(_, reply)| reply.clone())
                .unwrap_or_else(|| format!("{}\r\n", RESULT_HEADERS));
            stream.write_all(reply.as_bytes()).await.ok();
            stream.shutdown().await.ok();
        }
    });

    port
}

#[tokio::test]
async fn result_stream_errors() {
    let names: &str = "[\"n\"]\n[\"UInt64\"]\n[0]\n[1]\n[2]\n";
    let port: u16 = fake(vec![
        (
            "version()",
            format!(
                "{}\r\n[\"version()\", \"currentDatabase()\"]\n[\"String\", \"String\"]\n[\"26.9.1.1\", \"fake\"]\n",
                RESULT_HEADERS
            ),
        ),
        (
            "framed",
            format!(
                "{}\r\n{}[3]\n\r\n__exception__\r\nabcdefgh\r\nCode: 395. DB::Exception: boom framed. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO) (version 26.9.1.1 (official build))\n104 abcdefgh\r\n__exception__\r\n",
                RESULT_HEADERS, names
            ),
        ),
        (
            "legacy",
            format!(
                "{}\r\n{}Code: 241. DB::Exception: boom legacy. (MEMORY_LIMIT_EXCEEDED) (version 23.8.1.1)\nStack trace:\n0. foo\n",
                RESULT_HEADERS, names
            ),
        ),
        (
            "broken",
            format!("{}Content-Length: 1000\r\n\r\n{}", RESULT_HEADERS, names),
        ),
        (
            "failed",
            "HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\nCode: 60. DB::Exception: Table fake.t doesn't exist. (UNKNOWN_TABLE) (version 26.9.1.1 (official build))\n".to_string(),
        ),
    ])
    .await;

    let state: State = State::default();
    let connected: Value = call(
        &state,
        "connect",
        json!({ "engine": "clickhouse", "host": "127.0.0.1", "port": port, "user": "u", "password": "p" }),
    )
    .await
    .expect("connect to the fake server");
    assert_eq!(
        connected,
        json!({ "server": "ClickHouse 26.9.1.1", "database": "fake", "import_limit": 0 })
    );

    for (statement, expected) in [
        (
            "SELECT 'framed'",
            "Code: 395. DB::Exception: boom framed. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO)",
        ),
        (
            "SELECT 'legacy'",
            "Code: 241. DB::Exception: boom legacy. (MEMORY_LIMIT_EXCEEDED)",
        ),
        (
            "SELECT 'failed'",
            "Code: 60. DB::Exception: Table fake.t doesn't exist. (UNKNOWN_TABLE)",
        ),
    ] {
        let err: String = execute(&state, "fake", None, statement, 100)
            .await
            .unwrap_err();
        assert_eq!(err, expected);
    }

    let err: String = execute(&state, "fake", None, "SELECT 'broken'", 100)
        .await
        .unwrap_err();
    println!("broken: {}", err);
    assert!(
        err.starts_with("ClickHouse stopped sending results: "),
        "{}",
        err
    );
}

const META_SQL: &[&str] = &[
    "CREATE TABLE {db}.meta (
        id UInt64,
        name String DEFAULT 'none' COMMENT 'the name',
        note Nullable(String),
        created DateTime MATERIALIZED now(),
        INDEX name_idx name TYPE bloom_filter GRANULARITY 1
    ) ENGINE = MergeTree ORDER BY (id, name) COMMENT 'table comment'",
    "INSERT INTO {db}.meta (id, name, note) SELECT number, toString(number), NULL FROM numbers(100)",
    "CREATE VIEW {db}.meta_view AS SELECT id FROM {db}.meta",
    "CREATE TABLE {db}.edits (
        id UInt32,
        name String,
        flag UInt8 DEFAULT 1,
        gone String,
        label Nullable(String)
    ) ENGINE = MergeTree ORDER BY id",
    "INSERT INTO {db}.edits (id, name, gone) VALUES (1, 'one', 'x'), (2, 'two', 'y')",
];

async fn structure(state: &State, scratch: &Scratch, object: &str) -> Value {
    call(
        state,
        "structure",
        json!({ "database": scratch.database, "schema": null, "object": object }),
    )
    .await
    .unwrap()
}

async fn alter(
    state: &State,
    scratch: &Scratch,
    object: &str,
    preview: bool,
    changes: Value,
) -> Result<Value, String> {
    call(
        state,
        "alter",
        json!({
            "database": scratch.database,
            "schema": null,
            "object": object,
            "preview": preview,
            "changes": changes,
        }),
    )
    .await
}

fn field(definition: &Value, name: &str) -> Value {
    definition["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|column| column["name"] == name)
        .cloned()
        .unwrap_or(Value::Null)
}

fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn structure_of_table_and_view() {
    with_scratch(META_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let table: Value = structure(&state, &scratch, "meta").await;
        assert_eq!(table["kind"], "table");
        assert_eq!(table["comment"], "table comment");
        assert_eq!(
            table["columns"],
            json!([
                { "name": "id", "type": "UInt64", "nullable": false, "default": null, "comment": null },
                { "name": "name", "type": "String", "nullable": false, "default": "'none'", "comment": "the name" },
                { "name": "note", "type": "Nullable(String)", "nullable": true, "default": null, "comment": null },
                { "name": "created", "type": "DateTime", "nullable": false, "default": "MATERIALIZED now()", "comment": null },
            ])
        );
        assert_eq!(table["primary_key"], json!(["id", "name"]));
        assert_eq!(
            table["indexes"],
            json!([
                { "name": "primary", "columns": ["id", "name"], "unique": false, "primary": true, "method": null, "condition": null },
                { "name": "name_idx", "columns": ["name"], "unique": false, "primary": false, "method": "bloom_filter", "condition": null },
            ])
        );
        for empty in ["foreign_keys", "checks", "triggers", "referenced_by"] {
            assert_eq!(table[empty], json!([]), "{}", empty);
        }
        let ddl: &str = table["ddl"].as_str().unwrap();
        println!("ddl: {}", ddl);
        assert!(ddl.starts_with("CREATE TABLE"), "{}", ddl);
        assert!(ddl.contains("INDEX name_idx name TYPE bloom_filter GRANULARITY 1"), "{}", ddl);
        assert!(ddl.contains("COMMENT 'table comment'"), "{}", ddl);
        assert!(ddl.ends_with(';'), "{}", ddl);
        println!("size: {}", table["size"]);
        assert!(table["size"]["data"].as_i64().unwrap() > 0);
        assert!(table["size"]["indexes"].as_i64().unwrap() > 0);
        assert!(
            table["size"]["total"].as_i64().unwrap()
                >= table["size"]["data"].as_i64().unwrap()
                    + table["size"]["indexes"].as_i64().unwrap()
        );
        assert_eq!(table["options"]["comments"], true);
        assert_eq!(table["options"]["actions"], json!([]));
        assert_eq!(
            table["options"]["sections"],
            json!(["columns", "indexes"])
        );
        assert_eq!(
            table["options"]["index_methods"],
            json!(["minmax", "set", "bloom_filter", "ngrambf_v1", "tokenbf_v1"])
        );
        assert!(
            table["options"]["types"]
                .as_array()
                .unwrap()
                .contains(&json!("LowCardinality(String)"))
        );

        let view: Value = structure(&state, &scratch, "meta_view").await;
        assert_eq!(view["kind"], "view");
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(view["indexes"], json!([]));
        assert_eq!(view["size"], Value::Null);
        assert!(view["ddl"].as_str().unwrap().starts_with("CREATE VIEW"));
    })
    .await;
}

#[tokio::test]
async fn alter_every_op() {
    with_scratch(META_SQL, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let changes: Value = json!([
            { "op": "add_column", "column": { "name": "extra", "type": "String", "nullable": true, "default": "'x'", "comment": "added" } },
            { "op": "add_column", "column": { "name": "tags", "type": "Array(String)", "nullable": true, "default": null, "comment": null } },
            { "op": "alter_column", "name": "name", "rename": "title", "type": "LowCardinality(String)", "nullable": null, "default": "'untitled'", "comment": "the title" },
            { "op": "alter_column", "name": "label", "rename": null, "type": null, "nullable": false, "default": "''", "comment": null },
            { "op": "alter_column", "name": "flag", "rename": null, "type": null, "nullable": null, "default": "", "comment": null },
            { "op": "drop_column", "name": "gone" },
            { "op": "set_comment", "comment": "edited table" },
            { "op": "add_index", "index": { "name": "title_idx", "columns": ["title"], "unique": false, "method": "bloom_filter", "condition": null } },
            { "op": "add_index", "index": { "name": "ngram_idx", "columns": ["lower(title)"], "unique": false, "method": "ngrambf_v1", "condition": null } },
        ]);
        let previewed: Value = alter(&state, &scratch, "edits", true, changes.clone())
            .await
            .unwrap();
        let statements: Vec<&str> = previewed["statements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|statement| statement.as_str().unwrap())
            .collect();
        println!("{}", statements.join("\n---\n"));
        assert_eq!(statements.len(), 3);
        assert!(statements[1].contains("RENAME COLUMN `name` TO `title`"));
        assert!(statements[0].contains("ADD COLUMN `extra` Nullable(String) DEFAULT 'x' COMMENT 'added'"));
        assert!(statements[0].contains("ADD COLUMN `tags` Array(String)"));
        assert!(statements[2].contains("MODIFY COLUMN `label` String DEFAULT ''"));
        assert!(statements[2].contains("TYPE ngrambf_v1(3, 256, 2, 0) GRANULARITY 1"));
        let untouched: Value = structure(&state, &scratch, "edits").await;
        assert_eq!(field(&untouched, "extra"), Value::Null);

        alter(&state, &scratch, "edits", false, changes).await.unwrap();
        let edited: Value = structure(&state, &scratch, "edits").await;
        assert_eq!(edited["comment"], "edited table");
        assert_eq!(
            field(&edited, "extra"),
            json!({ "name": "extra", "type": "Nullable(String)", "nullable": true, "default": "'x'", "comment": "added" })
        );
        assert_eq!(field(&edited, "tags")["type"], "Array(String)");
        assert_eq!(
            field(&edited, "title"),
            json!({ "name": "title", "type": "LowCardinality(String)", "nullable": false, "default": "'untitled'", "comment": "the title" })
        );
        assert_eq!(field(&edited, "name"), Value::Null);
        assert_eq!(field(&edited, "label")["type"], "String");
        assert_eq!(field(&edited, "label")["nullable"], false);
        assert_eq!(field(&edited, "flag")["default"], Value::Null);
        assert_eq!(field(&edited, "gone"), Value::Null);
        assert_eq!(names(&edited["indexes"]), vec!["primary", "ngram_idx", "title_idx"]);
        let ngram: &Value = &edited["indexes"][1];
        assert_eq!(ngram["columns"], json!(["lower(title)"]));
        assert_eq!(ngram["method"], "ngrambf_v1");

        alter(
            &state,
            &scratch,
            "edits",
            false,
            json!([
                { "op": "alter_column", "name": "label", "rename": null, "type": null, "nullable": true, "default": null, "comment": "" },
                { "op": "drop_index", "name": "ngram_idx" },
            ]),
        )
        .await
        .unwrap();
        let toggled: Value = structure(&state, &scratch, "edits").await;
        assert_eq!(field(&toggled, "label")["type"], "Nullable(String)");
        assert_eq!(names(&toggled["indexes"]), vec!["primary", "title_idx"]);

        for (change, expected) in [
            (json!({ "op": "set_primary_key", "columns": ["title"] }), "Change 1: ClickHouse can't change a table's primary key"),
            (json!({ "op": "drop_index", "name": "primary" }), "Change 1: ClickHouse can't change a table's primary key"),
            (json!({ "op": "add_foreign_key", "foreign_key": { "name": "fk", "columns": ["id"], "references": { "schema": null, "table": "meta", "columns": ["id"] }, "on_update": "no action", "on_delete": "cascade" } }), "Change 1: ClickHouse has no foreign keys"),
            (json!({ "op": "drop_foreign_key", "name": "fk" }), "Change 1: ClickHouse has no foreign keys"),
            (json!({ "op": "add_check", "check": { "name": "c", "expression": "id > 0" } }), "Change 1: ClickHouse check constraints aren't supported"),
            (json!({ "op": "drop_trigger", "name": "t" }), "Change 1: ClickHouse has no triggers"),
            (json!({ "op": "add_index", "index": { "name": "u", "columns": ["id"], "unique": true, "method": null, "condition": null } }), "Change 1: ClickHouse indexes can't be unique"),
            (json!({ "op": "add_column", "column": { "name": "bad", "type": "String; DROP TABLE meta", "nullable": false, "default": null, "comment": null } }), "Change 1: Invalid type: String; DROP TABLE meta"),
        ] {
            let err: String = alter(&state, &scratch, "edits", false, json!([change]))
                .await
                .unwrap_err();
            assert_eq!(err, expected);
        }

        let err: String = alter(
            &state,
            &scratch,
            "edits",
            false,
            json!([
                { "op": "add_column", "column": { "name": "z", "type": "UInt8", "nullable": false, "default": null, "comment": null } },
                { "op": "alter_column", "name": "title", "rename": "heading", "type": null, "nullable": null, "default": null, "comment": null },
                { "op": "alter_column", "name": "z", "rename": null, "type": "NotAType", "nullable": null, "default": null, "comment": null },
            ]),
        )
        .await
        .unwrap_err();
        println!("partial: {}", err);
        assert!(err.starts_with("Change 3: Code: 50."), "{}", err);
        assert!(err.ends_with("(changes 1, 2 already applied)"), "{}", err);
        let partial: Value = structure(&state, &scratch, "edits").await;
        assert_eq!(field(&partial, "z")["type"], "UInt8");
        assert_eq!(field(&partial, "heading")["type"], "LowCardinality(String)");

        let truncated: Value = alter(&state, &scratch, "edits", false, json!([{ "op": "truncate_table" }]))
            .await
            .unwrap();
        assert_eq!(
            truncated["statements"],
            json!([format!("TRUNCATE TABLE `{}`.`edits`", scratch.database)])
        );
        let empty: Value = call(&state, "browse", browse(&scratch, "edits", json!({})))
            .await
            .unwrap();
        assert_eq!(empty["rows"], json!([]));

        let created: Value = alter(
            &state,
            &scratch,
            "fresh",
            false,
            json!([{
                "op": "create_table",
                "columns": [
                    { "name": "id", "type": "INTEGER", "nullable": false, "default": null, "comment": null },
                    { "name": "body", "type": "String", "nullable": true, "default": null, "comment": "text" },
                ],
                "primary_key": ["id"],
            }]),
        )
        .await
        .unwrap();
        println!("{}", created["statements"][0].as_str().unwrap());
        let fresh: Value = structure(&state, &scratch, "fresh").await;
        assert_eq!(fresh["primary_key"], json!(["id"]));
        assert_eq!(field(&fresh, "body")["type"], "Nullable(String)");
        assert_eq!(field(&fresh, "body")["comment"], "text");

        alter(
            &state,
            &scratch,
            "keyless",
            false,
            json!([{ "op": "create_table", "columns": [{ "name": "x", "type": "UInt8", "nullable": false, "default": null, "comment": null }], "primary_key": [] }]),
        )
        .await
        .unwrap();
        assert_eq!(structure(&state, &scratch, "keyless").await["primary_key"], json!([]));

        let err: String = alter(
            &state,
            &scratch,
            "fresh",
            false,
            json!([{ "op": "drop_table" }, { "op": "truncate_table" }]),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "drop_table must be the only change");

        alter(&state, &scratch, "fresh", false, json!([{ "op": "drop_table" }]))
            .await
            .unwrap();
        let err: String = call(
            &state,
            "structure",
            json!({ "database": scratch.database, "schema": null, "object": "fresh" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, format!("No such table: {}.fresh", scratch.database));
    })
    .await;
}

#[tokio::test]
async fn read_only() {
    with_scratch(META_SQL, |server, scratch| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, mode(&server));
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let database: &str = &scratch.database;

        let page: Value = call(&state, "browse", browse(&scratch, "meta", json!({ "limit": 5 })))
            .await
            .unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 5);
        let selected: Value = execute(&state, database, Some("ro"), "SELECT count() FROM meta", 10)
            .await
            .unwrap();
        assert_eq!(selected["rows"], json!([["100"]]));
        let shown: Value = execute(&state, database, Some("ro"), "SHOW TABLES", 10)
            .await
            .unwrap();
        assert!(!shown["rows"].as_array().unwrap().is_empty());
        execute(&state, database, Some("ro"), "SET max_threads = 2", 10)
            .await
            .unwrap();
        call(&state, "structure", json!({ "database": database, "schema": null, "object": "meta" }))
            .await
            .unwrap();

        for statement in [
            "INSERT INTO meta (id) VALUES (999)",
            "CREATE TABLE nope (x UInt8) ENGINE = Memory",
            "DROP TABLE meta",
            "ALTER TABLE meta DELETE WHERE 1",
        ] {
            let err: String = execute(&state, database, Some("ro"), statement, 10)
                .await
                .unwrap_err();
            println!("read-only {}: {}", statement, err);
            assert!(err.starts_with("Code: 164."), "{}: {}", statement, err);
        }

        execute(
            &state,
            database,
            Some("ro"),
            "CREATE TEMPORARY TABLE tmp (x UInt8)",
            10,
        )
        .await
        .expect("ClickHouse allows session temporary tables in read-only mode");

        let change: Value = json!([{ "op": "drop_column", "name": "note" }]);
        let err: String = alter(&state, &scratch, "meta", false, change.clone())
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let previewed: Value = alter(&state, &scratch, "meta", true, change).await.unwrap();
        assert_eq!(
            previewed["statements"],
            json!([format!("ALTER TABLE `{}`.`meta`\n    DROP COLUMN `note`", database)])
        );

        let err: String = call(
            &state,
            "apply",
            json!({ "database": database, "schema": null, "object": "meta", "preview": true, "changes": [] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "ClickHouse row editing isn't supported");

        let after: String = admin(
            &server,
            &format!("SELECT count() FROM `{}`.meta", database),
        )
        .await
        .unwrap();
        assert_eq!(after.trim(), "100");
    })
    .await;
}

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

#[tokio::test]
async fn explain_statements() {
    with_scratch(SETUP_SQL, |server, scratch| async move {
        fill_items(&server, &scratch).await;
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;

        let plan: Value = explain(
            &state,
            db,
            Some("a"),
            "SELECT name, count() FROM items WHERE id > 20 GROUP BY name ORDER BY name -- last",
            false,
        )
        .await
        .unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        let read: &Value = nodes
            .iter()
            .find(|node| node["title"] == "ReadFromMergeTree")
            .unwrap();
        assert_eq!(read["target"], format!("{}.items", db));
        assert!(
            read["details"]
                .as_array()
                .unwrap()
                .iter()
                .any(|detail| detail["label"] == "PrimaryKey Index")
        );
        assert!(nodes.iter().any(|node| node["title"] == "Aggregating"));

        execute(
            &state,
            db,
            Some("a"),
            "CREATE TEMPORARY TABLE kept (id UInt8)",
            1,
        )
        .await
        .unwrap();
        explain(&state, db, Some("a"), "SELECT * FROM kept", false)
            .await
            .unwrap();

        let err: String = explain(&state, db, None, "SELECT * FROM nope", false)
            .await
            .unwrap_err();
        assert!(err.starts_with("Code: 60."), "{}", err);
        for (statement, expected) in [
            ("INSERT INTO items SELECT * FROM items", "Code: 80."),
            ("SELECT 1; SELECT 2", "Code: 62."),
            ("DROP TABLE items", "Code: 62."),
        ] {
            let err: String = explain(&state, db, None, statement, false)
                .await
                .unwrap_err();
            assert!(err.starts_with(expected), "{}", err);
        }
        let left: Value = execute(&state, db, None, "SELECT count() FROM items", 1)
            .await
            .unwrap();
        assert_eq!(left["rows"], json!([["25"]]));
        let err: String = explain(&state, db, None, "SELECT 1", true)
            .await
            .unwrap_err();
        assert_eq!(err, "ClickHouse can't analyze statements");
        let err: String = explain(&state, db, None, "EXPLAIN SELECT 1", false)
            .await
            .unwrap_err();
        assert_eq!(err, "Remove EXPLAIN from the start of the statement first");
    })
    .await;
}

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
        "object": object,
        "columns": columns,
        "rows": rows,
    });
    for (key, value) in extra.as_object().expect("object") {
        params[key] = value.clone();
    }

    call(state, "import", params).await
}

fn import_default(columns: &Value) -> Value {
    match columns[1].as_str().unwrap() {
        "stamp" => json!(["1", "2026-11-10 10:00:12"]),
        "day" => json!(["1", "2026-11-10"]),
        "flag" => json!(["1", "true"]),
        "mood" => json!(["1", "happy"]),
        _ => json!(["1", "1.5"]),
    }
}

#[tokio::test]
async fn import_rows() {
    let setup: Vec<&str> = [&TYPES_SQL[..1], SETUP_SQL].concat();
    with_scratch(&setup, |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let columns: Value = json!([
            "id", "big", "huge", "ratio", "price", "flag", "note", "label", "fixed", "uid", "day",
            "stamp", "precise", "tags", "attrs", "pair", "doc", "mood", "address"
        ]);
        let first: Value = json!([
            "1",
            "-9007199254740993",
            "115792089237316195423570985008687907853269984665640564039457584007913129639935",
            "1.5",
            "12.5",
            "true",
            null,
            "l\"c\n",
            "abc",
            "0f66e2da-a90f-4542-be55-4ceaa8118ad5",
            "2026-11-10",
            "2026-11-10T10:00:12Z",
            "2026-11-10 10:00:12.345",
            "[\"a\", \"b\\\"c\"]",
            "{\"k\": 1}",
            "[7, \"x\"]",
            "{\"a\": {\"b\": 1}}",
            "it's",
            "1.2.3.4"
        ]);
        let imported: Value = import(
            &state,
            &scratch,
            "types",
            columns.clone(),
            json!([first]),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(imported, json!({ "inserted": 1 }));
        let page: Value = call(&state, "browse", browse(&scratch, "types", json!({})))
            .await
            .unwrap();
        assert_eq!(column(&page, 0, "big"), "-9007199254740993");
        assert_eq!(column(&page, 0, "price"), "12.5");
        assert_eq!(column(&page, 0, "flag"), "true");
        assert_eq!(column(&page, 0, "note"), Value::Null);
        assert_eq!(column(&page, 0, "label"), "l\"c\n");
        assert_eq!(column(&page, 0, "precise"), "2026-11-10 10:00:12.345");
        assert_eq!(column(&page, 0, "tags"), "[\"a\",\"b\\\"c\"]");
        assert_eq!(column(&page, 0, "attrs"), "{\"k\":1}");
        assert_eq!(column(&page, 0, "doc"), "{\"a\":{\"b\":1}}");
        assert_eq!(column(&page, 0, "mood"), "it's");
        assert_eq!(column(&page, 0, "address"), "1.2.3.4");
        assert_eq!(column(&page, 0, "counted"), "7");

        for (columns, rows, expected) in [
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
                json!([["3", "x"], ["", "y"]]),
                "Row 2: Invalid UInt32 for id: ",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], ["4.5", "y"], ["5", "z"]]),
                "Row 2: Invalid UInt32 for id: 4.5",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], ["-4", "y"]]),
                "Row 2: Invalid UInt32 for id: -4",
            ),
            (
                json!(["id", "name"]),
                json!([["4294967295", "x"], ["4294967296", "y"]]),
                "Row 2: Invalid UInt32 for id: 4294967296",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], [null, "y"]]),
                "Row 2: id can't be NULL",
            ),
        ] {
            let err: String = import(&state, &scratch, "items", columns, rows, json!({}))
                .await
                .unwrap_err();
            assert_eq!(err, expected);
        }
        for (columns, bad) in [
            (json!(["id", "ratio"]), json!(["2", "x"])),
            (json!(["id", "price"]), json!(["2", "1.2.3"])),
            (json!(["id", "stamp"]), json!(["2", "soon"])),
            (json!(["id", "day"]), json!(["2", ""])),
            (json!(["id", "flag"]), json!(["2", "maybe"])),
            (json!(["id", "mood"]), json!(["2", "angry"])),
        ] {
            let good: Value = import_default(&columns);
            let failed: Result<Value, String> = import(
                &state,
                &scratch,
                "types",
                columns,
                json!([good, good, bad]),
                json!({}),
            )
            .await;
            let err: String = match failed {
                Ok(failed) => {
                    assert_eq!(failed["inserted"], Value::Null);

                    failed["error"].as_str().unwrap().to_string()
                }
                Err(err) => err,
            };
            assert!(err.starts_with("Row 3: "), "{}", err);
        }
        import(
            &state,
            &scratch,
            "types",
            json!(["id", "big"]),
            json!([["255", "-9223372036854775808"]]),
            json!({}),
        )
        .await
        .unwrap();
        let err: String = import(
            &state,
            &scratch,
            "items",
            json!(["id"]),
            json!([["3"]]),
            json!({ "transaction": "t" }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            "This database can't keep a transaction open between imports"
        );
        let left: Value = execute(&state, &scratch.database, None, "SELECT * FROM items", 10)
            .await
            .unwrap();
        assert_eq!(left["rows"], json!([]));

        let many: Value = (1..=5000)
            .map(|id| json!([id.to_string(), format!("name {}", id)]))
            .collect();
        let started: std::time::Instant = std::time::Instant::now();
        let imported: Value = import(
            &state,
            &scratch,
            "items",
            json!(["id", "name"]),
            many,
            json!({}),
        )
        .await
        .unwrap();
        println!("clickhouse imported 5000 rows in {:?}", started.elapsed());
        assert_eq!(imported, json!({ "inserted": 5000 }));

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, mode(&server));
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        let err: String = import(
            &read_only,
            &scratch,
            "items",
            json!(["id"]),
            json!([["9"]]),
            json!({}),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        explain(
            &read_only,
            &scratch.database,
            None,
            "SELECT * FROM items",
            false,
        )
        .await
        .unwrap();
    })
    .await;
}

const SOURCE_SQL: &[&str] = &[
    "CREATE TABLE {db}.src (id UInt32, name String, INDEX src_name name TYPE bloom_filter GRANULARITY 1) \
     ENGINE = MergeTree ORDER BY id",
    "INSERT INTO {db}.src VALUES (1, 'a'), (2, 'b')",
    "CREATE VIEW {db}.src_view AS SELECT id, name FROM {db}.src WHERE id > 0",
    "CREATE MATERIALIZED VIEW {db}.src_mv ENGINE = MergeTree ORDER BY id AS SELECT id FROM {db}.src",
];

async fn definition(
    state: &State,
    scratch: &Scratch,
    object: &str,
    kind: &str,
) -> Result<String, String> {
    let result: Value = call(
        state,
        "definition",
        json!({ "database": scratch.database, "schema": null, "object": object, "kind": kind, "signature": null }),
    )
    .await?;

    Ok(result["ddl"].as_str().expect("ddl").to_string())
}

fn listed(objects: &Value, name: &str) -> Option<Value> {
    objects
        .as_array()
        .unwrap()
        .iter()
        .find(|object| object["name"] == name)
        .cloned()
}

#[tokio::test]
async fn objects_and_definitions() {
    with_scratch(SOURCE_SQL, |server, scratch| async move {
        let function: String = format!("rc_{}_plus", &random()[..12]);
        admin(
            &server,
            &format!("CREATE FUNCTION {function} AS (a, b) -> a + b"),
        )
        .await
        .expect("create function");
        let body = {
            let server: Arc<Server> = Arc::clone(&server);
            let scratch: Arc<Scratch> = Arc::clone(&scratch);
            let function: String = function.clone();
            tokio::spawn(async move {
                let state: State = connected(&server, &scratch).await;
                let db: &str = &scratch.database;
                let objects: Value =
                    call(&state, "objects", json!({ "database": db, "schema": null }))
                        .await
                        .unwrap();
                let ours: Vec<Value> = objects
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|object| {
                        object["kind"] != "function"
                            && !object["name"].as_str().unwrap().starts_with(".inner")
                    })
                    .cloned()
                    .collect();
                assert_eq!(
                    ours,
                    vec![
                        json!({ "name": "src", "kind": "table" }),
                        json!({ "name": "src_view", "kind": "view" }),
                        json!({ "name": "src_mv", "kind": "materialized_view" }),
                    ]
                );
                assert_eq!(
                    listed(&objects, &function),
                    Some(json!({ "name": function, "kind": "function", "signature": "a, b" }))
                );

                let view: String = definition(&state, &scratch, "src_view", "view")
                    .await
                    .unwrap();
                assert!(
                    view.starts_with(&format!("CREATE OR REPLACE VIEW {db}.src_view")),
                    "{view}"
                );
                execute(&state, db, None, &view, 10).await.unwrap();
                assert_eq!(
                    definition(&state, &scratch, "src_view", "view")
                        .await
                        .unwrap(),
                    view
                );

                let udf: String = definition(&state, &scratch, &function, "function")
                    .await
                    .unwrap();
                assert!(
                    udf.starts_with(&format!("CREATE OR REPLACE FUNCTION {function} AS")),
                    "{udf}"
                );
                execute(&state, db, None, &udf, 10).await.unwrap();
                assert_eq!(
                    definition(&state, &scratch, &function, "function")
                        .await
                        .unwrap(),
                    udf
                );

                let mv: String = definition(&state, &scratch, "src_mv", "materialized_view")
                    .await
                    .unwrap();
                assert!(
                    mv.starts_with(&format!("CREATE MATERIALIZED VIEW {db}.src_mv")),
                    "{mv}"
                );
                execute(&state, db, None, &format!("DROP VIEW {db}.src_mv SYNC"), 10)
                    .await
                    .unwrap();
                execute(&state, db, None, &mv, 10).await.unwrap();
                assert_eq!(
                    definition(&state, &scratch, "src_mv", "materialized_view")
                        .await
                        .unwrap(),
                    mv
                );

                let err: String = definition(&state, &scratch, "src", "view")
                    .await
                    .unwrap_err();
                assert_eq!(err, format!("No such view: {db}.src"));
                let err: String = definition(&state, &scratch, "src", "sequence")
                    .await
                    .unwrap_err();
                assert_eq!(err, "ClickHouse has no sequence to show");
                let table: String = definition(&state, &scratch, "src", "table").await.unwrap();
                assert!(
                    table.starts_with(&format!("CREATE TABLE {db}.src")),
                    "{table}"
                );
            })
            .await
        };
        admin(&server, &format!("DROP FUNCTION IF EXISTS {function}"))
            .await
            .expect("drop function");
        if let Err(err) = body {
            std::panic::resume_unwind(err.into_panic());
        }
    })
    .await;
}

#[tokio::test]
async fn alter_rename_and_copy() {
    with_scratch(&SOURCE_SQL[..2], |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: String = format!("`{}`", scratch.database);
        let rename: Value = json!([{ "op": "rename_table", "name": "moved" }]);

        let preview: Value = alter(&state, &scratch, "src", true, rename.clone())
            .await
            .unwrap();
        assert_eq!(
            preview["statements"],
            json!([format!("RENAME TABLE {db}.`src` TO {db}.`moved`")])
        );
        structure(&state, &scratch, "src").await;
        alter(&state, &scratch, "src", false, rename).await.unwrap();
        let original: Value = structure(&state, &scratch, "moved").await;

        let empty: Value = alter(
            &state,
            &scratch,
            "moved",
            false,
            json!([{ "op": "copy_table", "name": "empty", "data": false }]),
        )
        .await
        .unwrap();
        assert_eq!(
            empty["statements"],
            json!([format!("CREATE TABLE {db}.`empty` AS {db}.`moved`")])
        );
        let copy: Value = structure(&state, &scratch, "empty").await;
        assert_eq!(copy["columns"], original["columns"]);
        assert_eq!(copy["indexes"], original["indexes"]);
        let page: Value = call(&state, "browse", browse(&scratch, "empty", json!({})))
            .await
            .unwrap();
        assert_eq!(page["rows"], json!([]));

        let full: Value = alter(
            &state,
            &scratch,
            "moved",
            false,
            json!([{ "op": "copy_table", "name": "full", "data": true }]),
        )
        .await
        .unwrap();
        assert_eq!(
            full["statements"],
            json!([
                format!("CREATE TABLE {db}.`full` AS {db}.`moved`"),
                format!("INSERT INTO {db}.`full` SELECT * FROM {db}.`moved`"),
            ])
        );
        let page: Value = call(
            &state,
            "browse",
            browse(
                &scratch,
                "full",
                json!({ "sort": [{ "column": "id", "descending": false }] }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(page["rows"], json!([["1", "a"], ["2", "b"]]));

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &scratch.database, mode(&server));
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        let copy: Value = json!([{ "op": "copy_table", "name": "other", "data": true }]);
        let err: String = alter(&read_only, &scratch, "moved", false, copy.clone())
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let preview: Value = alter(&read_only, &scratch, "moved", true, copy)
            .await
            .unwrap();
        assert_eq!(preview["statements"].as_array().unwrap().len(), 2);
    })
    .await;
}

const CLOSED: &str = "This result is closed. Run the statement again.";
const ENDLESS_SQL: &str = "SELECT number + 1 AS n FROM system.numbers";

fn series(last: u32) -> String {
    format!(
        "SELECT number + 1 AS n, concat('row ', toString(number + 1)) AS label \
         FROM numbers({last}) ORDER BY n"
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

async fn selects(state: &State, database: &str, session: Option<&str>, number: &str) {
    let result: Value = execute(state, database, session, &format!("SELECT {}", number), 10)
        .await
        .unwrap();
    assert_eq!(result["rows"], json!([[number]]));
}

#[tokio::test]
async fn fetch_pages() {
    with_scratch(&[], |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;

        for session in [Some("k"), None] {
            let id: String = random();
            let first: Value = kept(&state, db, session, &id, &series(2500), 1000)
                .await
                .unwrap();
            assert_eq!(first["more"], true);
            assert_eq!(first["truncated"], true);
            assert_eq!(first["columns"][0]["name"], "n");
            assert_eq!(numbers(&first), (1..=1000).collect::<Vec<u32>>());
            let second: Value = fetch(&state, &id, 1000).await.unwrap();
            assert_eq!(second["more"], true);
            assert_eq!(numbers(&second), (1001..=2000).collect::<Vec<u32>>());
            let last: Value = fetch(&state, &id, 1000).await.unwrap();
            assert_eq!(last["more"], false);
            assert_eq!(numbers(&last), (2001..=2500).collect::<Vec<u32>>());
            assert_eq!(last["rows"][499], json!(["2500", "row 2500"]));
            assert_eq!(fetch(&state, &id, 1000).await.unwrap_err(), CLOSED);
            selects(&state, db, session, "1").await;
        }

        let exact: Value = kept(&state, db, Some("k"), "exact", &series(1000), 1000)
            .await
            .unwrap();
        assert_eq!(exact["more"], false);
        assert_eq!(exact["truncated"], false);
        assert_eq!(fetch(&state, "exact", 10).await.unwrap_err(), CLOSED);

        let unkept: Value = execute(&state, db, Some("k"), &series(2500), 1000)
            .await
            .unwrap();
        assert_eq!(unkept["more"], false);
        assert_eq!(unkept["truncated"], true);

        let small: Value = kept(&state, db, Some("k"), "small", &series(2500), 7)
            .await
            .unwrap();
        assert_eq!(small["more"], true);
        let page: Value = fetch(&state, "small", 3).await.unwrap();
        assert_eq!(numbers(&page), vec![8, 9, 10]);
        let rest: Value = fetch(&state, "small", 100_000).await.unwrap();
        assert_eq!(rest["more"], false);
        assert_eq!(numbers(&rest), (11..=2500).collect::<Vec<u32>>());

        let limited: Value = execute(
            &state,
            db,
            Some("k"),
            "SELECT 0 AS zero FROM numbers(100001)",
            100_000,
        )
        .await
        .unwrap();
        assert_eq!(limited["rows"].as_array().unwrap().len(), 100_000);
        assert_eq!(limited["rows"][99_999], json!(["0"]));
        assert_eq!(limited["truncated"], true);
        let err: String = execute(&state, db, Some("k"), "SELECT 1", 100_001)
            .await
            .unwrap_err();
        assert_eq!(err, "limit must be between 1 and 100000");
    })
    .await;
}

#[tokio::test]
async fn fetch_releases() {
    with_scratch(&[], |server, scratch| async move {
        let state: State = connected(&server, &scratch).await;
        let db: &str = &scratch.database;

        let closing: String = random();
        kept(&state, db, Some("k"), &closing, ENDLESS_SQL, 10)
            .await
            .unwrap();
        assert_eq!(running(&server, &closing).await, "1");
        let closed: Value = call(&state, "close_result", json!({ "query_id": closing }))
            .await
            .unwrap();
        assert_eq!(closed, json!({}));
        assert_eq!(running(&server, &closing).await, "0");
        assert_eq!(fetch(&state, &closing, 10).await.unwrap_err(), CLOSED);
        let unknown: Value = call(&state, "close_result", json!({ "query_id": "nothing" }))
            .await
            .unwrap();
        assert_eq!(unknown, json!({}));
        selects(&state, db, Some("k"), "1").await;

        let replaced: String = random();
        let other: String = random();
        kept(&state, db, Some("k"), &replaced, ENDLESS_SQL, 10)
            .await
            .unwrap();
        kept(&state, db, Some("o"), &other, ENDLESS_SQL, 10)
            .await
            .unwrap();
        selects(&state, db, Some("k"), "2").await;
        assert_eq!(running(&server, &replaced).await, "0");
        assert_eq!(fetch(&state, &replaced, 10).await.unwrap_err(), CLOSED);
        let page: Value = fetch(&state, &other, 10).await.unwrap();
        assert_eq!(numbers(&page), (11..=20).collect::<Vec<u32>>());

        let explained: String = random();
        kept(&state, db, Some("k"), &explained, ENDLESS_SQL, 10)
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
        assert_eq!(fetch(&state, &explained, 10).await.unwrap_err(), CLOSED);

        let ending: String = random();
        kept(&state, db, Some("k"), &ending, ENDLESS_SQL, 10)
            .await
            .unwrap();
        call(&state, "end_session", json!({ "session": "k" }))
            .await
            .unwrap();
        assert_eq!(fetch(&state, &ending, 10).await.unwrap_err(), CLOSED);
        assert_eq!(running(&server, &ending).await, "0");
        selects(&state, db, Some("k"), "3").await;

        let cancelled: String = random();
        kept(&state, db, Some("k"), &cancelled, ENDLESS_SQL, 10)
            .await
            .unwrap();
        call(&state, "cancel", json!({ "query_id": cancelled }))
            .await
            .unwrap();
        assert_eq!(fetch(&state, &cancelled, 10).await.unwrap_err(), CLOSED);
        assert_eq!(running(&server, &cancelled).await, "0");
        selects(&state, db, Some("k"), "4").await;
        selects(&state, db, Some("o"), "5").await;
        assert_eq!(fetch(&state, &other, 10).await.unwrap_err(), CLOSED);
        assert_eq!(running(&server, &other).await, "0");
    })
    .await;
}
