pub mod tls;

use crate::Error;
use crate::engines::{
    Column, Connected, Editing, Named, Object, Page, Reference, TlsMode, Total, hex, offset,
    order_by, required, tls_mode, where_clause,
};
use crate::params::{Browse, Connect, Objects};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, DriverError, IoError, Opts, OptsBuilder, Row, Statement, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

const APPLICATION_NAME: &str = "Recordcrate";
const CHECKS_SINCE_MARIADB: (u16, u16, u16) = (10, 2, 22);
const CHECKS_SINCE_MYSQL: (u16, u16, u16) = (8, 0, 16);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_PORT: u16 = 3306;
const EXACT_COUNT_THRESHOLD: u64 = 1_000_000;
const NUMERIC_TYPES: [&str; 13] = [
    "bigint",
    "decimal",
    "double",
    "fixed",
    "float",
    "int",
    "integer",
    "mediumint",
    "numeric",
    "real",
    "smallint",
    "tinyint",
    "year",
];
const READ_ONLY_SQL: &str = "SET SESSION TRANSACTION READ ONLY";
const SYSTEM_DATABASES: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

const VERSION_SQL: &str = "SELECT VERSION(), DATABASE()";

const OBJECTS_SQL: &str = "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
    WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('BASE TABLE', 'VIEW', 'SYSTEM VERSIONED') \
    ORDER BY TABLE_NAME";

const RELATION_SQL: &str = "SELECT TABLE_TYPE, TABLE_ROWS FROM information_schema.TABLES \
    WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
    AND TABLE_TYPE IN ('BASE TABLE', 'VIEW', 'SYSTEM VERSIONED')";

const COLUMNS_SQL: &str = "SELECT COLUMN_NAME, COLUMN_TYPE, DATA_TYPE, IS_NULLABLE = 'YES', \
    COLUMN_DEFAULT, EXTRA FROM information_schema.COLUMNS \
    WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION";

const REFERENCES_SQL: &str = "SELECT CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_NAME, \
    REFERENCED_COLUMN_NAME FROM information_schema.KEY_COLUMN_USAGE \
    WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND REFERENCED_TABLE_NAME IS NOT NULL \
    ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION";

const PRIMARY_KEY_SQL: &str = "SELECT COLUMN_NAME FROM information_schema.STATISTICS \
    WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND INDEX_NAME = 'PRIMARY' \
    ORDER BY SEQ_IN_INDEX";

const JSON_CHECKS_SQL: &str = "SELECT CONSTRAINT_NAME, CHECK_CLAUSE \
    FROM information_schema.CHECK_CONSTRAINTS \
    WHERE CONSTRAINT_SCHEMA = ? AND TABLE_NAME = ? AND LEVEL = 'Column'";

type Key = (String, Option<String>);

pub struct Session {
    pub database: String,
    pub links: Mutex<HashMap<Key, Arc<Link>>>,
    pub mariadb: bool,
    pub opts: Opts,
    pub read_only: bool,
    pub version: (u16, u16, u16),
}

pub struct Link {
    pub conn: Mutex<Conn>,
}

struct Relation {
    estimate: Option<u64>,
    view: bool,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode: TlsMode = tls_mode(&params.tls)?;
        let init: Vec<&str> = if params.read_only {
            vec![READ_ONLY_SQL]
        } else {
            Vec::new()
        };
        let builder: OptsBuilder = OptsBuilder::default()
            .ip_or_hostname(required(&params.host, "host")?)
            .tcp_port(params.port.unwrap_or(DEFAULT_PORT))
            .user(Some(required(&params.user, "user")?))
            .pass(params.password.clone())
            .prefer_socket(false)
            .client_found_rows(true)
            .connect_attribute("program_name", APPLICATION_NAME)
            .init(init);
        let requested: Option<String> = params.database.clone().filter(|name| !name.is_empty());

