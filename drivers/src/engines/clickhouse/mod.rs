pub mod alter;
pub mod explain;
pub mod http;
pub mod import;
pub mod structure;

use crate::Error;
use crate::engines::clickhouse::http::{FORMAT, Header, Reader};
use crate::engines::import::Imported;
use crate::engines::plan::Explanation;
use crate::engines::queries::{CANCELLED, Queries};
use crate::engines::reconnect::{self, Build, KEEPALIVE_IDLE, Pool};
use crate::engines::results::{Rest, Results};
use crate::engines::structure::{
    Altered, Definition, Field, Token, closing, parenthesized, replacing, split, tokens,
};
use crate::engines::{
    Batch, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, TlsMode, Total,
    keyword, offset, order_by, required, tls, tls_mode, transport, unrenderable, where_clause,
};
use crate::params::{Alter, Browse, Connect, Execute, Explain, Import, Objects, Source, Structure};
use reqwest::{Client, ClientBuilder, Response, Url};
use rustls::ClientConfig;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard, Notify};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_PORT: u16 = 8123;
const DEFAULT_USER: &str = "default";
const EXACT_COUNT_THRESHOLD: u64 = 1_000_000;
const MAX_QUERY_ID: usize = 128;
const INTEGER_TYPES: [&str; 12] = [
    "Int8", "Int16", "Int32", "Int64", "Int128", "Int256", "UInt8", "UInt16", "UInt32", "UInt64",
    "UInt128", "UInt256",
];
const READ_ONLY_SETTING: (&str, &str) = ("readonly", "2");
const SESSION_GONE: &str = "SESSION_NOT_FOUND";
const SESSION_TIMEOUT: &str = "3600";
const SETTINGS: [(&str, &str); 5] = [
    ("cancel_http_readonly_queries_on_client_close", "1"),
    ("default_format", FORMAT),
    ("http_write_exception_in_output_format", "0"),
    ("output_format_json_quote_64bit_integers", "0"),
    ("replace_running_query", "1"),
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

const FUNCTIONS_SQL: &str = "SELECT name, create_query FROM system.functions \
    WHERE origin = 'SQLUserDefined' ORDER BY name";

const FUNCTION_SQL: &str = "SELECT create_query FROM system.functions \
    WHERE origin = 'SQLUserDefined' AND name = {name:String}";

const TABLE_SQL: &str = "SELECT engine, total_rows, primary_key, comment FROM system.tables \
    WHERE database = {database:String} AND name = {table:String}";

const FIELDS_SQL: &str = "SELECT name, type, default_kind, default_expression, comment \
    FROM system.columns WHERE database = {database:String} AND table = {table:String} \
    ORDER BY position";

pub struct Session {
    pub client: Pool,
    pub database: String,
    pub endpoint: Url,
    pub password: String,
    pub queries: Queries<Arc<Notify>>,
    pub read_only: bool,
    pub results: Arc<Results<Tail>>,
    pub sessions: Mutex<HashMap<String, Arc<Slot>>>,
    pub user: String,
}

pub struct Tail {
    client: Client,
    ended: bool,
    kill: Url,
    next: Option<Vec<Option<String>>>,
    password: String,
    query_id: String,
    reader: Reader,
    user: String,
}

pub struct Slot {
    pub id: String,
    pub started: AtomicBool,
    pub turn: Mutex<()>,
}

pub struct Request<'a> {
    pub database: &'a str,
    pub parameters: &'a [(&'a str, &'a str)],
    pub query_id: &'a str,
    pub session: Option<&'a Slot>,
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

        let secure: Option<ClientConfig> = match mode {
            TlsMode::Disable => None,
            mode => Some(tls::config(mode, &params.tls)?),
        };
        let scheme: &str = if secure.is_some() { "https" } else { "http" };
        let resolved: Option<(String, SocketAddr)> = match server_name {
            Some(name) => Some((name, resolve(host, port).await?)),
            None => None,
        };
        let address: String = match &resolved {
            Some((name, _)) => name.clone(),
            None => host.to_string(),
        };
        let build: Build = Box::new(move || {
            let mut builder: ClientBuilder = Client::builder()
                .http1_only()
                .no_proxy()
                .connect_timeout(CONNECT_TIMEOUT)
                .tcp_keepalive(KEEPALIVE_IDLE);
            if let Some(secure) = &secure {
                builder = builder.tls_backend_preconfigured(secure.clone());
            }
            if let Some((name, address)) = &resolved {
                builder = builder.resolve(name, *address);
            }

            builder.build().map_err(transport)
        });

        let user: String = params
            .user
            .clone()
            .filter(|user| !user.is_empty())
            .unwrap_or_else(|| DEFAULT_USER.to_string());
        let requested: String = params.database.clone().unwrap_or_default();
        let mut session: Session = Session {
            client: Pool::new(build)?,
            database: requested.clone(),
            endpoint: endpoint(scheme, &address, port)?,
            password: params.password.clone().unwrap_or_default(),
            queries: Queries::default(),
            read_only: params.read_only,
            results: Arc::default(),
            sessions: Mutex::new(HashMap::new()),
            user,
        };

        let rows: Vec<Vec<Option<String>>> = session.rows(&requested, VERSION_SQL, &[]).await?;
        let row: &Vec<Option<String>> =
            rows.first().ok_or("The server didn't report its version")?;
        let server: String = format!("ClickHouse {}", cell(row, 0));
        let database: String = cell(row, 1);
        log::info!("Connected to {} on {}", database, server);
        session.database = database.clone();

        Ok((
            session,
            Connected {
                database,
                import_limit: Some(0),
                server,
            },
        ))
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

        let functions: Vec<Vec<Option<String>>> =
            self.rows(&params.database, FUNCTIONS_SQL, &[]).await?;

        Ok(rows
            .iter()
            .map(|row| {
                let engine: String = cell(row, 1);
                let kind: &str = match engine.as_str() {
                    "MaterializedView" => "materialized_view",
                    engine => object_kind(engine),
                };

                Object {
                    kind: kind.to_string(),
                    name: cell(row, 0),
                    signature: None,
                }
            })
            .chain(functions.iter().map(|row| Object {
                kind: "function".to_string(),
                name: cell(row, 0),
                signature: Some(parameters(&cell(row, 1))),
            }))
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

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        let database: &str = &params.database;
        let object: &str = &params.object;
        let missing: String = format!(
            "No such {}: {}.{}",
            params.kind.replace('_', " "),
            database,
            object
        );
        let engine: &str = match params.kind.as_str() {
            "view" => "View",
            "materialized_view" => "MaterializedView",
            "function" => {
                let rows: Vec<Vec<Option<String>>> = self
                    .rows(database, FUNCTION_SQL, &[("name", object)])
                    .await?;
                let ddl: String = rows.first().map(|row| cell(row, 0)).ok_or(missing)?;

                return Ok(replacing(&ddl, "OR REPLACE"));
            }
            kind => return Err(unrenderable("ClickHouse", kind)),
        };

        let rows: Vec<Vec<Option<String>>> = self
            .rows(
                database,
                TABLE_SQL,
                &[("database", database), ("table", object)],
            )
            .await?;
        if rows.first().map(|row| cell(row, 0)).as_deref() != Some(engine) {
            return Err(missing.into());
        }
        let created: Vec<Vec<Option<String>>> = self
            .rows(
                database,
                &format!("SHOW CREATE TABLE {}.{}", quote(database), quote(object)),
                &[],
            )
            .await?;
        let ddl: String = created.first().map(|row| cell(row, 0)).unwrap_or_default();
        if params.kind == "view" {
            return Ok(replacing(&ddl, "OR REPLACE"));
        }

        Ok(ddl)
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let object: &str = required(&params.object, "object")?;

        structure::inspect(self, &params.database, object).await
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let object: &str = required(&params.object, "object")?;
        let database: &str = &params.database;
        let creating: bool = params
            .changes
            .first()
            .is_some_and(|change| change.op == "create_table");
        let current: Option<Definition> = if creating {
            None
        } else {
            Some(structure::inspect(self, database, object).await?)
        };
        let steps: Vec<alter::Step> =
            alter::plan(database, object, current.as_ref(), &params.changes)?;
        let statements: Vec<String> = steps.iter().map(|step| step.sql.clone()).collect();
        if params.preview {
            return Ok(Altered { statements });
        }

        alter::run(self, database, &steps).await?;
        log::info!(
            "Altered {}.{} with {} statements",
            database,
            object,
            steps.len()
        );

        Ok(Altered { statements })
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        checked(&params.query_id)?;
        self.queries.register(&params.query_id)?;
        let slot: Option<Arc<Slot>> = match params.session.as_deref() {
            Some(session) => Some(self.slot(session).await),
            None => None,
        };
        let _turn: Option<MutexGuard<'_, ()>> = match &slot {
            Some(slot) => Some(slot.turn.lock().await),
            None => None,
        };

        let notify: Arc<Notify> = Arc::new(Notify::new());
        let outcome: Result<(Outcome, Option<Tail>), Error> =
            match self.queries.start(&params.query_id, Arc::clone(&notify)) {
                Ok(()) => tokio::select! {
                    outcome = self.run(&params, slot.as_deref()) => outcome,
                    _ = notify.notified() => {
                        self.kill(&params.query_id).await;

                        Err(CANCELLED.into())
                    }
                },
                Err(err) => Err(err),
            };
        let outcome: Result<Outcome, Error> = outcome.map(|(outcome, tail)| {
            if let Some(tail) = tail {
                self.results
                    .keep(&params.query_id, params.session.as_deref(), tail);
            }

            outcome
        });

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        if params.analyze {
            return Err("ClickHouse can't analyze statements".into());
        }
        checked(&params.query_id)?;
        self.queries.register(&params.query_id)?;
        let slot: Option<Arc<Slot>> = match params.session.as_deref() {
            Some(session) => Some(self.slot(session).await),
            None => None,
        };
        let _turn: Option<MutexGuard<'_, ()>> = match &slot {
            Some(slot) => Some(slot.turn.lock().await),
            None => None,
        };

        let notify: Arc<Notify> = Arc::new(Notify::new());
        let outcome: Result<Explanation, Error> =
            match self.queries.start(&params.query_id, Arc::clone(&notify)) {
                Ok(()) => tokio::select! {
                    outcome = explain::explain(self, &params, slot.as_deref()) => outcome,
                    _ = notify.notified() => {
                        self.kill(&params.query_id).await;

                        Err(CANCELLED.into())
                    }
                },
                Err(err) => Err(err),
            };

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        if self.read_only {
            return Err(READ_ONLY.into());
        }

        import::import(self, &params).await
    }

    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        if self
            .queries
            .cancel(query_id, |notify| notify.notify_one())
            .is_some()
        {
            log::info!("Cancelling query {}", query_id);
        }

        Ok(())
    }

    pub async fn end_session(&self, session: &str) {
        if self.sessions.lock().await.remove(session).is_some() {
            log::info!("Forgot session {}", session);
        }
    }

    async fn run(
        &self,
        params: &Execute,
        slot: Option<&Slot>,
    ) -> Result<(Outcome, Option<Tail>), Error> {
        let mut reader: Reader = self
            .open(Request {
                database: &params.database,
                parameters: &[],
                query_id: &params.query_id,
                session: slot,
                sql: &params.statement,
            })
            .await?;
        let affected: Option<u64> = if keyword(&params.statement) == "INSERT" {
            reader.written
        } else {
            None
        };
        let header: Header = match reader.header().await? {
            Some(header) => header,
            None => {
                let outcome: Outcome = Outcome {
                    affected,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    truncated: false,
                };

                return Ok((outcome, None));
            }
        };

        let columns: Vec<Column> = header
            .names
            .into_iter()
            .zip(header.types)
            .map(|(name, r#type)| Column {
                editing: None,
                kind: kind(&r#type).to_string(),
                name,
                r#type,
            })
            .collect();
        let limit: usize = params.limit as usize;
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        let mut next: Option<Vec<Option<String>>> = None;
        while let Some(row) = reader.row().await? {
            if rows.len() == limit {
                next = Some(row);

                break;
            }
            rows.push(row);
        }
        let truncated: bool = next.is_some();
        let outcome: Outcome = Outcome {
            affected,
            columns,
            rows,
            truncated,
        };
        if !truncated {
            return Ok((outcome, None));
        }
        if !params.keep {
            drop(reader);
            self.kill(&params.query_id).await;

            return Ok((outcome, None));
        }

        let kill: Url = self.url(&Request {
            database: &self.database,
            parameters: &[],
            query_id: &generated(),
            session: None,
            sql: "",
        });
        let tail: Tail = Tail {
            client: self.client.current(),
            ended: false,
            kill,
            next,
            password: self.password.clone(),
            query_id: params.query_id.clone(),
            reader,
            user: self.user.clone(),
        };

        Ok((outcome, Some(tail)))
    }

    async fn kill(&self, query_id: &str) {
        let sql: String = format!("KILL QUERY WHERE query_id = {} SYNC", literal(query_id));
        match self.rows(&self.database, &sql, &[]).await {
            Ok(_) => log::debug!("Stopped query {}", query_id),
            Err(err) => log::warn!("Could not stop query {}: {}", query_id, err),
        }
    }

    pub async fn reconnect(&self, session: Option<&str>) {
        let session: &str = match session {
            Some(session) => session,
            None => return,
        };
        self.sessions
            .lock()
            .await
            .insert(session.to_string(), Arc::new(fresh()));
        log::info!("Started a new server session for session {}", session);
    }

    async fn slot(&self, session: &str) -> Arc<Slot> {
        let mut sessions = self.sessions.lock().await;
        let slot: &Arc<Slot> = sessions
            .entry(session.to_string())
            .or_insert_with(|| Arc::new(fresh()));

        Arc::clone(slot)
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
        let url: Url = self.url(&request);
        let client: Client = self.client.current();
        let reader: Reader = match post(&client, url, &self.user, &self.password, request.sql).await
        {
            Err(failure)
                if request.session.is_some() && failure.to_string().contains(SESSION_GONE) =>
            {
                return Err(reconnect::lost(failure));
            }
            reader => reader?,
        };
        if let Some(slot) = request.session {
            slot.started.store(true, Ordering::SeqCst);
        }

        Ok(reader)
    }

    fn url(&self, request: &Request<'_>) -> Url {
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
            if let Some(slot) = request.session {
                pairs.append_pair("session_id", &slot.id);
                pairs.append_pair("session_timeout", SESSION_TIMEOUT);
                if slot.started.load(Ordering::SeqCst) {
                    pairs.append_pair("session_check", "1");
                }
            }
            for (name, value) in request.parameters {
                pairs.append_pair(&format!("param_{}", name), &escaped(value));
            }
        }

        url
    }
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        let mut rows: Vec<Vec<Option<String>>> = self.next.take().into_iter().collect();
        loop {
            let row: Vec<Option<String>> = match self.reader.row().await? {
                Some(row) => row,
                None => {
                    self.ended = true;

                    break;
                }
            };
            if rows.len() == limit {
                self.next = Some(row);

                break;
            }
            rows.push(row);
        }

        Ok(Batch {
            more: self.next.is_some(),
            rows,
        })
    }

    async fn release(self) {
        drop(self.reader);
        if self.ended {
            return;
        }

        let sql: String = format!(
            "KILL QUERY WHERE query_id = {} SYNC",
            literal(&self.query_id)
        );
        let killed: Result<Vec<Vec<Option<String>>>, Error> =
            match post(&self.client, self.kill, &self.user, &self.password, &sql).await {
                Ok(mut reader) => reader.rows().await,
                Err(err) => Err(err),
            };
        match killed {
            Ok(_) => log::debug!("Stopped query {}", self.query_id),
            Err(err) => log::warn!("Could not stop query {}: {}", self.query_id, err),
        }
    }
}

