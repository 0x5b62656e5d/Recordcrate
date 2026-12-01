pub mod alter;
pub mod cells;
pub mod explain;
pub mod graph;
pub mod import;
pub mod structure;

use crate::Error;
use crate::engines::changes::{self, Dialect, Write};
use crate::engines::graph::Diagram;
use crate::engines::import::{ENDED, Imported, Transactions};
use crate::engines::plan::Explanation;
use crate::engines::queries::Queries;
use crate::engines::results::{CLOSED, Rest, Results};
use crate::engines::structure::{Altered, Definition, Kind, Token, tokens};
use crate::engines::{
    Applied, Batch, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, Reference,
    Total, keyword, offset, order_by, quote, required, string_literal, unhex, unrenderable,
    where_clause,
};
use crate::params::{
    Alter, Apply, Browse, Connect, Execute, Explain, Finish, Graph, Import, Objects, Source,
    Structure,
};
use cells::Shape;
use duckdb::arrow::array::{Array, StructArray};
use duckdb::arrow::datatypes::SchemaRef;
use duckdb::core::LogicalTypeId;
use duckdb::types::Value;
use duckdb::{AccessMode, Config, Connection, InterruptHandle, Params, Statement};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use tokio::sync::oneshot;

pub const COUNTED_COMMANDS: [&str; 5] = ["DELETE", "INSERT", "MERGE", "UPDATE", "WITH"];
pub const PRODUCT: &str = "DuckDB";
const QUERY_COMMANDS: [&str; 13] = [
    "CALL",
    "DESC",
    "DESCRIBE",
    "EXPLAIN",
    "FROM",
    "PIVOT",
    "PRAGMA",
    "SELECT",
    "SHOW",
    "SUMMARIZE",
    "TABLE",
    "UNPIVOT",
    "VALUES",
];
const CHANGED_COLUMN: &str = "Count";
const DONE_COLUMN: &str = "Success";
const HIDDEN_DATABASES: [&str; 2] = ["system", "temp"];
const HIDDEN_SCHEMAS: [&str; 2] = ["information_schema", "pg_catalog"];

const OPEN_SQL: &str = "SELECT version(), current_database()";

const DATABASES_SQL: &str = "SELECT database_name FROM duckdb_databases() \
    WHERE database_name NOT IN ($1, $2) ORDER BY database_name";

const SCHEMAS_SQL: &str = "SELECT schema_name FROM duckdb_schemas() \
    WHERE database_name = $1 AND schema_name NOT IN ($2, $3) ORDER BY schema_name";

const OBJECTS_SQL: &str = "SELECT name, kind FROM ( \
        SELECT table_name AS name, 'table' AS kind, 1 AS rank FROM duckdb_tables() \
            WHERE database_name = $1 AND schema_name = $2 AND NOT internal \
        UNION ALL SELECT view_name, 'view', 1 FROM duckdb_views() \
            WHERE database_name = $1 AND schema_name = $2 AND NOT internal \
        UNION ALL SELECT sequence_name, 'sequence', 2 FROM duckdb_sequences() \
            WHERE database_name = $1 AND schema_name = $2 \
        UNION ALL SELECT type_name, 'type', 3 FROM duckdb_types() \
            WHERE database_name = $1 AND schema_name = $2 AND NOT internal \
    ) ORDER BY rank, name";

const MACROS_SQL: &str = "SELECT function_name, array_to_string(parameters, ', ') \
    FROM duckdb_functions() \
    WHERE database_name = $1 AND schema_name = $2 AND NOT internal \
        AND function_type IN ('macro', 'table_macro') \
    ORDER BY function_name, len(parameters)";

const EXISTS_SQL: &str = "SELECT count(*) FROM ( \
        SELECT table_name FROM duckdb_tables() WHERE database_name = $1 AND schema_name = $2 AND table_name = $3 \
        UNION ALL SELECT view_name FROM duckdb_views() WHERE database_name = $1 AND schema_name = $2 AND view_name = $3 \
    )";

pub const COLUMNS_SQL: &str = "SELECT column_name, data_type, is_nullable, column_default, is_generated, comment \
    FROM duckdb_columns() WHERE database_name = $1 AND schema_name = $2 AND table_name = $3 \
    ORDER BY column_index";

