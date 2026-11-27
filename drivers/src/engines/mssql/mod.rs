pub mod alter;
pub mod apply;
pub mod definition;
pub mod execute;
pub mod explain;
pub mod graph;
pub mod import;
pub mod structure;
pub mod values;

use crate::Error;
use crate::engines::graph::Diagram;
use crate::engines::import::{ENDED, Imported, Transactions};
use crate::engines::plan::Explanation;
use crate::engines::queries::Queries;
use crate::engines::reconnect::{self, CHECK_TIMEOUT, Idle, LOST_SESSION};
use crate::engines::results::Results;
use crate::engines::structure::{Altered, Definition, Token, closing, tokens};
use crate::engines::{
    Applied, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, Reference,
    TlsMode, Total, offset, order_by, required, tls_mode, where_clause,
};
use crate::params::{
    Alter, Apply, Browse, Connect, Execute, Explain, Finish, Graph, Import, Objects, Source,
    Structure, Tls,
};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tiberius::{
    AuthMethod, Client, Config, EncryptionLevel, QueryItem, QueryStream, Row, SqlBrowser, ToSql,
};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, MutexGuard, Notify};
use tokio::task::JoinHandle;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const APPLICATION_NAME: &str = "Recordcrate";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_DATABASE: &str = "master";
pub const DEFAULT_PORT: u16 = 1433;
const EXACT_COUNT_LIMIT: i64 = 1_000_000;
const MULTIPLE_STATEMENTS: &str = "Filters can't contain more than one statement";
const UNBALANCED: &str = "Filters can't close parentheses they didn't open";
pub const TYPES: [&str; 20] = [
    "bigint",
    "int",
    "smallint",
    "tinyint",
    "bit",
    "decimal(18,2)",
    "money",
    "float",
    "real",
    "nvarchar(255)",
    "nvarchar(max)",
    "varchar(255)",
    "char(10)",
    "uniqueidentifier",
    "date",
    "datetime2",
    "datetimeoffset",
    "time",
    "varbinary(max)",
    "xml",
];

const VERSION_SQL: &str = "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), \
    CAST(SERVERPROPERTY('Edition') AS nvarchar(128)), DB_NAME()";

const DATABASES_SQL: &str = "SELECT name FROM sys.databases \
    WHERE name NOT IN (N'tempdb', N'model', N'msdb') AND state = 0 AND HAS_DBACCESS(name) = 1 \
    ORDER BY name";

const SCHEMAS_SQL: &str = "SELECT name FROM sys.schemas \
    WHERE schema_id < 16384 AND name NOT IN (N'sys', N'INFORMATION_SCHEMA', N'guest') \
    ORDER BY name";

const OBJECTS_SQL: &str = "SELECT name, CASE type WHEN 'U' THEN 'table' WHEN 'V' THEN 'view' \
        WHEN 'P' THEN 'procedure' WHEN 'SO' THEN 'sequence' ELSE 'function' END \
    FROM sys.objects WHERE schema_id = SCHEMA_ID(@P1) \
    AND type IN ('U', 'V', 'FN', 'IF', 'TF', 'P', 'SO') AND is_ms_shipped = 0 \
    UNION ALL \
    SELECT name, 'type' FROM sys.types WHERE schema_id = SCHEMA_ID(@P1) AND is_user_defined = 1 \
    ORDER BY name";

const PARAMETERS_SQL: &str = "SELECT o.name, t.name, b.name, CAST(p.max_length AS int), \
    CAST(p.precision AS int), CAST(p.scale AS int), p.is_output, \
    CAST(t.is_user_defined AS bit), SCHEMA_NAME(t.schema_id) \
    FROM sys.parameters p \
    JOIN sys.objects o ON o.object_id = p.object_id \
    JOIN sys.types t ON t.user_type_id = p.user_type_id \
    LEFT JOIN sys.types b ON b.user_type_id = p.system_type_id \
    WHERE o.schema_id = SCHEMA_ID(@P1) AND o.type IN ('FN', 'IF', 'TF', 'P') \
    AND p.parameter_id > 0 ORDER BY o.name, p.parameter_id";

const RELATION_SQL: &str = "SELECT object_id, CAST(CASE type WHEN 'V' THEN 1 ELSE 0 END AS bit) \
    FROM sys.objects WHERE schema_id = SCHEMA_ID(@P1) AND name = @P2 AND type IN ('U', 'V')";

