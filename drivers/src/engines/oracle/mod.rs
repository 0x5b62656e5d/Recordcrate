pub mod alter;
pub mod definition;
pub mod explain;
pub mod graph;
pub mod import;
pub mod relay;
pub mod structure;
pub mod values;

use crate::Error;
use crate::engines::changes::{self, Dialect, Write};
use crate::engines::graph::Diagram;
use crate::engines::import::{ENDED, Imported, Transactions};
use crate::engines::plan::Explanation;
use crate::engines::queries::Queries;
use crate::engines::reconnect::{self, CHECK_TIMEOUT, Idle, LOST_SESSION};
use crate::engines::results::{CLOSED, Rest, Results};
use crate::engines::structure::{Altered, Definition, Kind, Token, tokens};
use crate::engines::{
    Applied, Batch, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, Reference,
    TlsMode, Total, keyword, offset, order_by, quote, required, tls, tls_mode, where_clause,
};
use crate::params::{
    Alter, Apply, Browse, Connect, Execute, Explain, Finish, Graph, Import, Objects, Source,
    Structure,
};
use oracledb::{Config, Connection, Cursor, ErrorKind, Metadata, ToDbValue};
use relay::{Relay, Target};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};
use values::Bind;

const CANCEL_GRACE: Duration = Duration::from_secs(2);
const CANCEL_POLL: Duration = Duration::from_millis(50);
const CANCELLED_CODE: &str = "ORA-01013";
pub const DEFAULT_PORT: u16 = 1521;
const EXACT_COUNT_LIMIT: i64 = 1_000_000;
const FETCH_ROWS: u32 = 1_000;
const LOST_CODES: [usize; 12] = [
    28, 1012, 1033, 1034, 1089, 1092, 2396, 3113, 3114, 3135, 12537, 12547,
];
const PROGRAM: &str = "Recordcrate";
pub const PSEUDO: [&str; 2] = ["ROWID", "ORA_ROWSCN"];
const UNITS: [&str; 7] = [
    "FUNCTION",
    "PROCEDURE",
    "PACKAGE",
    "TRIGGER",
    "TYPE",
    "LIBRARY",
    "JAVA",
];
const UNIT_MODIFIERS: [&str; 5] = [
    "OR",
    "REPLACE",
    "EDITIONABLE",
    "NONEDITIONABLE",
    "EDITIONING",
];

pub const TYPES: [&str; 26] = [
    "BINARY_DOUBLE",
    "BINARY_FLOAT",
    "BLOB",
    "BOOLEAN",
    "CHAR(1)",
    "CLOB",
    "DATE",
    "FLOAT",
    "INTERVAL DAY(2) TO SECOND(6)",
    "INTERVAL YEAR(2) TO MONTH",
    "JSON",
    "NCHAR(1)",
    "NCLOB",
    "NUMBER",
    "NUMBER(10)",
    "NUMBER(19)",
    "NUMBER(10,2)",
    "NVARCHAR2(255)",
    "RAW(16)",
    "TIMESTAMP",
    "TIMESTAMP WITH LOCAL TIME ZONE",
    "TIMESTAMP WITH TIME ZONE",
    "UROWID",
    "VARCHAR2(255)",
    "VARCHAR2(4000)",
    "VECTOR",
];

// Cells and strings bound to columns are read and parsed in these formats on every connection.
const SETUP_SQL: &str = "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS' \
    NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF' \
    NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZR' \
    NLS_NUMERIC_CHARACTERS = '.,'";

const READ_ONLY_SQL: &str = "ALTER SESSION SET READ_ONLY = TRUE";

const SERVER_SQL: &str = "SELECT SYS_CONTEXT('USERENV', 'CON_NAME'), USER FROM dual";

const SCHEMAS_SQL: &str = "SELECT username FROM all_users u \
    WHERE username = USER OR (oracle_maintained = 'N' \
        AND EXISTS (SELECT 1 FROM all_objects o WHERE o.owner = u.username)) \
    ORDER BY CASE WHEN username = USER THEN 0 ELSE 1 END, username";

const OBJECTS_SQL: &str = "SELECT name, kind, signature FROM ( \
    SELECT t.table_name name, 'table' kind, NULL signature FROM all_tables t \
    WHERE t.owner = :1 AND t.dropped = 'NO' AND t.nested = 'NO' AND t.secondary = 'N' \
    AND (t.iot_type IS NULL OR t.iot_type = 'IOT') \
    AND NOT EXISTS (SELECT 1 FROM all_mviews m WHERE m.owner = t.owner AND m.mview_name = t.table_name) \
    UNION ALL SELECT view_name, 'view', NULL FROM all_views WHERE owner = :1 \
    UNION ALL SELECT mview_name, 'materialized_view', NULL FROM all_mviews WHERE owner = :1 \
    UNION ALL SELECT o.object_name, CASE o.object_type WHEN 'FUNCTION' THEN 'function' ELSE 'procedure' END, \
        CASE o.object_type WHEN 'PACKAGE' THEN 'package' ELSE ( \
            SELECT LISTAGG(CASE a.in_out WHEN 'IN' THEN NULL WHEN 'OUT' THEN 'OUT ' ELSE 'IN OUT ' END \
                || a.data_type, ', ') WITHIN GROUP (ORDER BY a.position) \
            FROM all_arguments a WHERE a.owner = o.owner AND a.object_name = o.object_name \
            AND a.package_name IS NULL AND a.position > 0 AND a.data_level = 0) END \
    FROM all_objects o WHERE o.owner = :1 AND o.object_type IN ('FUNCTION', 'PROCEDURE', 'PACKAGE') \
    UNION ALL SELECT sequence_name, 'sequence', NULL FROM all_sequences \
    WHERE sequence_owner = :1 AND sequence_name NOT LIKE 'ISEQ$$%' \
    UNION ALL SELECT type_name, 'type', NULL FROM all_types WHERE owner = :1 \
    ) ORDER BY name, signature";