        let secure: Opts = builder
            .clone()
            .ssl_opts(tls::ssl_opts(mode, &params.tls)?)
            .into();
        let (opts, mut conn): (Opts, Conn) = match open(&secure, requested.as_deref()).await {
            Ok(conn) => (secure, conn),
            Err(mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer))
                if mode == TlsMode::Prefer =>
            {
                log::info!("The server doesn't offer TLS, connecting without it");
                let plain: Opts = builder.into();
                let conn: Conn = open(&plain, requested.as_deref()).await.map_err(db_error)?;

                (plain, conn)
            }
            Err(err) => return Err(connect_error(err, mode)),
        };

        let row: Row = conn
            .query_first(VERSION_SQL)
            .await
            .map_err(db_error)?
            .ok_or("The server didn't report its version")?;
        let version: String = text(&row, 0).unwrap_or_default();
        let database: String = match text(&row, 1) {
            Some(database) => database,
            None => {
                let database: String = user_databases(&mut conn)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or("This server has no databases to open")?;
                conn.query_drop(format!("USE {}", quote(&database)))
                    .await
                    .map_err(db_error)?;

                database
            }
        };
        let mariadb: bool = version.contains("MariaDB");
        let number: &str = version.split('-').next().unwrap_or_default();
        let server: String = format!("{} {}", if mariadb { "MariaDB" } else { "MySQL" }, number);
        log::info!("Connected to {} on {}", database, server);

        let link: Link = Link {
            conn: Mutex::new(conn),
        };
        let session: Session = Session {
            database: database.clone(),
            links: Mutex::new(HashMap::from([((database.clone(), None), Arc::new(link))])),
            mariadb,
            opts,
            read_only: params.read_only,
            version: parse_version(number),
        };

        Ok((session, Connected { database, server }))
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        let link: Arc<Link> = self.link(&self.database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
        let names: Vec<String> = user_databases(&mut conn).await?;

        Ok(names.into_iter().map(|name| Named { name }).collect())
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
        let rows: Vec<Row> = conn
            .exec(OBJECTS_SQL, (&params.database,))
            .await
            .map_err(db_error)?;

        Ok(rows
            .iter()
            .map(|row| Object {
                kind: object_kind(&string(row, 1)).to_string(),
                name: string(row, 0),
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let object: &str = required(&params.object, "object")?;
        let database: &str = &params.database;
        let link: Arc<Link> = self.link(database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;

        let relation: Relation = relation(&mut conn, database, object).await?;
        let columns: Vec<Column> = self.columns(&mut conn, database, object).await?;
        let primary_key: Vec<String> = primary_key(&mut conn, database, object).await?;

        let table: String = format!("{}.{}", quote(database), quote(object));
        let select: String = columns
            .iter()
            .map(|column| quote(&column.name))
            .collect::<Vec<String>>()
            .join(", ");
        let filter: String = where_clause(&params.filter);
        let offset: i64 = offset(&params.page)?;
        let limit: i64 = i64::from(params.limit);
        let sql: String = format!(
            "SELECT {} FROM {}{}{} LIMIT {} OFFSET {}",
            select,
            table,
            filter,
            order_by(&params.sort, &columns, &table, quote)?,
            limit + 1,
            offset
        );
        if !filter.is_empty() {
            single(&mut conn, &sql).await?;
        }

        let mut rows: Vec<Row> = conn.query(&sql).await.map_err(db_error)?;
        let next_page: Option<String> = if rows.len() > params.limit as usize {
            Some((offset + limit).to_string())
        } else {
            None
        };
        rows.truncate(params.limit as usize);
        let rows: Vec<Vec<Option<String>>> = rows.iter().map(|row| cells(row, &columns)).collect();

        let small: bool = relation.estimate.unwrap_or_default() < EXACT_COUNT_THRESHOLD;
        let total: Option<Total> = match (relation.view, small, filter.is_empty()) {
            (true, _, _) | (false, false, false) => None,
            (false, true, _) => {
                let count: Option<i64> = conn
                    .exec_first(format!("SELECT COUNT(*) FROM {}{}", table, filter), ())
                    .await
                    .map_err(db_error)?;

                Some(Total {
                    count: count.unwrap_or_default(),
                    exact: true,
                })
            }
            (false, false, true) => Some(Total {
                count: relation.estimate.unwrap_or_default() as i64,
                exact: false,
            }),
        };

        Ok(Page {
            columns,
            next_page,
            primary_key,
            rows,
            total,
        })
    }

    pub fn checks(&self) -> bool {
        let since: (u16, u16, u16) = if self.mariadb {
            CHECKS_SINCE_MARIADB
        } else {
            CHECKS_SINCE_MYSQL
        };

        self.version >= since
    }

    async fn columns(
        &self,
        conn: &mut Conn,
        database: &str,
        object: &str,
    ) -> Result<Vec<Column>, Error> {
        let rows: Vec<Row> = conn
            .exec(COLUMNS_SQL, (database, object))
            .await
            .map_err(db_error)?;
        let links: Vec<Row> = conn
            .exec(REFERENCES_SQL, (database, object))
            .await
            .map_err(db_error)?;
        let json: Vec<String> = if self.mariadb && self.checks() {
            let checks: Vec<Row> = conn
                .exec(JSON_CHECKS_SQL, (database, object))
                .await
                .map_err(db_error)?;
            checks
                .iter()
                .map(|row| string(row, 0))
                .filter(|name| {
                    checks
                        .iter()
                        .any(|row| string(row, 1) == format!("json_valid({})", quote(name)))
                })
                .collect()
        } else {
            Vec::new()
        };

        let mut references: HashMap<String, Reference> = HashMap::new();
        for row in &links {
            let constraint: String = string(row, 0);
            let parts: usize = links
                .iter()
                .filter(|other| string(other, 0) == constraint)
                .count();
            if parts != 1 {
                continue;
            }
            references.entry(string(row, 1)).or_insert(Reference {
                column: string(row, 3),
                schema: None,
                table: string(row, 2),
            });
        }

        Ok(rows
            .iter()
            .map(|row| {
                let name: String = string(row, 0);
                let r#type: String = string(row, 1);
                let data_type: String = string(row, 2).to_ascii_lowercase();
                let kind: &str = if json.contains(&name) {
                    "json"
                } else {
                    kind(&data_type, &r#type)
                };

                Column {
                    editing: Some(Editing {
                        default: default(self.mariadb, text(row, 4), &string(row, 5), &data_type),
                        nullable: flag(row, 3),
                        references: references.remove(&name),
                        values: values(&r#type),
                    }),
                    kind: kind.to_string(),
                    name,
                    r#type,
                }
            })
            .collect())
    }

    async fn link(&self, database: &str, session: Option<&str>) -> Result<Arc<Link>, Error> {
        let key: Key = (database.to_string(), session.map(str::to_string));
        let mut links = self.links.lock().await;
        match links.get(&key) {
            Some(link) if alive(link) => return Ok(Arc::clone(link)),
            _ => {}
        }

        let conn: Conn = open(&self.opts, Some(database)).await.map_err(db_error)?;
        let link: Arc<Link> = Arc::new(Link {
            conn: Mutex::new(conn),
        });
        links.insert(key, Arc::clone(&link));
        match session {
            Some(session) => log::info!(
                "Opened connection to database {} for session {}",
                database,
                session
            ),
            None => log::info!("Opened connection to database {}", database),
        }

        Ok(link)
    }
}

async fn open(opts: &Opts, database: Option<&str>) -> Result<Conn, mysql_async::Error> {
    let opts: Opts = OptsBuilder::from_opts(opts.clone())
        .db_name(database)
        .into();

    match tokio::time::timeout(CONNECT_TIMEOUT, Conn::new(opts)).await {
        Ok(conn) => conn,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "Timed out connecting to the server",
        )
        .into()),
    }
}

fn alive(link: &Link) -> bool {
    match link.conn.try_lock() {
        Ok(conn) => !conn.is_disconnected(),
        Err(_) => true,
    }
}

async fn user_databases(conn: &mut Conn) -> Result<Vec<String>, Error> {
    let rows: Vec<Row> = conn.query("SHOW DATABASES").await.map_err(db_error)?;

    Ok(rows
        .iter()
        .map(|row| string(row, 0))
        .filter(|name| !SYSTEM_DATABASES.contains(&name.to_ascii_lowercase().as_str()))
        .collect())
}

async fn relation(conn: &mut Conn, database: &str, object: &str) -> Result<Relation, Error> {
    let row: Row = conn
        .exec_first(RELATION_SQL, (database, object))
        .await
        .map_err(db_error)?
        .ok_or_else(|| format!("No such table: {}.{}", database, object))?;

    Ok(Relation {
        estimate: number(&row, 1).map(|rows| rows.max(0) as u64),
        view: object_kind(&string(&row, 0)) == "view",
    })
}

pub async fn primary_key(
    conn: &mut Conn,
    database: &str,
    object: &str,
) -> Result<Vec<String>, Error> {
    let rows: Vec<Row> = conn
        .exec(PRIMARY_KEY_SQL, (database, object))
        .await
        .map_err(db_error)?;

    Ok(rows.iter().map(|row| string(row, 0)).collect())
}

async fn single(conn: &mut Conn, sql: &str) -> Result<(), Error> {
    let statement: Statement = conn.prep(sql).await.map_err(db_error)?;

    conn.close(statement).await.map_err(db_error)
}

fn object_kind(table_type: &str) -> &'static str {
    match table_type {
        "VIEW" => "view",
        _ => "table",
    }
}

fn parse_version(number: &str) -> (u16, u16, u16) {
    let mut parts = number
        .split('.')
        .map(|part| part.parse::<u16>().unwrap_or_default());

    (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    )
}

pub fn kind(data_type: &str, column_type: &str) -> &'static str {
    if column_type.to_ascii_lowercase().starts_with("tinyint(1)") {
        return "boolean";
    }

    match data_type {
        "bool" | "boolean" => "boolean",
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "year" => "integer",
        "float" | "double" | "real" | "double precision" => "float",
        "decimal" | "numeric" | "fixed" => "decimal",
        "date" => "date",
        "time" => "time",
        "datetime" | "timestamp" => "timestamp",
        "json" => "json",
        "uuid" => "uuid",
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set" => {
            "text"
        }
        "bit" | "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob"
        | "vector" | "geometry" | "point" | "linestring" | "polygon" | "multipoint"
        | "multilinestring" | "multipolygon" | "geometrycollection" | "geomcollection" => "bytes",
        _ => "other",
    }
}