const INFO_SQL: &str = "SELECT c.name, t.name, b.name, CAST(c.max_length AS int), \
    CAST(c.precision AS int), CAST(c.scale AS int), c.is_nullable, \
    CAST(t.is_user_defined AS bit), SCHEMA_NAME(t.schema_id), \
    d.definition, d.name, CAST(i.seed_value AS nvarchar(64)), \
    CAST(i.increment_value AS nvarchar(64)), m.definition, \
    CAST(e.value AS nvarchar(max)), r.schema_name, r.table_name, r.column_name \
    FROM sys.columns c \
    JOIN sys.types t ON t.user_type_id = c.user_type_id \
    LEFT JOIN sys.types b ON b.user_type_id = c.system_type_id \
    LEFT JOIN sys.default_constraints d ON d.object_id = c.default_object_id \
    LEFT JOIN sys.identity_columns i ON i.object_id = c.object_id AND i.column_id = c.column_id \
    LEFT JOIN sys.computed_columns m ON m.object_id = c.object_id AND m.column_id = c.column_id \
    LEFT JOIN sys.extended_properties e ON e.class = 1 AND e.major_id = c.object_id \
        AND e.minor_id = c.column_id AND e.name = N'MS_Description' \
    OUTER APPLY ( \
        SELECT TOP 1 SCHEMA_NAME(rt.schema_id) AS schema_name, rt.name AS table_name, \
            rc.name AS column_name \
        FROM sys.foreign_key_columns k \
        JOIN sys.foreign_keys f ON f.object_id = k.constraint_object_id \
        JOIN sys.objects rt ON rt.object_id = k.referenced_object_id \
        JOIN sys.columns rc ON rc.object_id = k.referenced_object_id \
            AND rc.column_id = k.referenced_column_id \
        WHERE k.parent_object_id = c.object_id AND k.parent_column_id = c.column_id \
        AND NOT EXISTS (SELECT 1 FROM sys.foreign_key_columns o \
            WHERE o.constraint_object_id = k.constraint_object_id AND o.constraint_column_id > 1) \
        ORDER BY f.name \
    ) r \
    WHERE c.object_id = @P1 ORDER BY c.column_id";

const PRIMARY_KEY_SQL: &str = "SELECT c.name FROM sys.indexes i \
    JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id \
    JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id \
    WHERE i.object_id = @P1 AND i.is_primary_key = 1 AND k.key_ordinal > 0 \
    ORDER BY k.key_ordinal";

const ROW_COUNT_SQL: &str = "SELECT CAST(SUM(row_count) AS bigint) \
    FROM sys.dm_db_partition_stats WHERE object_id = @P1 AND index_id IN (0, 1)";

type Key = (String, Option<String>);

pub type Connection = Client<Compat<TcpStream>>;

pub struct Settings {
    pub host: String,
    pub mode: TlsMode,
    pub password: String,
    pub port: u16,
    pub tls: Option<Tls>,
    pub user: String,
}

pub struct Session {
    pub database: String,
    pub imports: Transactions<Link>,
    pub links: Mutex<HashMap<Key, Arc<Link>>>,
    pub queries: Queries<Arc<Notify>>,
    pub read_only: bool,
    pub results: Arc<Results<execute::Tail>>,
    pub settings: Settings,
}

pub struct Link {
    pub broken: AtomicBool,
    pub client: Mutex<Connection>,
    pub idle: Idle,
}

pub struct Info {
    pub cast: String,
    pub comment: Option<String>,
    pub computed: Option<String>,
    pub default: Option<String>,
    pub default_name: Option<String>,
    pub identity: Option<String>,
    pub name: String,
    pub nullable: bool,
    pub references: Option<Reference>,
    pub system: String,
    pub r#type: String,
}