const RELATION_SQL: &str = "SELECT 'table', t.num_rows, t.iot_type FROM all_tables t \
    WHERE t.owner = :1 AND t.table_name = :2 \
    AND NOT EXISTS (SELECT 1 FROM all_mviews m WHERE m.owner = t.owner AND m.mview_name = t.table_name) \
    UNION ALL SELECT 'view', NULL, NULL FROM all_views WHERE owner = :1 AND view_name = :2 \
    UNION ALL SELECT 'materialized_view', t.num_rows, NULL FROM all_mviews m \
    JOIN all_tables t ON t.owner = m.owner AND t.table_name = m.mview_name \
    WHERE m.owner = :1 AND m.mview_name = :2";

const ERRORS_SQL: &str = "SELECT type, line, position, text FROM all_errors \
    WHERE owner = :1 AND name = :2 AND attribute = 'ERROR' ORDER BY type, sequence";

const DIALECT: Dialect = Dialect {
    default,
    default_values: "VALUES (DEFAULT)",
    literal,
    omits_defaults: false,
    placeholder,
    quote,
    target,
};

type Key = Option<String>;

pub type Cells = Vec<Option<String>>;

#[derive(Clone, Copy, PartialEq)]
pub enum Guard {
    Server,
    Statements,
}

#[derive(Clone)]
pub struct Login {
    pub password: String,
    pub service: String,
    pub target: Target,
    pub user: String,
}

pub struct Session {
    pub database: String,
    pub guard: Option<Guard>,
    pub imports: Transactions<Link>,
    pub links: Mutex<HashMap<Key, Arc<Link>>>,
    pub login: Login,
    pub queries: Queries<Arc<Link>>,
    pub read_only: bool,
    pub results: Arc<Results<Tail>>,
    pub user: String,
}

pub struct Link {
    pub abandoned: AtomicBool,
    pub connection: Arc<Connection>,
    pub explicit: AtomicBool,
    pub idle: Idle,
    pub owed: AtomicBool,
    pub relay: Relay,
    pub turn: Mutex<()>,
}

pub struct Tail {
    cursor: Option<Cursor>,
    link: Arc<Link>,
    metadata: Vec<Metadata>,
    next: Option<Cells>,
}

pub struct Table {
    pub columns: Vec<Column>,
    pub generated: Vec<String>,
    pub kind: String,
    pub primary_key: Vec<String>,
    pub rows: Option<i64>,
}

struct Unread {
    cursor: Cursor,
    metadata: Vec<Metadata>,
    next: Cells,
}

struct Ran {
    outcome: Outcome,
    unread: Option<Unread>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode: TlsMode = tls_mode(&params.tls)?;
        let host: String = required(&params.host, "host")?.to_string();
        let service: String = required(&params.database, "service name")?.to_string();
        if !service
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._$#-".contains(character))
        {
            return Err(format!("Invalid service name: {}", service).into());
        }
        let server_name: String = params
            .tls
            .as_ref()
            .and_then(|tls| tls.server_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| host.clone());
        let config = match mode {
            TlsMode::Disable => None,
            _ => Some(Arc::new(tls::config(mode, &params.tls)?)),
        };
        let login: Login = Login {
            password: params.password.clone().unwrap_or_default(),
            service,
            target: Target {
                host,
                mode,
                port: params.port.unwrap_or(DEFAULT_PORT),
                server_name,
                tls: config,
            },
            user: required(&params.user, "user")?.to_string(),
        };

        let link: Link = open(&login, None).await?;
        let guard: Option<Guard> = if params.read_only {
            Some(protect(&link).await?)
        } else {
            None
        };
        let version: String = link.connection.version().map_err(db_error)?.to_string();
        let link: Arc<Link> = Arc::new(link);
        let found: Vec<Cells> = link
            .call(|connection| rows(connection, SERVER_SQL, &[]))
            .await?;
        let database: String = found.first().map(|row| text(row, 0)).unwrap_or_default();
        let user: String = found.first().map(|row| text(row, 1)).unwrap_or_default();
        let server: String = format!("Oracle Database {}", version);
        log::info!("Connected to {} on {}", database, server);