pub const CONSTRAINTS_SQL: &str = "SELECT constraint_type, constraint_name, \
        to_json(constraint_column_names)::VARCHAR, referenced_table, \
        to_json(referenced_column_names)::VARCHAR, expression \
    FROM duckdb_constraints() WHERE database_name = $1 AND schema_name = $2 AND table_name = $3 \
    ORDER BY constraint_index";

const CURRENT_SQL: &str = "SELECT current_database()";

type Answer = oneshot::Sender<Result<(Outcome, Option<Tail>), Error>>;
type Cells = Vec<Option<String>>;
type Keyed = (String, String, Option<String>, Option<String>);
type Listed = (String, String, bool, Option<String>, bool);

pub struct Session {
    pub imports: Transactions<Mutex<Pending>>,
    pub links: tokio::sync::Mutex<HashMap<String, Link>>,
    pub main: Link,
    pub origin: Mutex<Connection>,
    pub queries: Arc<Queries<Arc<InterruptHandle>>>,
    pub read_only: bool,
    pub results: Arc<Results<Tail>>,
}

pub struct Pending {
    pub connection: Connection,
    pub open: bool,
}

#[derive(Clone)]
pub struct Link {
    pub connection: Arc<Mutex<Connection>>,
    pub interrupt: Arc<InterruptHandle>,
}

pub struct Tail {
    asks: mpsc::Sender<Ask>,
}

struct Ask {
    limit: usize,
    reply: oneshot::Sender<Result<Batch, Error>>,
}

pub struct Cursor<'a, 'b> {
    batch: Option<StructArray>,
    pub names: Vec<String>,
    position: usize,
    pub shapes: Vec<Shape>,
    statement: &'a Statement<'b>,
}

pub struct Place<'a> {
    pub database: &'a str,
    pub object: &'a str,
    pub schema: &'a str,
}

pub struct Table {
    pub columns: Vec<Column>,
    pub primary_key: Vec<String>,
}