pub struct Relation {
    pub id: i32,
    pub view: bool,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let settings: Settings = Settings {
            host: required(&params.host, "host")?.to_string(),
            mode: tls_mode(&params.tls)?,
            password: params.password.clone().unwrap_or_default(),
            port: params.port.unwrap_or(DEFAULT_PORT),
            tls: params.tls.clone(),
            user: required(&params.user, "user")?.to_string(),
        };
        let requested: String = params
            .database
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| DEFAULT_DATABASE.to_string());

        let mut client: Connection = open(&settings, &requested).await?;
        let rows: Vec<Row> = fetch(&mut client, VERSION_SQL, &[]).await?;
        let row: &Row = rows.first().ok_or("The server didn't report its version")?;
        let version: String = text(row, 0).unwrap_or_default();
        let edition: String = text(row, 1).unwrap_or_default();
        let database: String = text(row, 2).unwrap_or(requested);
        let edition: &str = edition.split(" (").next().unwrap_or_default();
        let server: String = format!("Microsoft SQL Server {} {}", version, edition)
            .trim_end()
            .to_string();
        log::info!("Connected to {} on {}", database, server);

        let link: Link = Link {
            broken: AtomicBool::new(false),
            client: Mutex::new(client),
            idle: Idle::default(),
        };
        let session: Session = Session {
            database: database.clone(),
            imports: Transactions::default(),
            links: Mutex::new(HashMap::from([((database.clone(), None), Arc::new(link))])),
            queries: Queries::default(),
            read_only: params.read_only,
            results: Arc::default(),
            settings,
        };

        Ok((
            session,
            Connected {
                database,
                import_limit: None,
                server,
            },
        ))
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        let rows: Vec<Row> = self.fetch(&self.database, DATABASES_SQL, &[]).await?;

        Ok(rows.iter().map(named).collect())
    }

    pub async fn schemas(&self, database: &str) -> Result<Vec<Named>, Error> {
        let rows: Vec<Row> = self.fetch(database, SCHEMAS_SQL, &[]).await?;

        Ok(rows.iter().map(named).collect())
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let rows: Vec<Row> = self
            .fetch(&params.database, OBJECTS_SQL, &[&schema])
            .await?;
        let parameters: Vec<Row> = self
            .fetch(&params.database, PARAMETERS_SQL, &[&schema])
            .await?;
        let mut signatures: HashMap<String, Vec<String>> = HashMap::new();
        for row in &parameters {
            let (_, _, display): (String, String, String) = declared_type(row);
            let output: &str = if integer(row, 6) == Some(1) {
                " OUTPUT"
            } else {
                ""
            };
            signatures
                .entry(text(row, 0).unwrap_or_default())
                .or_default()
                .push(format!("{}{}", display, output));
        }

        Ok(rows
            .iter()
            .map(|row| {
                let kind: String = text(row, 1).unwrap_or_default();
                let name: String = text(row, 0).unwrap_or_default();
                let signature: Option<String> = match kind.as_str() {
                    "function" | "procedure" => Some(
                        signatures
                            .get(&name)
                            .map(|parts| parts.join(", "))
                            .unwrap_or_default(),
                    ),
                    _ => None,
                };

                Object {
                    kind,
                    name,
                    signature,
                }
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        if let Some(filter) = &params.filter {
            single_statement(filter)?;
        }
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let outcome: Result<Page, Error> = browse(&mut client, schema, object, &params).await;

        link.settle(outcome)
    }

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let outcome: Result<Applied, Error> =
            apply::apply(&mut client, schema, object, &params).await;

        link.settle(outcome)
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let outcome: Result<String, Error> = definition::render(&mut client, schema, params).await;

        link.settle(outcome)
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let outcome: Result<Definition, Error> = async {
            let id: i32 = relation(&mut client, schema, object).await?.id;
            let inspected: structure::Inspected =
                structure::inspect(&mut client, id, schema, object).await?;

            Ok(inspected.definition)
        }
        .await;

        link.settle(outcome)
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let outcome: Result<Altered, Error> = async {
            let creating: bool = params
                .changes
                .first()
                .is_some_and(|change| change.op == "create_table");
            let current: Option<structure::Inspected> = if creating {
                None
            } else {
                let id: i32 = relation(&mut client, schema, object).await?.id;
                Some(structure::inspect(&mut client, id, schema, object).await?)
            };
            let steps: Vec<alter::Step> =
                alter::plan(schema, object, current.as_ref(), &params.changes)?;
            let statements: Vec<String> = steps.iter().map(|step| step.sql.clone()).collect();
            if params.preview {
                return Ok(Altered { statements });
            }

            alter::run(&mut client, &steps).await?;
            log::info!(
                "Altered {}.{} with {} statements",
                schema,
                object,
                steps.len()
            );

            Ok(Altered { statements })
        }
        .await;

        link.settle(outcome)
    }

    pub async fn graph(&self, params: Graph) -> Result<Diagram, Error> {
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let outcome: Result<Diagram, Error> =
            graph::inspect(&mut client, params.schema.as_deref()).await;

        link.settle(outcome)
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.queries.register(&params.query_id)?;
        if let Err(err) = execute::guard(&params.statement, self.read_only) {
            return self.queries.finish(&params.query_id, Err(err));
        }
        let link: Arc<Link> = match self.link(&params.database, params.session.as_deref()).await {
            Ok(link) => link,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        if params.keep && params.session.is_some() {
            return self.keep(params, link).await;
        }

        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let notify: Arc<Notify> = Arc::new(Notify::new());
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&notify)) {
            return self.queries.finish(&params.query_id, Err(err));
        }
        let request: execute::Request<'_> = execute::Request {
            limit: params.limit as usize,
            plans: false,
            statement: &params.statement,
        };
        let outcome: Result<Outcome, Error> =
            execute::run(&link, &mut client, &request, &notify, self.read_only, None).await;
        let outcome: Result<Outcome, Error> = link.settle(outcome);
        drop(client);
        if link.broken.load(Ordering::SeqCst) {
            self.forget(&link).await;
        }

        self.queries.finish(&params.query_id, outcome)
    }

    async fn keep(&self, params: Execute, link: Arc<Link>) -> Result<Outcome, Error> {
        let notify: Arc<Notify> = Arc::new(Notify::new());
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&notify)) {
            return self.queries.finish(&params.query_id, Err(err));
        }

        // The stream borrows the connection, so it lives in a task that answers fetches.
        let (mut pager, asks, answered) = execute::pager();
        let running: Arc<Link> = Arc::clone(&link);
        let statement: String = params.statement.clone();
        let limit: usize = params.limit as usize;
        let read_only: bool = self.read_only;
        let task: JoinHandle<()> = tokio::spawn(async move {
            let mut client: MutexGuard<'_, Connection> = running.client.lock().await;
            let request: execute::Request<'_> = execute::Request {
                limit,
                plans: false,
                statement: &statement,
            };
            let outcome: Result<Outcome, Error> = execute::run(
                &running,
                &mut client,
                &request,
                &notify,
                read_only,
                Some(&mut pager),
            )
            .await;
            pager.settle(running.settle(outcome));
        });

        let outcome: Result<Outcome, Error> = match answered.await {
            Ok(Ok((outcome, true))) => {
                let tail: execute::Tail = execute::Tail { asks, task };
                self.results
                    .keep(&params.query_id, params.session.as_deref(), tail);

                Ok(outcome)
            }
            Ok(Ok((outcome, false))) => Ok(outcome),
            Ok(Err(err)) => Err(err),
            Err(_) => Err("The connection closed before the statement answered".into()),
        };
        if link.broken.load(Ordering::SeqCst) {
            self.forget(&link).await;
        }

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        self.queries.register(&params.query_id)?;
        if let Err(err) = execute::guard(&params.statement, self.read_only && params.analyze) {
            return self.queries.finish(&params.query_id, Err(err));
        }
        let link: Arc<Link> = match self.link(&params.database, params.session.as_deref()).await {
            Ok(link) => link,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };

        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let notify: Arc<Notify> = Arc::new(Notify::new());
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&notify)) {
            return self.queries.finish(&params.query_id, Err(err));
        }
        let outcome: Result<Explanation, Error> =
            explain::explain(&link, &mut client, &params, &notify, self.read_only).await;
        let outcome: Result<Explanation, Error> = link.settle(outcome);
        drop(client);
        if link.broken.load(Ordering::SeqCst) {
            self.forget(&link).await;
        }

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        if self.read_only {
            return Err(READ_ONLY.into());
        }

        let id: &str = match params.transaction.as_deref() {
            Some(id) => id,
            None => {
                let link: Arc<Link> = self.link(&params.database, None).await?;
                let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
                let outcome: Result<Imported, Error> = async {
                    execute::execute(&mut client, import::BEGIN).await?;

                    import::run(&mut client, &params, Some(Finish::Commit)).await
                }
                .await;

                return link.settle(outcome);
            }
        };
        let link: Arc<Link> = match self.transaction(id, &params).await? {
            Some(link) => link,
            None => return Ok(Imported::all(0)),
        };
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        if !self.imports.holds(id, &link).await {
            return Err(ENDED.into());
        }

        let outcome: Result<Imported, Error> =
            import::run(&mut client, &params, params.finish).await;
        if outcome.is_err() || params.finish.is_some() {
            self.imports.forget(id, &link).await;
        }

        link.settle(outcome)
    }

    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        if self
            .queries
            .cancel(query_id, |notify| notify.notify_one())
            .is_some()
        {
            log::info!("Cancelled query {}", query_id);
        }

        Ok(())
    }

    pub async fn end_session(&self, session: &str) {
        let mut links = self.links.lock().await;
        let before: usize = links.len();
        links.retain(|(_, key), _| key.as_deref() != Some(session));
        log::info!(
            "Ended session {}, closing {} connections",
            session,
            before - links.len()
        );
    }

    pub async fn fetch(
        &self,
        database: &str,
        sql: &str,
        parameters: &[&dyn ToSql],
    ) -> Result<Vec<Row>, Error> {
        let link: Arc<Link> = self.link(database, None).await?;
        let mut client: MutexGuard<'_, Connection> = link.client.lock().await;
        let outcome: Result<Vec<Row>, Error> = fetch(&mut client, sql, parameters).await;

        link.settle(outcome)
    }

    async fn transaction(&self, id: &str, params: &Import) -> Result<Option<Arc<Link>>, Error> {
        let mut open = self.imports.open.lock().await;
        match open.get(id) {
            Some(link) => return Ok(Some(Arc::clone(link))),
            None if params.finish == Some(Finish::Rollback) => return Ok(None),
            None => {}
        }

        let mut client: Connection = self::open(&self.settings, &params.database).await?;
        execute::execute(&mut client, import::BEGIN).await?;
        let link: Arc<Link> = Arc::new(Link {
            broken: AtomicBool::new(false),
            client: Mutex::new(client),
            idle: Idle::default(),
        });
        open.insert(id.to_string(), Arc::clone(&link));
        log::info!("Opened import transaction {}", id);

        Ok(Some(link))
    }

    pub async fn forget_broken(&self) {
        let mut links = self.links.lock().await;
        let before: usize = links.len();
        links.retain(|_, link| !link.broken.load(Ordering::SeqCst));
        if links.len() < before {
            log::info!("Closed a connection that a released result left unusable");
        }
    }

    async fn forget(&self, link: &Arc<Link>) {
        let mut links = self.links.lock().await;
        links.retain(|_, held| !Arc::ptr_eq(held, link));
        log::info!("Closed a connection that can't be reused");
    }

    pub async fn reconnect(
        &self,
        database: Option<&str>,
        session: Option<&str>,
    ) -> Result<(), Error> {
        let database: &str = database.unwrap_or(&self.database);
        let link: Arc<Link> = Arc::new(self.connection(database).await?);
        let key: Key = (database.to_string(), session.map(str::to_string));
        self.links.lock().await.insert(key, link);
        match session {
            Some(session) => log::info!("Reconnected session {} to database {}", session, database),
            None => log::info!("Reconnected to database {}", database),
        }

        Ok(())
    }

    pub async fn link(&self, database: &str, session: Option<&str>) -> Result<Arc<Link>, Error> {
        let key: Key = (database.to_string(), session.map(str::to_string));
        let mut links = self.links.lock().await;
        let held: Option<Arc<Link>> = links.get(&key).map(Arc::clone);
        if let Some(link) = &held
            && alive(link).await
        {
            link.idle.touch();

            return Ok(Arc::clone(link));
        }

        let link: Arc<Link> = Arc::new(self.connection(database).await?);
        links.insert(key, Arc::clone(&link));
        match (session, held.is_some()) {
            (Some(session), true) => {
                log::info!(
                    "Reconnected session {} to database {} after its connection died",
                    session,
                    database
                );

                return Err(LOST_SESSION.into());
            }
            (Some(session), false) => log::info!(
                "Opened connection to database {} for session {}",
                database,
                session
            ),
            (None, true) => log::info!(
                "Reconnected to database {} after its connection died",
                database
            ),
            (None, false) => log::info!("Opened connection to database {}", database),
        }

        Ok(link)
    }

    async fn connection(&self, database: &str) -> Result<Link, Error> {
        Ok(Link {
            broken: AtomicBool::new(false),
            client: Mutex::new(open(&self.settings, database).await?),
            idle: Idle::default(),
        })
    }
}