        let session: Session = Session {
            database: database.clone(),
            guard,
            imports: Transactions::default(),
            links: Mutex::new(HashMap::from([(None, link)])),
            login,
            queries: Queries::default(),
            read_only: params.read_only,
            results: Arc::default(),
            user,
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

    pub fn databases(&self) -> Vec<Named> {
        vec![Named {
            name: self.database.clone(),
        }]
    }

    pub async fn schemas(&self) -> Result<Vec<Named>, Error> {
        let found: Vec<Cells> = self
            .read(|connection| rows(connection, SCHEMAS_SQL, &[]))
            .await?;

        Ok(found
            .iter()
            .map(|row| Named { name: text(row, 0) })
            .collect())
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let schema: String = required(&params.schema, "schema")?.to_string();
        let found: Vec<Cells> = self
            .read(move |connection| rows(connection, OBJECTS_SQL, &[&schema]))
            .await?;

        Ok(found
            .iter()
            .map(|row| {
                let kind: String = text(row, 1);
                let signature: Option<String> = match kind.as_str() {
                    "function" | "procedure" => Some(text(row, 2)),
                    _ => None,
                };

                Object {
                    kind,
                    name: text(row, 0),
                    signature,
                }
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let schema: String = required(&params.schema, "schema")?.to_string();
        let object: String = required(&params.object, "object")?.to_string();
        let offset: i64 = offset(&params.page)?;
        let limit: i64 = i64::from(params.limit);

        self.read(move |connection| {
            let table: Table = table(connection, &schema, &object, true)?;
            let name: String = format!("{}.{}", quote(&schema), quote(&object));
            let select: String = table
                .columns
                .iter()
                .map(selected)
                .collect::<Vec<String>>()
                .join(", ");
            let real: Vec<Column> = table
                .columns
                .iter()
                .filter(|column| !is_pseudo(&column.name))
                .map(plain)
                .collect();
            let filter: String = where_clause(&params.filter);
            let sql: String = format!(
                "SELECT {} FROM {} t{}{} OFFSET :1 ROWS FETCH NEXT :2 ROWS ONLY",
                select,
                name,
                filter,
                order_by(&params.sort, &real, "t", quote)?
            );
            let fetched: i64 = limit + 1;
            let mut found: Vec<Cells> = rows(connection, &sql, &[&offset, &fetched])?;
            let next_page: Option<String> = if found.len() > limit as usize {
                Some((offset + limit).to_string())
            } else {
                None
            };
            found.truncate(limit as usize);

            let small: bool = table.rows.is_none_or(|rows| rows < EXACT_COUNT_LIMIT);
            let total: Option<Total> = match (table.kind == "view", small, filter.is_empty()) {
                (true, _, _) | (false, false, false) => None,
                (false, true, _) => {
                    let sql: String = format!(
                        "SELECT COUNT(*) FROM (SELECT 1 FROM {}{} FETCH FIRST :1 ROWS ONLY)",
                        name, filter
                    );
                    let most: i64 = EXACT_COUNT_LIMIT + 1;
                    let counted: Vec<Cells> = rows(connection, &sql, &[&most])?;
                    let count: i64 = counted
                        .first()
                        .and_then(|row| text(row, 0).parse::<i64>().ok())
                        .unwrap_or_default();

                    if count > EXACT_COUNT_LIMIT {
                        None
                    } else {
                        Some(Total { count, exact: true })
                    }
                }
                (false, false, true) => Some(Total {
                    count: table.rows.unwrap_or_default(),
                    exact: false,
                }),
            };

            Ok(Page {
                columns: table.columns,
                next_page,
                primary_key: table.primary_key,
                rows: found,
                total,
            })
        })
        .await
    }

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let schema: String = required(&params.schema, "schema")?.to_string();
        let object: String = required(&params.object, "object")?.to_string();
        let link: Arc<Link> = self.link(None).await?;
        let _turn: MutexGuard<'_, ()> = link.enter().await?;

        link.call(move |connection| {
            let table: Table = table(connection, &schema, &object, true)?;
            let name: String = format!("{}.{}", quote(&schema), quote(&object));
            for change in &params.changes {
                let pseudo: Option<&String> = change.values.keys().find(|name| is_pseudo(name));
                if let Some(pseudo) = pseudo {
                    return Err(format!("{} can't be changed", pseudo).into());
                }
            }
            let changes: Vec<crate::params::Change> = params
                .changes
                .iter()
                .map(|change| {
                    let mut change: crate::params::Change = change.clone();
                    change.defaults.retain(|name| !is_pseudo(name));

                    change
                })
                .collect();
            let writes: Vec<Write> = changes::plan(
                &name,
                &table.columns,
                &table.primary_key,
                &changes,
                &DIALECT,
            )?;
            let statements: Vec<String> =
                writes.iter().map(|write| write.preview.clone()).collect();
            if params.preview {
                return Ok(Applied {
                    affected: None,
                    statements,
                });
            }

            let by_rowid: bool = table.primary_key.iter().any(|name| is_pseudo(name));
            let affected: u64 = match write(connection, &table.columns, &writes, by_rowid) {
                Ok(affected) => affected,
                Err(err) => {
                    if let Err(rollback) = connection.rollback() {
                        log::warn!("Could not roll back changes: {}", rollback);
                    }

                    return Err(err);
                }
            };
            connection.commit().map_err(db_error)?;
            log::info!("Applied {} changes to {}", writes.len(), name);

            Ok(Applied {
                affected: Some(affected),
                statements,
            })
        })
        .await
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        let schema: String = required(&params.schema, "schema")?.to_string();
        let source: Source = params.clone();

        self.read(move |connection| definition::render(connection, &schema, &source))
            .await
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let schema: String = required(&params.schema, "schema")?.to_string();
        let object: String = required(&params.object, "object")?.to_string();
        let user: String = self.user.clone();

        self.read(move |connection| {
            structure::inspect(connection, &user, &schema, &object)
                .map(|inspected| inspected.definition)
        })
        .await
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let schema: String = required(&params.schema, "schema")?.to_string();
        let object: String = required(&params.object, "object")?.to_string();
        let user: String = self.user.clone();
        let link: Arc<Link> = self.link(None).await?;
        let _turn: MutexGuard<'_, ()> = link.enter().await?;

        link.call(move |connection| {
            let creating: bool = params
                .changes
                .first()
                .is_some_and(|change| change.op == "create_table");
            let current: Option<structure::Inspected> = if creating {
                None
            } else {
                Some(structure::inspect(connection, &user, &schema, &object)?)
            };
            let steps: Vec<alter::Step> =
                alter::plan(&schema, &object, current.as_ref(), &params.changes)?;
            let statements: Vec<String> = steps.iter().map(|step| step.sql.clone()).collect();
            if params.preview {
                return Ok(Altered { statements });
            }

            alter::run(connection, &steps)?;
            log::info!(
                "Altered {}.{} with {} statements",
                schema,
                object,
                steps.len()
            );

            Ok(Altered { statements })
        })
        .await
    }

    pub async fn graph(&self, params: Graph) -> Result<Diagram, Error> {
        self.read(move |connection| graph::inspect(connection, params.schema.as_deref()))
            .await
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.permit(&params.statement)?;
        self.queries.register(&params.query_id)?;
        let link: Arc<Link> = match self.link(params.session.as_deref()).await {
            Ok(link) => link,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        let turn: MutexGuard<'_, ()> = match link.enter().await {
            Ok(turn) => turn,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&link)) {
            return self.queries.finish(&params.query_id, Err(err));
        }

        let outcome: Result<Outcome, Error> = match self.run(&link, &params).await {
            Ok(Ran {
                outcome,
                unread: Some(unread),
            }) => {
                let tail: Tail = Tail {
                    cursor: Some(unread.cursor),
                    link: Arc::clone(&link),
                    metadata: unread.metadata,
                    next: Some(unread.next),
                };
                self.results
                    .keep(&params.query_id, params.session.as_deref(), tail);

                Ok(outcome)
            }
            Ok(Ran {
                outcome,
                unread: None,
            }) => Ok(outcome),
            Err(err) => Err(err),
        };
        drop(turn);

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        if params.analyze {
            self.permit(&params.statement)?;
        }

        self.queries.register(&params.query_id)?;
        let link: Arc<Link> = match self.link(params.session.as_deref()).await {
            Ok(link) => link,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        let turn: MutexGuard<'_, ()> = match link.enter().await {
            Ok(turn) => turn,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&link)) {
            return self.queries.finish(&params.query_id, Err(err));
        }

        let statement: String = clean(&params.statement);
        let commit: bool = self.commits(&link, params.session.is_some());
        let analyze: bool = params.analyze;
        let outcome: Result<Explanation, Error> = link
            .call(move |connection| {
                if analyze {
                    explain::analyze(connection, &statement, commit)
                } else {
                    explain::plan(connection, &statement)
                }
            })
            .await;
        let outcome: Result<Explanation, Error> = match self.settle(&link).await {
            Ok(()) => outcome,
            Err(err) => outcome.and(Err(err)),
        };
        drop(turn);

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        if self.read_only {
            return Err(READ_ONLY.into());
        }

        let id: String = match params.transaction.clone() {
            Some(id) => id,
            None => {
                let link: Arc<Link> = self.link(None).await?;
                let _turn: MutexGuard<'_, ()> = link.enter().await?;

                return link
                    .call(move |connection| import::run(connection, &params, Some(Finish::Commit)))
                    .await;
            }
        };
        let link: Arc<Link> = match self.transaction(&id, &params).await? {
            Some(link) => link,
            None => return Ok(Imported::all(0)),
        };
        let _turn: MutexGuard<'_, ()> = link.enter().await?;
        if !self.imports.holds(&id, &link).await {
            return Err(ENDED.into());
        }

        let finish: Option<Finish> = params.finish;
        let outcome: Result<Imported, Error> = link
            .call(move |connection| import::run(connection, &params, finish))
            .await;
        if outcome.is_err() || finish.is_some() {
            self.imports.forget(&id, &link).await;
        }

        outcome
    }

    // Oracle checks for a break only while it runs SQL or sends rows, so a call stuck waiting,
    // such as on a lock or in DBMS_SESSION.SLEEP, is cut off by closing its connection.
    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        let link: Arc<Link> = match self.queries.cancel(query_id, |link| {
            link.owed.store(true, Ordering::SeqCst);
            link.relay.interrupt();

            Arc::clone(link)
        }) {
            Some(link) => link,
            None => return Ok(()),
        };
        log::info!("Interrupted query {}", query_id);

        let deadline: tokio::time::Instant = tokio::time::Instant::now() + CANCEL_GRACE;
        while self.queries.cancelled(query_id) {
            if tokio::time::Instant::now() >= deadline {
                link.abandoned.store(true, Ordering::SeqCst);
                link.relay.abandon();
                log::info!(
                    "Closed the connection of query {}, which didn't stop when interrupted",
                    query_id
                );

                return Ok(());
            }
            tokio::time::sleep(CANCEL_POLL).await;
        }

        Ok(())
    }