pub fn default(
    mariadb: bool,
    value: Option<String>,
    extra: &str,
    data_type: &str,
) -> Option<String> {
    let value: String = value?;
    if mariadb {
        return match value.as_str() {
            "NULL" => None,
            _ => Some(value),
        };
    }

    let upper: String = value.to_ascii_uppercase();
    let generated: bool = extra.to_ascii_uppercase().contains("DEFAULT_GENERATED");
    if upper.starts_with("CURRENT_TIMESTAMP") || upper.starts_with("NOW(") {
        return Some(value);
    }
    if generated {
        return Some(format!("({})", value));
    }
    if NUMERIC_TYPES.contains(&data_type) || (data_type == "bit" && upper.starts_with("B'")) {
        return Some(value);
    }

    Some(literal(&value))
}

fn values(column_type: &str) -> Option<Vec<String>> {
    let lower: String = column_type.to_ascii_lowercase();
    if !lower.starts_with("enum(") || !column_type.ends_with(')') {
        return None;
    }

    let inner: &str = &column_type[5..column_type.len() - 1];
    let mut values: Vec<String> = Vec::new();
    let mut current: String = String::new();
    let mut quoted: bool = false;
    let mut characters = inner.chars().peekable();
    while let Some(character) = characters.next() {
        match (quoted, character) {
            (false, '\'') => quoted = true,
            (true, '\'') if characters.peek() == Some(&'\'') => {
                characters.next();
                current.push('\'');
            }
            (true, '\'') => {
                quoted = false;
                values.push(std::mem::take(&mut current));
            }
            (true, character) => current.push(character),
            (false, _) => {}
        }
    }

    Some(values)
}