impl Link {
    pub fn settle<T>(&self, outcome: Result<T, Error>) -> Result<T, Error> {
        if let Err(err) = &outcome {
            let broken: bool = err
                .downcast_ref::<tiberius::error::Error>()
                .is_some_and(|err| !matches!(err, tiberius::error::Error::Server(_)));
            if broken {
                self.broken.store(true, Ordering::SeqCst);
            }
        }

        outcome.map_err(|err| match err.downcast::<tiberius::error::Error>() {
            Ok(err) if matches!(*err, tiberius::error::Error::Io { .. }) => {
                reconnect::lost(describe_error(*err))
            }
            Ok(err) => describe_error(*err).into(),
            Err(err) => err,
        })
    }
}

async fn alive(link: &Link) -> bool {
    if link.broken.load(Ordering::SeqCst) {
        return false;
    }
    if !link.idle.is_stale() {
        return true;
    }
    let mut client: MutexGuard<'_, Connection> = match link.client.try_lock() {
        Ok(client) => client,
        Err(_) => return true,
    };

    match tokio::time::timeout(CHECK_TIMEOUT, fetch(&mut client, "SELECT 1", &[])).await {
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

async fn open(settings: &Settings, database: &str) -> Result<Connection, Error> {
    let config: Config = config(settings, database);
    let address: String = config.get_addr();
    let connecting = async {
        if settings.host.contains('\\') {
            return TcpStream::connect_named(&config).await;
        }

        TcpStream::connect(&address)
            .await
            .map_err(tiberius::error::Error::from)
    };
    let tcp: TcpStream = match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(Ok(tcp)) => tcp,
        Ok(Err(err)) => return Err(format!("Could not connect to {}: {}", address, err).into()),
        Err(_) => return Err(format!("Timed out connecting to {}", address).into()),
    };
    tcp.set_nodelay(true)?;
    reconnect::keepalive(&tcp)?;

    Client::connect(config, tcp.compat_write())
        .await
        .map_err(connect_error)
}