    pub async fn end_session(&self, session: &str) -> bool {
        let removed: Option<Arc<Link>> = self.links.lock().await.remove(&Some(session.to_string()));
        match removed {
            Some(_) => {
                log::info!("Ended session {}, closing its connection", session);

                true
            }
            None => false,
        }
    }

    pub async fn reconnect(&self, session: Option<&str>) -> Result<(), Error> {
        let link: Arc<Link> = Arc::new(self.connection().await?);
        self.links
            .lock()
            .await
            .insert(session.map(str::to_string), link);
        match session {
            Some(session) => log::info!("Reconnected session {}", session),
            None => log::info!("Reconnected to {}", self.database),
        }

        Ok(())
    }

    async fn read<T, F>(&self, work: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    {
        let link: Arc<Link> = self.link(None).await?;
        let _turn: MutexGuard<'_, ()> = link.enter().await?;

        link.call(work).await
    }

    fn permit(&self, statement: &str) -> Result<(), Error> {
        if !self.read_only {
            return Ok(());
        }
        let mentions: bool = statement
            .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
            .any(|word| word.eq_ignore_ascii_case("READ_ONLY"));
        if mentions {
            return Err(READ_ONLY.into());
        }
        if self.guard == Some(Guard::Statements) && !reconnect::reads_only(statement) {
            return Err(READ_ONLY.into());
        }

        Ok(())
    }

    fn commits(&self, link: &Link, in_session: bool) -> bool {
        !self.read_only && (!in_session || !link.explicit.load(Ordering::SeqCst))
    }

    async fn run(&self, link: &Arc<Link>, params: &Execute) -> Result<Ran, Error> {
        let statement: String = clean(&params.statement);
        let limit: usize = params.limit as usize;
        let keep: bool = params.keep;
        let commit: bool = self.commits(link, params.session.is_some());
        let words: Vec<String> = leading(&statement, 2);
        let ran: Result<Ran, Error> = link
            .call(move |connection| run(connection, &statement, limit, keep, commit))
            .await;
        if ran.is_ok() {
            match words.iter().map(String::as_str).collect::<Vec<&str>>()[..] {
                ["SET", "TRANSACTION"] => link.explicit.store(true, Ordering::SeqCst),
                ["COMMIT", ..] | ["ROLLBACK"] => link.explicit.store(false, Ordering::SeqCst),
                ["ROLLBACK", second] if second != "TO" => {
                    link.explicit.store(false, Ordering::SeqCst)
                }
                [
                    "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "GRANT" | "REVOKE" | "RENAME"
                    | "COMMENT" | "ANALYZE" | "AUDIT" | "PURGE" | "FLASHBACK",
                    ..,
                ] => link.explicit.store(false, Ordering::SeqCst),
                _ => {}
            }
        }
        let settled: Result<(), Error> = self.settle(link).await;

        match (ran, settled) {
            (Ok(ran), Ok(())) => Ok(ran),
            (Err(err), _) | (Ok(_), Err(err)) => Err(err),
        }
    }

    async fn settle(&self, link: &Arc<Link>) -> Result<(), Error> {
        if self.guard != Some(Guard::Server) {
            if self.read_only {
                return link
                    .call(|connection| connection.rollback().map_err(db_error))
                    .await;
            }

            return Ok(());
        }

        link.call(|connection| {
            connection.rollback().map_err(db_error)?;
            connection.execute(READ_ONLY_SQL, &[]).map_err(db_error)?;

            Ok(())
        })
        .await
    }

    async fn transaction(&self, id: &str, params: &Import) -> Result<Option<Arc<Link>>, Error> {
        let mut open = self.imports.open.lock().await;
        match open.get(id) {
            Some(link) => return Ok(Some(Arc::clone(link))),
            None if params.finish == Some(Finish::Rollback) => return Ok(None),
            None => {}
        }

        let link: Arc<Link> = Arc::new(self.connection().await?);
        open.insert(id.to_string(), Arc::clone(&link));
        log::info!("Opened import transaction {}", id);

        Ok(Some(link))
    }

    async fn link(&self, session: Option<&str>) -> Result<Arc<Link>, Error> {
        let key: Key = session.map(str::to_string);
        let mut links = self.links.lock().await;
        let held: Option<Arc<Link>> = links.get(&key).map(Arc::clone);
        let living: Option<Arc<Link>> = match &held {
            Some(link) if alive(link).await => Some(Arc::clone(link)),
            _ => None,
        };
        if let Some(link) = living {
            link.idle.touch();

            return Ok(link);
        }

        let link: Arc<Link> = Arc::new(self.connection().await?);
        links.insert(key, Arc::clone(&link));
        let abandoned: bool = held
            .as_ref()
            .is_some_and(|held| held.abandoned.load(Ordering::SeqCst));
        match (session, held.is_some(), abandoned) {
            (Some(session), true, false) => {
                log::info!("Reconnected session {} after its connection died", session);

                return Err(LOST_SESSION.into());
            }
            (Some(session), true, true) => log::info!(
                "Reconnected session {} after a cancelled query closed its connection",
                session
            ),
            (Some(session), false, _) => log::info!("Opened a connection for session {}", session),
            (None, true, _) => log::info!("Reconnected after the connection died"),
            (None, false, _) => log::info!("Opened a connection"),
        }

        Ok(link)
    }

    async fn connection(&self) -> Result<Link, Error> {
        open(&self.login, self.guard).await
    }
}

impl Link {
    pub async fn call<T, F>(&self, work: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    {
        let connection: Arc<Connection> = Arc::clone(&self.connection);
        let outcome: Result<T, Error> =
            match tokio::task::spawn_blocking(move || work(&connection)).await {
                Ok(outcome) => outcome,
                Err(err) => Err(format!("The Oracle client stopped unexpectedly: {}", err).into()),
            };
        let interrupted: bool = outcome
            .as_ref()
            .is_err_and(|err| err.to_string().starts_with(CANCELLED_CODE));
        if interrupted {
            self.owed.store(false, Ordering::SeqCst);
        }

        outcome
    }

    // An interrupt that arrived after its call had finished stops the next call instead, so a
    // cheap ping takes it first.
    async fn enter(&self) -> Result<MutexGuard<'_, ()>, Error> {
        let turn: MutexGuard<'_, ()> = self.turn.lock().await;
        if self.owed.load(Ordering::SeqCst) {
            let pinged: Result<(), Error> = self
                .call(|connection| connection.ping().map_err(db_error))
                .await;
            match pinged {
                Ok(()) => log::debug!("Nothing was left of an earlier interrupt"),
                Err(err) if err.to_string().starts_with(CANCELLED_CODE) => {
                    log::debug!("Took the rest of an earlier interrupt");
                }
                Err(err) => return Err(err),
            }
            self.owed.store(false, Ordering::SeqCst);
        }

        Ok(turn)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let connection: Arc<Connection> = Arc::clone(&self.connection);
        let close = move || {
            if let Err(err) = connection.rollback() {
                log::debug!("Could not roll back a closing connection: {}", err);
            }
            drop(connection);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(close);
            }
            Err(_) => close(),
        }
    }
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        let link: Arc<Link> = Arc::clone(&self.link);
        let _turn: MutexGuard<'_, ()> = link.enter().await?;
        let cursor: Cursor = self.cursor.take().ok_or(CLOSED)?;
        let metadata: Vec<Metadata> = self.metadata.clone();
        let first: Option<Cells> = self.next.take();
        let read = tokio::task::spawn_blocking(move || {
            let mut cursor: Cursor = cursor;
            let mut rows: Vec<Cells> = first.into_iter().collect();
            let mut next: Option<Cells> = None;
            for row in cursor.by_ref() {
                let cells: Cells = values::cells(&row.map_err(statement_error)?, &metadata);
                if rows.len() < limit {
                    rows.push(cells);

                    continue;
                }
                next = Some(cells);

                break;
            }

            Ok::<(Cursor, Vec<Cells>, Option<Cells>), Error>((cursor, rows, next))
        })
        .await;
        let (cursor, rows, next) = match read {
            Ok(read) => read?,
            Err(err) => {
                return Err(format!("The Oracle client stopped unexpectedly: {}", err).into());
            }
        };
        if next.is_some() {
            self.cursor = Some(cursor);
        } else {
            tokio::task::spawn_blocking(move || drop(cursor));
        }
        self.next = next;

