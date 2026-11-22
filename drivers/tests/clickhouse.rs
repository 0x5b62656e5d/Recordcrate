use drivers::engines::clickhouse;
use drivers::handler::{self, State};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};

const SERVER_NAME: &str = "db.example.test";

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
            ("items_mv", "view"),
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