const DIALECT: Dialect = Dialect {
    default,
    default_values: "DEFAULT VALUES",
    literal,
    omits_defaults: true,
    placeholder,
    quote,
    target,
};

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let path: String = required(&params.path, "path")?.to_string();
        let read_only: bool = params.read_only;
        let (connection, origin, version, database): (Connection, Connection, String, String) =
            tokio::task::spawn_blocking(move || open(&path, read_only)).await??;
        let server: String = format!("{} {}", PRODUCT, version.trim_start_matches('v'));
        log::info!("Opened {}", server);

        let session: Session = Session {
            imports: Transactions::default(),
            links: tokio::sync::Mutex::new(HashMap::new()),
            main: Link::new(connection),
            origin: Mutex::new(origin),
            queries: Arc::new(Queries::default()),
            read_only,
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
        self.run(|connection| {
            let mut statement: Statement = connection.prepare(DATABASES_SQL)?;
            let names: Vec<Named> = statement
                .query_map(HIDDEN_DATABASES, |row| Ok(Named { name: row.get(0)? }))?
                .collect::<Result<Vec<Named>, duckdb::Error>>()?;

            Ok(names)
        })
        .await
    }

    pub async fn schemas(&self, database: &str) -> Result<Vec<Named>, Error> {
        let database: String = database.to_string();

        self.run(move |connection| {
            let mut statement: Statement = connection.prepare(SCHEMAS_SQL)?;
            let names: Vec<Named> = statement
                .query_map(
                    [database.as_str(), HIDDEN_SCHEMAS[0], HIDDEN_SCHEMAS[1]],
                    |row| Ok(Named { name: row.get(0)? }),
                )?
                .collect::<Result<Vec<Named>, duckdb::Error>>()?;

            Ok(names)
        })
        .await
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let schema: String = required(&params.schema, "schema")?.to_string();

        self.run(move |connection| objects(connection, &params.database, &schema))
            .await
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        self.run(move |connection| browse(connection, params)).await
    }

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        self.run(move |connection| apply(connection, params)).await
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        let params: Source = params.clone();

        self.run(move |connection| structure::definition(connection, &params))
            .await
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let schema: String = required(&params.schema, "schema")?.to_string();
        let object: String = required(&params.object, "object")?.to_string();

        self.run(move |connection| {
            let place: Place<'_> = Place {
                database: &params.database,
                object: &object,
                schema: &schema,
            };

            structure::inspect(connection, &place).map(|inspected| inspected.definition)
        })
        .await
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        self.run(move |connection| alter::alter(connection, params))
            .await
    }

    pub async fn graph(&self, params: Graph) -> Result<Diagram, Error> {
        self.run(move |connection| graph::inspect(connection, &params))
            .await
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        let link: Link = self.link(params.session.as_deref()).await?;
        self.queries.register(&params.query_id)?;
        let queries: Arc<Queries<Arc<InterruptHandle>>> = Arc::clone(&self.queries);
        let query_id: String = params.query_id.clone();
        let session: Option<String> = params.session.clone();

        // A kept result holds its statement and the connection on this thread until released.
        let (answer, answered) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let connection = match link.connection.lock() {
                Ok(connection) => connection,
                Err(_) => {
                    let _ = answer.send(Err("DuckDB connection is unusable".into()));

                    return;
                }
            };
            match queries.start(&params.query_id, Arc::clone(&link.interrupt)) {
                Ok(()) => execute(&connection, &params, &queries, answer),
                Err(err) => {
                    let _ = answer.send(queries.finish(&params.query_id, Err(err)));
                }
            }
        });

        let outcome: Result<Outcome, Error> = match answered.await {
            Ok(Ok((outcome, Some(tail)))) => {
                self.results.keep(&query_id, session.as_deref(), tail);

                Ok(outcome)
            }
            Ok(Ok((outcome, None))) => Ok(outcome),
            Ok(Err(err)) => Err(err),
            Err(_) => Err("DuckDB stopped before answering".into()),
        };

        self.queries.finish(&query_id, outcome)
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        let link: Link = self.link(params.session.as_deref()).await?;
        self.queries.register(&params.query_id)?;
        let queries: Arc<Queries<Arc<InterruptHandle>>> = Arc::clone(&self.queries);
        let interrupt: Arc<InterruptHandle> = Arc::clone(&link.interrupt);
        let query_id: String = params.query_id.clone();

        let outcome: Result<Explanation, Error> = blocking(link.connection, move |connection| {
            queries.start(&params.query_id, interrupt)?;
            enter(connection, &params.database);

            explain::explain(connection, &params.statement, params.analyze)
        })
        .await;

        self.queries.finish(&query_id, outcome)
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        if self.read_only {
            return Err(READ_ONLY.into());
        }

        let id: String = match params.transaction.clone() {
            Some(id) => id,
            None => {
                return self
                    .run(move |connection| {
                        connection.execute_batch("BEGIN TRANSACTION")?;

                        import::run(connection, &params, Some(Finish::Commit))
                    })
                    .await;
            }
        };
        let finish: Option<Finish> = params.finish;
        let pending: Arc<Mutex<Pending>> = match self.transaction(&id, finish).await? {
            Some(pending) => pending,
            None => return Ok(Imported::all(0)),
        };
        if !self.imports.holds(&id, &pending).await {
            return Err(ENDED.into());
        }

        let held: Arc<Mutex<Pending>> = Arc::clone(&pending);
        let outcome: Result<Imported, Error> = tokio::task::spawn_blocking(move || {
            let mut pending = held.lock().map_err(|_| "DuckDB connection is unusable")?;
            if !pending.open {
                return Err(ENDED.into());
            }

            let outcome: Result<Imported, Error> =
                import::run(&pending.connection, &params, finish);
            if outcome.is_err() || finish.is_some() {
                pending.open = false;
            }

            outcome
        })
        .await?;
        if outcome.is_err() || finish.is_some() {
            self.imports.forget(&id, &pending).await;
        }

        outcome
    }

    pub fn cancel(&self, query_id: &str) {
        self.queries
            .cancel(query_id, |interrupt| interrupt.interrupt());
    }

    pub async fn end_session(&self, session: &str) {
        let removed: Option<Link> = self.links.lock().await.remove(session);
        if removed.is_some() {
            log::info!("Closed session {}", session);
        }
    }

    async fn link(&self, session: Option<&str>) -> Result<Link, Error> {
        let session: &str = match session {
            Some(session) => session,
            None => return Ok(self.main.clone()),
        };

        let mut links = self.links.lock().await;
        if let Some(link) = links.get(session) {
            return Ok(link.clone());
        }
        let connection: Connection = self
            .origin
            .lock()
            .map_err(|_| "DuckDB connection is unusable")?
            .try_clone()?;
        let link: Link = Link::new(connection);
        links.insert(session.to_string(), link.clone());
        log::info!("Opened session {}", session);

        Ok(link)
    }

    async fn run<T, F>(&self, work: F) -> Result<T, Error>
    where
        F: FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
        T: Send + 'static,
    {
        self.results.release_session(None).await;

        blocking(Arc::clone(&self.main.connection), work).await
    }

    async fn transaction(
        &self,
        id: &str,
        finish: Option<Finish>,
    ) -> Result<Option<Arc<Mutex<Pending>>>, Error> {
        let mut open = self.imports.open.lock().await;
        match open.get(id) {
            Some(pending) => return Ok(Some(Arc::clone(pending))),
            None if finish == Some(Finish::Rollback) => return Ok(None),
            None => {}
        }

        let connection: Connection = self
            .origin
            .lock()
            .map_err(|_| "DuckDB connection is unusable")?
            .try_clone()?;
        connection.execute_batch("BEGIN TRANSACTION")?;
        let pending: Arc<Mutex<Pending>> = Arc::new(Mutex::new(Pending {
            connection,
            open: true,
        }));
        open.insert(id.to_string(), Arc::clone(&pending));
        log::info!("Opened import transaction {}", id);

        Ok(Some(pending))
    }
}