fn config(settings: &Settings, database: &str) -> Config {
    let mut config: Config = Config::new();
    match settings.host.split_once('\\') {
        Some((host, instance)) => {
            config.host(host);
            config.instance_name(instance);
        }
        None => config.host(&settings.host),
    }
    config.port(settings.port);
    config.database(database);
    config.application_name(APPLICATION_NAME);
    config.authentication(AuthMethod::sql_server(&settings.user, &settings.password));
    config.handshake_timeout(Some(CONNECT_TIMEOUT));
    config.command_timeout(None);

    let (ca_file, server_name): (Option<&str>, Option<&str>) = match &settings.tls {
        Some(tls) => (
            tls.ca_file.as_deref().filter(|path| !path.is_empty()),
            tls.server_name.as_deref().filter(|name| !name.is_empty()),
        ),
        None => (None, None),
    };
    match settings.mode {
        TlsMode::Disable => config.encryption(EncryptionLevel::NotSupported),
        TlsMode::Prefer => {
            config.encryption(EncryptionLevel::On);
            config.trust_cert();
        }
        TlsMode::Require => {
            config.encryption(EncryptionLevel::Required);
            config.trust_cert();
        }
        TlsMode::VerifyCa | TlsMode::VerifyFull => {
            config.encryption(EncryptionLevel::Required);
            if let Some(ca_file) = ca_file {
                config.trust_cert_ca(ca_file);
            }
            if let Some(server_name) = server_name {
                config.hostname_in_certificate(server_name);
            }
        }
    }

    config
}

