pub mod alter;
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
use crate::engines::queries::{CANCELLED, Queries};
use crate::engines::reconnect::{self, CHECK_TIMEOUT, Idle, KEEPALIVE_IDLE, LOST_SESSION};
use crate::engines::results::{CLOSED, Rest, Results};
use crate::engines::structure::{Altered, Definition, replacing};
use crate::engines::{
    Applied, Batch, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, Reference,
    TlsMode, Total, hex, keyword, offset, order_by, required, tls_mode, unhex, unrenderable,
    where_clause,
};
use crate::params::{
    Alter, Apply, Browse, Connect, Execute, Explain, Finish, Graph, Import, Objects, Source,
    Structure,
};
use mysql_async::consts::{ColumnFlags, ColumnType, StatusFlags};
use mysql_async::prelude::Queryable;
use mysql_async::{
    Conn, DriverError, IoError, Opts, OptsBuilder, QueryResult, Row, Statement, TextProtocol, Value,
};
use std::collections::{HashMap, HashSet};
use std::pin::{Pin, pin};
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

const APPLICATION_NAME: &str = "Recordcrate";
const BINARY_CHARSET: u16 = 63;
const CHECKS_SINCE_MARIADB: (u16, u16, u16) = (10, 2, 22);
const CHECKS_SINCE_MYSQL: (u16, u16, u16) = (8, 0, 16);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECTION_ENDED: [u16; 3] = [1053, 1927, 4031];
const COUNTED_COMMANDS: [&str; 5] = ["DELETE", "INSERT", "REPLACE", "UPDATE", "WITH"];
pub const DEFAULT_PORT: u16 = 3306;
pub const TIDB_PORT: u16 = 4000;
const DRAIN_GRACE: Duration = Duration::from_millis(100);
const EXACT_COUNT_THRESHOLD: u64 = 1_000_000;
const INTERRUPTIBLE_COMMANDS: [&str; 5] = ["SELECT", "SHOW", "TABLE", "VALUES", "WITH"];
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

// The server drops a client that stops reading for net_write_timeout, 60 seconds by default.
const STRETCH_SQL: &str =
    "SET SESSION net_write_timeout = CAST(GREATEST(@@SESSION.net_write_timeout, 630) AS UNSIGNED)";
const SYSTEM_DATABASES: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

const VERSION_SQL: &str = "SELECT VERSION(), DATABASE()";

const OBJECTS_SQL: &str = "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
    WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('BASE TABLE', 'VIEW', 'SYSTEM VERSIONED', 'SEQUENCE') \
    ORDER BY TABLE_NAME";

const ROUTINES_SQL: &str = "SELECT r.ROUTINE_NAME, r.ROUTINE_TYPE, \
    coalesce((SELECT GROUP_CONCAT( \
        IF(p.PARAMETER_MODE IN ('OUT', 'INOUT'), CONCAT(p.PARAMETER_MODE, ' ', p.DTD_IDENTIFIER), \
            p.DTD_IDENTIFIER) \
        ORDER BY p.ORDINAL_POSITION SEPARATOR ', ') \
    FROM information_schema.PARAMETERS p \
    WHERE p.SPECIFIC_SCHEMA = r.ROUTINE_SCHEMA AND p.SPECIFIC_NAME = r.SPECIFIC_NAME \
    AND p.ROUTINE_TYPE = r.ROUTINE_TYPE AND p.ORDINAL_POSITION > 0), '') \
    FROM information_schema.ROUTINES r WHERE r.ROUTINE_SCHEMA = ? ORDER BY r.ROUTINE_NAME";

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

const DIALECT: Dialect = Dialect {
    default,
    default_values: "() VALUES ()",
    literal,
    omits_defaults: false,
    placeholder,
    quote,
    target,
};

type Key = (String, Option<String>);

pub struct Session {
    pub database: String,
    pub imports: Transactions<Link>,
    pub links: Mutex<HashMap<Key, Arc<Link>>>,
    pub mariadb: bool,
    pub opts: Opts,
    pub queries: Queries<u32>,
    pub read_only: bool,
    pub results: Arc<Results<Tail>>,
    pub stretched: std::sync::Mutex<HashSet<u32>>,
    pub version: (u16, u16, u16),
}

pub struct Link {
    pub conn: Mutex<Conn>,
    pub idle: Idle,
}