        Ok(Batch {
            more: self.next.is_some(),
            rows,
        })
    }

    async fn release(mut self) {
        if let Some(cursor) = self.cursor.take() {
            let _turn: MutexGuard<'_, ()> = self.link.turn.lock().await;
            if let Err(err) = tokio::task::spawn_blocking(move || drop(cursor)).await {
                log::debug!("Could not close a kept cursor: {}", err);
            }
        }
    }
}

async fn open(login: &Login, guard: Option<Guard>) -> Result<Link, Error> {
    let relay: Relay = Relay::open(&login.target).await?;
    let descriptor: String = format!(
        "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT={}))\
         (CONNECT_DATA=(SERVICE_NAME={})(CONNECTION_ID_PREFIX={})))",
        relay.port, login.service, relay.token
    );
    let config: Config = Config::default()
        .set_credentials(&login.user, &login.password)
        .set_connect_string(&descriptor)
        .map_err(db_error)?
        .set_program(PROGRAM)
        .map_err(db_error)?;
    let connecting = tokio::task::spawn_blocking(move || {
        let connection: Connection = oracledb::connect(config).map_err(connect_error)?;
        connection
            .execute(SETUP_SQL, &[])
            .map_err(|err| reconnect::plain(db_error(err)))?;
        if guard == Some(Guard::Server) {
            connection
                .execute(READ_ONLY_SQL, &[])
                .map_err(|err| reconnect::plain(db_error(err)))?;
        }

        Ok::<Connection, Error>(connection)
    });
    let connection: Connection = match connecting.await {
        Ok(connection) => connection?,
        Err(err) => return Err(format!("The Oracle client stopped unexpectedly: {}", err).into()),
    };

    Ok(Link {
        abandoned: AtomicBool::new(false),
        connection: Arc::new(connection),
        explicit: AtomicBool::new(false),
        idle: Idle::default(),
        owed: AtomicBool::new(false),
        relay,
        turn: Mutex::new(()),
    })
}

