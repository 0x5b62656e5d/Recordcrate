use crate::Error;
use crate::engines::{Column, Connected, Named, Page, TlsMode, Total, required, tls_mode};
use crate::params::{Browse, Connect, Tls};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use redis::{
    Client, ClientTlsConfig, ConnectionAddr, ConnectionInfo, IntoConnectionInfo, Pipeline,
    RedisConnectionInfo, RedisError, TlsCertificates, Value,
};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use tokio::sync::Mutex;

const CONNECT_RETRIES: usize = 0;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_PATTERN: &str = "*";
pub const DEFAULT_PORT: u16 = 6379;
const ELLIPSIS: &str = "…";
const PREFER_TLS_TIMEOUT: Duration = Duration::from_secs(5);
const PREVIEW_ITEMS: usize = 5;
const PREVIEW_LENGTH: usize = 200;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const SCAN_ROUNDS: usize = 100;

pub struct Session {
    pub connections: Mutex<HashMap<i64, ConnectionManager>>,
    pub info: ConnectionInfo,
}

struct Scan {
    keys: Vec<Vec<u8>>,
    next_page: Option<String>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode: TlsMode = tls_mode(&params.tls)?;
        let host: String = required(&params.host, "host")?.to_string();
        let port: u16 = params.port.unwrap_or(DEFAULT_PORT);
        let database: i64 = match params.database.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => index(name)?,
            None => 0,
        };

        let mut settings: RedisConnectionInfo = RedisConnectionInfo::default().set_db(database);
        if let Some(user) = params.user.as_deref().filter(|user| !user.is_empty()) {
            settings = settings.set_username(user);
        }
        if let Some(password) = params
            .password
            .as_deref()
            .filter(|password| !password.is_empty())
        {
            settings = settings.set_password(password);
        }
        let plain: ConnectionInfo = ConnectionAddr::Tcp(host.clone(), port)
            .into_connection_info()?
            .set_redis_settings(settings);

        let (info, mut connection) = match mode {
            TlsMode::Disable => (plain.clone(), open(&plain).await?),
            TlsMode::Prefer => {
                let secure: ConnectionInfo = secured(&plain, host, port, mode, &params.tls)?;
                match tokio::time::timeout(PREFER_TLS_TIMEOUT, open(&secure)).await {
                    Ok(Ok(connection)) => (secure, connection),
                    Ok(Err(err)) => {
                        log::info!("TLS failed, connecting without it: {}", err);
                        (plain.clone(), open(&plain).await?)
                    }
                    Err(_) => {
                        log::info!("TLS timed out, connecting without it");
                        (plain.clone(), open(&plain).await?)
                    }
                }
            }
            TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => {
                let secure: ConnectionInfo = secured(&plain, host, port, mode, &params.tls)?;
                let connection: ConnectionManager = open(&secure).await?;
                (secure, connection)
            }
        };

        let report: String = redis::cmd("INFO")
            .arg("server")
            .query_async(&mut connection)
            .await?;
        let version: String = field(&report, "redis_version")
            .unwrap_or("unknown")
            .to_string();
        let server: String = format!("Redis {}", version);
        log::info!("Connected to {}", server);

        let session: Session = Session {
            connections: Mutex::new(HashMap::from([(database, connection)])),
            info,
        };
        let connected: Connected = Connected {
            database: name(database),
            server,
        };

        Ok((session, connected))
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        let mut connection: ConnectionManager =
            self.connection(self.info.redis_settings().db()).await?;
        let report: String = redis::cmd("INFO")
            .arg("keyspace")
            .query_async(&mut connection)
            .await?;

        let indexes: BTreeSet<i64> = report
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter_map(|(database, _)| index(database).ok())
            .chain([0])
            .collect();

        Ok(indexes
            .into_iter()
            .map(|index| Named { name: name(index) })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        if params.sort.as_ref().is_some_and(|sort| !sort.is_empty()) {
            return Err("Redis keys can't be sorted".into());
        }

        let mut connection: ConnectionManager = self.connection(index(&params.database)?).await?;
        let filter: Option<&str> = params.filter.as_deref().filter(|filter| !filter.is_empty());
        let scan: Scan = scan(
            &mut connection,
            filter.unwrap_or(DEFAULT_PATTERN),
            params.limit as usize,
            &params.page,
        )
        .await?;
        let rows: Vec<Vec<Option<String>>> = rows(&mut connection, &scan.keys).await?;

        let total: Option<Total> = match filter {
            Some(_) => None,
            None => {
                let count: i64 = redis::cmd("DBSIZE").query_async(&mut connection).await?;

                Some(Total { count, exact: true })
            }
        };

        Ok(Page {
            columns: columns(),
            next_page: scan.next_page,
            rows,
            total,
        })
    }

    async fn connection(&self, database: i64) -> Result<ConnectionManager, Error> {
        let mut connections = self.connections.lock().await;
        if let Some(connection) = connections.get(&database) {
            return Ok(connection.clone());
        }

        let settings: RedisConnectionInfo = self.info.redis_settings().clone().set_db(database);
        let connection: ConnectionManager =
            open(&self.info.clone().set_redis_settings(settings)).await?;
        connections.insert(database, connection.clone());
        log::info!("Opened connection to {}", name(database));

        Ok(connection)
    }
}

