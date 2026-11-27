use drivers::handler::{self, State};
use redis::aio::MultiplexedConnection;
use redis::{
    AsyncCommands, AsyncConnectionConfig, Client, ConnectionAddr, ConnectionInfo,
    IntoConnectionInfo,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::Duration;

const PAGED_KEYS: usize = 23;

struct Server {
    database: i64,
    host: String,
    password: Option<String>,
    port: u16,
    url: String,
    user: Option<String>,
}

fn server() -> Option<Server> {
    dotenv::dotenv().ok();
    let url: String = match std::env::var("REDIS_URL") {
        Ok(url) => url,
        Err(_) => {
            println!("skipping: REDIS_URL is not set");

            return None;
        }
    };

    let info: ConnectionInfo = url
        .as_str()
        .into_connection_info()
        .expect("REDIS_URL is not a valid URL");
    let (host, port) = match info.addr() {
        ConnectionAddr::Tcp(host, port) => (host.clone(), *port),
        _ => panic!("REDIS_URL needs a plain TCP address"),
    };
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1",
        "refusing to test against a local server"
    );

    Some(Server {
        database: info.redis_settings().db(),
        host,
        password: info.redis_settings().password().map(str::to_string),
        port,
        user: info.redis_settings().username().map(str::to_string),
        url,
    })
}

fn connect_params(server: &Server, mode: &str) -> Value {
    json!({
        "engine": "redis",
        "host": server.host,
        "port": server.port,
        "user": server.user,
        "password": server.password,
        "database": format!("db{}", server.database),
        "path": null,
        "tls": { "mode": mode, "ca_file": null, "cert_file": null, "key_file": null },
    })
}

async fn call(state: &State, method: &str, params: Value) -> Result<Value, String> {
    match handler::handle(Arc::clone(state), method.to_string(), Some(params)).await {
        Some(Ok(value)) => Ok(value),
        Some(Err(err)) => Err(err.to_string()),
        None => panic!("unknown method {}", method),
    }
}

fn browse(database: &str, filter: Option<&str>, limit: usize, page: Value) -> Value {
    json!({
        "database": database,
        "schema": null,
        "object": null,
        "sort": [],
        "filter": filter,
        "limit": limit,
        "page": page,
    })
}

async fn cleanup(connection: &mut MultiplexedConnection, prefix: &str) {
    let pattern: String = format!("{}*", prefix);
    let mut cursor: u64 = 0;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(&pattern)
            .arg("COUNT")
            .arg(1000)
            .query_async(connection)
            .await
            .expect("scan for cleanup");
        if !keys.is_empty() {
            let _: () = connection.del(keys).await.expect("delete test keys");
        }
        cursor = next;
        if cursor == 0 {
            break;
        }
    }
}

async fn with_keys<F, Fut>(server: Server, body: F)
where
    F: FnOnce(Arc<Server>, String) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let prefix: String = format!(
        "recordcrate-test:{:016x}:",
        RandomState::new().build_hasher().finish()
    );
    let client: Client = Client::open(server.url.as_str()).expect("client");
    let config: AsyncConnectionConfig =
        AsyncConnectionConfig::new().set_connection_timeout(Some(Duration::from_secs(15)));
    let mut connection: MultiplexedConnection = client
        .get_multiplexed_async_connection_with_config(&config)
        .await
        .expect("setup connection");

    let outcome = tokio::spawn({
        let mut connection: MultiplexedConnection = connection.clone();
        let prefix: String = prefix.clone();
        let server: Arc<Server> = Arc::new(server);
        async move {
            let mut pipe = redis::pipe();
            pipe.set(format!("{prefix}string"), "hello")
                .set(format!("{prefix}long"), "x".repeat(500))
                .rpush(format!("{prefix}list"), (1..=10).collect::<Vec<i32>>())
                .hset_multiple(format!("{prefix}hash"), &[("a", "1")])
                .sadd(format!("{prefix}set"), "only")
                .zadd(format!("{prefix}zset"), "low", 1)
                .zadd(format!("{prefix}zset"), "high", 2.5)
                .set_ex(format!("{prefix}expiring"), "soon", 1000)
                .cmd("XADD")
                .arg(format!("{prefix}stream"))
                .arg("*")
                .arg("field")
                .arg("value");
            for index in 0..PAGED_KEYS {
                pipe.set(format!("{prefix}page:{index:02}"), index);
            }
            let _: () = pipe.query_async(&mut connection).await.expect("setup keys");

            body(server, prefix).await
        }
    })
    .await;

    cleanup(&mut connection, &prefix).await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