// Oracle 23ai can make a whole session read-only, which also stops DDL and dynamic SQL; older
// servers can't, so there only statements that provably read are let through.
async fn protect(link: &Link) -> Result<Guard, Error> {
    let protected: Result<(), Error> = link
        .call(|connection| {
            connection
                .execute(READ_ONLY_SQL, &[])
                .map(|_| ())
                .map_err(db_error)
        })
        .await;
    match protected {
        Ok(()) => Ok(Guard::Server),
        Err(err) if reconnect::is_lost(&err) => Err(err),
        Err(err) => {
            log::info!(
                "The server can't make a session read-only, so only reads will run: {}",
                err
            );

            Ok(Guard::Statements)
        }
    }
}

async fn alive(link: &Arc<Link>) -> bool {
    if link.relay.closed() {
        return false;
    }
    if !link.idle.is_stale() {
        return true;
    }
    let _turn: MutexGuard<'_, ()> = match link.turn.try_lock() {
        Ok(turn) => turn,
        Err(_) => return true,
    };

    let pinging = link.call(|connection| connection.ping().map_err(db_error));
    match tokio::time::timeout(CHECK_TIMEOUT, pinging).await {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            log::info!("An idle connection failed its check: {}", err);
            link.relay.abandon();

            false
        }
        Err(_) => {
            log::info!("An idle connection didn't answer its check");
            link.relay.abandon();

            false
        }
    }
}

fn run(
    connection: &Connection,
    sql: &str,
    limit: usize,
    keep: bool,
    commit: bool,
) -> Result<Ran, Error> {
    let size: u32 = (limit as u32).saturating_add(1).min(FETCH_ROWS);
    let mut statement = connection
        .statement(sql)
        .map_err(db_error)?
        .fetch_array_size(size)
        .prefetch_rows(size)
        .build()
        .map_err(statement_error)?;

    if statement.is_query() {
        let locks: bool = leading(sql, usize::MAX)
            .windows(2)
            .any(|pair| pair[0] == "FOR" && pair[1] == "UPDATE");
        let mut cursor: Cursor = statement.query(&[]).map_err(statement_error)?;
        let metadata: Vec<Metadata> = cursor.columns().to_vec();
        let mut found: Vec<Cells> = Vec::new();
        let mut next: Option<Cells> = None;
        for row in cursor.by_ref() {
            let cells: Cells = values::cells(&row.map_err(statement_error)?, &metadata);
            if found.len() < limit {
                found.push(cells);

                continue;
            }
            next = Some(cells);

            break;
        }
        let truncated: bool = next.is_some();
        let unread: Option<Unread> = match next {
            Some(next) if keep && !(locks && commit) => Some(Unread {
                cursor,
                metadata: metadata.clone(),
                next,
            }),
            _ => None,
        };
        if locks && commit {
            connection.commit().map_err(db_error)?;
        }

        return Ok(Ran {
            outcome: Outcome {
                affected: None,
                columns: metadata.iter().map(values::column).collect(),
                rows: found,
                truncated,
            },
            unread,
        });
    }

    let executed = statement.execute(&[]).map_err(statement_error)?;
    let affected: Option<u64> = if statement.is_dml() {
        Some(executed.rows_affected())
    } else {
        None
    };
    if commit {
        connection.commit().map_err(db_error)?;
    }
    if let Some((owner, name)) = unit_name(sql) {
        compiled(connection, owner, &name)?;
    }

    Ok(Ran {
        outcome: Outcome {
            affected,
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
        },
        unread: None,
    })
}

