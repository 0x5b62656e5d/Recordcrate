pub mod alter;
pub mod definition;
pub mod explain;
pub mod graph;
pub mod import;
pub mod structure;
pub mod tls;

use crate::Error;
use crate::engines::changes::{self, Dialect, Write};
use crate::engines::graph::Diagram;
use crate::engines::import::{ENDED, Imported, Transactions};
use crate::engines::plan::Explanation;
use crate::engines::queries::Queries;
use crate::engines::reconnect::{
    self, CHECK_TIMEOUT, Idle, KEEPALIVE_IDLE, KEEPALIVE_INTERVAL, KEEPALIVE_RETRIES, LOST_SESSION,
};
use crate::engines::results::{Rest, Results};
use crate::engines::structure::{Altered, Definition};
use crate::engines::{
    Applied, Batch, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, Reference,
    Total, keyword, offset, order_by, quote, required, string_literal, tls_mode, where_clause,
};
use crate::params::{
    Alter, Apply, Browse, Connect, Execute, Explain, Finish, Graph, Import, Objects, Source,
    Structure,
};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::error::Error as _;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, MutexGuard};
use tokio_postgres::config::Host;
use tokio_postgres::error::{DbError, ErrorPosition, SqlState};
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{
    CancelToken, Client, Config, Row, SimpleColumn, SimpleQueryMessage, SimpleQueryRow,
    SimpleQueryStream, Statement,
};

const APPLICATION_NAME: &str = "Recordcrate";
const CANCEL_WAIT: Duration = Duration::from_secs(5);
const COCKROACH: &str = "CockroachDB";
pub const COCKROACH_PORT: u16 = 26257;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const COUNTED_COMMANDS: [&str; 6] = ["COPY", "DELETE", "INSERT", "MERGE", "UPDATE", "WITH"];
const CURSOR: &str = "recordcrate_kept";
pub const DEFAULT_PORT: u16 = 5432;
const DEFAULT_SCHEMA: &str = "public";
const DRAIN_GRACE: Duration = Duration::from_millis(100);
const EXACT_COUNT_LIMIT: i64 = 1_000_000;
const PAGED_COMMANDS: [&str; 4] = ["SELECT", "TABLE", "VALUES", "WITH"];
const UNKNOWN_TYPE: &str = "unknown";
const YUGABYTE: &str = "YugabyteDB";
const YUGABYTE_MARK: &str = "-YB-";
pub const YUGABYTE_PORT: u16 = 5433;

const DATABASES_SQL: &str =
    "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY datname";

const SCHEMAS_SQL: &str = "SELECT nspname FROM pg_namespace \
    WHERE left(nspname, 3) <> 'pg_' \
    AND nspname NOT IN ('information_schema', 'crdb_internal') \
    ORDER BY nspname";