pub async fn fetch(
    client: &mut Connection,
    sql: &str,
    parameters: &[&dyn ToSql],
) -> Result<Vec<Row>, Error> {
    let mut stream: QueryStream<'_> = client.query(sql, parameters).await?;
    let mut rows: Vec<Row> = Vec::new();
    while let Some(item) = stream.next().await {
        if let QueryItem::Row(row) = item? {
            rows.push(row);
        }
    }

    Ok(rows)
}

pub async fn relation(
    client: &mut Connection,
    schema: &str,
    object: &str,
) -> Result<Relation, Error> {
    let rows: Vec<Row> = fetch(client, RELATION_SQL, &[&schema, &object]).await?;
    let row: &Row = match rows.first() {
        Some(row) => row,
        None => return Err(format!("No such table: {}.{}", schema, object).into()),
    };

    Ok(Relation {
        id: integer(row, 0).unwrap_or_default() as i32,
        view: integer(row, 1) == Some(1),
    })
}

pub async fn infos(client: &mut Connection, id: i32) -> Result<Vec<Info>, Error> {
    let rows: Vec<Row> = fetch(client, INFO_SQL, &[&id]).await?;

    Ok(rows.iter().map(info).collect())
}

pub async fn primary_key(client: &mut Connection, id: i32) -> Result<Vec<String>, Error> {
    let rows: Vec<Row> = fetch(client, PRIMARY_KEY_SQL, &[&id]).await?;

    Ok(rows.iter().filter_map(|row| text(row, 0)).collect())
}

pub fn columns(infos: &[Info]) -> Vec<Column> {
    infos
        .iter()
        .map(|info| Column {
            editing: Some(Editing {
                default: match &info.identity {
                    Some(identity) => Some(identity.clone()),
                    None => info.default.clone(),
                },
                nullable: info.nullable,
                references: info.references.as_ref().map(|reference| Reference {
                    column: reference.column.clone(),
                    schema: reference.schema.clone(),
                    table: reference.table.clone(),
                }),
                values: None,
            }),
            kind: values::kind(&info.system).to_string(),
            name: info.name.clone(),
            r#type: info.r#type.clone(),
        })
        .collect()
}

