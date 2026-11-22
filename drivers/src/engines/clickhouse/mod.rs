pub mod http;

use crate::Error;
use crate::engines::clickhouse::http::{FORMAT, Reader};
use crate::engines::structure::{self, Field};
use crate::engines::{
    Column, Connected, Editing, Named, Object, Page, TlsMode, Total, offset, order_by, required,
    tls, tls_mode, where_clause,
};
use crate::params::{Browse, Connect, Objects};
use reqwest::{Client, ClientBuilder, Response, Url};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_PORT: u16 = 8123;
const DEFAULT_USER: &str = "default";
const EXACT_COUNT_THRESHOLD: u64 = 1_000_000;
const INTEGER_TYPES: [&str; 12] = [
    "Int8", "Int16", "Int32", "Int64", "Int128", "Int256", "UInt8", "UInt16", "UInt32", "UInt64",
    "UInt128", "UInt256",
];
const READ_ONLY_SETTING: (&str, &str) = ("readonly", "2");
const SETTINGS: [(&str, &str); 4] = [
    ("cancel_http_readonly_queries_on_client_close", "1"),
    ("default_format", FORMAT),
    ("http_write_exception_in_output_format", "0"),
    ("output_format_json_quote_64bit_integers", "0"),
];
const SYSTEM_DATABASES: [&str; 3] = ["INFORMATION_SCHEMA", "information_schema", "system"];
pub const TYPES: [&str; 24] = [
    "UInt8",
    "UInt16",
    "UInt32",
    "UInt64",
    "Int8",
    "Int16",
    "Int32",
    "Int64",
    "Float32",
    "Float64",
    "Decimal(18, 4)",
    "Bool",
    "String",
    "FixedString(16)",
    "UUID",
    "Date",
    "Date32",
    "DateTime",
    "DateTime64(3)",
    "Nullable(String)",
    "LowCardinality(String)",
    "Array(String)",
    "Map(String, String)",
    "JSON",
];

const VERSION_SQL: &str = "SELECT version(), currentDatabase()";

const OBJECTS_SQL: &str = "SELECT name, engine FROM system.tables \
    WHERE database = {database:String} AND NOT is_temporary ORDER BY name";

const TABLE_SQL: &str = "SELECT engine, total_rows, primary_key, comment FROM system.tables \
    WHERE database = {database:String} AND name = {table:String}";

const FIELDS_SQL: &str = "SELECT name, type, default_kind, default_expression, comment \
    FROM system.columns WHERE database = {database:String} AND table = {table:String} \
    ORDER BY position";

pub struct Session {
    pub client: Client,
    pub database: String,
    pub endpoint: Url,
    pub password: String,
    pub read_only: bool,
    pub user: String,
}

pub struct Request<'a> {
    pub database: &'a str,
    pub parameters: &'a [(&'a str, &'a str)],
    pub query_id: &'a str,
    pub session: Option<&'a str>,
    pub sql: &'a str,
}

pub struct Table {
    pub comment: Option<String>,
    pub engine: String,
    pub primary_key: Vec<String>,
    pub rows: Option<u64>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode: TlsMode = tls_mode(&params.tls)?;
        let host: &str = required(&params.host, "host")?;
        let port: u16 = params.port.unwrap_or(DEFAULT_PORT);
        let server_name: Option<String> = match &params.tls {
            Some(tls) if mode != TlsMode::Disable => {
                tls.server_name.clone().filter(|name| !name.is_empty())
            }
            _ => None,
        };