impl Link {
    fn new(connection: Connection) -> Link {
        Link {
            interrupt: connection.interrupt_handle(),
            connection: Arc::new(Mutex::new(connection)),
        }
    }
}

impl Place<'_> {
    pub fn name(&self) -> String {
        format!(
            "{}.{}.{}",
            quote(self.database),
            quote(self.schema),
            quote(self.object)
        )
    }

    pub fn keys(&self) -> [&str; 3] {
        [self.database, self.schema, self.object]
    }
}

async fn blocking<T, F>(connection: Arc<Mutex<Connection>>, work: F) -> Result<T, Error>
where
    F: FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let connection = connection
            .lock()
            .map_err(|_| "DuckDB connection is unusable")?;
        work(&connection)
    })
    .await?
}

fn open(path: &str, read_only: bool) -> Result<(Connection, Connection, String, String), Error> {
    if !Path::new(path).is_file() {
        return Err(format!("No such file: {}", path).into());
    }

    let access: AccessMode = if read_only {
        AccessMode::ReadOnly
    } else {
        AccessMode::ReadWrite
    };
    let config: Config = Config::default().access_mode(access)?;
    let connection: Connection = Connection::open_with_flags(path, config)?;
    let (version, database): (String, String) =
        connection.query_row(OPEN_SQL, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let origin: Connection = connection.try_clone()?;

    Ok((connection, origin, version, database))
}

pub fn enter(connection: &Connection, database: &str) {
    let current: Result<String, duckdb::Error> =
        connection.query_row(CURRENT_SQL, [], |row| row.get(0));
    let current: String = match current {
        Ok(current) => current,
        Err(err) => {
            log::debug!("Could not read the current database: {}", err);

            return;
        }
    };
    if current == database {
        return;
    }
    if let Err(err) = connection.execute_batch(&format!("USE {}", quote(database))) {
        log::warn!("Could not switch to database {}: {}", database, err);
    }
}

fn objects(connection: &Connection, database: &str, schema: &str) -> Result<Vec<Object>, Error> {
    let mut statement: Statement = connection.prepare(OBJECTS_SQL)?;
    let mut objects: Vec<Object> = statement
        .query_map([database, schema], |row| {
            Ok(Object {
                kind: row.get(1)?,
                name: row.get(0)?,
                signature: None,
            })
        })?
        .collect::<Result<Vec<Object>, duckdb::Error>>()?;

    let mut statement: Statement = connection.prepare(MACROS_SQL)?;
    let macros: Vec<Object> = statement
        .query_map([database, schema], |row| {
            Ok(Object {
                kind: "function".to_string(),
                name: row.get(0)?,
                signature: Some(row.get(1)?),
            })
        })?
        .collect::<Result<Vec<Object>, duckdb::Error>>()?;
    objects.extend(macros);

    Ok(objects)
}

pub fn single(sql: &str) -> bool {
    let bytes: &[u8] = sql.as_bytes();
    let mut index: usize = 0;
    let mut ended: bool = false;
    while index < bytes.len() {
        let byte: u8 = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;

            continue;
        }
        if bytes[index..].starts_with(b"--") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }

            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            index = match sql[index + 2..].find("*/") {
                Some(found) => index + 2 + found + 2,
                None => bytes.len(),
            };

            continue;
        }
        if ended {
            return false;
        }

        index = match byte {
            b';' => {
                ended = true;

                index + 1
            }
            b'\'' | b'"' => closing(bytes, index + 1, byte),
            b'$' => match dollar_tag(sql, index) {
                Some(tag) => match sql[index + tag.len()..].find(tag) {
                    Some(found) => index + tag.len() + found + tag.len(),
                    None => bytes.len(),
                },
                None => index + 1,
            },
            _ if byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80 => {
                let mut end: usize = index;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] == b'$'
                        || bytes[end] >= 0x80)
                {
                    end += 1;
                }

                end
            }
            _ => index + 1,
        };
    }

    true
}