async fn open(info: &ConnectionInfo) -> Result<ConnectionManager, Error> {
    let config: ConnectionManagerConfig = ConnectionManagerConfig::new()
        .set_connection_timeout(Some(CONNECT_TIMEOUT))
        .set_response_timeout(Some(RESPONSE_TIMEOUT))
        .set_number_of_retries(CONNECT_RETRIES);
    let client: Client = Client::open(info.clone())?;

    Ok(ConnectionManager::new_with_config(client, config).await?)
}

fn secured(
    plain: &ConnectionInfo,
    host: String,
    port: u16,
    mode: TlsMode,
    tls: &Option<Tls>,
) -> Result<ConnectionInfo, Error> {
    let addr: ConnectionAddr = ConnectionAddr::TcpTls {
        host,
        port,
        insecure: matches!(mode, TlsMode::Prefer | TlsMode::Require),
        tls_params: None,
    };
    let certificates: TlsCertificates = certificates(tls)?;
    let client: Client = Client::build_with_tls(plain.clone().set_addr(addr), certificates)?;

    let mut addr: ConnectionAddr = client.get_connection_info().addr().clone();
    addr.set_danger_accept_invalid_hostnames(mode == TlsMode::VerifyCa);

    Ok(client.get_connection_info().clone().set_addr(addr))
}

fn certificates(tls: &Option<Tls>) -> Result<TlsCertificates, Error> {
    let tls: &Tls = match tls {
        Some(tls) => tls,
        None => {
            return Ok(TlsCertificates {
                client_tls: None,
                root_cert: None,
            });
        }
    };

    let client_tls: Option<ClientTlsConfig> = match (&tls.cert_file, &tls.key_file) {
        (Some(cert_file), Some(key_file)) => Some(ClientTlsConfig {
            client_cert: read(cert_file)?,
            client_key: read(key_file)?,
        }),
        (None, None) => None,
        _ => return Err("cert_file and key_file must be given together".into()),
    };
    let root_cert: Option<Vec<u8>> = match &tls.ca_file {
        Some(ca_file) => Some(read(ca_file)?),
        None => None,
    };

    Ok(TlsCertificates {
        client_tls,
        root_cert,
    })
}

fn read(path: &str) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(|err| format!("Could not read {}: {}", path, err).into())
}

async fn scan(
    connection: &mut ConnectionManager,
    pattern: &str,
    limit: usize,
    page: &Option<String>,
) -> Result<Scan, Error> {
    let (mut cursor, mut skip) = position(page)?;
    let mut keys: Vec<Vec<u8>> = Vec::new();

    for _ in 0..SCAN_ROUNDS {
        let (next, batch): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(pattern)
            .arg("COUNT")
            .arg(limit)
            .query_async(connection)
            .await?;
        let fresh: Vec<Vec<u8>> = batch.into_iter().skip(skip).collect();
        let room: usize = limit - keys.len();
        if fresh.len() > room {
            keys.extend(fresh.into_iter().take(room));
            let next_page: Option<String> = Some(format!("{}:{}", cursor, skip + room));

            return Ok(Scan { keys, next_page });
        }

        keys.extend(fresh);
        skip = 0;
        cursor = next;
        if cursor == 0 {
            return Ok(Scan {
                keys,
                next_page: None,
            });
        }
        if keys.len() == limit {
            break;
        }
    }

    Ok(Scan {
        keys,
        next_page: Some(cursor.to_string()),
    })
}