        let mut builder: ClientBuilder = Client::builder()
            .http1_only()
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT);
        let scheme: &str = if mode == TlsMode::Disable {
            "http"
        } else {
            builder = builder.tls_backend_preconfigured(tls::config(mode, &params.tls)?);

            "https"
        };
        let address: String = match server_name {
            Some(name) => {
                builder = builder.resolve(&name, resolve(host, port).await?);

                name
            }
            None => host.to_string(),
        };

        let user: String = params
            .user
            .clone()
            .filter(|user| !user.is_empty())
            .unwrap_or_else(|| DEFAULT_USER.to_string());
        let requested: String = params.database.clone().unwrap_or_default();
        let mut session: Session = Session {
            client: builder.build().map_err(http::transport)?,
            database: requested.clone(),
            endpoint: endpoint(scheme, &address, port)?,
            password: params.password.clone().unwrap_or_default(),
            read_only: params.read_only,
            user,
        };

        let rows: Vec<Vec<Option<String>>> = session.rows(&requested, VERSION_SQL, &[]).await?;
        let row: &Vec<Option<String>> =
            rows.first().ok_or("The server didn't report its version")?;
        let server: String = format!("ClickHouse {}", cell(row, 0));
        let database: String = cell(row, 1);
        log::info!("Connected to {} on {}", database, server);
        session.database = database.clone();

        Ok((session, Connected { database, server }))
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        let rows: Vec<Vec<Option<String>>> =
            self.rows(&self.database, "SHOW DATABASES", &[]).await?;

        Ok(rows
            .iter()
            .map(|row| cell(row, 0))
            .filter(|name| !SYSTEM_DATABASES.contains(&name.as_str()))
            .map(|name| Named { name })
            .collect())
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let rows: Vec<Vec<Option<String>>> = self
            .rows(
                &params.database,
                OBJECTS_SQL,
                &[("database", &params.database)],
            )
            .await?;

        Ok(rows
            .iter()
            .map(|row| Object {
                kind: object_kind(&cell(row, 1)).to_string(),
                name: cell(row, 0),
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let object: &str = required(&params.object, "object")?;
        let database: &str = &params.database;
        let table: Table = self.table(database, object).await?;
        let columns: Vec<Column> = self
            .fields(database, object)
            .await?
            .into_iter()
            .map(|field| Column {
                editing: Some(Editing {
                    default: field.default,
                    nullable: field.nullable,
                    references: None,
                    values: values(&field.r#type),
                }),
                kind: kind(&field.r#type).to_string(),
                name: field.name,
                r#type: field.r#type,
            })
            .collect();

        let source: String = format!("{}.{}", quote(database), quote(object));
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
            source,
            filter,
            order_by(&params.sort, &columns, &quote(object), quote)?,
            limit + 1,
            offset
        );
        let mut rows: Vec<Vec<Option<String>>> = self.rows(database, &sql, &[]).await?;
        let next_page: Option<String> = if rows.len() > params.limit as usize {
            Some((offset + limit).to_string())
        } else {
            None
        };
        rows.truncate(params.limit as usize);

        let view: bool = object_kind(&table.engine) == "view";
        let small: bool = table.rows.unwrap_or_default() < EXACT_COUNT_THRESHOLD;
        let total: Option<Total> = match (view, table.rows, filter.is_empty(), small) {
            (true, _, _, _) => None,
            (false, Some(count), true, _) => Some(Total {
                count: count as i64,
                exact: true,
            }),
            (false, _, _, true) => {
                let counted: Vec<Vec<Option<String>>> = self
                    .rows(
                        database,
                        &format!("SELECT count() FROM {}{}", source, filter),
                        &[],
                    )
                    .await?;

                Some(Total {
                    count: counted
                        .first()
                        .and_then(|row| cell(row, 0).parse::<i64>().ok())
                        .unwrap_or_default(),
                    exact: true,
                })
            }
            _ => None,
        };

        Ok(Page {
            columns,
            next_page,
            primary_key: if view { Vec::new() } else { table.primary_key },
            rows,
            total,
        })
    }

    pub async fn table(&self, database: &str, object: &str) -> Result<Table, Error> {
        let rows: Vec<Vec<Option<String>>> = self
            .rows(
                database,
                TABLE_SQL,
                &[("database", database), ("table", object)],
            )
            .await?;
        let row: &Vec<Option<String>> = rows
            .first()
            .ok_or_else(|| format!("No such table: {}.{}", database, object))?;

        Ok(Table {
            comment: text(row, 3).filter(|comment| !comment.is_empty()),
            engine: cell(row, 0),
            primary_key: key_columns(&cell(row, 2)),
            rows: text(row, 1).and_then(|rows| rows.parse::<u64>().ok()),
        })
    }

    pub async fn fields(&self, database: &str, object: &str) -> Result<Vec<Field>, Error> {
        let rows: Vec<Vec<Option<String>>> = self
            .rows(
                database,
                FIELDS_SQL,
                &[("database", database), ("table", object)],
            )
            .await?;

        Ok(rows
            .iter()
            .map(|row| {
                let r#type: String = cell(row, 1);
                let expression: String = cell(row, 3);
                let default: Option<String> = match cell(row, 2).as_str() {
                    "DEFAULT" => Some(expression),
                    kind @ ("MATERIALIZED" | "ALIAS") => Some(format!("{} {}", kind, expression)),
                    _ => None,
                };

                Field {
                    comment: text(row, 4).filter(|comment| !comment.is_empty()),
                    default,
                    name: cell(row, 0),
                    nullable: nullable(&r#type),
                    r#type,
                }
            })
            .collect())
    }

    pub async fn rows(
        &self,
        database: &str,
        sql: &str,
        parameters: &[(&str, &str)],
    ) -> Result<Vec<Vec<Option<String>>>, Error> {
        let query_id: String = generated();
        let mut reader: Reader = self
            .open(Request {
                database,
                parameters,
                query_id: &query_id,
                session: None,
                sql,
            })
            .await?;

        reader.rows().await
    }

    pub async fn open(&self, request: Request<'_>) -> Result<Reader, Error> {
        let mut url: Url = self.endpoint.clone();
        {
            let mut pairs = url.query_pairs_mut();
            if !request.database.is_empty() {
                pairs.append_pair("database", request.database);
            }
            pairs.append_pair("query_id", request.query_id);
            for (name, value) in SETTINGS {
                pairs.append_pair(name, value);
            }
            if self.read_only {
                pairs.append_pair(READ_ONLY_SETTING.0, READ_ONLY_SETTING.1);
            }
            for (name, value) in request.parameters {
                pairs.append_pair(&format!("param_{}", name), &escaped(value));
            }
        }

        let response: Response = self
            .client
            .post(url)
            .header("X-ClickHouse-User", &self.user)
            .header("X-ClickHouse-Key", &self.password)
            .body(request.sql.to_string())
            .send()
            .await
            .map_err(http::transport)?;
        if !response.status().is_success() {
            return Err(http::failure(response).await);
        }

        Ok(Reader::new(response))
    }
}

pub fn endpoint(scheme: &str, host: &str, port: u16) -> Result<Url, Error> {
    let host: String = if host.contains(':') && !host.starts_with('[') {
        format!("[{}]", host)
    } else {
        host.to_string()
    };

    Url::parse(&format!("{}://{}:{}/", scheme, host, port))
        .map_err(|err| format!("Invalid host {}: {}", host, err).into())
}

async fn resolve(host: &str, port: u16) -> Result<SocketAddr, Error> {
    let mut addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|err| format!("Could not resolve {}: {}", host, err))?;

    addresses
        .next()
        .ok_or_else(|| format!("Could not resolve {}", host).into())
}

fn generated() -> String {
    format!(
        "recordcrate-{:016x}",
        RandomState::new().build_hasher().finish()
    )
}

fn escaped(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
}

pub fn object_kind(engine: &str) -> &'static str {
    if engine.ends_with("View") {
        return "view";
    }

    "table"
}

pub fn key_columns(key: &str) -> Vec<String> {
    let mut key: &str = key.trim();
    let tokens: Vec<structure::Token> = structure::tokens(key);
    if tokens.first().is_some_and(|token| token.symbol(key, '('))
        && structure::closing(key, &tokens, 0) == Some(tokens.len() - 1)
    {
        key = key[1..key.len() - 1].trim();
    }
    if key.is_empty() || key == "tuple()" {
        return Vec::new();
    }

    structure::split(key)
        .into_iter()
        .map(|part| match structure::tokens(part).as_slice() {
            [token] => token.identifier(part).unwrap_or_else(|| part.to_string()),
            _ => part.to_string(),
        })
        .collect()
}

pub fn inside<'a>(r#type: &'a str, wrapper: &str) -> Option<&'a str> {
    let r#type: &str = r#type.trim();
    let open: usize = wrapper.len();
    let name: &str = r#type.get(..open)?;
    if !name.eq_ignore_ascii_case(wrapper)
        || r#type.as_bytes().get(open) != Some(&b'(')
        || !r#type.ends_with(')')
    {
        return None;
    }

    Some(r#type[open + 1..r#type.len() - 1].trim())
}

