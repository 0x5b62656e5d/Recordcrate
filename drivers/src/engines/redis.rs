use crate::Error;
use crate::engines::reconnect::{self, CHECK_TIMEOUT, Idle};
use crate::engines::{
    Column, Connected, Named, Outcome, Page, READ_ONLY, TlsMode, Total, required, tls_mode,
};
use crate::params::{Browse, Connect, Execute, Tls};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use redis::io::tcp::TcpSettings;
use redis::{
    Client, ClientTlsConfig, Cmd, ConnectionAddr, ConnectionInfo, IntoConnectionInfo, Pipeline,
    RedisConnectionInfo, RedisError, TlsCertificates, Value,
};
use serde_json::Value as Json;
use std::collections::{BTreeSet, HashMap};
use std::iter::Peekable;
use std::str::Chars;
use std::time::Duration;
use tokio::sync::Mutex;

const COMMAND_FLAGS: usize = 2;
const COMMAND_SUBCOMMANDS: usize = 9;
const CONNECT_RETRIES: usize = 0;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_PATTERN: &str = "*";
pub const DEFAULT_PORT: u16 = 6379;
const ELLIPSIS: &str = "…";
const PAIRED_COMMANDS: [&str; 2] = ["CONFIG GET", "HGETALL"];
const PREFER_TLS_TIMEOUT: Duration = Duration::from_secs(5);
const PREVIEW_ITEMS: usize = 5;
const PREVIEW_LENGTH: usize = 200;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const SCAN_ROUNDS: usize = 100;
const SCRIPT_COMMANDS: [&str; 3] = ["eval", "evalsha", "fcall"];
const TUNNELLED_VERIFY_FULL: &str =
    "Verify Full isn't available through an SSH tunnel for Redis; use Verify CA";
const UNSUPPORTED_COMMANDS: [&str; 13] = [
    "DISCARD",
    "EXEC",
    "HELLO",
    "MONITOR",
    "MULTI",
    "PSUBSCRIBE",
    "QUIT",
    "RESET",
    "SELECT",
    "SSUBSCRIBE",
    "SUBSCRIBE",
    "UNWATCH",
    "WATCH",
];

pub struct Session {
    pub commands: Mutex<HashMap<String, Option<Command>>>,
    pub connections: Mutex<HashMap<i64, Link>>,
    pub info: ConnectionInfo,
    pub read_only: bool,
}

#[derive(Clone, Copy)]
pub struct Command {
    pub container: bool,
    pub write: bool,
}

pub struct Link {
    pub connection: ConnectionManager,
    pub idle: Idle,
}

