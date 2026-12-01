use drivers::engines::{TlsMode, tls};
use drivers::handler::{self, State};
use reqwest::Url;
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_postgres::Config;
use tokio_postgres::config::{Host, SslMode};

const CALL_LIMIT: Duration = Duration::from_secs(45);
const CLOSED: &str = "This result is closed. Run the statement again.";
const CUT_ROWS: u32 = 2_000_000;
const FETCHES: usize = 40;
const IDLE: Duration = Duration::from_secs(62);
const IDLE_ROWS: u32 = 5_000;
const IN_FLIGHT: Duration = Duration::from_millis(1000);
const KEPT_SESSION: &str = "reconnect-kept";
const LOST_CHANGE: &str = "The connection to the server was lost. It has been reopened; the change may or may not have been saved.";
const LOST_SESSION: &str = "The connection to the server was lost and has been reopened. This tab's transaction, temporary tables and session settings are gone. Run the statement again.";
const ORACLE_SPIN: &str = "(SELECT 1 FROM dual CONNECT BY LEVEL <= 20000) a, \
    (SELECT 1 FROM dual CONNECT BY LEVEL <= 20000) b";
const SESSION: &str = "reconnect-tab";
const SCENARIO_LIMIT: Duration = Duration::from_secs(300);
const TUNNEL_PORT: u16 = 443;
const WAKE_LIMIT: Duration = Duration::from_secs(20);

static TUNNEL: Once = Once::new();

struct Proxy {
    address: SocketAddr,
    control: Arc<Control>,
}

struct Control {
    frozen_below: AtomicU64,
    next_id: AtomicU64,
    severed: watch::Sender<u64>,
    upstream: Upstream,
}

enum Upstream {
    Fixed(String),
    Tunnel(String),
}

struct Target {
    connect: Value,
    database: String,
    hidden: Vec<String>,
    label: &'static str,
    proxy: Proxy,
    schema: Option<String>,
    script: Script,
}

struct Script {
    count: String,
    create: Vec<String>,
    drop: Vec<String>,
    object: String,
    read: String,
    slow_read: String,
    slow_write: String,
    write: String,
}

enum Outcome {
    Failed(String),
    Hung,
    Worked,
}

impl Proxy {
    async fn start(upstream: Upstream) -> Proxy {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let address: SocketAddr = listener.local_addr().expect("proxy address");
        let (severed, _) = watch::channel(0u64);
        let control: Arc<Control> = Arc::new(Control {
            frozen_below: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
            severed,
            upstream,
        });

        let accepting: Arc<Control> = Arc::clone(&control);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let control: Arc<Control> = Arc::clone(&accepting);
                tokio::spawn(async move {
                    if let Err(err) = relay(control, client).await {
                        eprintln!("proxy relay ended: {}", err.kind());
                    }
                });
            }
        });

        Proxy { address, control }
    }

    fn sever(&self) {
        self.control
            .severed
            .send_modify(|generation| *generation += 1);
    }

    fn freeze(&self) {
        let next: u64 = self.control.next_id.load(Ordering::SeqCst);
        self.control.frozen_below.store(next, Ordering::SeqCst);
    }

    fn port(&self) -> u16 {
        self.address.port()
    }
}

impl Control {
    fn is_frozen(&self, id: u64) -> bool {
        id < self.frozen_below.load(Ordering::SeqCst)
    }
}

async fn relay(control: Arc<Control>, mut client: TcpStream) -> std::io::Result<()> {
    let id: u64 = control.next_id.fetch_add(1, Ordering::SeqCst);
    let mut severed: watch::Receiver<u64> = control.severed.subscribe();
    let target: String = match &control.upstream {
        Upstream::Fixed(target) => target.clone(),
        Upstream::Tunnel(host) => tunnel(&mut client, host).await?,
    };
    let mut server: TcpStream = TcpStream::connect(&target).await?;
    let mut up: Vec<u8> = vec![0; 1 << 16];
    let mut down: Vec<u8> = vec![0; 1 << 16];

    loop {
        tokio::select! {
            read = client.read(&mut up) => {
                let count: usize = read?;
                if count == 0 {
                    break;
                }
                if control.is_frozen(id) {
                    let _ = severed.changed().await;

                    break;
                }
                server.write_all(&up[..count]).await?;
            }
            read = server.read(&mut down) => {
                let count: usize = read?;
                if count == 0 {
                    break;
                }
                if control.is_frozen(id) {
                    let _ = severed.changed().await;

                    break;
                }
                client.write_all(&down[..count]).await?;
            }
            _ = severed.changed() => break,
        }
    }

    Ok(())
}