pub struct Tail {
    columns: Vec<Column>,
    drains: bool,
    id: u32,
    link: Arc<Link>,
    next: Option<Vec<Option<String>>>,
    opts: Opts,
}

struct Unread {
    drains: bool,
    next: Vec<Option<String>>,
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
            .tcp_keepalive(Some(KEEPALIVE_IDLE))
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
                let conn: Conn = open(&plain, requested.as_deref())
                    .await
                    .map_err(opening_error)?;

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
        let server: String = match version.split_once("-TiDB-") {
            Some((_, tidb)) => format!("TiDB {}", tidb),
            None => format!("{} {}", if mariadb { "MariaDB" } else { "MySQL" }, number),
        };
        log::info!("Connected to {} on {}", database, server);

        let link: Link = Link {
            conn: Mutex::new(conn),
            idle: Idle::default(),
        };
        let session: Session = Session {
            database: database.clone(),
            imports: Transactions::default(),
            links: Mutex::new(HashMap::from([((database.clone(), None), Arc::new(link))])),
            mariadb,
            opts,
            queries: Queries::default(),
            read_only: params.read_only,
            results: Arc::default(),
            stretched: std::sync::Mutex::default(),
            version: parse_version(number),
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
        let routines: Vec<Row> = conn
            .exec(ROUTINES_SQL, (&params.database,))
            .await
            .map_err(db_error)?;

        Ok(rows
            .iter()
            .map(|row| Object {
                kind: object_kind(&string(row, 1)).to_string(),
                name: string(row, 0),
                signature: None,
            })
            .chain(routines.iter().map(|row| Object {
                kind: object_kind(&string(row, 1)).to_string(),
                name: string(row, 0),
                signature: Some(string(row, 2)),
            }))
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

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let object: &str = required(&params.object, "object")?;
        let database: &str = &params.database;
        let link: Arc<Link> = self.link(database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;

        relation(&mut conn, database, object).await?;
        let columns: Vec<Column> = self.columns(&mut conn, database, object).await?;
        let primary_key: Vec<String> = primary_key(&mut conn, database, object).await?;
        let table: String = format!("{}.{}", quote(database), quote(object));
        let writes: Vec<Write> =
            changes::plan(&table, &columns, &primary_key, &params.changes, &DIALECT)?;
        let statements: Vec<String> = writes.iter().map(|write| write.preview.clone()).collect();
        if params.preview {
            return Ok(Applied {
                affected: None,
                statements,
            });
        }

        conn.query_drop("START TRANSACTION")
            .await
            .map_err(db_error)?;
        let affected: u64 = match write(&mut conn, &writes, &columns).await {
            Ok(affected) => affected,
            Err(err) => {
                if let Err(rollback) = conn.query_drop("ROLLBACK").await {
                    log::warn!("Could not roll back changes: {}", rollback);
                }

                return Err(err);
            }
        };
        conn.query_drop("COMMIT").await.map_err(db_error)?;
        log::info!("Applied {} changes to {}", writes.len(), table);

        Ok(Applied {
            affected: Some(affected),
            statements,
        })
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        let product: &str = if self.mariadb { "MariaDB" } else { "MySQL" };
        let (noun, column): (&str, usize) = match params.kind.as_str() {
            "view" => ("VIEW", 1),
            "function" => ("FUNCTION", 2),
            "procedure" => ("PROCEDURE", 2),
            "sequence" if self.mariadb => ("SEQUENCE", 1),
            kind => return Err(unrenderable(product, kind)),
        };
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
        let sql: String = format!(
            "SHOW CREATE {} {}.{}",
            noun,
            quote(&params.database),
            quote(&params.object)
        );
        let rows: Vec<Row> = conn.query(sql).await.map_err(db_error)?;
        let ddl: String = rows
            .first()
            .and_then(|row| text(row, column))
            .map(|ddl| ddl.trim_end().trim_end_matches(';').to_string())
            .ok_or_else(|| {
                format!(
                    "{} won't show the definition of {} to this user",
                    product, params.object
                )
            })?;
        let replaceable: bool = match params.kind.as_str() {
            "view" => true,
            "function" | "procedure" => self.mariadb,
            _ => false,
        };
        if !replaceable {
            return Ok(ddl);
        }

        Ok(replacing(&ddl, "OR REPLACE"))
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
        let inspected: structure::Inspected =
            structure::inspect(&mut conn, &self.flavor(), &params.database, object).await?;

        Ok(inspected.definition)
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let object: &str = required(&params.object, "object")?;
        let database: &str = &params.database;
        let link: Arc<Link> = self.link(database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;

        let creating: bool = params
            .changes
            .first()
            .is_some_and(|change| change.op == "create_table");
        let current: Option<structure::Inspected> = if creating {
            None
        } else {
            Some(structure::inspect(&mut conn, &self.flavor(), database, object).await?)
        };
        let steps: Vec<alter::Step> = alter::plan(
            self.mariadb,
            database,
            object,
            current.as_ref(),
            &params.changes,
        )?;
        let statements: Vec<String> = steps.iter().map(|step| step.sql.clone()).collect();
        if params.preview {
            return Ok(Altered { statements });
        }

        alter::run(&mut conn, &steps).await?;
        log::info!(
            "Altered {}.{} with {} statements",
            database,
            object,
            steps.len()
        );

        Ok(Altered { statements })
    }

    pub async fn graph(&self, params: Graph) -> Result<Diagram, Error> {
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;

        graph::inspect(&mut conn, &params.database).await
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.queries.register(&params.query_id)?;
        let link: Arc<Link> = match self.link(&params.database, params.session.as_deref()).await {
            Ok(link) => link,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };

        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
        let keep: bool = params.keep && params.session.is_some();
        if keep {
            self.stretch(&mut conn).await;
        }
        let outcome: Result<Outcome, Error> = match self.run(&mut conn, &params, keep).await {
            Ok(_) if self.queries.cancelled(&params.query_id) => Err(CANCELLED.into()),
            Ok((outcome, Some(unread))) => {
                let tail: Tail = Tail {
                    columns: outcome.columns.iter().map(plain).collect(),
                    drains: unread.drains,
                    id: conn.id(),
                    link: Arc::clone(&link),
                    next: Some(unread.next),
                    opts: self.opts.clone(),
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

        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
        let outcome: Result<Explanation, Error> =
            match explain::explain(self, &mut conn, &params).await {
                Ok(_) if self.queries.cancelled(&params.query_id) => Err(CANCELLED.into()),
                outcome => outcome,
            };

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
                let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
                conn.query_drop("START TRANSACTION")
                    .await
                    .map_err(db_error)?;

                return import::run(self, &mut conn, &params, Some(Finish::Commit)).await;
            }
        };
        let link: Arc<Link> = match self.transaction(id, &params).await? {
            Some(link) => link,
            None => return Ok(Imported::all(0)),
        };
        let mut conn: MutexGuard<'_, Conn> = link.conn.lock().await;
        if !self.imports.holds(id, &link).await {
            return Err(ENDED.into());
        }

        let outcome: Result<Imported, Error> =
            import::run(self, &mut conn, &params, params.finish).await;
        if outcome.is_err() || params.finish.is_some() {
            self.imports.forget(id, &link).await;
        }

        outcome
    }

    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        let id: u32 = match self.queries.cancel(query_id, |id| *id) {
            Some(id) => id,
            None => return Ok(()),
        };
        kill(&self.opts, id).await?;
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

    fn flavor(&self) -> structure::Flavor {
        structure::Flavor {
            checks: self.checks(),
            mariadb: self.mariadb,
        }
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
                        default: expression(
                            self.mariadb,
                            text(row, 4),
                            &string(row, 5),
                            &data_type,
                        ),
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

    async fn stretch(&self, conn: &mut Conn) {
        let id: u32 = conn.id();
        let stretched: bool = self
            .stretched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id);
        if stretched {
            return;
        }

        match conn.query_drop(STRETCH_SQL).await {
            Ok(()) => {
                self.stretched
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(id);
            }
            Err(err) => log::warn!("Could not raise net_write_timeout: {}", err),
        }
    }

    async fn run(
        &self,
        conn: &mut Conn,
        params: &Execute,
        keep: bool,
    ) -> Result<(Outcome, Option<Unread>), Error> {
        let id: u32 = conn.id();
        self.queries.start(&params.query_id, id)?;
        let limit: usize = params.limit as usize;
        let counted: bool = COUNTED_COMMANDS.contains(&keyword(&params.statement).as_str());
        let drains: bool = in_transaction(conn) && !interruptible(&params.statement);

        let mut result: QueryResult<'_, 'static, TextProtocol> = conn
            .query_iter(params.statement.as_str())
            .await
            .map_err(statement_error)?;
        let mut columns: Option<Vec<Column>> = None;
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        let mut affected: Option<u64> = None;
        let mut next: Option<Vec<Option<String>>> = None;
        loop {
            let described: Vec<Column> = result.columns_ref().iter().map(describe).collect();
            if described.is_empty() {
                if counted && columns.is_none() {
                    affected = Some(result.affected_rows());
                }
            } else {
                columns = Some(described);
                rows.clear();
                affected = None;
            }

            while let Some(row) = result.next().await.map_err(statement_error)? {
                let cells: Vec<Option<String>> =
                    cells(&row, columns.as_deref().unwrap_or_default());
                if rows.len() == limit {
                    next = Some(cells);

                    break;
                }
                rows.push(cells);
            }
            if next.is_some() || result.is_empty() {
                break;
            }
        }

        let truncated: bool = next.is_some();
        let unread: Option<Unread> = match next {
            Some(next) if keep => Some(Unread { drains, next }),
            Some(_) => {
                stop(&self.opts, result, id, drains).await;

                None
            }
            None => None,
        };
        let outcome: Outcome = Outcome {
            affected,
            columns: columns.unwrap_or_default(),
            rows,
            truncated,
        };

        Ok((outcome, unread))
    }

    async fn transaction(&self, id: &str, params: &Import) -> Result<Option<Arc<Link>>, Error> {
        let mut open = self.imports.open.lock().await;
        match open.get(id) {
            Some(link) => return Ok(Some(Arc::clone(link))),
            None if params.finish == Some(Finish::Rollback) => return Ok(None),
            None => {}
        }

        let mut conn: Conn = self::open(&self.opts, Some(&params.database))
            .await
            .map_err(opening_error)?;
        conn.query_drop("START TRANSACTION")
            .await
            .map_err(db_error)?;
        let link: Arc<Link> = Arc::new(Link {
            conn: Mutex::new(conn),
            idle: Idle::default(),
        });
        open.insert(id.to_string(), Arc::clone(&link));
        log::info!("Opened import transaction {}", id);

        Ok(Some(link))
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
        let conn: Conn = open(&self.opts, Some(database))
            .await
            .map_err(opening_error)?;

        Ok(Link {
            conn: Mutex::new(conn),
            idle: Idle::default(),
        })
    }
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        let mut conn: MutexGuard<'_, Conn> = self.link.conn.lock().await;
        let mut result: QueryResult<'_, 'static, TextProtocol> = QueryResult::new(&mut *conn);
        if result.is_empty() {
            return Err(CLOSED.into());
        }

        let mut rows: Vec<Vec<Option<String>>> = self.next.take().into_iter().collect();
        while let Some(row) = result.next().await.map_err(statement_error)? {
            let cells: Vec<Option<String>> = cells(&row, &self.columns);
            if rows.len() == limit {
                self.next = Some(cells);

                break;
            }
            rows.push(cells);
        }

        Ok(Batch {
            more: self.next.is_some(),
            rows,
        })
    }

    async fn release(self) {
        let mut conn: MutexGuard<'_, Conn> = self.link.conn.lock().await;
        let result: QueryResult<'_, 'static, TextProtocol> = QueryResult::new(&mut *conn);
        stop(&self.opts, result, self.id, self.drains).await;
    }
}

async fn stop(opts: &Opts, result: QueryResult<'_, 'static, TextProtocol>, id: u32, drains: bool) {
    let mut drain: Pin<&mut _> = pin!(result.drop_result());
    if !drains {
        if tokio::time::timeout(DRAIN_GRACE, drain.as_mut())
            .await
            .is_ok()
        {
            return;
        }
        match kill(opts, id).await {
            Ok(()) => log::debug!("Cancelled the rest of a truncated result"),
            Err(err) => log::warn!("Could not cancel the rest of a truncated result: {}", err),
        }
    }

    if let Err(err) = drain.await {
        log::debug!("Discarded the rest of a truncated result: {}", err);
    }
}

async fn kill(opts: &Opts, id: u32) -> Result<(), Error> {
    let mut conn: Conn = open(opts, None).await.map_err(opening_error)?;
    conn.query_drop(format!("KILL QUERY {}", id))
        .await
        .map_err(db_error)?;
    if let Err(err) = conn.disconnect().await {
        log::debug!("Could not close the cancelling connection: {}", err);
    }

    Ok(())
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

// Stopping a statement undoes what it changed, so inside a transaction only reads are stopped.
fn interruptible(statement: &str) -> bool {
    let body: &str = statement.trim().trim_end_matches(';');

    INTERRUPTIBLE_COMMANDS.contains(&keyword(statement).as_str()) && !body.contains(';')
}

fn in_transaction(conn: &Conn) -> bool {
    match conn.last_ok_packet() {
        Some(ok) => {
            let flags: StatusFlags = ok.status_flags();

            flags.contains(StatusFlags::SERVER_STATUS_IN_TRANS)
                || !flags.contains(StatusFlags::SERVER_STATUS_AUTOCOMMIT)
        }
        None => false,
    }
}

async fn alive(link: &Link) -> bool {
    let mut conn: MutexGuard<'_, Conn> = match link.conn.try_lock() {
        Ok(conn) => conn,
        Err(_) => return true,
    };
    if conn.is_disconnected() {
        return false;
    }
    if !link.idle.is_stale() {
        return true;
    }

    match tokio::time::timeout(CHECK_TIMEOUT, conn.ping()).await {
        Ok(Ok(())) => true,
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

async fn write(conn: &mut Conn, writes: &[Write], columns: &[Column]) -> Result<u64, Error> {
    let mut affected: u64 = 0;
    for (index, write) in writes.iter().enumerate() {
        let number: usize = index + 1;
        let values: Vec<Value> = write
            .parameters
            .iter()
            .map(|parameter| bound(&parameter.value, &columns[parameter.column]))
            .collect();
        conn.exec_drop(write.sql.as_str(), values)
            .await
            .map_err(|err| reconnect::labelled(format!("Change {}", number), db_error(err)))?;
        let count: u64 = conn.affected_rows();
        if write.checked && count != 1 {
            return Err(format!("Change {} matched {} rows", number, count).into());
        }
        affected += count;
    }

    Ok(affected)
}

fn bound(value: &str, column: &Column) -> Value {
    let bit: bool = column.r#type.to_ascii_lowercase().starts_with("bit");
    match (column.kind.as_str(), value) {
        ("boolean", "true") => Value::Int(1),
        ("boolean", "false") => Value::Int(0),
        ("bytes", "true") if bit => Value::Int(1),
        ("bytes", "false") if bit => Value::Int(0),
        ("bytes", _) => match unhex(value) {
            Some(bytes) if bit && bytes.len() <= 8 => Value::UInt(
                bytes
                    .iter()
                    .fold(0, |number, byte| (number << 8) | u64::from(*byte)),
            ),
            Some(bytes) => Value::Bytes(bytes),
            None => Value::Bytes(value.as_bytes().to_vec()),
        },
        ("integer", _) => match value.parse::<i64>() {
            Ok(number) => Value::Int(number),
            Err(_) => Value::Bytes(value.as_bytes().to_vec()),
        },
        _ => Value::Bytes(value.as_bytes().to_vec()),
    }
}

fn placeholder(_position: usize, _column: &Column, _typed: bool) -> String {
    "?".to_string()
}

fn literal(value: &str, column: &Column, _typed: bool) -> String {
    match bound(value, column) {
        Value::Int(number) => number.to_string(),
        Value::UInt(number) => number.to_string(),
        Value::Bytes(bytes) if column.kind == "bytes" => format!("X'{}'", &hex(&bytes)[2..]),
        _ => text_literal(value),
    }
}

fn target(column: &Column, typed: bool) -> String {
    match column.kind.as_str() {
        "float" | "json" if !typed => format!("CAST({} AS CHAR)", quote(&column.name)),
        _ => quote(&column.name),
    }
}

fn default(_column: &Column) -> String {
    "DEFAULT".to_string()
}

async fn single(conn: &mut Conn, sql: &str) -> Result<(), Error> {
    let statement: Statement = conn.prep(sql).await.map_err(db_error)?;

    conn.close(statement).await.map_err(db_error)
}

fn object_kind(table_type: &str) -> &'static str {
    match table_type {
        "VIEW" => "view",
        "SEQUENCE" => "sequence",
        "FUNCTION" => "function",
        "PROCEDURE" => "procedure",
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

fn plain(column: &Column) -> Column {
    Column {
        editing: None,
        kind: column.kind.clone(),
        name: column.name.clone(),
        r#type: column.r#type.clone(),
    }
}

fn describe(column: &mysql_async::Column) -> Column {
    let binary: bool = column.character_set() == BINARY_CHARSET;
    let flags: ColumnFlags = column.flags();
    let (name, kind): (&str, &str) = match column.column_type() {
        ColumnType::MYSQL_TYPE_TINY if column.column_length() == 1 => ("tinyint(1)", "boolean"),
        ColumnType::MYSQL_TYPE_TINY => ("tinyint", "integer"),
        ColumnType::MYSQL_TYPE_SHORT => ("smallint", "integer"),
        ColumnType::MYSQL_TYPE_INT24 => ("mediumint", "integer"),
        ColumnType::MYSQL_TYPE_LONG => ("int", "integer"),
        ColumnType::MYSQL_TYPE_LONGLONG => ("bigint", "integer"),
        ColumnType::MYSQL_TYPE_YEAR => ("year", "integer"),
        ColumnType::MYSQL_TYPE_FLOAT => ("float", "float"),
        ColumnType::MYSQL_TYPE_DOUBLE => ("double", "float"),
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => {
            ("decimal", "decimal")
        }
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE => ("date", "date"),
        ColumnType::MYSQL_TYPE_TIME | ColumnType::MYSQL_TYPE_TIME2 => ("time", "time"),
        ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_DATETIME2 => {
            ("datetime", "timestamp")
        }
        ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_TIMESTAMP2 => {
            ("timestamp", "timestamp")
        }
        ColumnType::MYSQL_TYPE_JSON => ("json", "json"),
        ColumnType::MYSQL_TYPE_BIT => ("bit", "bytes"),
        ColumnType::MYSQL_TYPE_GEOMETRY => ("geometry", "bytes"),
        ColumnType::MYSQL_TYPE_VECTOR => ("vector", "bytes"),
        ColumnType::MYSQL_TYPE_NULL => ("null", "other"),
        _ if flags.contains(ColumnFlags::ENUM_FLAG) => ("enum", "text"),
        _ if flags.contains(ColumnFlags::SET_FLAG) => ("set", "text"),
        ColumnType::MYSQL_TYPE_STRING if binary => ("binary", "bytes"),
        ColumnType::MYSQL_TYPE_STRING => ("char", "text"),
        ColumnType::MYSQL_TYPE_VAR_STRING | ColumnType::MYSQL_TYPE_VARCHAR if binary => {
            ("varbinary", "bytes")
        }
        ColumnType::MYSQL_TYPE_VAR_STRING | ColumnType::MYSQL_TYPE_VARCHAR => ("varchar", "text"),
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB
            if binary =>
        {
            ("blob", "bytes")
        }
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB => ("text", "text"),
        _ => ("unknown", "other"),
    };
    let unsigned: bool = kind == "integer" && flags.contains(ColumnFlags::UNSIGNED_FLAG);

    Column {
        editing: None,
        kind: kind.to_string(),
        name: column.name_str().into_owned(),
        r#type: if unsigned {
            format!("{} unsigned", name)
        } else {
            name.to_string()
        },
    }
}

pub fn expression(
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

    Some(text_literal(&value))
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

pub fn text_literal(value: &str) -> String {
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

fn statement_error(err: mysql_async::Error) -> Error {
    match err {
        mysql_async::Error::Server(server) if !CONNECTION_ENDED.contains(&server.code) => {
            format!("{} (error {})", server.message, server.code).into()
        }
        err => db_error(err),
    }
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

fn opening_error(err: mysql_async::Error) -> Error {
    reconnect::plain(db_error(err))
}

pub fn db_error(err: mysql_async::Error) -> Error {
    match err {
        mysql_async::Error::Server(server) if CONNECTION_ENDED.contains(&server.code) => {
            reconnect::lost(server.message)
        }
        mysql_async::Error::Server(server) => server.message.into(),
        mysql_async::Error::Driver(DriverError::UnknownAuthPlugin { name }) => format!(
            "The server asks for the {} authentication plugin, which Recordcrate doesn't support",
            name
        )
        .into(),
        mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer) => {
            "The server does not support TLS".into()
        }
        mysql_async::Error::Driver(DriverError::ConnectionClosed) => {
            reconnect::lost("The server closed the connection")
        }
        mysql_async::Error::Io(IoError::Io(err)) => reconnect::lost(err),
        mysql_async::Error::Io(IoError::Tls(err)) => reconnect::lost(format!("TLS error: {}", err)),
        err => err.to_string().into(),
    }
}