fn closing(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut index: usize = start;
    while index < bytes.len() {
        if bytes[index] == quote {
            if bytes.get(index + 1) == Some(&quote) {
                index += 2;

                continue;
            }

            return index + 1;
        }
        index += 1;
    }

    bytes.len()
}

fn dollar_tag(sql: &str, start: usize) -> Option<&str> {
    let rest: &str = &sql[start + 1..];
    let end: usize = rest.find('$')?;
    let tag: &str = &rest[..end];
    let valid: bool = tag
        .chars()
        .next()
        .is_none_or(|first| first.is_alphabetic() || first == '_')
        && tag
            .chars()
            .all(|character| character.is_alphanumeric() || character == '_');

    valid.then(|| &sql[start..start + end + 2])
}

pub fn table(connection: &Connection, place: &Place<'_>) -> Result<Table, Error> {
    let found: i64 = connection.query_row(EXISTS_SQL, place.keys(), |row| row.get(0))?;
    if found == 0 {
        return Err(format!("No such table: {}", place.object).into());
    }

    let mut primary_key: Vec<String> = Vec::new();
    let mut references: HashMap<String, Reference> = HashMap::new();
    let mut statement: Statement = connection.prepare(CONSTRAINTS_SQL)?;
    let rows: Vec<Keyed> = statement
        .query_map(place.keys(), |row| {
            Ok((row.get(0)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?
        .collect::<Result<Vec<Keyed>, duckdb::Error>>()?;
    for (kind, columns, referenced, targets) in rows {
        let columns: Vec<String> = names(&columns);
        match kind.as_str() {
            "PRIMARY KEY" => primary_key = columns,
            "FOREIGN KEY" if columns.len() == 1 => {
                let targets: Vec<String> = names(targets.as_deref().unwrap_or("[]"));
                if let (Some(table), Some(column)) = (referenced, targets.into_iter().next()) {
                    references.entry(columns[0].clone()).or_insert(Reference {
                        column,
                        schema: Some(place.schema.to_string()),
                        table,
                    });
                }
            }
            _ => {}
        }
    }

    let mut columns: Vec<Column> = Vec::new();
    let mut statement: Statement = connection.prepare(COLUMNS_SQL)?;
    let rows: Vec<Listed> = statement
        .query_map(place.keys(), |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<Result<Vec<Listed>, duckdb::Error>>()?;
    for (name, declared, nullable, default, generated) in rows {
        columns.push(Column {
            editing: Some(Editing {
                default: if generated { None } else { default },
                nullable,
                references: references.remove(&name),
                values: labels(&declared),
            }),
            kind: kind(&declared).to_string(),
            name,
            r#type: declared,
        });
    }

    Ok(Table {
        columns,
        primary_key,
    })
}

fn labels(declared: &str) -> Option<Vec<String>> {
    if !declared.starts_with("ENUM(") {
        return None;
    }

    let tokens: Vec<Token> = tokens(declared);
    let labels: Vec<String> = tokens
        .iter()
        .filter(|token| token.kind == Kind::Text)
        .filter_map(|token| {
            let text: &str = token.text(declared);

            text.strip_prefix('\'')
                .and_then(|text| text.strip_suffix('\''))
                .map(|text| text.replace("''", "'"))
        })
        .collect();

    Some(labels)
}

pub fn names(json: &str) -> Vec<String> {
    serde_json::from_str::<Vec<Option<String>>>(json)
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .collect()
}

fn browse(connection: &Connection, params: Browse) -> Result<Page, Error> {
    let schema: &str = required(&params.schema, "schema")?;
    let object: &str = required(&params.object, "object")?;
    let place: Place<'_> = Place {
        database: &params.database,
        object,
        schema,
    };
    let Table {
        columns,
        primary_key,
        ..
    } = table(connection, &place)?;

    let list: String = columns
        .iter()
        .map(|column| quote(&column.name))
        .collect::<Vec<String>>()
        .join(", ");
    let filter: String = where_clause(&params.filter);
    let order: String = order_by(&params.sort, &columns, &place.name(), quote)?;
    let start: i64 = offset(&params.page)?;
    let select: String = format!(
        "SELECT {} FROM {}{}{} LIMIT {} OFFSET {}",
        list,
        place.name(),
        filter,
        order,
        i64::from(params.limit) + 1,
        start
    );
    let count: String = format!("SELECT count(*) FROM {}{}", place.name(), filter);
    if !single(&select) || !single(&count) {
        return Err("The filter can't end the statement and start another".into());
    }

    let mut statement: Statement = connection.prepare(&select)?;
    let mut cursor: Cursor<'_, '_> = Cursor::open(&mut statement, [])?;
    let limit: usize = params.limit as usize;
    let mut rows: Vec<Cells> = Vec::new();
    while let Some(row) = cursor.read()? {
        rows.push(row);
    }
    let count: i64 = connection.query_row(&count, [], |row| row.get(0))?;

    let next_page: Option<String> = if rows.len() > limit {
        Some((start + i64::from(params.limit)).to_string())
    } else {
        None
    };
    rows.truncate(limit);

    Ok(Page {
        columns,
        next_page,
        primary_key,
        rows,
        total: Some(Total { count, exact: true }),
    })
}

pub fn writes(
    connection: &Connection,
    place: &Place<'_>,
    params: &Apply,
) -> Result<(Vec<Column>, Vec<Write>), Error> {
    let Table {
        columns,
        primary_key,
        ..
    } = table(connection, place)?;
    let writes: Vec<Write> = changes::plan(
        &place.name(),
        &columns,
        &primary_key,
        &params.changes,
        &DIALECT,
    )?;

    Ok((columns, writes))
}

pub fn arguments(write: &Write, columns: &[Column]) -> Vec<Value> {
    write
        .parameters
        .iter()
        .map(|parameter| bound(&parameter.value, &columns[parameter.column]))
        .collect()
}

fn apply(connection: &Connection, params: Apply) -> Result<Applied, Error> {
    let schema: &str = required(&params.schema, "schema")?;
    let object: &str = required(&params.object, "object")?;
    let place: Place<'_> = Place {
        database: &params.database,
        object,
        schema,
    };
    let (columns, writes): (Vec<Column>, Vec<Write>) = writes(connection, &place, &params)?;
    let statements: Vec<String> = writes.iter().map(|write| write.preview.clone()).collect();
    if params.preview {
        return Ok(Applied {
            affected: None,
            statements,
        });
    }

    connection.execute_batch("BEGIN TRANSACTION")?;
    let mut affected: u64 = 0;
    for (index, write) in writes.iter().enumerate() {
        let number: usize = index + 1;
        let outcome: Result<usize, Error> = connection
            .execute(
                &write.sql,
                duckdb::params_from_iter(arguments(write, &columns)),
            )
            .map_err(|err| format!("Change {}: {}", number, err).into());
        let count: usize = match outcome {
            Ok(count) if write.checked && count != 1 => {
                rollback(connection);

                return Err(format!("Change {} matched {} rows", number, count).into());
            }
            Ok(count) => count,
            Err(err) => {
                rollback(connection);

                return Err(err);
            }
        };
        affected += count as u64;
    }
    connection.execute_batch("COMMIT")?;
    log::info!("Applied {} changes to {}", writes.len(), object);

    Ok(Applied {
        affected: Some(affected),
        statements,
    })
}

pub fn rollback(connection: &Connection) {
    if let Err(err) = connection.execute_batch("ROLLBACK") {
        log::warn!("Could not roll back: {}", err);
    }
}

fn bound(value: &str, column: &Column) -> Value {
    match (column.kind.as_str(), unhex(value)) {
        ("bytes", Some(bytes)) => Value::Blob(bytes),
        _ => Value::Text(value.to_string()),
    }
}

fn placeholder(position: usize, column: &Column, _typed: bool) -> String {
    format!("CAST(${} AS {})", position, column.r#type)
}

fn literal(value: &str, column: &Column, _typed: bool) -> String {
    let numeric: bool = matches!(column.kind.as_str(), "integer" | "float" | "decimal")
        && value.parse::<f64>().is_ok_and(f64::is_finite);
    match (bound(value, column), column.kind.as_str()) {
        (Value::Blob(_), _) => format!("from_hex('{}')", &value[2..]),
        (_, "boolean") if value == "true" || value == "false" => value.to_string(),
        _ if numeric => value.to_string(),
        _ => string_literal(value),
    }
}

fn target(column: &Column, _typed: bool) -> String {
    quote(&column.name)
}

fn default(_column: &Column) -> String {
    "DEFAULT".to_string()
}

impl<'a, 'b> Cursor<'a, 'b> {
    pub fn open<P: Params>(
        statement: &'a mut Statement<'b>,
        params: P,
    ) -> Result<Cursor<'a, 'b>, Error> {
        drop(statement.stream_arrow(params)?);
        let statement: &'a Statement<'b> = statement;
        let schema: SchemaRef = statement.schema();
        let names: Vec<String> = schema
            .fields()
            .iter()
            .map(|field| field.name().clone())
            .collect();
        let shapes: Vec<Shape> = schema
            .fields()
            .iter()
            .enumerate()
            .map(|(index, field)| {
                Shape::new(&statement.column_logical_type(index), field.data_type())
            })
            .collect();

        Ok(Cursor {
            batch: None,
            names,
            position: 0,
            shapes,
            statement,
        })
    }

    pub fn columns(&self) -> Vec<Column> {
        self.names
            .iter()
            .zip(&self.shapes)
            .map(|(name, shape)| Column {
                editing: None,
                kind: kind(&shape.name).to_string(),
                name: name.clone(),
                r#type: shape.name.clone(),
            })
            .collect()
    }

    pub fn read(&mut self) -> Result<Option<Cells>, Error> {
        loop {
            let position: usize = self.position;
            let current: Option<&StructArray> =
                self.batch.as_ref().filter(|batch| position < batch.len());
            if let Some(batch) = current {
                let cells: Cells = batch
                    .columns()
                    .iter()
                    .zip(&self.shapes)
                    .map(|(column, shape)| cells::cell(column.as_ref(), position, shape))
                    .collect();
                self.position += 1;

                return Ok(Some(cells));
            }

            match self.statement.step()? {
                Some(batch) => {
                    self.batch = Some(batch);
                    self.position = 0;
                }
                None => return Ok(None),
            }
        }
    }

    fn changed(&self, statement: &str) -> Option<bool> {
        let returns: bool = QUERY_COMMANDS.contains(&keyword(statement).as_str())
            || tokens(statement)
                .iter()
                .any(|token| token.is(statement, "RETURNING"));
        if returns || self.shapes.len() != 1 {
            return None;
        }

        match (self.names[0].as_str(), self.shapes[0].id) {
            (CHANGED_COLUMN, LogicalTypeId::Bigint) => Some(true),
            (DONE_COLUMN, LogicalTypeId::Boolean) => Some(false),
            _ => None,
        }
    }
}

fn execute(
    connection: &Connection,
    params: &Execute,
    queries: &Queries<Arc<InterruptHandle>>,
    answer: Answer,
) {
    let fail = |answer: Answer, err: Error| {
        let _ = answer.send(queries.finish(&params.query_id, Err(err)));
    };

    enter(connection, &params.database);
    let mut statement: Statement = match connection.prepare(&params.statement) {
        Ok(statement) => statement,
        Err(err) => return fail(answer, err.into()),
    };
    let mut cursor: Cursor<'_, '_> = match Cursor::open(&mut statement, []) {
        Ok(cursor) => cursor,
        Err(err) => return fail(answer, err),
    };

    if let Some(changed) = cursor.changed(&params.statement) {
        let count: Option<u64> = match cursor.read() {
            Ok(Some(row)) if changed => row
                .first()
                .cloned()
                .flatten()
                .and_then(|count| count.parse::<u64>().ok()),
            Ok(_) => None,
            Err(err) => return fail(answer, err),
        };
        let counted: bool = COUNTED_COMMANDS.contains(&keyword(&params.statement).as_str());
        let outcome: Outcome = Outcome {
            affected: count.filter(|_| counted),
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
        };
        let _ = answer.send(queries.finish(&params.query_id, Ok((outcome, None))));

        return;
    }

    let columns: Vec<Column> = cursor.columns();
    let (rows, next): (Vec<Cells>, Option<Cells>) =
        match page(&mut cursor, params.limit as usize, None) {
            Ok(page) => page,
            Err(err) => return fail(answer, err),
        };

    let mut next: Cells = match next {
        Some(next) if params.keep => next,
        next => {
            let outcome: Outcome = Outcome {
                affected: None,
                columns,
                rows,
                truncated: next.is_some(),
            };
            let _ = answer.send(queries.finish(&params.query_id, Ok((outcome, None))));

            return;
        }
    };

    let (asks, asked) = mpsc::channel::<Ask>();
    let outcome: Outcome = Outcome {
        affected: None,
        columns,
        rows,
        truncated: true,
    };
    let tail: Tail = Tail { asks };
    if answer
        .send(queries.finish(&params.query_id, Ok((outcome, Some(tail)))))
        .is_err()
    {
        return;
    }

    while let Ok(ask) = asked.recv() {
        let (batch, after): (Result<Batch, Error>, Option<Cells>) =
            match page(&mut cursor, ask.limit, Some(next)) {
                Ok((rows, after)) => (
                    Ok(Batch {
                        more: after.is_some(),
                        rows,
                    }),
                    after,
                ),
                Err(err) => (Err(err), None),
            };
        let _ = ask.reply.send(batch);
        match after {
            Some(after) => next = after,
            None => return,
        }
    }
}

fn page(
    cursor: &mut Cursor<'_, '_>,
    limit: usize,
    first: Option<Cells>,
) -> Result<(Vec<Cells>, Option<Cells>), Error> {
    let mut rows: Vec<Cells> = first.into_iter().collect();
    while let Some(cells) = cursor.read()? {
        if rows.len() == limit {
            return Ok((rows, Some(cells)));
        }
        rows.push(cells);
    }

    Ok((rows, None))
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        let (reply, replied) = oneshot::channel();
        self.asks.send(Ask { limit, reply }).map_err(|_| CLOSED)?;

        replied.await.map_err(|_| CLOSED)?
    }

    async fn release(self) {}
}

pub fn unrendered(kind: &str) -> Error {
    unrenderable(PRODUCT, kind)
}

pub fn kind(declared: &str) -> &'static str {
    let name: String = declared.trim().to_uppercase();
    let nested: bool = name.ends_with(']')
        || name.starts_with("STRUCT")
        || name.starts_with("MAP")
        || name.starts_with("UNION");
    if nested {
        return "other";
    }

    let base: &str = name.split('(').next().unwrap_or_default().trim();
    match base {
        "BOOLEAN" | "BOOL" | "LOGICAL" => "boolean",
        "TINYINT" | "SMALLINT" | "INTEGER" | "BIGINT" | "HUGEINT" | "UTINYINT" | "USMALLINT"
        | "UINTEGER" | "UBIGINT" | "UHUGEINT" | "BIGNUM" | "VARINT" | "INT" | "INT1" | "INT2"
        | "INT4" | "INT8" | "INT16" | "INT32" | "INT64" | "INT128" | "SHORT" | "LONG"
        | "SIGNED" => "integer",
        "FLOAT" | "DOUBLE" | "REAL" | "FLOAT4" | "FLOAT8" => "float",
        "DECIMAL" | "NUMERIC" => "decimal",
        "DATE" => "date",
        "TIME" | "TIME_NS" | "TIMETZ" | "TIME WITH TIME ZONE" => "time",
        "JSON" => "json",
        "UUID" => "uuid",
        "BLOB" | "BYTEA" | "BINARY" | "VARBINARY" => "bytes",
        "VARCHAR" | "TEXT" | "STRING" | "CHAR" | "BPCHAR" | "ENUM" => "text",
        _ if base.starts_with("TIMESTAMP") || base == "DATETIME" => "timestamp",
        _ => "other",
    }
}