// A PL/SQL unit with errors is still created, so the errors come from the data dictionary.
fn compiled(connection: &Connection, owner: Option<String>, name: &str) -> Result<(), Error> {
    let owner: String = match owner {
        Some(owner) => owner,
        None => {
            let found: Vec<Cells> = rows(connection, "SELECT USER FROM dual", &[])?;
            found.first().map(|row| text(row, 0)).unwrap_or_default()
        }
    };
    let name: String = name.to_string();
    let errors: Vec<Cells> = rows(connection, ERRORS_SQL, &[&owner, &name])?;
    if errors.is_empty() {
        return Ok(());
    }

    let lines: Vec<String> = errors
        .iter()
        .map(|row| {
            format!(
                "{} line {}, column {}: {}",
                text(row, 0),
                text(row, 1),
                text(row, 2),
                text(row, 3).trim()
            )
        })
        .collect();

    Err(format!(
        "{} was created with compilation errors:\n{}",
        name,
        lines.join("\n")
    )
    .into())
}

pub fn rows(
    connection: &Connection,
    sql: &str,
    binds: &[&dyn ToDbValue],
) -> Result<Vec<Cells>, Error> {
    let cursor: Cursor = connection
        .statement(sql)
        .map_err(db_error)?
        .fetch_array_size(FETCH_ROWS)
        .prefetch_rows(FETCH_ROWS)
        .build()
        .map_err(db_error)?
        .query(&repeated(sql, binds))
        .map_err(db_error)?;
    let metadata: Vec<Metadata> = cursor.columns().to_vec();
    let mut found: Vec<Cells> = Vec::new();
    for row in cursor {
        found.push(values::cells(&row.map_err(db_error)?, &metadata));
    }

    Ok(found)
}

// The client binds by position, one value per placeholder, so a placeholder that appears
// several times takes its value again each time.
fn repeated<'a>(sql: &str, binds: &[&'a dyn ToDbValue]) -> Vec<&'a dyn ToDbValue> {
    let bytes: &[u8] = sql.as_bytes();
    let mut values: Vec<&'a dyn ToDbValue> = Vec::new();
    let mut quoted: bool = false;
    let mut index: usize = 0;
    while index < bytes.len() {
        let byte: u8 = bytes[index];
        index += 1;
        if byte == b'\'' {
            quoted = !quoted;

            continue;
        }
        if quoted || byte != b':' {
            continue;
        }
        let start: usize = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let position: Option<usize> = sql[start..index].parse::<usize>().ok();
        if let Some(value) = position.and_then(|position| binds.get(position.wrapping_sub(1))) {
            values.push(*value);
        }
    }

    values
}