async fn rows(
    connection: &mut ConnectionManager,
    keys: &[Vec<u8>],
) -> Result<Vec<Vec<Option<String>>>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }

    let mut pipe: Pipeline = redis::pipe();
    for key in keys {
        pipe.cmd("TYPE").arg(key).cmd("TTL").arg(key);
    }
    let replies: Vec<Value> = pipe.query_async(connection).await?;
    let details: Vec<(String, Option<i64>)> = replies
        .chunks(2)
        .map(|pair| {
            let kind: String = texts(&pair[0]).concat();
            let ttl: Option<i64> = match pair[1] {
                Value::Int(ttl) if ttl >= 0 => Some(ttl),
                _ => None,
            };
            (kind, ttl)
        })
        .collect();

    let mut pipe: Pipeline = redis::pipe();
    let mut has_previews: bool = false;
    for (key, (kind, _)) in keys.iter().zip(&details) {
        match kind.as_str() {
            "string" => pipe
                .cmd("GETRANGE")
                .arg(key)
                .arg(0)
                .arg(PREVIEW_LENGTH - 1)
                .cmd("STRLEN")
                .arg(key),
            "list" => pipe
                .cmd("LRANGE")
                .arg(key)
                .arg(0)
                .arg(PREVIEW_ITEMS - 1)
                .cmd("LLEN")
                .arg(key),
            "hash" => pipe
                .cmd("HSCAN")
                .arg(key)
                .arg(0)
                .arg("COUNT")
                .arg(PREVIEW_ITEMS)
                .cmd("HLEN")
                .arg(key),
            "set" => pipe
                .cmd("SSCAN")
                .arg(key)
                .arg(0)
                .arg("COUNT")
                .arg(PREVIEW_ITEMS)
                .cmd("SCARD")
                .arg(key),
            "zset" => pipe
                .cmd("ZRANGE")
                .arg(key)
                .arg(0)
                .arg(PREVIEW_ITEMS - 1)
                .arg("WITHSCORES")
                .cmd("ZCARD")
                .arg(key),
            _ => continue,
        };
        has_previews = true;
    }
    let previews: Vec<Value> = if has_previews {
        pipe.query_async(connection).await?
    } else {
        Vec::new()
    };
    let mut previews = previews.into_iter();

    let mut rows: Vec<Vec<Option<String>>> = Vec::with_capacity(keys.len());
    for (key, (kind, ttl)) in keys.iter().zip(details) {
        let value: Option<String> = match kind.as_str() {
            "string" | "list" | "hash" | "set" | "zset" => {
                let reply: Value = previews.next().unwrap_or(Value::Nil);
                let length: Value = previews.next().unwrap_or(Value::Nil);
                Some(preview(&kind, &reply, &length))
            }
            "none" => None,
            other => Some(other.to_string()),
        };
        rows.push(vec![
            Some(String::from_utf8_lossy(key).into_owned()),
            Some(kind),
            ttl.map(|ttl| ttl.to_string()),
            value,
        ]);
    }

    Ok(rows)
}

fn preview(kind: &str, reply: &Value, length: &Value) -> String {
    let length: usize = match length {
        Value::Int(length) => *length as usize,
        _ => 0,
    };
    let parts: Vec<String> = texts(reply);
    if kind == "string" {
        let text: String = parts.concat();
        if length > PREVIEW_LENGTH {
            return format!("{}{}", text.trim_end_matches('\u{FFFD}'), ELLIPSIS);
        }

        return text;
    }

    let items: Vec<String> = match kind {
        "hash" => parts
            .get(1..)
            .unwrap_or_default()
            .chunks(2)
            .map(|pair| pair.join("="))
            .collect(),
        "set" => parts.into_iter().skip(1).collect(),
        "zset" => parts
            .chunks(2)
            .map(|pair| match pair {
                [member, score] => format!("{} ({})", member, score),
                _ => pair.concat(),
            })
            .collect(),
        _ => parts,
    };

    let shown: Vec<String> = items.into_iter().take(PREVIEW_ITEMS).collect();
    if length > shown.len() {
        return format!("{}, {}", shown.join(", "), ELLIPSIS);
    }

    shown.join(", ")
}

fn texts(value: &Value) -> Vec<String> {
    match value {
        Value::BulkString(bytes) => vec![String::from_utf8_lossy(bytes).into_owned()],
        Value::SimpleString(text) => vec![text.clone()],
        Value::VerbatimString { text, .. } => vec![text.clone()],
        Value::Int(number) => vec![number.to_string()],
        Value::Double(number) => vec![number.to_string()],
        Value::Array(items) | Value::Set(items) => items.iter().flat_map(texts).collect(),
        Value::Map(pairs) => pairs
            .iter()
            .flat_map(|(key, value)| texts(key).into_iter().chain(texts(value)))
            .collect(),
        _ => Vec::new(),
    }
}

fn columns() -> Vec<Column> {
    [
        ("key", "text"),
        ("type", "text"),
        ("ttl", "integer"),
        ("value", "text"),
    ]
    .into_iter()
    .map(|(name, kind)| Column {
        kind: kind.to_string(),
        name: name.to_string(),
        r#type: kind.to_string(),
    })
    .collect()
}

fn position(page: &Option<String>) -> Result<(u64, usize), Error> {
    let page: &str = match page {
        Some(page) => page,
        None => return Ok((0, 0)),
    };

    let (cursor, skip) = page.split_once(':').unwrap_or((page, "0"));
    match (cursor.parse::<u64>(), skip.parse::<usize>()) {
        (Ok(cursor), Ok(skip)) => Ok((cursor, skip)),
        _ => Err(format!("Invalid page: {}", page).into()),
    }
}

fn index(name: &str) -> Result<i64, Error> {
    name.strip_prefix("db")
        .unwrap_or(name)
        .parse::<i64>()
        .ok()
        .filter(|index| *index >= 0)
        .ok_or_else(|| format!("Unknown database: {}", name).into())
}

fn name(index: i64) -> String {
    format!("db{}", index)
}

fn field<'a>(report: &'a str, key: &str) -> Option<&'a str> {
    report.lines().find_map(|line| match line.split_once(':') {
        Some((name, value)) if name == key => Some(value.trim()),
        _ => None,
    })
}

pub fn clean(err: Error) -> Error {
    match err.downcast_ref::<RedisError>() {
        Some(redis) => redis
            .to_string()
            .replacen(&format!(" - {:?}", redis.kind()), "", 1)
            .into(),
        None => err,
    }
}