async fn browse(
    client: &mut Connection,
    schema: &str,
    object: &str,
    params: &Browse,
) -> Result<Page, Error> {
    let relation: Relation = relation(client, schema, object).await?;
    let infos: Vec<Info> = infos(client, relation.id).await?;
    let columns: Vec<Column> = columns(&infos);
    let primary_key: Vec<String> = primary_key(client, relation.id).await?;

    let table: String = format!("{}.{}", quote(schema), quote(object));
    let select: String = infos
        .iter()
        .map(|info| format!("{} AS {}", selected(info), quote(&info.name)))
        .collect::<Vec<String>>()
        .join(", ");
    let filter: String = where_clause(&params.filter);
    let mut order: String = order_by(&params.sort, &columns, &quote(object), quote)?;
    if order.is_empty() {
        order = match primary_key.is_empty() {
            true => " ORDER BY (SELECT NULL)".to_string(),
            false => format!(
                " ORDER BY {}",
                primary_key
                    .iter()
                    .map(|name| format!("{}.{}", quote(object), quote(name)))
                    .collect::<Vec<String>>()
                    .join(", ")
            ),
        };
    }
    let sql: String = format!(
        "SELECT {} FROM {}{}{} OFFSET @P1 ROWS FETCH NEXT @P2 ROWS ONLY",
        select, table, filter, order
    );
    let offset: i64 = offset(&params.page)?;
    let limit: i64 = i64::from(params.limit);

    let rows: Vec<Row> = fetch(client, &sql, &[&offset, &(limit + 1)]).await?;
    let next_page: Option<String> = if rows.len() > params.limit as usize {
        Some((offset + limit).to_string())
    } else {
        None
    };
    let rows: Vec<Vec<Option<String>>> =
        rows.iter().take(params.limit as usize).map(cells).collect();

    let total: Option<Total> = if relation.view {
        None
    } else {
        total(client, relation.id, &table, &filter).await?
    };

    Ok(Page {
        columns,
        next_page,
        primary_key,
        rows,
        total,
    })
}

async fn total(
    client: &mut Connection,
    id: i32,
    table: &str,
    filter: &str,
) -> Result<Option<Total>, Error> {
    let stored: Option<i64> = match fetch(client, ROW_COUNT_SQL, &[&id]).await {
        Ok(rows) => rows.first().and_then(|row| integer(row, 0)),
        Err(err) => {
            log::debug!("Could not read the stored row count: {}", err);
            None
        }
    };
    match (stored, filter.is_empty()) {
        (Some(count), true) => return Ok(Some(Total { count, exact: true })),
        (Some(count), false) if count > EXACT_COUNT_LIMIT => return Ok(None),
        _ => {}
    }

    let sql: String = format!(
        "SELECT COUNT_BIG(*) FROM (SELECT TOP (@P1) 1 AS found FROM {}{}) AS counted",
        table, filter
    );
    let rows: Vec<Row> = fetch(client, &sql, &[&(EXACT_COUNT_LIMIT + 1)]).await?;
    let count: i64 = rows
        .first()
        .and_then(|row| integer(row, 0))
        .unwrap_or_default();
    if count > EXACT_COUNT_LIMIT {
        return Ok(None);
    }

    Ok(Some(Total { count, exact: true }))
}

pub fn declared_type(row: &Row) -> (String, String, String) {
    let declared: String = text(row, 1).unwrap_or_default();
    let base: Option<String> = text(row, 2);
    let length: i64 = integer(row, 3).unwrap_or_default();
    let precision: i64 = integer(row, 4).unwrap_or_default();
    let scale: i64 = integer(row, 5).unwrap_or_default();
    let alias: bool = integer(row, 7) == Some(1) && base.is_some();
    let system: String = match (&base, alias) {
        (Some(base), true) => base.clone(),
        _ => declared.clone(),
    };
    let cast: String = full_type(&system, length, precision, scale);
    let display: String = match (alias, text(row, 8)) {
        (true, Some(owner)) if owner != "dbo" && owner != "sys" => {
            format!("{}.{}", owner, declared)
        }
        (true, _) => declared,
        (false, _) => cast.clone(),
    };

    (system, cast, display)
}