#[tokio::test]
async fn not_connected() {
    let state: State = State::default();
    let err: String = call(&state, "browse", browse("db0", None, 10, Value::Null))
        .await
        .unwrap_err();
    assert_eq!(err, "Not connected");
}

#[tokio::test]
async fn catalog() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, _prefix| async move {
        let state: State = State::default();
        let result: Value = call(&state, "connect", connect_params(&server, "disable"))
            .await
            .expect("connect");
        assert!(result["server"].as_str().unwrap().starts_with("Redis "));
        assert_eq!(result["database"], format!("db{}", server.database));

        let databases: Value = call(&state, "databases", json!({})).await.unwrap();
        let databases: &Vec<Value> = databases.as_array().unwrap();
        assert_eq!(databases[0], json!({ "name": "db0" }));
        assert!(databases.contains(&json!({ "name": format!("db{}", server.database) })));

        let objects: Value = call(
            &state,
            "objects",
            json!({ "database": "db0", "schema": null }),
        )
        .await
        .unwrap();
        assert_eq!(objects, json!([]));

        let err: String = call(&state, "schemas", json!({ "database": "db0" }))
            .await
            .unwrap_err();
        assert_eq!(err, "Redis has no schemas");
    })
    .await;
}

#[tokio::test]
async fn paging() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, prefix| async move {
        let state: State = State::default();
        call(&state, "connect", connect_params(&server, "disable"))
            .await
            .expect("connect");
        let database: String = format!("db{}", server.database);
        let filter: String = format!("{prefix}page:*");

        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut page: Value = Value::Null;
        let mut pages: usize = 0;
        loop {
            let result: Value = call(&state, "browse", browse(&database, Some(&filter), 5, page))
                .await
                .unwrap();
            let rows: &Vec<Value> = result["rows"].as_array().unwrap();
            assert_eq!(result["total"], Value::Null);
            for row in rows {
                seen.insert(row[0].as_str().unwrap().to_string());
                assert_eq!(row[1], "string");
            }
            pages += 1;
            assert!(pages < 100, "paging never ended");
            page = result["next_page"].clone();
            if page.is_null() {
                break;
            }
        }
        assert_eq!(seen.len(), PAGED_KEYS);
        assert!(pages > 1);

        let unfiltered: Value = call(&state, "browse", browse(&database, None, 1, Value::Null))
            .await
            .unwrap();
        assert_eq!(unfiltered["total"]["exact"], true);
        assert!(unfiltered["total"]["count"].as_i64().unwrap() >= 31);

        let err: String = call(
            &state,
            "browse",
            json!({
                "database": database,
                "schema": null,
                "object": null,
                "sort": [{ "column": "key", "descending": false }],
                "filter": null,
                "limit": 10,
                "page": null,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Redis keys can't be sorted");

        let err: String = call(&state, "browse", browse(&database, None, 10, json!("nope")))
            .await
            .unwrap_err();
        assert_eq!(err, "Invalid page: nope");
    })
    .await;
}

#[tokio::test]
async fn previews() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, prefix| async move {
        let state: State = State::default();
        call(&state, "connect", connect_params(&server, "disable"))
            .await
            .expect("connect");
        let database: String = format!("db{}", server.database);
        let filter: String = format!("{prefix}*");

        let mut rows: Vec<Value> = Vec::new();
        let mut page: Value = Value::Null;
        loop {
            let result: Value = call(
                &state,
                "browse",
                browse(&database, Some(&filter), 100, page),
            )
            .await
            .unwrap();
            assert_eq!(
                result["columns"],
                json!([
                    { "name": "key", "type": "text", "kind": "text" },
                    { "name": "type", "type": "text", "kind": "text" },
                    { "name": "ttl", "type": "integer", "kind": "integer" },
                    { "name": "value", "type": "text", "kind": "text" },
                ])
            );
            rows.extend(result["rows"].as_array().unwrap().iter().cloned());
            page = result["next_page"].clone();
            if page.is_null() {
                break;
            }
        }
        assert_eq!(rows.len(), PAGED_KEYS + 8);

        let row = |name: &str| -> Value {
            rows.iter()
                .find(|row| row[0] == format!("{prefix}{name}"))
                .unwrap_or_else(|| panic!("missing {}", name))
                .clone()
        };
        assert_eq!(
            row("string"),
            json!([format!("{prefix}string"), "string", null, "hello"])
        );
        let long: Value = row("long");
        assert_eq!(long[3], format!("{}…", "x".repeat(200)));
        assert_eq!(row("list")[3], "1, 2, 3, 4, 5, …");
        assert_eq!(row("hash")[3], "a=1");
        assert_eq!(row("set")[3], "only");
        assert_eq!(row("zset")[3], "low (1), high (2.5)");
        assert_eq!(row("stream")[1], "stream");
        assert_eq!(row("stream")[3], "stream");
        let ttl: i64 = row("expiring")[2].as_str().unwrap().parse().unwrap();
        assert!(ttl > 900 && ttl <= 1000);

        let other: Value = call(
            &state,
            "browse",
            browse("db1", Some(&filter), 10, Value::Null),
        )
        .await
        .unwrap();
        assert_eq!(other["rows"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn tls_modes() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = State::default();
    let preferred: Result<Value, String> =
        call(&state, "connect", connect_params(&server, "prefer")).await;
    assert!(preferred.is_ok(), "prefer failed: {:?}", preferred);

    let required: Result<Value, String> =
        call(&state, "connect", connect_params(&server, "require")).await;
    println!(
        "require: {:?}",
        required.map(|result| result["server"].clone())
    );
}

#[tokio::test]
async fn tunnelled_verify_full() {
    let params: Value = json!({
        "engine": "redis",
        "host": "127.0.0.1",
        "port": 6379,
        "tls": { "mode": "verify-full", "server_name": "cache.example.test" },
    });
    let err: String = call(&State::default(), "connect", params)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Verify Full isn't available through an SSH tunnel for Redis; use Verify CA"
    );
}

#[tokio::test]
async fn bad_password() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let mut params: Value = connect_params(&server, "disable");
    params["password"] = json!("definitely wrong");
    let err: String = call(&State::default(), "connect", params)
        .await
        .unwrap_err();
    println!("bad password: {}", err);
    assert!(err.starts_with("Password authentication failed"), "{}", err);
    assert!(!err.contains("AuthenticationFailed"), "{}", err);
}

async fn execute(
    state: &State,
    database: &str,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": database,
            "session": null,
            "query_id": "q",
            "statement": statement,
            "limit": limit,
        }),
    )
    .await
}