struct Scan {
    keys: Vec<Vec<u8>>,
    next_page: Option<String>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode: TlsMode = tls_mode(&params.tls)?;
        let tunnelled: bool = match &params.tls {
            Some(tls) => tls
                .server_name
                .as_deref()
                .is_some_and(|name| !name.is_empty()),
            None => false,
        };
        if mode == TlsMode::VerifyFull && tunnelled {
            return Err(TUNNELLED_VERIFY_FULL.into());
        }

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
            commands: Mutex::new(HashMap::new()),
            connections: Mutex::new(HashMap::from([(
                database,
                Link {
                    connection,
                    idle: Idle::default(),
                },
            )])),
            info,
            read_only: params.read_only,
        };
        let connected: Connected = Connected {
            database: name(database),
            import_limit: Some(0),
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
            primary_key: Vec::new(),
            rows,
            total,
        })
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        let arguments: Vec<Vec<u8>> = split(&params.statement)?;
        let name: String = match arguments.first() {
            Some(name) => String::from_utf8_lossy(name).to_ascii_uppercase(),
            None => return Err("Empty command".into()),
        };
        if UNSUPPORTED_COMMANDS.contains(&name.as_str()) {
            return Err(format!("{} isn't supported in the query editor", name).into());
        }

        let mut connection: ConnectionManager = self.connection(index(&params.database)?).await?;
        if self.read_only && self.writes(&mut connection, &arguments).await? {
            return Err(READ_ONLY.into());
        }

        let mut command: Cmd = Cmd::new();
        for argument in &arguments {
            command.arg(argument);
        }
        let reply: Value = command
            .query_async(&mut connection)
            .await
            .map_err(server_error)?;

        let full_name: String = match arguments.get(1) {
            Some(second) => format!(
                "{} {}",
                name,
                String::from_utf8_lossy(second).to_ascii_uppercase()
            ),
            None => name.clone(),
        };
        let paired: bool = PAIRED_COMMANDS.contains(&name.as_str())
            || PAIRED_COMMANDS.contains(&full_name.as_str());

        Ok(outcome(reply, paired, params.limit as usize))
    }

    pub async fn reads(&self, statement: &str) -> bool {
        let arguments: Vec<Vec<u8>> = match split(statement) {
            Ok(arguments) => arguments,
            Err(_) => return false,
        };
        let name: String = match arguments.first() {
            Some(name) => String::from_utf8_lossy(name).to_lowercase(),
            None => return false,
        };
        let mut connection: ConnectionManager =
            match self.connection(self.info.redis_settings().db()).await {
                Ok(connection) => connection,
                Err(_) => return false,
            };

        match self.command(&mut connection, &name).await {
            Ok(Some(_)) => matches!(self.writes(&mut connection, &arguments).await, Ok(false)),
            _ => false,
        }
    }

    async fn writes(
        &self,
        connection: &mut ConnectionManager,
        arguments: &[Vec<u8>],
    ) -> Result<bool, Error> {
        let name: String = match arguments.first() {
            Some(name) => String::from_utf8_lossy(name).to_lowercase(),
            None => return Ok(false),
        };
        if SCRIPT_COMMANDS.contains(&name.as_str()) {
            return Ok(true);
        }
        let command: Command = match self.command(connection, &name).await? {
            Some(command) => command,
            None => return Ok(false),
        };
        let subcommand: String = match (command.container, arguments.get(1)) {
            (true, Some(subcommand)) => format!(
                "{}|{}",
                name,
                String::from_utf8_lossy(subcommand).to_lowercase()
            ),
            _ => return Ok(command.write),
        };

        Ok(self
            .command(connection, &subcommand)
            .await?
            .map_or(command.write, |found| found.write))
    }

    async fn command(
        &self,
        connection: &mut ConnectionManager,
        name: &str,
    ) -> Result<Option<Command>, Error> {
        if let Some(found) = self.commands.lock().await.get(name) {
            return Ok(*found);
        }

        let reply: Value = redis::cmd("COMMAND")
            .arg("INFO")
            .arg(name)
            .query_async(connection)
            .await
            .map_err(server_error)?;
        let command: Option<Command> = match reply {
            Value::Array(entries) => match entries.first() {
                Some(Value::Array(details)) => Some(Command {
                    container: matches!(
                        details.get(COMMAND_SUBCOMMANDS),
                        Some(Value::Array(subcommands)) if !subcommands.is_empty()
                    ),
                    write: details
                        .get(COMMAND_FLAGS)
                        .is_some_and(|flags| texts(flags).iter().any(|flag| flag == "write")),
                }),
                _ => None,
            },
            _ => None,
        };
        self.commands.lock().await.insert(name.to_string(), command);

        Ok(command)
    }

    pub async fn reconnect(&self, database: Option<&str>) {
        let database: i64 = match database.map(index) {
            Some(Ok(database)) => database,
            Some(Err(_)) => return,
            None => self.info.redis_settings().db(),
        };
        if self.connections.lock().await.remove(&database).is_some() {
            log::info!("Closed the connection to {}", name(database));
        }
    }

    async fn connection(&self, database: i64) -> Result<ConnectionManager, Error> {
        let mut connections = self.connections.lock().await;
        let held: bool = match connections.get(&database) {
            Some(link) if alive(link).await => {
                link.idle.touch();

                return Ok(link.connection.clone());
            }
            Some(_) => true,
            None => false,
        };

        let settings: RedisConnectionInfo = self.info.redis_settings().clone().set_db(database);
        let connection: ConnectionManager =
            open(&self.info.clone().set_redis_settings(settings)).await?;
        connections.insert(
            database,
            Link {
                connection: connection.clone(),
                idle: Idle::default(),
            },
        );
        match held {
            true => log::info!(
                "Reconnected to {} after its connection died",
                name(database)
            ),
            false => log::info!("Opened connection to {}", name(database)),
        }

        Ok(connection)
    }
}