async fn tunnel(client: &mut TcpStream, host: &str) -> std::io::Result<String> {
    let mut head: Vec<u8> = Vec::new();
    let mut byte: [u8; 1] = [0];
    while !head.ends_with(b"\r\n\r\n") {
        if client.read(&mut byte).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.push(byte[0]);
    }
    let text: String = String::from_utf8_lossy(&head).into_owned();
    let requested: &str = text
        .strip_prefix("CONNECT ")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_default();
    let allowed: String = format!("{}:{}", host, TUNNEL_PORT);
    if requested != allowed {
        client.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await?;

        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;

    Ok(allowed)
}

fn variable(name: &str) -> Option<String> {
    dotenv::dotenv().ok();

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
}

fn remote(host: &str) -> bool {
    let host: &str = host.trim_start_matches('[').trim_end_matches(']');

    !(host == "localhost"
        || host.starts_with("127.")
        || host == "::1"
        || host.to_ascii_lowercase().contains("omnivault"))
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
    format!("{:08x}", RandomState::new().build_hasher().finish() as u32)
}

fn tls(mode: &str, server_name: Option<&str>) -> Value {
    json!({ "mode": mode, "ca_file": null, "cert_file": null, "key_file": null, "server_name": server_name })
}

fn sql_script(label: &str, table: &str, schema: Option<&str>) -> Script {
    let qualified: String = match schema {
        Some(schema) => format!("{}.{}", schema, table),
        None => table.to_string(),
    };
    let mut create: Vec<String> = Vec::new();
    let mut drop: Vec<String> = Vec::new();
    if let Some(schema) = schema {
        create.push(format!("CREATE SCHEMA {}", schema));
    }
    let (slow_read, slow_write): (String, String) = match label {
        "postgres" => (
            "SELECT pg_sleep(2)".to_string(),
            format!("INSERT INTO {} SELECT 2 FROM pg_sleep(2)", qualified),
        ),
        "cockroachdb" => (
            "SELECT pg_sleep(2)".to_string(),
            format!("INSERT INTO {} SELECT 2 WHERE pg_sleep(2)", qualified),
        ),
        "mssql" => (
            "SELECT MAX(CHECKSUM(a.name, b.name)) FROM (SELECT TOP 3000 name FROM sys.all_columns) a CROSS JOIN (SELECT TOP 3000 name FROM sys.all_columns) b".to_string(),
            format!("WAITFOR DELAY '00:00:02'; INSERT INTO {} VALUES (2)", qualified),
        ),
        "clickhouse" => (
            "SELECT sleep(2)".to_string(),
            format!("INSERT INTO {} SELECT 2 FROM numbers(1) WHERE sleep(2) = 0", qualified),
        ),
        "oracle" => (
            format!("SELECT COUNT(*) FROM {}", ORACLE_SPIN),
            format!("INSERT INTO {} SELECT COUNT(*) FROM {}", qualified, ORACLE_SPIN),
        ),
        "turso" => (
            "SELECT count(*) FROM (WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 80000000) SELECT x FROM c)".to_string(),
            format!("INSERT INTO {} WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 80000000) SELECT count(*) FROM c", qualified),
        ),
        _ => (
            "SELECT SLEEP(2)".to_string(),
            format!("INSERT INTO {} SELECT SLEEP(2)", qualified),
        ),
    };
    let columns: &str = match label {
        "clickhouse" => "(id Int64) ENGINE = Memory",
        "oracle" => "(id NUMBER(19))",
        _ => "(id bigint)",
    };
    create.push(format!("CREATE TABLE {} {}", qualified, columns));
    match schema {
        Some(schema) if label != "mssql" => drop.push(format!("DROP SCHEMA {} CASCADE", schema)),
        Some(schema) => {
            drop.push(format!("DROP TABLE {}", qualified));
            drop.push(format!("DROP SCHEMA {}", schema));
        }
        None if label == "oracle" => drop.push(format!("DROP TABLE {} PURGE", qualified)),
        None => drop.push(format!("DROP TABLE {}", qualified)),
    }

    Script {
        count: format!("SELECT count(*) FROM {}", qualified),
        create,
        drop,
        object: table.to_string(),
        read: format!("SELECT count(*) FROM {}", qualified),
        slow_read,
        slow_write,
        write: format!("INSERT INTO {} VALUES (1)", qualified),
    }
}

async fn targets(tunnelled: bool) -> Vec<Target> {
    let suffix: String = random();
    let mut targets: Vec<Target> = Vec::new();

    for (label, name) in [
        ("postgres", "POSTGRES_URL"),
        ("cockroachdb", "COCKROACH_URL"),
    ] {
        let url: String = match variable(name) {
            Some(url) => url,
            None => continue,
        };
        let config: Config = Config::from_str(&url).expect("a Postgres URL");
        let host: String = match config.get_hosts().first() {
            Some(Host::Tcp(host)) => host.clone(),
            _ => continue,
        };
        assert!(remote(&host), "refusing to test against a local server");
        let port: u16 = config.get_ports().first().copied().unwrap_or(5432);
        let mode: &str = match config.get_ssl_mode() {
            SslMode::Disable => "disable",
            SslMode::Prefer => "prefer",
            _ => "require",
        };
        let proxy: Proxy = Proxy::start(Upstream::Fixed(format!("{}:{}", host, port))).await;
        let schema: String = format!("rc_reconnect_{}", suffix);
        targets.push(Target {
            connect: json!({
                "engine": label,
                "host": "127.0.0.1",
                "port": proxy.port(),
                "user": config.get_user(),
                "password": String::from_utf8_lossy(config.get_password().unwrap_or_default()),
                "database": config.get_dbname(),
                "tls": tls(mode, None),
            }),
            database: String::new(),
            hidden: vec![host],
            label,
            proxy,
            schema: Some(schema.clone()),
            script: sql_script(label, "items", Some(&schema)),
        });
    }

    for (label, name) in [("mysql", "MYSQL_URL"), ("mariadb", "MARIADB_URL")] {
        let url: Url = match variable(name).and_then(|url| Url::parse(&url).ok()) {
            Some(url) => url,
            None => continue,
        };
        let host: String = url.host_str().unwrap_or_default().to_string();
        assert!(remote(&host), "refusing to test against a local server");
        let proxy: Proxy = Proxy::start(Upstream::Fixed(format!(
            "{}:{}",
            host,
            url.port().unwrap_or(3306)
        )))
        .await;
        let table: String = format!("rc_reconnect_{}", suffix);
        targets.push(Target {
            connect: json!({
                "engine": label,
                "host": "127.0.0.1",
                "port": proxy.port(),
                "user": decoded(url.username()),
                "password": decoded(url.password().unwrap_or_default()),
                "database": url.path().trim_start_matches('/'),
                "tls": tls("prefer", None),
            }),
            database: String::new(),
            hidden: vec![host],
            label,
            proxy,
            schema: None,
            script: sql_script(label, &table, None),
        });
    }

    if let Some(host) = variable("MSSQL_HOST") {
        assert!(remote(&host), "refusing to test against a local server");
        let port: u16 = variable("MSSQL_PORT")
            .and_then(|port| port.parse::<u16>().ok())
            .unwrap_or(1433);
        let proxy: Proxy = Proxy::start(Upstream::Fixed(format!("{}:{}", host, port))).await;
        let table: String = format!("rc_reconnect_{}", suffix);
        targets.push(Target {
            connect: json!({
                "engine": "mssql",
                "host": "127.0.0.1",
                "port": proxy.port(),
                "user": variable("MSSQL_USER"),
                "password": variable("MSSQL_PASSWORD"),
                "database": variable("MSSQL_DATABASE").unwrap_or_else(|| "master".to_string()),
                "tls": tls("require", None),
            }),
            database: String::new(),
            hidden: vec![host],
            label: "mssql",
            proxy,
            schema: Some("dbo".to_string()),
            script: sql_script("mssql", &table, None),
        });
    }

    if let Some(url) = variable("ORACLE_URL").and_then(|url| Url::parse(&url).ok()) {
        let host: String = url.host_str().unwrap_or_default().to_string();
        assert!(remote(&host), "refusing to test against a local server");
        let proxy: Proxy = Proxy::start(Upstream::Fixed(format!(
            "{}:{}",
            host,
            url.port().unwrap_or(1521)
        )))
        .await;
        let user: String = decoded(url.username()).to_uppercase();
        let table: String = format!("RC_RECONNECT_{}", suffix.to_uppercase());
        targets.push(Target {
            connect: json!({
                "engine": "oracle",
                "host": "127.0.0.1",
                "port": proxy.port(),
                "user": decoded(url.username()),
                "password": decoded(url.password().unwrap_or_default()),
                "database": url.path().trim_start_matches('/'),
                "tls": tls("disable", None),
            }),
            database: String::new(),
            hidden: vec![host],
            label: "oracle",
            proxy,
            schema: Some(user),
            script: sql_script("oracle", &table, None),
        });
    }

    if let Some(url) = variable("CLICKHOUSE_URL").and_then(|url| Url::parse(&url).ok()) {
        let host: String = url.host_str().unwrap_or_default().to_string();
        assert!(remote(&host), "refusing to test against a local server");
        let secure: bool = matches!(url.scheme(), "https" | "clickhouses");
        let port: u16 = url.port().unwrap_or(if secure { 443 } else { 8123 });
        let proxy: Proxy = Proxy::start(Upstream::Fixed(format!("{}:{}", host, port))).await;
        let table: String = format!("rc_reconnect_{}", suffix);
        let tls: Value = if secure {
            tls("require", Some(&host))
        } else {
            tls("disable", None)
        };
        targets.push(Target {
            connect: json!({
                "engine": "clickhouse",
                "host": "127.0.0.1",
                "port": proxy.port(),
                "user": decoded(url.username()),
                "password": decoded(url.password().unwrap_or_default()),
                "database": url.path().trim_start_matches('/'),
                "tls": tls,
            }),
            database: String::new(),
            hidden: vec![host],
            label: "clickhouse",
            proxy,
            schema: None,
            script: sql_script("clickhouse", &table, None),
        });
    }

    if let Some(url) = variable("REDIS_URL").and_then(|url| Url::parse(&url).ok()) {
        let host: String = url.host_str().unwrap_or_default().to_string();
        assert!(remote(&host), "refusing to test against a local server");
        let proxy: Proxy = Proxy::start(Upstream::Fixed(format!(
            "{}:{}",
            host,
            url.port().unwrap_or(6379)
        )))
        .await;
        let key: String = format!("rc_reconnect_{}", suffix);
        let user: String = decoded(url.username());
        targets.push(Target {
            connect: json!({
                "engine": "redis",
                "host": "127.0.0.1",
                "port": proxy.port(),
                "user": if user.is_empty() { None } else { Some(user) },
                "password": decoded(url.password().unwrap_or_default()),
                "database": null,
                "tls": tls("disable", None),
            }),
            database: String::new(),
            hidden: vec![host],
            label: "redis",
            proxy,
            schema: None,
            script: Script {
                count: format!("GET {}", key),
                create: vec![format!("SET {}:seed 1", key)],
                drop: vec![format!("DEL {} {}:seed {}:list", key, key, key)],
                object: key.clone(),
                read: format!("GET {}:seed", key),
                slow_read: "WAIT 1 2000".to_string(),
                slow_write: format!("BLPOP {}:list 3", key),
                write: format!("INCR {}", key),
            },
        });
    }

    if let Some(url) = variable("MONGODB_URL").and_then(|url| Url::parse(&url).ok()) {
        let host: String = url.host_str().unwrap_or_default().to_string();
        assert!(remote(&host), "refusing to test against a local server");
        let proxy: Proxy = Proxy::start(Upstream::Fixed(format!(
            "{}:{}",
            host,
            url.port().unwrap_or(27017)
        )))
        .await;
        let collection: String = format!("rc_reconnect_{}", suffix);
        let target: String = format!("db.getCollection(\"{}\")", collection);
        let database: &str = url.path().trim_start_matches('/');
        targets.push(Target {
            connect: json!({
                "engine": "mongodb",
                "host": "127.0.0.1",
                "port": proxy.port(),
                "user": decoded(url.username()),
                "password": decoded(url.password().unwrap_or_default()),
                "database": if database.is_empty() { "test" } else { database },
                "tls": tls("disable", None),
                "options": { "directConnection": "true" },
            }),
            database: String::new(),
            hidden: vec![host],
            label: "mongodb",
            proxy,
            schema: None,
            script: Script {
                count: format!("{}.countDocuments({{ n: 1 }})", target),
                create: vec![format!("{}.insertOne({{ _id: 0 }})", target)],
                drop: vec![format!("{}.drop()", target)],
                object: collection.clone(),
                read: format!("{}.find({{}})", target),
                slow_read: format!("{}.find({{ $where: \"sleep(2000) || true\" }})", target),
                slow_write: format!(
                    "{}.updateMany({{ $where: \"sleep(2000) || true\" }}, {{ $inc: {{ m: 1 }} }})",
                    target
                ),
                write: format!("{}.insertOne({{ n: 1 }})", target),
            },
        });
    }

    for (label, prefix) in [
        ("elasticsearch", "ELASTICSEARCH"),
        ("opensearch", "OPENSEARCH"),
    ] {
        let named = |suffix: &str| -> String { format!("{}_{}", prefix, suffix) };
        let url: Url = match variable(&named("URL")).and_then(|url| Url::parse(&url).ok()) {
            Some(url) => url,
            None => continue,
        };
        let host: String = url.host_str().unwrap_or_default().to_string();
        assert!(remote(&host), "refusing to test against a local server");
        let secure: bool = url.scheme() == "https";
        let port: u16 = url.port().unwrap_or(if secure { 443 } else { 9200 });
        let user: Option<String> = variable(&named("USER"))
            .or_else(|| Some(decoded(url.username())).filter(|user| !user.is_empty()));
        let password: Option<String> =
            variable("ELASTICSEARCH_PASSWORD").or_else(|| url.password().map(decoded));
        let index: String = format!("recordcrate_test_{}", suffix);
        let checked: bool = label == "opensearch"
            || writable(&url, user.as_deref(), password.as_deref(), &index).await;
        if checked {
            let proxy: Proxy = Proxy::start(Upstream::Fixed(format!("{}:{}", host, port))).await;
            let tls: Value = if secure {
                tls("require", Some(&host))
            } else {
                tls("disable", None)
            };
            let seed: String = (1..=3)
                .map(|n| format!("{}\n{}\n", json!({ "index": {} }), json!({ "id": n })))
                .collect();
            targets.push(Target {
                connect: json!({
                    "engine": label,
                    "host": "127.0.0.1",
                    "port": proxy.port(),
                    "user": user,
                    "password": password,
                    "database": null,
                    "tls": tls,
                }),
                database: String::new(),
                hidden: vec![host],
                label,
                proxy,
                schema: None,
                script: Script {
                    count: format!("GET /{}/_count", index),
                    create: vec![
                        format!("PUT /{}\n{{ \"mappings\": {{ \"properties\": {{ \"id\": {{ \"type\": \"long\" }} }} }} }}", index),
                        format!("POST /{}/_bulk?refresh=true\n{}", index, seed),
                    ],
                    // The throttled update cut off in flight runs on, and its writes would recreate a dropped index.
                    drop: vec![
                        "GET /_cluster/health?wait_for_nodes=99&timeout=5s".to_string(),
                        format!("DELETE /{}", index),
                    ],
                    object: index.clone(),
                    read: format!("GET /{}/_count", index),
                    slow_read: "GET /_cluster/health?wait_for_nodes=99&timeout=2s".to_string(),
                    slow_write: format!(
                        "POST /{}/_update_by_query?requests_per_second=0.5&scroll_size=1&conflicts=proceed",
                        index
                    ),
                    write: format!("POST /{}/_doc?refresh=true\n{{ \"id\": 1 }}", index),
                },
            });
        } else {
            println!(
                "skipping elasticsearch: the test user can't create and write {}",
                index
            );
        }
    }

    if let (true, Some(url), Some(token)) = (
        tunnelled,
        variable("TURSO_URL"),
        variable("TURSO_AUTH_TOKEN"),
    ) {
        let parsed: Url = Url::parse(&url).expect("TURSO_URL is a URL");
        let host: String = parsed.host_str().unwrap_or_default().to_string();
        assert!(remote(&host), "refusing to test against a local server");
        if parsed.scheme() == "https" || parsed.scheme() == "libsql" {
            let proxy: Proxy = Proxy::start(Upstream::Tunnel(host.clone())).await;
            let address: String = format!("http://{}", proxy.address);
            TUNNEL.call_once(|| unsafe { std::env::set_var("HTTPS_PROXY", &address) });
            let table: String = format!("rc_reconnect_{}", suffix);
            targets.push(Target {
                connect: json!({ "engine": "turso", "fields": { "url": url, "auth_token": token } }),
                database: String::new(),
                hidden: vec![host],
                label: "turso",
                proxy,
                schema: None,
                script: sql_script("turso", &table, None),
            });
        }
    }

    targets
}

async fn writable(url: &Url, user: Option<&str>, password: Option<&str>, index: &str) -> bool {
    let config = tls::config(TlsMode::VerifyFull, &None).expect("tls config");
    let client: reqwest::Client = reqwest::Client::builder()
        .tls_backend_preconfigured(config)
        .build()
        .expect("client");
    let check: Value = json!({ "index": [{ "names": [index], "privileges": ["create_index", "delete_index", "write", "read"] }] });
    let mut request = client
        .post(
            url.join("/_security/user/_has_privileges")
                .expect("privileges url"),
        )
        .header("content-type", "application/json")
        .body(check.to_string());
    if let Some(user) = user {
        request = request.basic_auth(user, password);
    }
    let reply: Value = match request.send().await {
        Ok(response) => match response.bytes().await {
            Ok(body) => serde_json::from_slice(&body).unwrap_or(Value::Null),
            Err(_) => Value::Null,
        },
        Err(_) => Value::Null,
    };
    let disabled: bool = reply["error"]["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("Security must be explicitly enabled"));

    reply["has_all_requested"] == true || disabled
}

async fn call(state: &State, method: &str, params: Value) -> Result<Value, String> {
    let response = tokio::time::timeout(
        CALL_LIMIT,
        Box::pin(handler::handle(
            Arc::clone(state),
            method.to_string(),
            Some(params),
        )),
    )
    .await
    .map_err(|_| "hung".to_string())?;

    response
        .expect("known method")
        .map_err(|err| err.to_string())
}

impl Target {
    fn scrub(&self, text: &str) -> String {
        let mut text: String = text.to_string();
        for hidden in &self.hidden {
            text = text.replace(hidden.as_str(), "<host>");
        }

        text
    }

    async fn connect(&mut self) -> State {
        let state: State = State::default();
        let connected: Value = call(&state, "connect", self.connect.clone())
            .await
            .unwrap_or_else(|err| panic!("{}: connect failed: {}", self.label, self.scrub(&err)));
        self.database = connected["database"]
            .as_str()
            .unwrap_or_default()
            .to_string();

        state
    }

    async fn execute(
        &self,
        state: &State,
        statement: &str,
        session: Option<&str>,
    ) -> Result<Value, String> {
        call(
            state,
            "execute",
            json!({
                "database": self.database,
                "session": session,
                "query_id": format!("q{}", random()),
                "statement": statement,
                "limit": 100,
            }),
        )
        .await
        .map_err(|err| self.scrub(&err))
    }

    async fn setup(&self, state: &State) {
        for statement in &self.script.create {
            self.execute(state, statement, None)
                .await
                .unwrap_or_else(|err| panic!("{}: setup failed: {}", self.label, err));
        }
    }

    async fn cleanup(&self, state: &State) {
        for statement in &self.script.drop {
            let outcome: Result<Value, String> = match self.execute(state, statement, None).await {
                Err(err) if err == LOST_CHANGE => self.execute(state, statement, None).await,
                outcome => outcome,
            };
            if let Err(err) = outcome {
                eprintln!("{}: cleanup failed: {}", self.label, err);
            }
        }
    }

    async fn method(&self, state: &State, method: &str) -> Result<Value, String> {
        let outcome: Result<Value, String> = match method {
            "databases" => call(state, "databases", json!({})).await,
            "objects" => {
                call(
                    state,
                    "objects",
                    json!({ "database": self.database, "schema": self.object_schema() }),
                )
                .await
            }
            "browse" => {
                call(
                    state,
                    "browse",
                    json!({
                        "database": self.database,
                        "schema": self.object_schema(),
                        "object": self.script.object,
                        "filter": null,
                        "limit": 10,
                        "page": null,
                        "sort": null,
                    }),
                )
                .await
            }
            "structure" => {
                call(
                    state,
                    "structure",
                    json!({
                        "database": self.database,
                        "schema": self.object_schema(),
                        "object": self.script.object,
                    }),
                )
                .await
            }
            "session execute" => {
                return self.execute(state, &self.script.read, Some(SESSION)).await;
            }
            "execute" => return self.execute(state, &self.script.read, None).await,
            method => panic!("unknown method {}", method),
        };

        outcome.map_err(|err| self.scrub(&err))
    }

    fn object_schema(&self) -> Option<String> {
        self.schema.clone()
    }

    fn qualified(&self, name: &str) -> String {
        match &self.schema {
            Some(schema) => format!("{}.{}", schema, name),
            None => name.to_string(),
        }
    }

    async fn objects(&self, state: &State) -> Result<Value, String> {
        self.method(state, "objects").await
    }

    async fn definition(&self, state: &State, object: &str, kind: &str) -> Result<Value, String> {
        call(
            state,
            "definition",
            json!({
                "database": self.database,
                "schema": self.object_schema(),
                "object": object,
                "kind": kind,
                "signature": null,
            }),
        )
        .await
        .map_err(|err| self.scrub(&err))
    }

    async fn alter(&self, state: &State, object: &str, changes: Value) -> Result<Value, String> {
        call(
            state,
            "alter",
            json!({
                "database": self.database,
                "schema": self.object_schema(),
                "object": object,
                "preview": false,
                "changes": changes,
            }),
        )
        .await
        .map_err(|err| self.scrub(&err))
    }

    async fn keep(&self, state: &State, query_id: &str, statement: &str) -> Result<Value, String> {
        call(
            state,
            "execute",
            json!({
                "database": self.database,
                "session": KEPT_SESSION,
                "query_id": query_id,
                "statement": statement,
                "limit": 10,
                "keep": true,
            }),
        )
        .await
        .map_err(|err| self.scrub(&err))
    }

    async fn fetch(&self, state: &State, query_id: &str) -> Result<Value, String> {
        call(
            state,
            "fetch",
            json!({ "query_id": query_id, "limit": 100_000 }),
        )
        .await
        .map_err(|err| self.scrub(&err))
    }

    fn supports(&self, method: &str) -> bool {
        !matches!(
            (self.label, method),
            (
                "redis",
                "structure" | "objects" | "session execute" | "apply"
            ) | (
                "mongodb" | "elasticsearch" | "opensearch",
                "session execute"
            ) | ("clickhouse", "apply")
        )
    }

    fn holds_sessions_on_server(&self) -> bool {
        matches!(self.label, "clickhouse" | "turso")
    }

    fn idle_checked(&self) -> bool {
        matches!(
            self.label,
            "postgres" | "cockroachdb" | "mysql" | "mariadb" | "mssql" | "oracle"
        )
    }

    async fn count(&self, state: &State) -> i64 {
        let outcome: Value = self
            .execute(state, &self.script.count, None)
            .await
            .unwrap_or_else(|err| panic!("{}: count failed: {}", self.label, err));

        count(&outcome)
    }

    async fn apply(&self, state: &State) -> Result<Value, String> {
        let values: Value = if self.label == "mongodb" {
            json!({ "n": "1" })
        } else if self.label == "oracle" {
            json!({ "ID": "9" })
        } else {
            json!({ "id": "9" })
        };

        call(
            state,
            "apply",
            json!({
                "database": self.database,
                "schema": self.object_schema(),
                "object": self.script.object,
                "preview": false,
                "changes": [{ "op": "insert", "match": null, "values": values, "defaults": [] }],
            }),
        )
        .await
        .map_err(|err| self.scrub(&err))
    }

    async fn in_flight(
        &self,
        state: &State,
        statement: &str,
        session: Option<&str>,
    ) -> Result<Value, String> {
        let request = self.execute(state, statement, session);
        let mut request = std::pin::pin!(request);
        tokio::select! {
            outcome = &mut request => {
                return Err(format!("finished before it could be cut off: {:?}", outcome));
            }
            _ = tokio::time::sleep(IN_FLIGHT) => self.proxy.sever(),
        }

        request.await
    }
}

fn count(outcome: &Value) -> i64 {
    let cell: &Value = &outcome["rows"][0][0];
    match cell {
        Value::String(text) => text.parse::<i64>().unwrap_or(0),
        Value::Number(number) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

fn kept_statement(label: &str, rows: u32) -> Option<String> {
    match label {
        "postgres" | "cockroachdb" => Some(format!(
            "SELECT g, repeat('x', 50) AS pad FROM generate_series(1, {}) g",
            rows
        )),
        "mysql" | "mariadb" => Some(format!(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000) \
             SELECT a.x * 1000 + b.x AS v, REPEAT('x', 50) AS pad FROM n a CROSS JOIN n b LIMIT {}",
            rows
        )),
        "mssql" => Some(format!(
            "SELECT TOP {} a.object_id, REPLICATE('x', 50) AS pad \
             FROM sys.all_columns a CROSS JOIN sys.all_columns b",
            rows
        )),
        "oracle" => Some(format!(
            "SELECT LEVEL AS v, RPAD('x', 50, 'x') AS pad FROM dual CONNECT BY LEVEL <= {}",
            rows
        )),
        _ => None,
    }
}

fn written(outcome: &Result<Value, String>) -> bool {
    match outcome {
        Ok(_) => true,
        Err(err) => err == LOST_CHANGE,
    }
}

fn listed(objects: &Value, names: &[&str]) -> Vec<(String, String)> {
    objects
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|object| names.iter().any(|name| object["name"] == *name))
        .map(|object| {
            (
                object["name"].as_str().unwrap_or_default().to_string(),
                object["kind"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn summary(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Worked => "ok".to_string(),
        Outcome::Hung => "HUNG".to_string(),
        Outcome::Failed(message) => {
            let short: String = message.chars().take(70).collect();

            format!("error: {}", short.replace('\n', " "))
        }
    }
}

async fn survey_target(mut target: Target) -> Vec<String> {
    let state: State = target.connect().await;
    target.setup(&state).await;
    target
        .execute(&state, &target.script.read, Some(SESSION))
        .await
        .ok();
    let mut lines: Vec<String> = Vec::new();

    for method in [
        "databases",
        "objects",
        "browse",
        "structure",
        "session execute",
        "execute",
    ] {
        if !target.supports(method) {
            lines.push(format!("| {} | {} | n/a | |", target.label, method));
            continue;
        }

        target.proxy.sever();
        let started: Instant = Instant::now();
        let outcome: Outcome = match target.method(&state, method).await {
            Ok(_) => Outcome::Worked,
            Err(err) if err == "hung" => Outcome::Hung,
            Err(err) => Outcome::Failed(err),
        };
        let elapsed: Duration = started.elapsed();
        let after: Outcome = match target.method(&state, method).await {
            Ok(_) => Outcome::Worked,
            Err(err) if err == "hung" => Outcome::Hung,
            Err(err) => Outcome::Failed(err),
        };
        lines.push(format!(
            "| {} | {} | {} ({} ms) | {} |",
            target.label,
            method,
            summary(&outcome),
            elapsed.as_millis(),
            summary(&after)
        ));
    }

    target.cleanup(&state).await;

    lines
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn survey() {
    let targets: Vec<Target> = targets(true).await;
    let handles: Vec<tokio::task::JoinHandle<Vec<String>>> = targets
        .into_iter()
        .map(|target| tokio::spawn(survey_target(target)))
        .collect();

    println!("| engine | method | first call after sever | next call |");
    println!("|---|---|---|---|");
    for handle in handles {
        for line in handle.await.expect("survey task") {
            println!("{}", line);
        }
    }
}

fn check(failures: &mut Vec<String>, what: &str, passed: bool, detail: String) {
    if !passed {
        failures.push(format!("{}: {}", what, detail));
    }
}

fn counted_once(outcome: &Result<Value, String>, before: i64, after: i64) -> bool {
    match outcome {
        Ok(_) => after == before + 1,
        Err(err) => err == LOST_CHANGE && after - before <= 1,
    }
}

async fn scenario(mut target: Target) -> Vec<String> {
    let mut failures: Vec<String> = Vec::new();
    let state: State = target.connect().await;
    target.setup(&state).await;

    for method in ["databases", "objects", "browse", "structure", "execute"] {
        if !target.supports(method) {
            continue;
        }
        target.proxy.sever();
        let started: Instant = Instant::now();
        let outcome: Result<Value, String> = target.method(&state, method).await;
        check(
            &mut failures,
            &format!("{} after a dropped connection", method),
            outcome.is_ok(),
            format!("{:?} after {:?}", outcome.err(), started.elapsed()),
        );
    }

    let outcome: Result<Value, String> = target
        .in_flight(&state, &target.script.slow_read, None)
        .await;
    check(
        &mut failures,
        "read cut off in flight",
        outcome.is_ok(),
        format!("{:?}", outcome.err()),
    );

    let before: i64 = target.count(&state).await;
    target.proxy.sever();
    let outcome: Result<Value, String> = target.execute(&state, &target.script.write, None).await;
    let after: i64 = target.count(&state).await;
    check(
        &mut failures,
        "write after a dropped connection",
        counted_once(&outcome, before, after),
        format!("{:?}, count {} -> {}", outcome, before, after),
    );

    let before: i64 = target.count(&state).await;
    let outcome: Result<Value, String> = target
        .in_flight(&state, &target.script.slow_write, None)
        .await;
    let after: i64 = target.count(&state).await;
    check(
        &mut failures,
        "write cut off in flight",
        outcome.as_ref().err().is_some_and(|err| err == LOST_CHANGE) && after - before <= 1,
        format!("{:?}, count {} -> {}", outcome, before, after),
    );

    if target.supports("apply") {
        let before: i64 = target.count(&state).await;
        target.proxy.sever();
        let outcome: Result<Value, String> = target.apply(&state).await;
        let after: i64 = target.count(&state).await;
        check(
            &mut failures,
            "apply after a dropped connection",
            counted_once(&outcome, before, after),
            format!("{:?}, count {} -> {}", outcome, before, after),
        );
    }

    if target.supports("session execute") {
        target
            .execute(&state, &target.script.read, Some(SESSION))
            .await
            .unwrap_or_else(|err| panic!("{}: session setup failed: {}", target.label, err));
        target.proxy.sever();
        let outcome: Result<Value, String> = target
            .execute(&state, &target.script.read, Some(SESSION))
            .await;
        let expected: bool = match &outcome {
            Err(err) => err == LOST_SESSION,
            Ok(_) => target.holds_sessions_on_server(),
        };
        check(
            &mut failures,
            "session statement after a dropped connection",
            expected,
            format!("{:?}", outcome),
        );
        let outcome: Result<Value, String> = target
            .execute(&state, &target.script.read, Some(SESSION))
            .await;
        check(
            &mut failures,
            "session statement after reconnecting",
            outcome.is_ok(),
            format!("{:?}", outcome.err()),
        );

        let outcome: Result<Value, String> = target
            .in_flight(&state, &target.script.slow_read, Some(SESSION))
            .await;
        check(
            &mut failures,
            "session statement cut off in flight",
            outcome
                .as_ref()
                .err()
                .is_some_and(|err| err == LOST_SESSION),
            format!("{:?}", outcome),
        );
        let outcome: Result<Value, String> = target
            .execute(&state, &target.script.read, Some(SESSION))
            .await;
        check(
            &mut failures,
            "session statement after an in-flight loss",
            outcome.is_ok(),
            format!("{:?}", outcome.err()),
        );
    }

    target.cleanup(&state).await;

    failures
}

async fn idle_scenario(mut target: Target) -> Vec<String> {
    let mut failures: Vec<String> = Vec::new();
    let state: State = target.connect().await;
    if target.supports("session execute") {
        target
            .execute(&state, "SELECT 1", Some(SESSION))
            .await
            .unwrap_or_else(|err| panic!("{}: session setup failed: {}", target.label, err));
    }

    let kept: Option<String> = match kept_statement(target.label, IDLE_ROWS) {
        Some(statement) => {
            let id: String = format!("k{}", random());
            let first: Value = target
                .keep(&state, &id, &statement)
                .await
                .unwrap_or_else(|err| panic!("{}: kept setup failed: {}", target.label, err));
            assert_eq!(first["more"], true, "{}: nothing kept", target.label);

            Some(id)
        }
        None => None,
    };

    tokio::time::sleep(IDLE).await;
    if let Some(id) = kept {
        let started: Instant = Instant::now();
        let outcome: Result<Value, String> =
            target.execute(&state, "SELECT 1", Some(KEPT_SESSION)).await;
        check(
            &mut failures,
            "session statement after a kept result sat idle",
            outcome.is_ok() && started.elapsed() < WAKE_LIMIT,
            format!("{:?} after {:?}", outcome.err(), started.elapsed()),
        );
        let outcome: Result<Value, String> = target.fetch(&state, &id).await;
        check(
            &mut failures,
            "fetch of a result its session released",
            outcome.as_ref().err().is_some_and(|err| err == CLOSED),
            format!("{:?}", outcome.map(|batch| batch["more"].clone())),
        );
    }
    target.proxy.freeze();

    let started: Instant = Instant::now();
    let outcome: Result<Value, String> = target.method(&state, "databases").await;
    check(
        &mut failures,
        "read on a dead idle connection",
        outcome.is_ok() && started.elapsed() < WAKE_LIMIT,
        format!("{:?} after {:?}", outcome.err(), started.elapsed()),
    );

    if target.supports("session execute") && target.idle_checked() {
        let started: Instant = Instant::now();
        let outcome: Result<Value, String> =
            target.execute(&state, "SELECT 1", Some(SESSION)).await;
        check(
            &mut failures,
            "session statement on a dead idle connection",
            outcome
                .as_ref()
                .err()
                .is_some_and(|err| err == LOST_SESSION)
                && started.elapsed() < WAKE_LIMIT,
            format!("{:?} after {:?}", outcome, started.elapsed()),
        );
        let outcome: Result<Value, String> =
            target.execute(&state, "SELECT 1", Some(SESSION)).await;
        check(
            &mut failures,
            "session statement after an idle reconnect",
            outcome.is_ok(),
            format!("{:?}", outcome.err()),
        );
    }
    target.proxy.sever();

    failures
}

async fn objects_scenario(mut target: Target) -> Vec<String> {
    let mut failures: Vec<String> = Vec::new();
    let statement: String = match kept_statement(target.label, CUT_ROWS) {
        Some(statement) => statement,
        None => return failures,
    };
    let state: State = target.connect().await;
    target.setup(&state).await;
    let table: String = target.script.object.clone();
    let named = |suffix: &str| -> String {
        let name: String = format!("{}_{}", table, suffix);
        match target.label {
            "oracle" => name.to_uppercase(),
            _ => name,
        }
    };
    let view: String = named("view");
    let copy: String = named("copy");
    let moved: String = named("moved");
    let create: String = format!(
        "CREATE VIEW {} AS SELECT id FROM {}",
        target.qualified(&view),
        target.qualified(&table)
    );
    target
        .execute(&state, &create, None)
        .await
        .unwrap_or_else(|err| panic!("{}: view setup failed: {}", target.label, err));

    target.proxy.sever();
    let outcome: Result<Value, String> = target.definition(&state, &view, "view").await;
    check(
        &mut failures,
        "definition after a dropped connection",
        outcome.as_ref().is_ok_and(|script| {
            script["ddl"]
                .as_str()
                .is_some_and(|ddl| ddl.contains(&view))
        }),
        format!("{:?}", outcome),
    );

    target.proxy.sever();
    let outcome: Result<Value, String> = target.objects(&state).await;
    let found: Vec<(String, String)> = match &outcome {
        Ok(objects) => listed(objects, &[&table, &view]),
        Err(_) => Vec::new(),
    };
    check(
        &mut failures,
        "objects after a dropped connection",
        found
            == vec![
                (table.clone(), "table".to_string()),
                (view.clone(), "view".to_string()),
            ],
        format!("{:?} from {:?}", found, outcome.err()),
    );

    target.proxy.sever();
    let outcome: Result<Value, String> = target
        .alter(
            &state,
            &table,
            json!([{ "op": "copy_table", "name": copy, "data": true }]),
        )
        .await;
    let objects: Value = target
        .objects(&state)
        .await
        .unwrap_or_else(|err| panic!("{}: objects failed: {}", target.label, err));
    let copied: bool = !listed(&objects, &[&copy]).is_empty();
    check(
        &mut failures,
        "copy_table after a dropped connection",
        written(&outcome) && (outcome.is_err() || copied),
        format!("{:?}, copied {}", outcome, copied),
    );

    if copied {
        target.proxy.sever();
        let outcome: Result<Value, String> = target
            .alter(
                &state,
                &copy,
                json!([{ "op": "rename_table", "name": moved }]),
            )
            .await;
        let objects: Value = target
            .objects(&state)
            .await
            .unwrap_or_else(|err| panic!("{}: objects failed: {}", target.label, err));
        let renamed: bool = !listed(&objects, &[&moved]).is_empty();
        let left: bool = !listed(&objects, &[&copy]).is_empty();
        check(
            &mut failures,
            "rename_table after a dropped connection",
            written(&outcome) && renamed != left && (outcome.is_err() || renamed),
            format!("{:?}, renamed {}, left {}", outcome, renamed, left),
        );
    }

    let id: String = format!("k{}", random());
    let first: Result<Value, String> = target.keep(&state, &id, &statement).await;
    let kept: bool = first.as_ref().is_ok_and(|first| first["more"] == true);
    check(
        &mut failures,
        "kept result",
        kept,
        format!("{:?}", first.map(|first| first["more"].clone())),
    );
    if kept {
        target.proxy.sever();
        let mut outcome: Result<Value, String> = Err("never fetched".to_string());
        for _ in 0..FETCHES {
            outcome = target.fetch(&state, &id).await;
            if !outcome.as_ref().is_ok_and(|batch| batch["more"] == true) {
                break;
            }
        }
        check(
            &mut failures,
            "fetch after a dropped connection",
            outcome
                .as_ref()
                .err()
                .is_some_and(|err| err == LOST_SESSION || err == CLOSED),
            format!("{:?}", outcome.map(|batch| batch["more"].clone())),
        );
        let outcome: Result<Value, String> = target.fetch(&state, &id).await;
        check(
            &mut failures,
            "fetch of a lost result",
            outcome.as_ref().err().is_some_and(|err| err == CLOSED),
            format!("{:?}", outcome.map(|batch| batch["more"].clone())),
        );
        let outcome: Result<Value, String> =
            target.execute(&state, "SELECT 1", Some(KEPT_SESSION)).await;
        check(
            &mut failures,
            "session statement after a lost result",
            outcome.is_ok(),
            format!("{:?}", outcome.err()),
        );
    }

    let extras: Vec<String> = match target.label {
        "oracle" => vec![
            format!("DROP VIEW IF EXISTS {}", target.qualified(&view)),
            format!("DROP TABLE IF EXISTS {} PURGE", target.qualified(&copy)),
            format!("DROP TABLE IF EXISTS {} PURGE", target.qualified(&moved)),
        ],
        _ => vec![
            format!("DROP VIEW IF EXISTS {}", target.qualified(&view)),
            format!(
                "DROP TABLE IF EXISTS {}, {}",
                target.qualified(&copy),
                target.qualified(&moved)
            ),
        ],
    };
    target.script.drop.splice(0..0, extras);
    target.cleanup(&state).await;

    failures
}

type Run = fn(Target) -> Pin<Box<dyn Future<Output = Vec<String>> + Send>>;

async fn run_all(run: Run, tunnelled: bool) {
    let targets: Vec<Target> = targets(tunnelled).await;
    let labels: Vec<&'static str> = targets.iter().map(|target| target.label).collect();
    let handles: Vec<tokio::task::JoinHandle<Vec<String>>> = targets
        .into_iter()
        .map(|target| {
            tokio::spawn(async move {
                let label: &str = target.label;
                let started: Instant = Instant::now();
                let task = tokio::spawn(tokio::time::timeout(SCENARIO_LIMIT, run(target)));
                let failures: Vec<String> = match task.await {
                    Ok(Ok(failures)) => failures,
                    Ok(Err(_)) => vec!["timed out".to_string()],
                    Err(err) => vec![format!("panicked: {}", err)],
                };
                println!("{} finished in {:?}", label, started.elapsed());

                failures
            })
        })
        .collect();

    let mut failures: Vec<String> = Vec::new();
    for (label, handle) in labels.iter().zip(handles) {
        let found: Vec<String> = handle.await.expect("scenario task");
        println!(
            "{}: {}",
            label,
            if found.is_empty() { "ok" } else { "FAILED" }
        );
        failures.extend(
            found
                .into_iter()
                .map(|failure| format!("{} | {}", label, failure)),
        );
    }

    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn dropped_connections() {
    run_all(|target| Box::pin(scenario(target)), true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn kept_and_object_requests() {
    run_all(|target| Box::pin(objects_scenario(target)), false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_connections() {
    run_all(|target| Box::pin(idle_scenario(target)), false).await;
}