#[tokio::test]
async fn execute_commands() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, prefix| async move {
        let state: State = State::default();
        call(&state, "connect", connect_params(&server, "disable"))
            .await
            .expect("connect");
        let db: String = format!("db{}", server.database);
        let value: Value = json!([{ "name": "value", "type": "text", "kind": "text" }]);
        let pairs: Value = json!([
            { "name": "field", "type": "text", "kind": "text" },
            { "name": "value", "type": "text", "kind": "text" },
        ]);

        let set: Value = execute(
            &state,
            &db,
            &format!("SET {prefix}greeting \"hello \\\"big\\\"\\tworld\""),
            10,
        )
        .await
        .unwrap();
        assert_eq!(set["columns"], value);
        assert_eq!(set["rows"], json!([["OK"]]));
        assert_eq!(set["affected"], Value::Null);
        let get: Value = execute(&state, &db, &format!("get {prefix}greeting"), 10)
            .await
            .unwrap();
        assert_eq!(get["rows"], json!([["hello \"big\"\tworld"]]));

        execute(
            &state,
            &db,
            &format!("SET '{prefix}single quoted' 'it\\'s here'"),
            10,
        )
        .await
        .unwrap();
        let single: Value = execute(&state, &db, &format!("GET \"{prefix}single quoted\""), 10)
            .await
            .unwrap();
        assert_eq!(single["rows"], json!([["it's here"]]));

        let missing: Value = execute(&state, &db, &format!("GET {prefix}missing"), 10)
            .await
            .unwrap();
        assert_eq!(missing["rows"], json!([[null]]));

        let count: Value = execute(&state, &db, &format!("LLEN {prefix}list"), 10)
            .await
            .unwrap();
        assert_eq!(
            count["columns"],
            json!([{ "name": "value", "type": "integer", "kind": "integer" }])
        );
        assert_eq!(count["rows"], json!([["10"]]));

        let range: Value = execute(&state, &db, &format!("LRANGE {prefix}list 0 -1"), 10)
            .await
            .unwrap();
        assert_eq!(range["columns"], value);
        assert_eq!(range["rows"].as_array().unwrap().len(), 10);
        assert_eq!(range["rows"][0], json!(["1"]));
        assert_eq!(range["truncated"], false);
        let short: Value = execute(&state, &db, &format!("LRANGE {prefix}list 0 -1"), 3)
            .await
            .unwrap();
        assert_eq!(short["rows"], json!([["1"], ["2"], ["3"]]));
        assert_eq!(short["truncated"], true);

        execute(&state, &db, &format!("HSET {prefix}hash b 2"), 10)
            .await
            .unwrap();
        let hash: Value = execute(&state, &db, &format!("HGETALL {prefix}hash"), 10)
            .await
            .unwrap();
        assert_eq!(hash["columns"], pairs);
        let mut rows: Vec<Value> = hash["rows"].as_array().unwrap().clone();
        rows.sort_by_key(|row| row[0].as_str().unwrap().to_string());
        assert_eq!(rows, vec![json!(["a", "1"]), json!(["b", "2"])]);

        let config: Result<Value, String> =
            execute(&state, &db, "config get maxmemory-policy", 10).await;
        match config {
            Ok(config) => {
                assert_eq!(config["columns"], pairs);
                assert_eq!(config["rows"][0][0], "maxmemory-policy");
            }
            Err(err) => println!("skipping CONFIG GET: {}", err),
        }

        let scored: Value = execute(
            &state,
            &db,
            &format!("ZRANGE {prefix}zset 0 -1 WITHSCORES"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(scored["rows"], json!([["low"], ["1"], ["high"], ["2.5"]]));

        let stream: Value = execute(&state, &db, &format!("XRANGE {prefix}stream - +"), 10)
            .await
            .unwrap();
        let entry: Value = serde_json::from_str(stream["rows"][0][0].as_str().unwrap()).unwrap();
        assert_eq!(entry[1], json!(["field", "value"]));

        let err: String = execute(&state, &db, "NOPE x", 10).await.unwrap_err();
        assert!(err.starts_with("ERR unknown command"), "{}", err);
        let err: String = execute(&state, &db, &format!("INCR {prefix}greeting"), 10)
            .await
            .unwrap_err();
        assert!(err.starts_with("ERR value is not an integer"), "{}", err);
        let err: String = execute(&state, &db, "SELECT 1", 10).await.unwrap_err();
        assert_eq!(err, "SELECT isn't supported in the query editor");
        let err: String = execute(&state, &db, "GET \"open", 10).await.unwrap_err();
        assert_eq!(err, "Unbalanced quotes");
        let err: String = execute(&state, &db, "   ", 10).await.unwrap_err();
        assert_eq!(err, "Empty command");

        let err: String = call(&state, "cancel", json!({ "query_id": "q" }))
            .await
            .unwrap_err();
        assert_eq!(err, "Redis can't cancel commands");
        let ended: Value = call(&state, "end_session", json!({ "session": "a" }))
            .await
            .unwrap();
        assert_eq!(ended, json!({}));
    })
    .await;
}