pub fn cells(row: &Row, columns: &[Column]) -> Vec<Option<String>> {
    (0..row.len())
        .map(|index| {
            let kind: &str = columns
                .get(index)
                .map(|column| column.kind.as_str())
                .unwrap_or_default();

            match row.as_ref(index) {
                Some(Value::Bytes(bytes)) => Some(cell(bytes, kind)),
                Some(Value::NULL) | None => None,
                Some(value) => Some(value.as_sql(true)),
            }
        })
        .collect()
}

fn cell(bytes: &[u8], kind: &str) -> String {
    match (kind, bytes) {
        ("bytes", _) => hex(bytes),
        ("boolean", b"0") => "false".to_string(),
        ("boolean", b"1") => "true".to_string(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

pub fn quote(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

pub fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
}

pub fn text(row: &Row, index: usize) -> Option<String> {
    match row.as_ref(index) {
        Some(Value::Bytes(bytes)) => Some(String::from_utf8_lossy(bytes).into_owned()),
        Some(Value::Int(number)) => Some(number.to_string()),
        Some(Value::UInt(number)) => Some(number.to_string()),
        _ => None,
    }
}

pub fn string(row: &Row, index: usize) -> String {
    text(row, index).unwrap_or_default()
}

pub fn number(row: &Row, index: usize) -> Option<i64> {
    match row.as_ref(index) {
        Some(Value::Int(number)) => Some(*number),
        Some(Value::UInt(number)) => i64::try_from(*number).ok(),
        Some(Value::Bytes(bytes)) => String::from_utf8_lossy(bytes).parse::<i64>().ok(),
        _ => None,
    }
}

pub fn flag(row: &Row, index: usize) -> bool {
    number(row, index).is_some_and(|number| number != 0)
}

fn connect_error(err: mysql_async::Error, mode: TlsMode) -> Error {
    let message: String = db_error(err).to_string();
    if mode == TlsMode::VerifyCa && message.contains("not valid for name") {
        return format!(
            "{} (mysql_async can't skip the name check, so verify-ca checks the name too)",
            message
        )
        .into();
    }

    message.into()
}

pub fn db_error(err: mysql_async::Error) -> Error {
    match err {
        mysql_async::Error::Server(server) => server.message.into(),
        mysql_async::Error::Driver(DriverError::UnknownAuthPlugin { name }) => format!(
            "The server asks for the {} authentication plugin, which Recordcrate doesn't support",
            name
        )
        .into(),
        mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer) => {
            "The server does not support TLS".into()
        }
        mysql_async::Error::Io(IoError::Io(err)) => err.to_string().into(),
        mysql_async::Error::Io(IoError::Tls(err)) => format!("TLS error: {}", err).into(),
        err => err.to_string().into(),
    }
}