fn info(row: &Row) -> Info {
    let name: String = text(row, 0).unwrap_or_default();
    let (system, cast, r#type): (String, String, String) = declared_type(row);
    let identity: Option<String> = match (text(row, 11), text(row, 12)) {
        (Some(seed), Some(increment)) => Some(format!("IDENTITY({},{})", seed, increment)),
        _ => None,
    };
    let references: Option<Reference> = match (text(row, 16), text(row, 17)) {
        (Some(table), Some(column)) => Some(Reference {
            column,
            schema: text(row, 15),
            table,
        }),
        _ => None,
    };

    Info {
        cast,
        comment: text(row, 14),
        computed: text(row, 13),
        default: text(row, 9).map(|default| unwrap_parentheses(&default)),
        default_name: text(row, 10),
        identity,
        name,
        nullable: integer(row, 6) == Some(1),
        references,
        system,
        r#type,
    }
}

pub fn full_type(system: &str, length: i64, precision: i64, scale: i64) -> String {
    match system {
        "varchar" | "char" | "varbinary" | "binary" => match length {
            -1 => format!("{}(max)", system),
            length => format!("{}({})", system, length),
        },
        "nvarchar" | "nchar" => match length {
            -1 => format!("{}(max)", system),
            length => format!("{}({})", system, length / 2),
        },
        "decimal" | "numeric" => format!("{}({},{})", system, precision, scale),
        "datetime2" | "datetimeoffset" | "time" => format!("{}({})", system, scale),
        _ => system.to_string(),
    }
}

fn selected(info: &Info) -> String {
    let column: String = quote(&info.name);
    match info.system.as_str() {
        "money" | "smallmoney" => format!("CAST({} AS decimal(19,4))", column),
        "sql_variant" => format!("CAST({} AS nvarchar(4000))", column),
        "hierarchyid" | "geometry" | "geography" => format!("{}.ToString()", column),
        _ => column,
    }
}

pub fn unwrap_parentheses(expression: &str) -> String {
    let mut current: &str = expression.trim();
    loop {
        let tokens: Vec<Token> = tokens(current);
        let wrapped: bool = tokens.len() >= 2
            && tokens[0].symbol(current, '(')
            && closing(current, &tokens, 0) == Some(tokens.len() - 1);
        if !wrapped {
            return current.to_string();
        }
        current = current[tokens[0].end..tokens[tokens.len() - 1].start].trim();
    }
}

pub fn single_statement(sql: &str) -> Result<(), Error> {
    let tokens: Vec<Token> = tokens(sql);
    let mut depth: i64 = 0;
    for token in &tokens {
        if token.symbol(sql, ';') {
            return Err(MULTIPLE_STATEMENTS.into());
        }
        if token.symbol(sql, '(') {
            depth += 1;
        }
        if token.symbol(sql, ')') {
            depth -= 1;
            if depth < 0 {
                return Err(UNBALANCED.into());
            }
        }
        if token.is(sql, "GO") && alone(sql, token) {
            return Err(MULTIPLE_STATEMENTS.into());
        }
    }

    Ok(())
}

fn alone(sql: &str, token: &Token) -> bool {
    let before: &str = sql[..token.start].rsplit('\n').next().unwrap_or_default();
    let after: &str = sql[token.end..].split('\n').next().unwrap_or_default();

    before.trim().is_empty() && after.trim().is_empty()
}

pub fn quote(identifier: &str) -> String {
    format!("[{}]", identifier.replace(']', "]]"))
}

pub fn unicode_literal(value: &str) -> String {
    format!("N'{}'", value.replace('\'', "''"))
}

pub fn cells(row: &Row) -> Vec<Option<String>> {
    row.cells().map(|(_, data)| values::cell(data)).collect()
}

pub fn text(row: &Row, index: usize) -> Option<String> {
    row.get_column_data(index).ok().and_then(values::cell)
}

pub fn integer(row: &Row, index: usize) -> Option<i64> {
    row.get_column_data(index).ok().and_then(values::integer)
}

fn named(row: &Row) -> Named {
    Named {
        name: text(row, 0).unwrap_or_default(),
    }
}

fn connect_error(err: tiberius::error::Error) -> Error {
    let message: String = describe_error(err);

    match message.split_once(". To connect anyway") {
        Some((first, _)) => format!("{}.", first).into(),
        None => message.into(),
    }
}

pub fn describe_error(err: tiberius::error::Error) -> String {
    match err {
        tiberius::error::Error::Server(token) => {
            format!("{} (error {})", token.message(), token.code())
        }
        err => err.to_string(),
    }
}