const OBJECTS_SQL: &str = "SELECT c.relname, CASE c.relkind WHEN 'v' THEN 'view' \
        WHEN 'm' THEN 'materialized_view' WHEN 'S' THEN 'sequence' ELSE 'table' END, NULL::text \
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'f', 'v', 'm', 'S') \
    AND NOT coalesce(c.relispartition, false) \
    AND (c.relkind <> 'S' OR NOT EXISTS (SELECT 1 FROM pg_depend d \
        WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype IN ('i', 'e'))) \
    UNION ALL \
    SELECT p.proname, CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END, \
        oidvectortypes(p.proargtypes) \
    FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
    WHERE n.nspname = $1 AND p.prokind IN ('f', 'p') \
    AND NOT EXISTS (SELECT 1 FROM pg_depend d \
        WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') \
    UNION ALL \
    SELECT t.typname, 'type', NULL::text \
    FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
    LEFT JOIN pg_class r ON r.oid = t.typrelid \
    WHERE n.nspname = $1 AND (t.typtype IN ('e', 'd') OR (t.typtype = 'c' AND r.relkind = 'c')) \
    AND NOT EXISTS (SELECT 1 FROM pg_depend d \
        WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e') \
    ORDER BY 1, 3";

const RELATION_SQL: &str = "SELECT c.oid, c.relkind = 'v', c.reltuples \
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'p', 'f', 'v', 'm')";

const COLUMNS_SQL: &str = "SELECT a.attname, format_type(a.atttypid, a.atttypmod), \
    coalesce(b.typname, t.typname), coalesce(b.typcategory, t.typcategory)::text, \
    NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid), \
    (SELECT array_agg(e.enumlabel::text ORDER BY e.enumsortorder) FROM pg_enum e \
        WHERE e.enumtypid = coalesce(b.oid, t.oid)), \
    r.nspname, r.relname, r.attname, format_type(a.atttypid, -1) \
    FROM pg_attribute a \
    JOIN pg_type t ON t.oid = a.atttypid \
    LEFT JOIN pg_type b ON b.oid = nullif(t.typbasetype, 0) \
    LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
    LEFT JOIN LATERAL ( \
        SELECT n.nspname, c.relname, fa.attname FROM pg_constraint f \
        JOIN pg_class c ON c.oid = f.confrelid \
        JOIN pg_namespace n ON n.oid = c.relnamespace \
        JOIN pg_attribute fa ON fa.attrelid = f.confrelid AND fa.attnum = f.confkey[1] \
        WHERE f.conrelid = a.attrelid AND f.contype = 'f' AND f.conkey = ARRAY[a.attnum] \
        ORDER BY f.conname LIMIT 1 \
    ) r ON true \
    WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped AND NOT $hidden \
    ORDER BY a.attnum";

const PRIMARY_KEY_SQL: &str = "SELECT a.attname FROM pg_index i \
    CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, position) \
    JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum \
    WHERE i.indrelid = $1 AND i.indisprimary AND NOT $hidden \
    ORDER BY k.position";

const TYPES_SQL: &str = "SELECT coalesce( \
        pg_catalog.current_setting('transaction_status', true) = 'Open', \
        pg_catalog.now() <> pg_catalog.statement_timestamp()), c.n, \
    pg_catalog.format_type(t.oid, c.typmod), coalesce(b.typname, t.typname), \
    coalesce(b.typcategory, t.typcategory)::text \
    FROM (VALUES $values) AS c(n, oid, typmod) \
    JOIN pg_catalog.pg_type t ON t.oid = c.oid \
    LEFT JOIN pg_catalog.pg_type b ON b.oid = nullif(t.typbasetype, 0)";

const DIALECT: Dialect = Dialect {
    default,
    default_values: "DEFAULT VALUES",
    literal,
    omits_defaults: false,
    placeholder,
    quote,
    target,
};

const SIMILAR_SQL: &str = "SELECT n.nspname, c.relname \
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE lower(c.relname) = lower($1::text) AND c.relname::text <> $1::text \
    AND ($2::text IS NULL OR lower(n.nspname) = lower($2::text)) \
    AND c.relkind IN ('r', 'p', 'f', 'v', 'm') \
    AND left(n.nspname, 3) <> 'pg_' \
    AND n.nspname NOT IN ('information_schema', 'crdb_internal') \
    LIMIT 2";

type Key = (String, Option<String>);

#[derive(Clone, Copy, PartialEq)]
pub enum Flavor {
    Cockroach,
    Postgres,
    Yugabyte,
}

pub struct Session {
    pub config: Config,
    pub connector: tls::Connector,
    pub database: String,
    pub flavor: Flavor,
    pub imports: Transactions<Link>,
    pub links: Mutex<HashMap<Key, Arc<Link>>>,
    pub queries: Queries<CancelToken>,
    pub read_only: bool,
    pub results: Arc<Results<Tail>>,
}

pub struct Link {
    pub client: Client,
    pub idle: Idle,
    pub turn: Mutex<()>,
}

pub struct Tail {
    columns: Vec<Column>,
    config: Config,
    connector: tls::Connector,
    feed: Feed,
    in_block: bool,
    link: Arc<Link>,
    next: Option<Vec<Option<String>>>,
}

enum Feed {
    Cursor,
    Stream(Pin<Box<SimpleQueryStream>>),
}

struct Described {
    columns: Vec<Column>,
    in_block: Option<bool>,
}

struct Unread {
    feed: Feed,
    in_block: bool,
    next: Vec<Option<String>>,
}

struct Lingering(TcpStream);

impl Flavor {
    // CockroachDB makes readers of a table wait for its writers, unless the writer's priority is low.
    fn begin_import(self) -> &'static str {
        match self {
            Flavor::Cockroach => "BEGIN PRIORITY LOW",
            Flavor::Postgres | Flavor::Yugabyte => "BEGIN",
        }
    }

    pub fn sql(self, sql: &str) -> String {
        let hidden: &str = match self {
            Flavor::Cockroach => "coalesce(a.attishidden, false)",
            Flavor::Postgres | Flavor::Yugabyte => "false",
        };

        sql.replace("$hidden", hidden)
    }
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode = tls_mode(&params.tls)?;
        let mut config: Config = Config::new();
        config
            .host(required(&params.host, "host")?)
            .port(params.port.unwrap_or(DEFAULT_PORT))
            .user(required(&params.user, "user")?)
            .ssl_mode(tls::ssl_mode(mode))
            .connect_timeout(CONNECT_TIMEOUT)
            .keepalives_idle(KEEPALIVE_IDLE)
            .keepalives_interval(KEEPALIVE_INTERVAL)
            .keepalives_retries(KEEPALIVE_RETRIES)
            .application_name(APPLICATION_NAME);
        if let Some(password) = params.password.as_deref() {
            config.password(password);
        }
        if let Some(database) = params.database.as_deref().filter(|name| !name.is_empty()) {
            config.dbname(database);
        }

        let connector: tls::Connector = tls::connector(mode, &params.tls)?;
        let client: Client = open(&config, &connector, params.read_only).await?;
        let row: Row = client
            .query_one(
                "SELECT current_database(), current_setting('server_version'), version()",
                &[],
            )
            .await
            .map_err(db_error)?;
        let database: String = row.get(0);
        let version: String = row.get(1);
        let banner: String = row.get(2);
        let number: &str = version.split_whitespace().next().unwrap_or(&version);
        let flavor: Flavor = if banner.starts_with(COCKROACH) {
            Flavor::Cockroach
        } else if number.contains(YUGABYTE_MARK) {
            Flavor::Yugabyte
        } else {
            Flavor::Postgres
        };
        let server: String = match flavor {
            Flavor::Cockroach => format!("{} {}", COCKROACH, release(&banner)),
            Flavor::Postgres => format!("PostgreSQL {}", number),
            Flavor::Yugabyte => {
                let (postgres, release) = number.split_once(YUGABYTE_MARK).unwrap_or((number, ""));
                let release: &str = release.split('-').next().unwrap_or(release);

                format!("{} {} (PostgreSQL {})", YUGABYTE, release, postgres)
            }
        };
        log::info!("Connected to {} on {}", database, server);

        let link: Link = Link {
            client,
            idle: Idle::default(),
            turn: Mutex::new(()),
        };
        let links: HashMap<Key, Arc<Link>> =
            HashMap::from([((database.clone(), None), Arc::new(link))]);
        let session: Session = Session {
            config,
            connector,
            database: database.clone(),
            flavor,
            imports: Transactions::default(),
            links: Mutex::new(links),
            queries: Queries::default(),
            read_only: params.read_only,
            results: Arc::default(),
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
        let link: Arc<Link> = self.link(&self.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let rows: Vec<Row> = link
            .client
            .query(DATABASES_SQL, &[])
            .await
            .map_err(db_error)?;

        Ok(rows.iter().map(|row| Named { name: row.get(0) }).collect())
    }

    pub async fn schemas(&self, database: &str) -> Result<Vec<Named>, Error> {
        let link: Arc<Link> = self.link(database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let rows: Vec<Row> = link
            .client
            .query(SCHEMAS_SQL, &[])
            .await
            .map_err(db_error)?;

        Ok(rows.iter().map(|row| Named { name: row.get(0) }).collect())
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let rows: Vec<Row> = link
            .client
            .query(OBJECTS_SQL, &[&schema])
            .await
            .map_err(db_error)?;

        Ok(rows
            .iter()
            .map(|row| Object {
                kind: row.get(1),
                name: row.get(0),
                signature: row.get(2),
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let client: &Client = &link.client;

        let relation: Row = relation(client, schema, object).await?;
        let oid: u32 = relation.get(0);
        let is_view: bool = relation.get(1);
        let estimate: Option<f32> = relation.get(2);

        let columns: Vec<Column> = columns(client, self.flavor, oid, false).await?;
        let primary_key: Vec<String> = primary_key(client, self.flavor, oid).await?;

        let table: String = format!("{}.{}", quote(schema), quote(object));
        let select: String = columns
            .iter()
            .map(|column| format!("{}::text", quote(&column.name)))
            .collect::<Vec<String>>()
            .join(", ");
        let filter: String = where_clause(&params.filter);
        let sql: String = format!(
            "SELECT {} FROM {}{}{} LIMIT $1 OFFSET $2",
            select,
            table,
            filter,
            order_by(&params.sort, &columns, &table, quote)?
        );
        let offset: i64 = offset(&params.page)?;
        let limit: i64 = i64::from(params.limit);

        let mut rows: Vec<Row> = match client.query(&sql, &[&(limit + 1), &offset]).await {
            Ok(rows) => rows,
            Err(err) => {
                let hint: String = hint(client, &err).await;

                return Err(hinted(db_error(err), hint));
            }
        };
        let next_page: Option<String> = if rows.len() > params.limit as usize {
            Some((offset + limit).to_string())
        } else {
            None
        };
        rows.truncate(params.limit as usize);
        let rows: Vec<Vec<Option<String>>> = rows
            .iter()
            .map(|row| (0..row.len()).map(|index| row.get(index)).collect())
            .collect();

        let small: bool = estimate.is_none_or(|estimate| estimate < EXACT_COUNT_LIMIT as f32);
        let total: Option<Total> = match (is_view, small, filter.is_empty()) {
            (true, _, _) | (false, false, false) => None,
            (false, true, _) => {
                let sql: String = format!(
                    "SELECT count(*) FROM (SELECT 1 FROM {}{} LIMIT $1) AS counted",
                    table, filter
                );
                let count: i64 = client
                    .query_one(&sql, &[&(EXACT_COUNT_LIMIT + 1)])
                    .await
                    .map_err(db_error)?
                    .get(0);

                if count > EXACT_COUNT_LIMIT {
                    None
                } else {
                    Some(Total { count, exact: true })
                }
            }
            (false, false, true) => Some(Total {
                count: estimate.unwrap_or_default() as i64,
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

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let client: &Client = &link.client;

        let oid: u32 = relation(client, schema, object).await?.get(0);
        let columns: Vec<Column> = columns(client, self.flavor, oid, true).await?;
        let primary_key: Vec<String> = primary_key(client, self.flavor, oid).await?;
        let table: String = format!("{}.{}", quote(schema), quote(object));
        let writes: Vec<Write> =
            changes::plan(&table, &columns, &primary_key, &params.changes, &DIALECT)?;
        let statements: Vec<String> = writes.iter().map(|write| write.preview.clone()).collect();
        if params.preview {
            return Ok(Applied {
                affected: None,
                statements,
            });
        }

        client.batch_execute("BEGIN").await.map_err(db_error)?;
        let affected: u64 = match write(client, &writes).await {
            Ok(affected) => affected,
            Err(err) => {
                if let Err(rollback) = client.batch_execute("ROLLBACK").await {
                    log::warn!("Could not roll back changes: {}", rollback);
                }

                return Err(err);
            }
        };
        client.batch_execute("COMMIT").await.map_err(db_error)?;
        log::info!("Applied {} changes to {}", writes.len(), table);

        Ok(Applied {
            affected: Some(affected),
            statements,
        })
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;

        definition::render(&link.client, schema, params).await
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let client: &Client = &link.client;

        let oid: u32 = relation(client, schema, object).await?.get(0);
        let inspected: structure::Inspected =
            structure::inspect(client, self.flavor, oid, schema, object).await?;

        Ok(inspected.definition)
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let client: &Client = &link.client;

        let creating: bool = params
            .changes
            .first()
            .is_some_and(|change| change.op == "create_table");
        let current: Option<structure::Inspected> = if creating {
            None
        } else {
            let oid: u32 = relation(client, schema, object).await?.get(0);
            Some(structure::inspect(client, self.flavor, oid, schema, object).await?)
        };
        let steps: Vec<alter::Step> = alter::plan(
            self.flavor,
            schema,
            object,
            current.as_ref(),
            &params.changes,
        )?;
        let statements: Vec<String> = steps.iter().map(|step| step.sql.clone()).collect();
        if params.preview {
            return Ok(Altered { statements });
        }

        alter::run(client, self.flavor, &steps).await?;
        log::info!(
            "Altered {}.{} with {} statements",
            schema,
            object,
            steps.len()
        );

        Ok(Altered { statements })
    }

    pub async fn graph(&self, params: Graph) -> Result<Diagram, Error> {
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;

        graph::inspect(&link.client, self.flavor, params.schema.as_deref()).await
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.queries.register(&params.query_id)?;
        let link: Arc<Link> = match self.link(&params.database, params.session.as_deref()).await {
            Ok(link) => link,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };

        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let outcome: Result<Outcome, Error> = match self.run(&link.client, &params).await {
            Ok((outcome, Some(unread))) => {
                let tail: Tail = Tail {
                    columns: outcome.columns.iter().map(plain).collect(),
                    config: self.config.clone(),
                    connector: self.connector.clone(),
                    feed: unread.feed,
                    in_block: unread.in_block,
                    link: Arc::clone(&link),
                    next: Some(unread.next),
                };
                self.results
                    .keep(&params.query_id, params.session.as_deref(), tail);

                Ok(outcome)
            }
            Ok((outcome, None)) => Ok(outcome),
            Err(err) => Err(err),
        };

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        self.queries.register(&params.query_id)?;
        let link: Arc<Link> = match self.link(&params.database, params.session.as_deref()).await {
            Ok(link) => link,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };

        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        let outcome: Result<Explanation, Error> = self.plan(&link.client, &params).await;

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
                let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
                link.client.batch_execute("BEGIN").await.map_err(db_error)?;

                return import::run(&link.client, self.flavor, &params, Some(Finish::Commit)).await;
            }
        };
        let link: Arc<Link> = match self.transaction(id, &params).await? {
            Some(link) => link,
            None => return Ok(Imported::all(0)),
        };
        let _turn: MutexGuard<'_, ()> = link.turn.lock().await;
        if !self.imports.holds(id, &link).await {
            return Err(ENDED.into());
        }

        let outcome: Result<Imported, Error> =
            import::run(&link.client, self.flavor, &params, params.finish).await;
        if outcome.is_err() || params.finish.is_some() {
            self.imports.forget(id, &link).await;
        }

        outcome
    }

    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        let token: CancelToken = match self.queries.cancel(query_id, CancelToken::clone) {
            Some(token) => token,
            None => return Ok(()),
        };
        interrupt(&self.config, &self.connector, &token).await?;
        log::info!("Cancelled query {}", query_id);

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

    async fn run(
        &self,
        client: &Client,
        params: &Execute,
    ) -> Result<(Outcome, Option<Unread>), Error> {
        if copies_to_client(&params.statement) {
            return Err("COPY to or from the client isn't supported".into());
        }

        let prepared: Result<Statement, tokio_postgres::Error> =
            client.prepare(&params.statement).await;
        let described: Option<Described> = match &prepared {
            Ok(statement) => Some(describe(client, statement).await),
            Err(err) => {
                log::debug!("Running without column types: {}", err);
                None
            }
        };
        self.queries
            .start(&params.query_id, client.cancel_token())?;

        let paged: Result<Option<(Outcome, Option<Unread>)>, tokio_postgres::Error> =
            match &described {
                // CockroachDB ignores both cancel requests and CANCEL QUERY while a cursor is fetching, so its kept results stream instead.
                Some(described) if self.flavor != Flavor::Cockroach && pages(params, described) => {
                    self.page(client, params, described).await
                }
                _ => Ok(None),
            };
        let streamed: Result<(Outcome, Option<Unread>), tokio_postgres::Error> = match paged {
            Ok(Some(paged)) => Ok(paged),
            Ok(None) => self.stream(client, params, described.as_ref()).await,
            Err(err) => Err(err),
        };
        let failure: tokio_postgres::Error = match streamed {
            Ok(streamed) => return Ok(streamed),
            Err(err) if err.code() == Some(&SqlState::IN_FAILED_SQL_TRANSACTION) => {
                match prepared {
                    Err(prepared) => prepared,
                    Ok(_) => err,
                }
            }
            Err(err) => err,
        };
        let hint: String = hint(client, &failure).await;

        Err(hinted(statement_error(failure), hint))
    }

    async fn transaction(&self, id: &str, params: &Import) -> Result<Option<Arc<Link>>, Error> {
        let mut open = self.imports.open.lock().await;
        match open.get(id) {
            Some(link) => return Ok(Some(Arc::clone(link))),
            None if params.finish == Some(Finish::Rollback) => return Ok(None),
            None => {}
        }

        let link: Arc<Link> = Arc::new(self.connection(&params.database).await?);
        link.client
            .batch_execute(self.flavor.begin_import())
            .await
            .map_err(db_error)?;
        open.insert(id.to_string(), Arc::clone(&link));
        log::info!("Opened import transaction {}", id);

        Ok(Some(link))
    }

    async fn plan(&self, client: &Client, params: &Explain) -> Result<Explanation, Error> {
        // Preparing takes one statement only, so nothing can follow the EXPLAIN and run.
        if let Err(err) = client.prepare(&params.statement).await {
            let hint: String = hint(client, &err).await;

            return Err(hinted(statement_error(err), hint));
        }
        self.queries
            .start(&params.query_id, client.cancel_token())?;

        let sql: String = explain::sql(self.flavor, &params.statement, params.analyze);
        let messages: Vec<SimpleQueryMessage> =
            client.simple_query(&sql).await.map_err(db_error)?;
        let lines: Vec<&str> = messages
            .iter()
            .filter_map(|message| match message {
                SimpleQueryMessage::Row(row) => Some(text(row, 0)),
                _ => None,
            })
            .collect();

        explain::read(self.flavor, lines.join("\n"))
    }

    // A cursor makes the server produce rows only as they are fetched, so releasing one is quick.
    async fn page(
        &self,
        client: &Client,
        params: &Execute,
        described: &Described,
    ) -> Result<Option<(Outcome, Option<Unread>)>, tokio_postgres::Error> {
        let limit: usize = params.limit as usize;
        let in_block: bool = described.in_block == Some(true);
        let opening: String = if in_block {
            format!(
                "SAVEPOINT {CURSOR}; DECLARE {CURSOR} NO SCROLL CURSOR FOR {}\n; \
                RELEASE SAVEPOINT {CURSOR}",
                params.statement
            )
        } else {
            format!(
                "BEGIN; SET LOCAL idle_in_transaction_session_timeout = 0; \
                DO $$ BEGIN IF current_setting('transaction_timeout', true) IS NOT NULL THEN \
                SET LOCAL transaction_timeout = 0; END IF; END $$; \
                DECLARE {CURSOR} NO SCROLL CURSOR FOR {}\n",
                params.statement
            )
        };
        let sql: String = format!("{}; FETCH FORWARD {} FROM {CURSOR}", opening, limit + 1);
        let mut stream: Pin<Box<SimpleQueryStream>> =
            Box::pin(client.simple_query_raw(&sql).await?);
        let mut columns: Option<Vec<Column>> = None;
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();

        while let Some(message) = stream.next().await {
            match message {
                Ok(SimpleQueryMessage::RowDescription(names)) => {
                    columns = Some(typed(&names, Some(described)));
                }
                Ok(SimpleQueryMessage::Row(row)) => {
                    rows.push(cells(&row, columns.as_deref().unwrap_or_default()));
                }
                Ok(_) => {}
                Err(err)
                    if columns.is_none()
                        && err.as_db_error().is_some()
                        && !self.queries.cancelled(&params.query_id) =>
                {
                    log::debug!("Running without a cursor: {}", err);
                    drain(stream.as_mut()).await;
                    undo(client, in_block).await;

                    return Ok(None);
                }
                Err(err) => {
                    if !in_block {
                        undo(client, false).await;
                    }

                    return Err(err);
                }
            }
        }

        let truncated: bool = rows.len() > limit;
        let next: Option<Vec<Option<String>>> = if truncated { rows.pop() } else { None };
        let unread: Option<Unread> = match next {
            Some(next) => Some(Unread {
                feed: Feed::Cursor,
                in_block,
                next,
            }),
            None => {
                close(client, in_block).await;

                None
            }
        };
        let outcome: Outcome = Outcome {
            affected: None,
            columns: columns.unwrap_or_else(|| described.columns.iter().map(plain).collect()),
            rows,
            truncated,
        };

        Ok(Some((outcome, unread)))
    }

    async fn stream(
        &self,
        client: &Client,
        params: &Execute,
        described: Option<&Described>,
    ) -> Result<(Outcome, Option<Unread>), tokio_postgres::Error> {
        let limit: usize = params.limit as usize;
        let keep: bool = params.keep && params.session.is_some();
        let counted: bool = COUNTED_COMMANDS.contains(&keyword(&params.statement).as_str());
        let in_block: bool = described.is_some_and(|described| described.in_block == Some(true));
        let mut stream: Pin<Box<SimpleQueryStream>> =
            Box::pin(client.simple_query_raw(&params.statement).await?);
        let mut columns: Option<Vec<Column>> = None;
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        let mut affected: Option<u64> = None;
        let mut unread: Option<Unread> = None;
        let mut truncated: bool = false;

        while let Some(message) = stream.next().await {
            match message? {
                SimpleQueryMessage::RowDescription(names) => {
                    columns = Some(typed(&names, described));
                    rows.clear();
                    affected = None;
                }
                SimpleQueryMessage::Row(row) => {
                    let cells: Vec<Option<String>> =
                        cells(&row, columns.as_deref().unwrap_or_default());
                    if rows.len() < limit {
                        rows.push(cells);

                        continue;
                    }

                    truncated = true;
                    if keep {
                        unread = Some(Unread {
                            feed: Feed::Stream(stream),
                            in_block,
                            next: cells,
                        });
                    } else {
                        stop(
                            client,
                            &self.config,
                            &self.connector,
                            stream.as_mut(),
                            in_block,
                        )
                        .await;
                    }

                    break;
                }
                SimpleQueryMessage::CommandComplete(count) if counted && columns.is_none() => {
                    affected = Some(count);
                }
                _ => {}
            }
        }

        let outcome: Outcome = Outcome {
            affected,
            columns: columns.unwrap_or_default(),
            rows,
            truncated,
        };

        Ok((outcome, unread))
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

    async fn link(&self, database: &str, session: Option<&str>) -> Result<Arc<Link>, Error> {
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
        let mut config: Config = self.config.clone();
        config.dbname(database);

        Ok(Link {
            client: open(&config, &self.connector, self.read_only).await?,
            idle: Idle::default(),
            turn: Mutex::new(()),
        })
    }
}

async fn alive(link: &Link) -> bool {
    if link.client.is_closed() {
        return false;
    }
    if !link.idle.is_stale() {
        return true;
    }
    let _turn: MutexGuard<'_, ()> = match link.turn.try_lock() {
        Ok(turn) => turn,
        Err(_) => return true,
    };

    match tokio::time::timeout(CHECK_TIMEOUT, link.client.simple_query("SELECT 1")).await {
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

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        let _turn: MutexGuard<'_, ()> = self.link.turn.lock().await;
        let mut rows: Vec<Vec<Option<String>>> = self.next.take().into_iter().collect();
        let stream: &mut Pin<Box<SimpleQueryStream>> = match &mut self.feed {
            Feed::Cursor => {
                let sql: String = format!("FETCH FORWARD {} FROM {CURSOR}", limit + 1 - rows.len());
                let messages: Vec<SimpleQueryMessage> = self
                    .link
                    .client
                    .simple_query(&sql)
                    .await
                    .map_err(statement_error)?;
                rows.extend(messages.iter().filter_map(|message| match message {
                    SimpleQueryMessage::Row(row) => Some(cells(row, &self.columns)),
                    _ => None,
                }));
                if rows.len() > limit {
                    self.next = rows.pop();
                }

                return Ok(Batch {
                    more: self.next.is_some(),
                    rows,
                });
            }
            Feed::Stream(stream) => stream,
        };

        while let Some(message) = stream.next().await {
            match message.map_err(statement_error)? {
                SimpleQueryMessage::Row(row) if rows.len() == limit => {
                    self.next = Some(cells(&row, &self.columns));

                    break;
                }
                SimpleQueryMessage::Row(row) => rows.push(cells(&row, &self.columns)),
                SimpleQueryMessage::RowDescription(_) => break,
                _ => {}
            }
        }

        Ok(Batch {
            more: self.next.is_some(),
            rows,
        })
    }

    async fn release(mut self) {
        let _turn: MutexGuard<'_, ()> = self.link.turn.lock().await;
        match &mut self.feed {
            Feed::Cursor => close(&self.link.client, self.in_block).await,
            Feed::Stream(stream) => {
                stop(
                    &self.link.client,
                    &self.config,
                    &self.connector,
                    stream.as_mut(),
                    self.in_block,
                )
                .await;
            }
        }
    }
}

impl AsyncRead for Lingering {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(context, buf)
    }
}

impl AsyncWrite for Lingering {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(context, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(context)
    }

    // A TCP proxy can drop a request whose client hangs up before the proxy has reached the
    // server, as Railway's does, so this waits for the server to hang up first.
    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut scratch: [u8; 64] = [0; 64];
        loop {
            let mut buf: ReadBuf<'_> = ReadBuf::new(&mut scratch);
            match ready!(Pin::new(&mut self.0).poll_read(context, &mut buf)) {
                Ok(()) if buf.filled().is_empty() => return Poll::Ready(Ok(())),
                Ok(()) => {}
                Err(_) => return Poll::Ready(Ok(())),
            }
        }
    }
}

async fn interrupt(
    config: &Config,
    connector: &tls::Connector,
    token: &CancelToken,
) -> Result<(), Error> {
    let (Some(Host::Tcp(host)), Some(port)) =
        (config.get_hosts().first(), config.get_ports().first())
    else {
        return token
            .cancel_query(connector.clone())
            .await
            .map_err(db_error);
    };
    let tls: <tls::Connector as MakeTlsConnect<Lingering>>::TlsConnect =
        MakeTlsConnect::<Lingering>::make_tls_connect(&mut connector.clone(), host)?;
    let socket: TcpStream =
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), *port)))
            .await
        {
            Ok(socket) => socket?,
            Err(_) => return Err("Timed out connecting to cancel the query".into()),
        };

    match tokio::time::timeout(CANCEL_WAIT, token.cancel_query_raw(Lingering(socket), tls)).await {
        Ok(sent) => sent.map_err(db_error),
        Err(_) => {
            log::debug!("The server didn't close the connection that cancelled a query");

            Ok(())
        }
    }
}

async fn close(client: &Client, in_block: bool) {
    let sql: String = if in_block {
        format!("CLOSE {CURSOR}")
    } else {
        "COMMIT".to_string()
    };
    if let Err(err) = client.batch_execute(&sql).await {
        log::debug!("Could not close the kept cursor: {}", err);
        if !in_block {
            undo(client, false).await;
        }
    }
}

async fn undo(client: &Client, in_block: bool) {
    let sql: String = if in_block {
        format!("ROLLBACK TO SAVEPOINT {CURSOR}; RELEASE SAVEPOINT {CURSOR}")
    } else {
        "ROLLBACK".to_string()
    };
    if let Err(err) = client.batch_execute(&sql).await {
        log::warn!("Could not undo opening the kept cursor: {}", err);
    }
}

async fn stop(
    client: &Client,
    config: &Config,
    connector: &tls::Connector,
    mut stream: Pin<&mut SimpleQueryStream>,
    in_block: bool,
) {
    if in_block {
        drain(stream).await;

        return;
    }
    if tokio::time::timeout(DRAIN_GRACE, drain(stream.as_mut()))
        .await
        .is_ok()
    {
        return;
    }

    match interrupt(config, connector, &client.cancel_token()).await {
        Ok(()) => log::debug!("Cancelled the rest of a truncated result"),
        Err(err) => log::warn!("Could not cancel the rest of a truncated result: {}", err),
    }
    drain(stream).await;
}

async fn open(
    config: &Config,
    connector: &tls::Connector,
    read_only: bool,
) -> Result<Client, Error> {
    let (client, connection) = config
        .connect(connector.clone())
        .await
        .map_err(|err| reconnect::plain(db_error(err)))?;
    tokio::spawn(async move {
        match connection.await {
            Ok(()) => log::debug!("Postgres connection closed"),
            Err(err) => log::warn!("Postgres connection failed: {}", err),
        }
    });
    let setup: &str = if read_only {
        "SET bytea_output = 'hex'; SET default_transaction_read_only = on"
    } else {
        "SET bytea_output = 'hex'"
    };
    client
        .batch_execute(setup)
        .await
        .map_err(|err| reconnect::plain(db_error(err)))?;

    Ok(client)
}

async fn relation(client: &Client, schema: &str, object: &str) -> Result<Row, Error> {
    client
        .query_opt(RELATION_SQL, &[&schema, &object])
        .await
        .map_err(db_error)?
        .ok_or_else(|| format!("No such table: {}.{}", schema, object).into())
}

async fn columns(
    client: &Client,
    flavor: Flavor,
    oid: u32,
    bare_types: bool,
) -> Result<Vec<Column>, Error> {
    let rows: Vec<Row> = client
        .query(&flavor.sql(COLUMNS_SQL), &[&oid])
        .await
        .map_err(db_error)?;

    Ok(rows
        .iter()
        .map(|row| {
            let table: Option<String> = row.get(8);
            let references: Option<Reference> = table.map(|table| Reference {
                column: row.get(9),
                schema: row.get(7),
                table,
            });

            Column {
                editing: Some(Editing {
                    default: row.get(5),
                    nullable: row.get(4),
                    references,
                    values: row.get(6),
                }),
                kind: kind(row.get(2), row.get(3)).to_string(),
                name: row.get(0),
                r#type: row.get(if bare_types { 10 } else { 1 }),
            }
        })
        .collect())
}

async fn primary_key(client: &Client, flavor: Flavor, oid: u32) -> Result<Vec<String>, Error> {
    let rows: Vec<Row> = client
        .query(&flavor.sql(PRIMARY_KEY_SQL), &[&oid])
        .await
        .map_err(db_error)?;

    Ok(rows.iter().map(|row| row.get(0)).collect())
}

async fn write(client: &Client, writes: &[Write]) -> Result<u64, Error> {
    let mut affected: u64 = 0;
    for (index, write) in writes.iter().enumerate() {
        let number: usize = index + 1;
        let types: Vec<Type> = vec![Type::TEXT; write.parameters.len()];
        let values: Vec<&(dyn ToSql + Sync)> = write
            .parameters
            .iter()
            .map(|parameter| &parameter.value as &(dyn ToSql + Sync))
            .collect();
        let count: Result<u64, tokio_postgres::Error> =
            match client.prepare_typed(&write.sql, &types).await {
                Ok(statement) => client.execute(&statement, &values).await,
                Err(err) => Err(err),
            };
        let count: u64 = count
            .map_err(|err| reconnect::labelled(format!("Change {}", number), db_error(err)))?;
        if write.checked && count != 1 {
            return Err(format!("Change {} matched {} rows", number, count).into());
        }
        affected += count;
    }

    Ok(affected)
}

fn release(banner: &str) -> &str {
    banner
        .split_whitespace()
        .find_map(|word| {
            word.strip_prefix('v')
                .filter(|rest| rest.starts_with(|character: char| character.is_ascii_digit()))
        })
        .unwrap_or(banner)
}

fn placeholder(position: usize, column: &Column, typed: bool) -> String {
    if typed {
        format!("${}::{}", position, column.r#type)
    } else {
        format!("${}", position)
    }
}

fn literal(value: &str, column: &Column, typed: bool) -> String {
    if typed {
        format!("{}::{}", string_literal(value), column.r#type)
    } else {
        string_literal(value)
    }
}

fn target(column: &Column, typed: bool) -> String {
    if typed {
        quote(&column.name)
    } else {
        format!("{}::text", quote(&column.name))
    }
}

fn default(_column: &Column) -> String {
    "DEFAULT".to_string()
}

fn kind(name: &str, category: &str) -> &'static str {
    match name {
        "bool" => "boolean",
        "int2" | "int4" | "int8" | "oid" => "integer",
        "float4" | "float8" => "float",
        "numeric" | "money" => "decimal",
        "date" => "date",
        "time" | "timetz" => "time",
        "timestamp" | "timestamptz" => "timestamp",
        "json" | "jsonb" => "json",
        "bytea" => "bytes",
        "uuid" => "uuid",
        _ => match category {
            "E" | "S" => "text",
            _ => "other",
        },
    }
}

async fn describe(client: &Client, statement: &Statement) -> Described {
    let mut columns: Vec<Column> = statement
        .columns()
        .iter()
        .map(|column| Column {
            editing: None,
            kind: kind(column.type_().name(), "").to_string(),
            name: column.name().to_string(),
            r#type: column.type_().name().to_string(),
        })
        .collect();
    if columns.is_empty() {
        return Described {
            columns,
            in_block: None,
        };
    }

    let values: String = statement
        .columns()
        .iter()
        .enumerate()
        .map(|(index, column)| {
            format!(
                "({}, {}::oid, {})",
                index,
                column.type_().oid(),
                column.type_modifier()
            )
        })
        .collect::<Vec<String>>()
        .join(", ");
    let messages: Vec<SimpleQueryMessage> = match client
        .simple_query(&TYPES_SQL.replace("$values", &values))
        .await
    {
        Ok(messages) => messages,
        Err(err) => {
            log::warn!("Could not look up column types: {}", err);

            return Described {
                columns,
                in_block: None,
            };
        }
    };

    let mut in_block: Option<bool> = None;
    for message in &messages {
        let row: &SimpleQueryRow = match message {
            SimpleQueryMessage::Row(row) => row,
            _ => continue,
        };
        in_block = Some(text(row, 0) == "t");
        let index: Option<usize> = text(row, 1).parse::<usize>().ok();
        if let Some(column) = index.and_then(|index| columns.get_mut(index)) {
            column.r#type = text(row, 2).to_string();
            column.kind = kind(text(row, 3), text(row, 4)).to_string();
        }
    }

    Described { columns, in_block }
}

fn typed(names: &[SimpleColumn], described: Option<&Described>) -> Vec<Column> {
    match described {
        Some(described) if described.columns.len() == names.len() => names
            .iter()
            .zip(&described.columns)
            .map(|(name, column)| Column {
                editing: None,
                kind: column.kind.clone(),
                name: name.name().to_string(),
                r#type: column.r#type.clone(),
            })
            .collect(),
        _ => names
            .iter()
            .map(|name| Column {
                editing: None,
                kind: "other".to_string(),
                name: name.name().to_string(),
                r#type: UNKNOWN_TYPE.to_string(),
            })
            .collect(),
    }
}

fn plain(column: &Column) -> Column {
    Column {
        editing: None,
        kind: column.kind.clone(),
        name: column.name.clone(),
        r#type: column.r#type.clone(),
    }
}

fn cells(row: &SimpleQueryRow, columns: &[Column]) -> Vec<Option<String>> {
    (0..row.len())
        .map(|index| {
            let value: &str = row.try_get(index).ok().flatten()?;
            let is_boolean: bool = columns
                .get(index)
                .is_some_and(|column| column.kind == "boolean");

            match (is_boolean, value) {
                (true, "t") => Some("true".to_string()),
                (true, "f") => Some("false".to_string()),
                _ => Some(value.to_string()),
            }
        })
        .collect()
}

fn text(row: &SimpleQueryRow, index: usize) -> &str {
    row.try_get(index).ok().flatten().unwrap_or_default()
}

async fn drain(mut stream: Pin<&mut SimpleQueryStream>) {
    while let Some(message) = stream.next().await {
        match message {
            Err(err) if err.is_closed() => return,
            Err(err) => log::debug!("Discarded the rest of a truncated result: {}", err),
            Ok(_) => {}
        }
    }
}

fn pages(params: &Execute, described: &Described) -> bool {
    params.keep
        && params.session.is_some()
        && described.in_block.is_some()
        && !described.columns.is_empty()
        && PAGED_COMMANDS.contains(&keyword(&params.statement).as_str())
}

fn copies_to_client(statement: &str) -> bool {
    let upper: String = statement.to_ascii_uppercase();

    keyword(statement) == "COPY" && (upper.contains("STDIN") || upper.contains("STDOUT"))
}

async fn hint(client: &Client, err: &tokio_postgres::Error) -> String {
    let message: &str = match err.as_db_error() {
        Some(db) if db.code() == &SqlState::UNDEFINED_TABLE => db.message(),
        _ => return String::new(),
    };
    let quoted: &str = match message
        .split_once('"')
        .and_then(|(_, rest)| rest.rsplit_once('"'))
    {
        Some((quoted, _)) => quoted,
        None => return String::new(),
    };
    let (schema, name) = match quoted.split_once('.') {
        Some((schema, name)) => (Some(schema), name),
        None => (None, quoted),
    };

    let rows: Vec<Row> = match client.query(SIMILAR_SQL, &[&name, &schema]).await {
        Ok(rows) => rows,
        Err(err) => {
            log::debug!("Could not look for similar names: {}", err);

            return String::new();
        }
    };
    let (schema, name): (String, String) = match rows.as_slice() {
        [row] => (row.get(0), row.get(1)),
        _ => return String::new(),
    };
    let target: String = if schema == DEFAULT_SCHEMA {
        quote(&name)
    } else {
        format!("{}.{}", quote(&schema), quote(&name))
    };

    format!(
        " Did you mean {}? Postgres lowercases names that aren't in double quotes.",
        target
    )
}

fn hinted(err: Error, hint: String) -> Error {
    if hint.is_empty() {
        return err;
    }

    format!("{}{}", err, hint).into()
}

fn statement_error(err: tokio_postgres::Error) -> Error {
    let db: &DbError = match err.as_db_error() {
        Some(db) if !ends_connection(db) => db,
        _ => return db_error(err),
    };

    match db.position() {
        Some(ErrorPosition::Original(position)) => {
            format!("{} (at character {})", db.message(), position).into()
        }
        _ => db.message().into(),
    }
}

fn db_error(err: tokio_postgres::Error) -> Error {
    if let Some(db) = err.as_db_error() {
        if ends_connection(db) {
            return reconnect::lost(db.message());
        }

        return db.message().into();
    }

    let message: String = match err.source() {
        Some(source) => format!("{}: {}", err, source),
        None => err.to_string(),
    };
    let broken: bool =
        err.is_closed() || err.source().is_some_and(|source| source.is::<io::Error>());
    if broken {
        return reconnect::lost(message);
    }

    message.into()
}

fn ends_connection(db: &DbError) -> bool {
    let code: &str = db.code().code();

    matches!(db.severity(), "FATAL" | "PANIC") || code.starts_with("57P") || code.starts_with("08")
}