async fn alive(link: &Link) -> bool {
    if !link.idle.is_stale() {
        return true;
    }

    let mut connection: ConnectionManager = link.connection.clone();
    let ping: Cmd = redis::cmd("PING");
    match tokio::time::timeout(CHECK_TIMEOUT, ping.query_async::<Value>(&mut connection)).await {
        Ok(Ok(_)) => true,
        Ok(Err(err)) => {
            log::info!("An idle connection failed its check: {}", err);

            false
        }
        Err(_) => {
            log::info!("An idle connection didn't answer its check");

            false
        }
    }
}

async fn open(info: &ConnectionInfo) -> Result<ConnectionManager, Error> {
    let config: ConnectionManagerConfig = ConnectionManagerConfig::new()
        .set_connection_timeout(Some(CONNECT_TIMEOUT))
        .set_response_timeout(Some(RESPONSE_TIMEOUT))
        .set_number_of_retries(CONNECT_RETRIES);
    let settings: TcpSettings = TcpSettings::default().set_keepalive(reconnect::probes());
    let client: Client = Client::open(info.clone().set_tcp_settings(settings))?;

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
    let mut cursor: u64 = position(page)?;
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
        keys.extend(batch);
        cursor = next;
        if cursor == 0 {
            return Ok(Scan {
                keys,
                next_page: None,
            });
        }
        if keys.len() >= limit {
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

fn split(line: &str) -> Result<Vec<Vec<u8>>, Error> {
    let mut characters: Peekable<Chars> = line.chars().peekable();
    let mut arguments: Vec<Vec<u8>> = Vec::new();

    loop {
        while characters
            .next_if(|character| character.is_whitespace())
            .is_some()
        {}
        if characters.peek().is_none() {
            return Ok(arguments);
        }

        let mut argument: Vec<u8> = Vec::new();
        while let Some(character) = characters.next_if(|character| !character.is_whitespace()) {
            match character {
                '"' => double_quoted(&mut characters, &mut argument)?,
                '\'' => single_quoted(&mut characters, &mut argument)?,
                character => push(&mut argument, character),
            }
        }
        arguments.push(argument);
    }
}

fn double_quoted(characters: &mut Peekable<Chars>, argument: &mut Vec<u8>) -> Result<(), Error> {
    loop {
        match characters.next() {
            Some('"') => return Ok(()),
            Some('\\') => match characters.next() {
                Some('n') => argument.push(b'\n'),
                Some('r') => argument.push(b'\r'),
                Some('t') => argument.push(b'\t'),
                Some('b') => argument.push(0x08),
                Some('a') => argument.push(0x07),
                Some('x') => escaped_byte(characters, argument),
                Some(character) => push(argument, character),
                None => return Err("Unbalanced quotes".into()),
            },
            Some(character) => push(argument, character),
            None => return Err("Unbalanced quotes".into()),
        }
    }
}

fn single_quoted(characters: &mut Peekable<Chars>, argument: &mut Vec<u8>) -> Result<(), Error> {
    loop {
        match characters.next() {
            Some('\'') => return Ok(()),
            Some('\\') if characters.peek() == Some(&'\'') => {
                characters.next();
                argument.push(b'\'');
            }
            Some(character) => push(argument, character),
            None => return Err("Unbalanced quotes".into()),
        }
    }
}

fn escaped_byte(characters: &mut Peekable<Chars>, argument: &mut Vec<u8>) {
    let high: Option<char> = characters.next_if(char::is_ascii_hexdigit);
    let low: Option<char> = match high {
        Some(_) => characters.next_if(char::is_ascii_hexdigit),
        None => None,
    };

    match (
        high.and_then(|high| high.to_digit(16)),
        low.and_then(|low| low.to_digit(16)),
    ) {
        (Some(high), Some(low)) => argument.push((high * 16 + low) as u8),
        _ => {
            push(argument, 'x');
            for character in high.into_iter().chain(low) {
                push(argument, character);
            }
        }
    }
}

fn push(argument: &mut Vec<u8>, character: char) {
    let mut buffer: [u8; 4] = [0; 4];
    argument.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
}

fn outcome(reply: Value, paired: bool, limit: usize) -> Outcome {
    let (columns, mut rows): (Vec<Column>, Vec<Vec<Option<String>>>) = match reply {
        Value::Map(pairs) => (
            reply_columns(&["field", "value"], "text"),
            pairs
                .iter()
                .map(|(field, value)| vec![cell(field), cell(value)])
                .collect(),
        ),
        Value::Array(items) if paired => (
            reply_columns(&["field", "value"], "text"),
            items
                .chunks(2)
                .map(|pair| vec![cell(&pair[0]), pair.get(1).and_then(cell)])
                .collect(),
        ),
        Value::Array(items) | Value::Set(items) => (
            reply_columns(&["value"], "text"),
            items.iter().map(|item| vec![cell(item)]).collect(),
        ),
        Value::Int(number) => (
            reply_columns(&["value"], "integer"),
            vec![vec![Some(number.to_string())]],
        ),
        reply => (reply_columns(&["value"], "text"), vec![vec![cell(&reply)]]),
    };

    let truncated: bool = rows.len() > limit;
    rows.truncate(limit);

    Outcome {
        affected: None,
        columns,
        rows,
        truncated,
    }
}

fn reply_columns(names: &[&str], kind: &str) -> Vec<Column> {
    names
        .iter()
        .map(|name| Column {
            editing: None,
            kind: kind.to_string(),
            name: name.to_string(),
            r#type: kind.to_string(),
        })
        .collect()
}

fn cell(value: &Value) -> Option<String> {
    match value {
        Value::Nil => None,
        Value::Int(number) => Some(number.to_string()),
        Value::Double(number) => Some(number.to_string()),
        Value::Boolean(flag) => Some(flag.to_string()),
        Value::Okay => Some("OK".to_string()),
        Value::BigNumber(number) => Some(number.to_string()),
        Value::BulkString(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        Value::SimpleString(text) | Value::VerbatimString { text, .. } => Some(text.clone()),
        Value::Attribute { data, .. } => cell(data),
        Value::ServerError(err) => Some(err.to_string()),
        nested => Some(json(nested).to_string()),
    }
}

fn json(value: &Value) -> Json {
    match value {
        Value::Nil => Json::Null,
        Value::Int(number) => Json::from(*number),
        Value::Double(number) => Json::from(*number),
        Value::Boolean(flag) => Json::from(*flag),
        Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => {
            items.iter().map(json).collect()
        }
        Value::Map(pairs) => pairs
            .iter()
            .map(|(field, value)| (cell(field).unwrap_or_default(), json(value)))
            .collect(),
        Value::Attribute { data, .. } => json(data),
        scalar => cell(scalar).map_or(Json::Null, Json::from),
    }
}

fn server_error(err: RedisError) -> Error {
    match (err.code(), err.detail()) {
        (Some(code), Some(detail)) => format!("{} {}", code, detail).into(),
        (Some(code), None) => code.into(),
        _ => clean(err.into()),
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
        editing: None,
        kind: kind.to_string(),
        name: name.to_string(),
        r#type: kind.to_string(),
    })
    .collect()
}

fn position(page: &Option<String>) -> Result<u64, Error> {
    let page: &str = match page {
        Some(page) => page,
        None => return Ok(0),
    };

    page.parse::<u64>()
        .map_err(|_| format!("Invalid page: {}", page).into())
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
    let redis: &RedisError = match err.downcast_ref::<RedisError>() {
        Some(redis) => redis,
        None => return err,
    };
    let message: String = redis
        .to_string()
        .replacen(&format!(" - {:?}", redis.kind()), "", 1);
    if redis.is_connection_dropped() || redis.is_io_error() {
        return reconnect::lost(message);
    }

    message.into()
}