async fn post(
    client: &Client,
    url: Url,
    user: &str,
    password: &str,
    sql: &str,
) -> Result<Reader, Error> {
    let response: Response = client
        .post(url)
        .header("X-ClickHouse-User", user)
        .header("X-ClickHouse-Key", password)
        .body(sql.to_string())
        .send()
        .await
        .map_err(reconnect::sending)?;
    if !response.status().is_success() {
        return Err(http::failure(response).await);
    }

    Ok(Reader::new(response))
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

fn checked(query_id: &str) -> Result<(), Error> {
    let valid: bool = !query_id.is_empty()
        && query_id.len() <= MAX_QUERY_ID
        && query_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_".contains(character));
    if !valid {
        return Err(format!("Invalid query_id: {}", query_id).into());
    }

    Ok(())
}

fn fresh() -> Slot {
    Slot {
        id: generated(),
        started: AtomicBool::new(false),
        turn: Mutex::new(()),
    }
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

pub fn parameters(create: &str) -> String {
    let tokens: Vec<Token> = tokens(create);
    let Some(start) = tokens.iter().position(|token| token.is(create, "AS")) else {
        return String::new();
    };
    match tokens.get(start + 1) {
        Some(token) if token.symbol(create, '(') => parenthesized(create, &tokens, start + 1)
            .map(|(inside, _)| inside.to_string())
            .unwrap_or_default(),
        Some(token) => token.text(create).to_string(),
        None => String::new(),
    }
}

pub fn key_columns(key: &str) -> Vec<String> {
    let mut key: &str = key.trim();
    let parsed: Vec<Token> = tokens(key);
    if parsed.first().is_some_and(|token| token.symbol(key, '('))
        && closing(key, &parsed, 0) == Some(parsed.len() - 1)
    {
        key = key[1..key.len() - 1].trim();
    }
    if key.is_empty() || key == "tuple()" {
        return Vec::new();
    }

    split(key)
        .into_iter()
        .map(|part| match tokens(part).as_slice() {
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