pub fn unwrapped(r#type: &str) -> &str {
    let mut current: &str = r#type.trim();
    loop {
        match inside(current, "Nullable").or_else(|| inside(current, "LowCardinality")) {
            Some(inner) => current = inner,
            None => return current,
        }
    }
}

pub fn nullable(r#type: &str) -> bool {
    let base: &str = inside(r#type, "LowCardinality").unwrap_or(r#type);

    inside(base, "Nullable").is_some()
}

pub fn kind(r#type: &str) -> &'static str {
    let name: &str = unwrapped(r#type)
        .split('(')
        .next()
        .unwrap_or_default()
        .trim();
    if INTEGER_TYPES.contains(&name) {
        return "integer";
    }

    match name {
        "Float32" | "Float64" | "BFloat16" => "float",
        "Decimal" | "Decimal32" | "Decimal64" | "Decimal128" | "Decimal256" => "decimal",
        "Bool" => "boolean",
        "Date" | "Date32" => "date",
        "DateTime" | "DateTime64" => "timestamp",
        "UUID" => "uuid",
        "JSON" | "Object" | "Map" | "Array" | "Tuple" | "Nested" => "json",
        "String" | "FixedString" => "text",
        _ => "other",
    }
}

pub fn values(r#type: &str) -> Option<Vec<String>> {
    let base: &str = unwrapped(r#type);
    let inner: &str = inside(base, "Enum8").or_else(|| inside(base, "Enum16"))?;
    let mut values: Vec<String> = Vec::new();
    let mut current: String = String::new();
    let mut quoted: bool = false;
    let mut characters = inner.chars().peekable();
    while let Some(character) = characters.next() {
        match (quoted, character) {
            (false, '\'') => quoted = true,
            (true, '\\') => current.extend(characters.next()),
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

pub fn quote(identifier: &str) -> String {
    format!("`{}`", identifier.replace('\\', "\\\\").replace('`', "``"))
}

pub fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

pub fn text(row: &[Option<String>], index: usize) -> Option<String> {
    row.get(index).cloned().flatten()
}

pub fn cell(row: &[Option<String>], index: usize) -> String {
    text(row, index).unwrap_or_default()
}