pub fn text(row: &Cells, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

pub fn number(row: &Cells, index: usize) -> Option<i64> {
    row.get(index)
        .cloned()
        .flatten()
        .and_then(|value| value.parse::<i64>().ok())
}

pub fn table(
    connection: &Connection,
    schema: &str,
    object: &str,
    pseudo: bool,
) -> Result<Table, Error> {
    let found: Vec<Cells> = rows(connection, RELATION_SQL, &[&schema, &object])?;
    let relation: &Cells = found
        .first()
        .ok_or_else(|| format!("No such table: {}.{}", schema, object))?;
    let kind: String = match text(relation, 0).as_str() {
        "table" => "table".to_string(),
        _ => "view".to_string(),
    };
    let fields: Vec<structure::Column> = structure::columns(connection, schema, object)?;
    let references: HashMap<String, Reference> = structure::references(connection, schema, object)?;
    let mut primary_key: Vec<String> = if kind == "table" {
        structure::primary_key(connection, schema, object)?
    } else {
        Vec::new()
    };

    let mut columns: Vec<Column> = fields
        .iter()
        .map(|field| Column {
            editing: Some(Editing {
                default: field.default.clone(),
                nullable: field.nullable,
                references: references.get(&field.name).map(|reference| Reference {
                    column: reference.column.clone(),
                    schema: reference.schema.clone(),
                    table: reference.table.clone(),
                }),
                values: None,
            }),
            kind: values::kind(&field.r#type).to_string(),
            name: field.name.clone(),
            r#type: field.r#type.clone(),
        })
        .collect();
    let heap: bool = text(relation, 2).is_empty();
    if pseudo && kind == "table" && primary_key.is_empty() && heap && text(relation, 0) == "table" {
        for name in PSEUDO {
            columns.push(Column {
                editing: Some(Editing {
                    default: None,
                    nullable: false,
                    references: None,
                    values: None,
                }),
                kind: if name == "ROWID" { "text" } else { "integer" }.to_string(),
                name: name.to_string(),
                r#type: if name == "ROWID" { "ROWID" } else { "NUMBER" }.to_string(),
            });
        }
        primary_key = PSEUDO.iter().map(|name| name.to_string()).collect();
    }

    Ok(Table {
        columns,
        generated: fields
            .iter()
            .filter(|field| field.virtual_column)
            .map(|field| field.name.clone())
            .collect(),
        kind,
        primary_key,
        rows: number(relation, 1),
    })
}

fn selected(column: &Column) -> String {
    let upper: String = column.r#type.to_uppercase();
    match column.name.as_str() {
        "ROWID" if is_pseudo(&column.name) => "ROWIDTOCHAR(t.ROWID)".to_string(),
        "ORA_ROWSCN" => "t.ORA_ROWSCN".to_string(),
        _ if upper.contains("TIME ZONE") => format!("TO_CHAR(t.{})", quote(&column.name)),
        _ if upper == "JSON" => format!("JSON_SERIALIZE(t.{} RETURNING CLOB)", quote(&column.name)),
        _ => format!("t.{}", quote(&column.name)),
    }
}

pub fn is_pseudo(name: &str) -> bool {
    PSEUDO.contains(&name)
}

fn plain(column: &Column) -> Column {
    Column {
        editing: None,
        kind: column.kind.clone(),
        name: column.name.clone(),
        r#type: column.r#type.clone(),
    }
}

fn write(
    connection: &Connection,
    columns: &[Column],
    writes: &[Write],
    by_rowid: bool,
) -> Result<u64, Error> {
    let mut affected: u64 = 0;
    for (index, write) in writes.iter().enumerate() {
        let number: usize = index + 1;
        let binds: Vec<Bind> = write
            .parameters
            .iter()
            .map(|parameter| values::bind(&parameter.value, &columns[parameter.column]))
            .collect::<Result<Vec<Bind>, Error>>()
            .map_err(|err| format!("Change {}: {}", number, err))?;
        let values: Vec<&dyn ToDbValue> = binds.iter().map(Bind::value).collect();
        let count: u64 = connection
            .execute(&write.sql, &values)
            .map_err(|err| reconnect::labelled(format!("Change {}", number), db_error(err)))?
            .rows_affected();
        if write.checked && count == 0 && by_rowid {
            return Err(format!(
                "Change {} matched no row: it was changed, moved or deleted since it was read. Refresh and try again.",
                number
            )
            .into());
        }
        if write.checked && count != 1 {
            return Err(format!("Change {} matched {} rows", number, count).into());
        }
        affected += count;
    }

    Ok(affected)
}

fn placeholder(position: usize, column: &Column, _typed: bool) -> String {
    match column.name.as_str() {
        "ROWID" => format!("CHARTOROWID(:{})", position),
        _ => format!(":{}", position),
    }
}

fn literal(value: &str, column: &Column, _typed: bool) -> String {
    match column.name.as_str() {
        "ROWID" => format!("CHARTOROWID({})", crate::engines::string_literal(value)),
        "ORA_ROWSCN" => value.to_string(),
        _ => values::literal(value, column),
    }
}

fn target(column: &Column, _typed: bool) -> String {
    match column.name.as_str() {
        "ROWID" | "ORA_ROWSCN" => column.name.clone(),
        _ => quote(&column.name),
    }
}

fn default(_column: &Column) -> String {
    "DEFAULT".to_string()
}

pub fn leading(statement: &str, count: usize) -> Vec<String> {
    tokens(statement)
        .iter()
        .filter(|token| token.kind == Kind::Word)
        .take(count)
        .map(|token| token.text(statement).to_uppercase())
        .collect()
}

// Oracle refuses a trailing semicolon after SQL but needs the one that ends a PL/SQL block.
pub fn clean(statement: &str) -> String {
    let mut body: &str = statement.trim();
    let terminated: Option<&str> = body
        .strip_suffix('/')
        .filter(|stripped| stripped.ends_with('\n') || stripped.ends_with('\r'));
    if let Some(stripped) = terminated {
        body = stripped.trim_end();
    }
    if is_unit(body) {
        return body.to_string();
    }

    body.trim_end_matches(|character: char| character == ';' || character.is_whitespace())
        .to_string()
}

fn is_unit(statement: &str) -> bool {
    let words: Vec<String> = leading(statement, 6);
    match words.first().map(String::as_str) {
        Some("BEGIN") | Some("DECLARE") => true,
        Some("CREATE") => words
            .iter()
            .skip(1)
            .find(|word| !UNIT_MODIFIERS.contains(&word.as_str()))
            .is_some_and(|word| UNITS.contains(&word.as_str())),
        _ => false,
    }
}

fn unit_name(statement: &str) -> Option<(Option<String>, String)> {
    if keyword(statement) != "CREATE" || !is_unit(statement) {
        return None;
    }
    let found: Vec<Token> = tokens(statement);
    let mut index: usize = found.iter().position(|token| {
        token.kind == Kind::Word && UNITS.contains(&token.text(statement).to_uppercase().as_str())
    })? + 1;
    if found
        .get(index)
        .is_some_and(|token| token.is(statement, "BODY"))
    {
        index += 1;
    }
    let first: String = identifier(statement, found.get(index)?)?;
    let dotted: bool = found
        .get(index + 1)
        .is_some_and(|token| token.symbol(statement, '.'));
    if dotted {
        let second: String = identifier(statement, found.get(index + 2)?)?;

        return Some((Some(first), second));
    }

    Some((None, first))
}

fn identifier(statement: &str, token: &Token) -> Option<String> {
    match token.kind {
        Kind::Word => Some(token.text(statement).to_uppercase()),
        Kind::Quoted => token.identifier(statement),
        _ => None,
    }
}

fn connect_error(err: oracledb::Error) -> Error {
    match err.kind() {
        ErrorKind::DbError(_) => err.to_string().into(),
        _ => reconnect::plain(db_error(err)),
    }
}

pub fn statement_error(err: oracledb::Error) -> Error {
    db_error(err)
}

pub fn db_error(err: oracledb::Error) -> Error {
    let lost: bool = match err.kind() {
        ErrorKind::DbError(db) => LOST_CODES.contains(&db.code()),
        ErrorKind::DeadConnection
        | ErrorKind::NotConnected
        | ErrorKind::StreamOperation
        | ErrorKind::UnableToRecover => true,
        _ => false,
    };
    let mut message: String = err.to_string();
    if let Some(source) = std::error::Error::source(&err) {
        let cause: String = source.to_string();
        if !message.contains(&cause) {
            message = format!("{}: {}", message, cause);
        }
    }
    if lost {
        return reconnect::lost(message);
    }

    message.into()
}