#[tokio::test]
async fn apply_unsupported() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = State::default();
    call(&state, "connect", connect_params(&server, "disable"))
        .await
        .expect("connect");
    let err: String = call(
        &state,
        "apply",
        json!({
            "database": format!("db{}", server.database),
            "schema": null,
            "object": null,
            "preview": false,
            "changes": [],
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Redis key editing isn't supported yet");

    let database: String = format!("db{}", server.database);
    let err: String = call(
        &state,
        "explain",
        json!({ "database": database, "query_id": "x", "statement": "GET x" }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Redis can't explain commands");
    let err: String = call(
        &state,
        "import",
        json!({ "database": database, "columns": ["key"], "rows": [["x"]] }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "Redis can't import rows");
}

#[tokio::test]
async fn read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, prefix| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, "disable");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: String = format!("db{}", server.database);

        for command in [
            format!("SET {prefix}string changed"),
            format!("set {prefix}fresh 1"),
            format!("DEL {prefix}string"),
            format!("XGROUP CREATE {prefix}stream readers $"),
        ] {
            let err: String = execute(&state, &db, &command, 10).await.unwrap_err();
            assert_eq!(err, "This connection is read-only", "{}", command);
        }

        let get: Value = execute(&state, &db, &format!("GET {prefix}string"), 10)
            .await
            .unwrap();
        assert_eq!(get["rows"], json!([["hello"]]));
        let encoding: Value = execute(&state, &db, &format!("OBJECT ENCODING {prefix}list"), 10)
            .await
            .unwrap();
        assert_eq!(encoding["rows"].as_array().unwrap().len(), 1);
        let err: String = execute(&state, &db, "NOPE x", 10).await.unwrap_err();
        assert!(err.starts_with("ERR unknown command"), "{}", err);

        let writable: State = State::default();
        call(&writable, "connect", connect_params(&server, "disable"))
            .await
            .expect("connect");
        let fresh: Value = execute(&writable, &db, &format!("EXISTS {prefix}fresh"), 10)
            .await
            .unwrap();
        assert_eq!(fresh["rows"], json!([["0"]]));
    })
    .await;
}

#[tokio::test]
async fn read_only_scripts() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, prefix| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, "disable");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let db: String = format!("db{}", server.database);

        for command in [
            format!("EVAL \"return redis.call('SET', KEYS[1], 'changed')\" 1 {prefix}string"),
            "eval \"return 1\" 0".to_string(),
            format!("EVALSHA e0e1f9fabfc9d4800c877a703b823ac0578ff8db 1 {prefix}string"),
            format!("FCALL recordcrate_missing 1 {prefix}string"),
        ] {
            let err: String = execute(&state, &db, &command, 10).await.unwrap_err();
            assert_eq!(err, "This connection is read-only", "{}", command);
        }

        let read: Value = execute(
            &state,
            &db,
            &format!("EVAL_RO \"return redis.call('GET', KEYS[1])\" 1 {prefix}string"),
            10,
        )
        .await
        .unwrap();
        assert_eq!(read["rows"], json!([["hello"]]));
        let err: String = execute(
            &state,
            &db,
            &format!("FCALL_RO recordcrate_missing 1 {prefix}string"),
            10,
        )
        .await
        .unwrap_err();
        assert_ne!(err, "This connection is read-only");
    })
    .await;
}

#[tokio::test]
async fn no_structure() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, _prefix| async move {
        let state: State = State::default();
        call(&state, "connect", connect_params(&server, "disable"))
            .await
            .expect("connect");
        let database: String = format!("db{}", server.database);

        let err: String = call(
            &state,
            "structure",
            json!({ "database": database, "schema": null, "object": "x" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Redis keys have no table structure");

        let err: String = call(
            &state,
            "alter",
            json!({ "database": database, "schema": null, "object": "x", "preview": true, "changes": [{ "op": "drop_table" }] }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Redis keys have no table structure");
    })
    .await;
}

#[tokio::test]
async fn no_graph() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_keys(server, |server, _prefix| async move {
        let state: State = State::default();
        call(&state, "connect", connect_params(&server, "disable"))
            .await
            .expect("connect");
        let database: String = format!("db{}", server.database);

        let err: String = call(
            &state,
            "graph",
            json!({ "database": database, "schema": null }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Redis has no relationship graph");
    })
    .await;
}
