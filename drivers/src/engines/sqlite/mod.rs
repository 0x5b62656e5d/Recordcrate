pub mod alter;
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
use crate::engines::structure::{Altered, Definition};
use crate::engines::{
    Applied, Batch, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, Reference,
    Total, hex, keyword, offset, order_by, quote, required, string_literal, unhex, unrenderable,
    where_clause,
};
use crate::params::{
    Alter, Apply, Browse, Connect, Execute, Explain, Finish, Import, Source, Structure,
};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{
    Connection, InterruptHandle, OpenFlags, OptionalExtension, Rows, Statement, Transaction,
    params_from_iter,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use tokio::sync::oneshot;

pub const COUNTED_COMMANDS: [&str; 5] = ["DELETE", "INSERT", "REPLACE", "UPDATE", "WITH"];
const DATABASE: &str = "main";

// Spilling a large transaction's cache would lock readers out until it ends.
const IMPORT_SQL: &str = "PRAGMA cache_spill = OFF; BEGIN IMMEDIATE";

const OBJECTS_SQL: &str = r"SELECT name, type FROM sqlite_schema
    WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite\_%' ESCAPE '\'
    ORDER BY name";

const VIEW_SQL: &str = "SELECT sql FROM sqlite_schema WHERE type = 'view' AND name = ?1";

const EXISTS_SQL: &str =
    "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type IN ('table', 'view') AND name = ?1)";

const COLUMNS_SQL: &str = "SELECT name, type, \"notnull\", dflt_value, pk \
    FROM pragma_table_xinfo(?1) WHERE hidden <> 1";

const REFERENCES_SQL: &str = r#"SELECT f."from", f."table", coalesce(f."to", (
        SELECT p.name FROM pragma_table_info(f."table") p WHERE p.pk = 1
        AND NOT EXISTS (SELECT 1 FROM pragma_table_info(f."table") q WHERE q.pk > 1)
    ))
    FROM pragma_foreign_key_list(?1) f
    WHERE NOT EXISTS (SELECT 1 FROM pragma_foreign_key_list(?1) g WHERE g.id = f.id AND g.seq > 0)
    ORDER BY f.id"#;

type Answer = oneshot::Sender<Result<(Outcome, Option<Tail>), Error>>;
type Cells = Vec<Option<String>>;

pub struct Session {
    pub connection: Arc<Mutex<Connection>>,
    pub imports: Transactions<Mutex<Connection>>,
    pub interrupt: Arc<InterruptHandle>,
    pub path: String,
    pub queries: Arc<Queries<Arc<InterruptHandle>>>,
    pub read_only: bool,
    pub results: Arc<Results<Tail>>,
}

pub struct Tail {
    asks: mpsc::Sender<Ask>,
}

struct Ask {
    limit: usize,
    reply: oneshot::Sender<Result<Batch, Error>>,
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

pub struct Listing {
    pub columns: Vec<Column>,
    pub count: String,
    pub limit: u32,
    pub offset: i64,
    pub primary_key: Vec<String>,
    pub select: String,
}

struct Table {
    columns: Vec<Column>,
    primary_key: Vec<String>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let path: String = required(&params.path, "path")?.to_string();
        let read_only: bool = params.read_only;
        let connection: Connection = {
            let path: String = path.clone();
            tokio::task::spawn_blocking(move || open(&path, read_only)).await??
        };
        let server: String = format!("SQLite {}", rusqlite::version());
        log::info!("Opened {}", server);

        let session: Session = Session {
            imports: Transactions::default(),
            interrupt: Arc::new(connection.get_interrupt_handle()),
            connection: Arc::new(Mutex::new(connection)),
            path,
            queries: Arc::new(Queries::default()),
            read_only,
            results: Arc::default(),
        };

        Ok((
            session,
            Connected {
                database: DATABASE.to_string(),
                import_limit: None,
                server,
            },
        ))
    }

    pub fn databases(&self) -> Vec<Named> {
        vec![Named {
            name: DATABASE.to_string(),
        }]
    }

    pub async fn objects(&self) -> Result<Vec<Object>, Error> {
        self.run(objects).await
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
        let kind: String = params.kind.clone();
        let object: String = params.object.clone();

        self.run(move |connection| definition(connection, "SQLite", &kind, &object))
            .await
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let object: String = required(&params.object, "object")?.to_string();

        self.run(move |connection| {
            structure::inspect(connection, &object).map(|inspected| inspected.definition)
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

    pub async fn graph(&self) -> Result<Diagram, Error> {
        self.run(graph::inspect).await
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.results.release_all().await;
        self.queries.register(&params.query_id)?;
        let queries: Arc<Queries<Arc<InterruptHandle>>> = Arc::clone(&self.queries);
        let interrupt: Arc<InterruptHandle> = Arc::clone(&self.interrupt);
        let connection: Arc<Mutex<Connection>> = Arc::clone(&self.connection);
        let query_id: String = params.query_id.clone();
        let session: Option<String> = params.session.clone();

        // A kept result holds its statement and the connection on this thread until released.
        let (answer, answered) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let connection = match connection.lock() {
                Ok(connection) => connection,
                Err(_) => {
                    let _ = answer.send(Err("SQLite connection is unusable".into()));

                    return;
                }
            };
            match queries.start(&params.query_id, interrupt) {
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
            Err(_) => Err("SQLite stopped before answering".into()),
        };

        self.queries.finish(&query_id, outcome)
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        if params.analyze {
            return Err("SQLite can't analyze statements".into());
        }
        self.queries.register(&params.query_id)?;
        let queries: Arc<Queries<Arc<InterruptHandle>>> = Arc::clone(&self.queries);
        let interrupt: Arc<InterruptHandle> = Arc::clone(&self.interrupt);
        let query_id: String = params.query_id.clone();

        let outcome: Result<Explanation, Error> = self
            .run(move |connection| {
                queries.start(&params.query_id, interrupt)?;

                explain::explain(connection, &params.statement)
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
                        connection.execute_batch("BEGIN")?;

                        import::run(connection, &params, Some(Finish::Commit))
                    })
                    .await;
            }
        };
        let finish: Option<Finish> = params.finish;
        let connection: Arc<Mutex<Connection>> = match self.transaction(&id, finish).await? {
            Some(connection) => connection,
            None => return Ok(Imported::all(0)),
        };
        if !self.imports.holds(&id, &connection).await {
            return Err(ENDED.into());
        }

        let outcome: Result<Imported, Error> =
            blocking(Arc::clone(&connection), move |connection| {
                if connection.is_autocommit() {
                    return Err(ENDED.into());
                }

                import::run(connection, &params, finish)
            })
            .await;
        if outcome.is_err() || finish.is_some() {
            self.imports.forget(&id, &connection).await;
        }

        outcome
    }

    pub fn cancel(&self, query_id: &str) {
        self.queries
            .cancel(query_id, |interrupt| interrupt.interrupt());
    }

    async fn run<T, F>(&self, work: F) -> Result<T, Error>
    where
        F: FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
        T: Send + 'static,
    {
        self.results.release_all().await;

        blocking(Arc::clone(&self.connection), work).await
    }

    async fn transaction(
        &self,
        id: &str,
        finish: Option<Finish>,
    ) -> Result<Option<Arc<Mutex<Connection>>>, Error> {
        let mut open = self.imports.open.lock().await;
        match open.get(id) {
            Some(connection) => return Ok(Some(Arc::clone(connection))),
            None if finish == Some(Finish::Rollback) => return Ok(None),
            None => {}
        }

        let path: String = self.path.clone();
        let connection: Connection = tokio::task::spawn_blocking(move || {
            let connection: Connection = self::open(&path, false)?;
            connection.execute_batch(IMPORT_SQL)?;

            Ok::<Connection, Error>(connection)
        })
        .await??;
        let connection: Arc<Mutex<Connection>> = Arc::new(Mutex::new(connection));
        open.insert(id.to_string(), Arc::clone(&connection));
        log::info!("Opened import transaction {}", id);

        Ok(Some(connection))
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
            .map_err(|_| "SQLite connection is unusable")?;
        work(&connection)
    })
    .await?
}

fn open(path: &str, read_only: bool) -> Result<Connection, Error> {
    let access: OpenFlags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let flags: OpenFlags = access | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection: Connection = Connection::open_with_flags(path, flags)?;
    connection.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
        row.get::<_, i64>(0)
    })?;

    Ok(connection)
}

pub fn objects(connection: &Connection) -> Result<Vec<Object>, Error> {
    let mut statement = connection.prepare(OBJECTS_SQL)?;
    let objects: Vec<Object> = statement
        .query_map([], |row| {
            Ok(Object {
                kind: row.get(1)?,
                name: row.get(0)?,
                signature: None,
            })
        })?
        .collect::<Result<Vec<Object>, rusqlite::Error>>()?;

    Ok(objects)
}

pub fn definition(
    connection: &Connection,
    product: &str,
    kind: &str,
    object: &str,
) -> Result<String, Error> {
    if kind != "view" {
        return Err(unrenderable(product, kind));
    }
    let sql: Option<Option<String>> = connection
        .query_row(VIEW_SQL, [object], |row| row.get(0))
        .optional()?;

    match sql.flatten() {
        Some(sql) => Ok(sql.trim_end().trim_end_matches(';').to_string()),
        None => Err(format!("No such view: {}", object).into()),
    }
}

fn table(connection: &Connection, object: &str) -> Result<Table, Error> {
    let exists: bool = connection.query_row(EXISTS_SQL, [object], |row| row.get(0))?;
    if !exists {
        return Err(format!("No such table: {}", object).into());
    }

    let mut references: HashMap<String, Reference> = HashMap::new();
    let mut statement = connection.prepare(REFERENCES_SQL)?;
    let mut rows: Rows = statement.query([object])?;
    while let Some(row) = rows.next()? {
        let column: Option<String> = row.get(2)?;
        if let Some(column) = column {
            references.entry(row.get(0)?).or_insert(Reference {
                column,
                schema: None,
                table: row.get(1)?,
            });
        }
    }

    let mut keys: Vec<(i64, String)> = Vec::new();
    let mut columns: Vec<Column> = Vec::new();
    let mut statement = connection.prepare(COLUMNS_SQL)?;
    let mut rows: Rows = statement.query([object])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let declared: String = row.get(1)?;
        let not_null: bool = row.get(2)?;
        let position: i64 = row.get(4)?;
        if position > 0 {
            keys.push((position, name.clone()));
        }

        columns.push(Column {
            editing: Some(Editing {
                default: row.get(3)?,
                nullable: !not_null,
                references: references.remove(&name),
                values: None,
            }),
            kind: kind(&declared).to_string(),
            name,
            r#type: declared,
        });
    }
    keys.sort();

    Ok(Table {
        columns,
        primary_key: keys.into_iter().map(|(_, name)| name).collect(),
    })
}

pub fn listing(connection: &Connection, params: &Browse) -> Result<Listing, Error> {
    let object: &str = required(&params.object, "object")?;
    let Table {
        columns,
        primary_key,
    } = table(connection, object)?;

    let select: String = columns
        .iter()
        .map(|column| quote(&column.name))
        .collect::<Vec<String>>()
        .join(", ");
    let filter: String = where_clause(&params.filter);
    let order: String = order_by(&params.sort, &columns, &quote(object), quote)?;

    Ok(Listing {
        count: format!("SELECT count(*) FROM {}{}", quote(object), filter),
        limit: params.limit,
        offset: offset(&params.page)?,
        select: format!(
            "SELECT {} FROM {}{}{} LIMIT ?1 OFFSET ?2",
            select,
            quote(object),
            filter,
            order
        ),
        columns,
        primary_key,
    })
}

impl Listing {
    pub fn arguments(&self) -> Vec<Value> {
        vec![
            Value::Integer(i64::from(self.limit) + 1),
            Value::Integer(self.offset),
        ]
    }

    pub fn page(self, rows: Vec<Vec<Value>>, count: i64) -> Page {
        let limit: usize = self.limit as usize;
        let next_page: Option<String> = if rows.len() > limit {
            Some((self.offset + i64::from(self.limit)).to_string())
        } else {
            None
        };
        let rows: Vec<Vec<Option<String>>> = rows
            .iter()
            .take(limit)
            .map(|row| cells(row, &self.columns))
            .collect();

        Page {
            columns: self.columns,
            next_page,
            primary_key: self.primary_key,
            rows,
            total: Some(Total { count, exact: true }),
        }
    }
}

fn browse(connection: &Connection, params: Browse) -> Result<Page, Error> {
    let listing: Listing = listing(connection, &params)?;
    let mut statement: Statement = connection.prepare(&listing.select).map_err(message)?;
    let width: usize = statement.column_count();
    let rows: Vec<Vec<Value>> = statement
        .query_map(params_from_iter(listing.arguments()), |row| {
            (0..width).map(|index| row.get(index)).collect()
        })?
        .collect::<Result<Vec<Vec<Value>>, rusqlite::Error>>()?;
    let count: i64 = connection
        .query_row(&listing.count, [], |row| row.get(0))
        .map_err(message)?;

    Ok(listing.page(rows, count))
}

pub fn writes(connection: &Connection, params: &Apply) -> Result<(Vec<Column>, Vec<Write>), Error> {
    let object: &str = required(&params.object, "object")?;
    let Table {
        columns,
        primary_key,
    } = table(connection, object)?;
    let writes: Vec<Write> = changes::plan(
        &quote(object),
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
    let (columns, writes): (Vec<Column>, Vec<Write>) = writes(connection, &params)?;
    let statements: Vec<String> = writes.iter().map(|write| write.preview.clone()).collect();
    if params.preview {
        return Ok(Applied {
            affected: None,
            statements,
        });
    }

    let transaction: Transaction = connection.unchecked_transaction()?;
    let mut affected: u64 = 0;
    for (index, write) in writes.iter().enumerate() {
        let number: usize = index + 1;
        let count: usize = transaction
            .execute(&write.sql, params_from_iter(arguments(write, &columns)))
            .map_err(|err| format!("Change {}: {}", number, message(err)))?;
        if write.checked && count != 1 {
            return Err(format!("Change {} matched {} rows", number, count).into());
        }
        affected += count as u64;
    }
    transaction.commit()?;
    log::info!(
        "Applied {} changes to {}",
        writes.len(),
        params.object.as_deref().unwrap_or_default()
    );

    Ok(Applied {
        affected: Some(affected),
        statements,
    })
}

fn bound(value: &str, column: &Column) -> Value {
    match (column.kind == "boolean", value) {
        (true, "true") => Value::Integer(1),
        (true, "false") => Value::Integer(0),
        _ => match unhex(value) {
            Some(bytes) => Value::Blob(bytes),
            None => Value::Text(value.to_string()),
        },
    }
}

fn placeholder(position: usize, _column: &Column, _typed: bool) -> String {
    format!("?{}", position)
}

fn literal(value: &str, column: &Column, _typed: bool) -> String {
    match bound(value, column) {
        Value::Integer(number) => number.to_string(),
        Value::Blob(bytes) => format!("X'{}'", &hex(&bytes)[2..]),
        _ => string_literal(value),
    }
}

fn target(column: &Column, _typed: bool) -> String {
    quote(&column.name)
}

fn default(column: &Column) -> String {
    column
        .editing
        .as_ref()
        .and_then(|editing| editing.default.clone())
        .unwrap_or_else(|| "NULL".to_string())
}

fn execute(
    connection: &Connection,
    params: &Execute,
    queries: &Queries<Arc<InterruptHandle>>,
    answer: Answer,
) {
    let mut statement: Statement = match connection.prepare(&params.statement) {
        Ok(statement) => statement,
        Err(err) => {
            let _ = answer.send(queries.finish(&params.query_id, Err(err.into())));

            return;
        }
    };
    let columns: Vec<Column> = statement
        .columns()
        .map(|column| {
            let declared: &str = column.decl_type().unwrap_or_default();

            Column {
                editing: None,
                kind: kind(declared).to_string(),
                name: column.name().to_string(),
                r#type: declared.to_string(),
            }
        })
        .collect();

    let mut results: Rows = match statement.query([]) {
        Ok(results) => results,
        Err(err) => {
            let _ = answer.send(queries.finish(&params.query_id, Err(err.into())));

            return;
        }
    };
    let (rows, next): (Vec<Cells>, Option<Cells>) =
        match page(&mut results, &columns, params.limit as usize, None) {
            Ok(page) => page,
            Err(err) => {
                let _ = answer.send(queries.finish(&params.query_id, Err(err)));

                return;
            }
        };

    let mut next: Cells = match next {
        Some(next) if params.keep => next,
        next => {
            drop(results);
            let counted: bool = COUNTED_COMMANDS.contains(&keyword(&params.statement).as_str());
            let affected: Option<u64> = if columns.is_empty() && counted {
                Some(connection.changes())
            } else {
                None
            };
            let outcome: Outcome = Outcome {
                affected,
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
        columns: columns.iter().map(plain).collect(),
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
            match page(&mut results, &columns, ask.limit, Some(next)) {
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
    results: &mut Rows,
    columns: &[Column],
    limit: usize,
    first: Option<Cells>,
) -> Result<(Vec<Cells>, Option<Cells>), Error> {
    let mut rows: Vec<Cells> = first.into_iter().collect();
    while let Some(row) = results.next()? {
        let values: Vec<Value> = (0..columns.len())
            .map(|index| row.get(index))
            .collect::<Result<Vec<Value>, rusqlite::Error>>()?;
        let cells: Cells = cells(&values, columns);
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

fn plain(column: &Column) -> Column {
    Column {
        editing: None,
        kind: column.kind.clone(),
        name: column.name.clone(),
        r#type: column.r#type.clone(),
    }
}

pub fn cells(row: &[Value], columns: &[Column]) -> Vec<Option<String>> {
    row.iter()
        .zip(columns)
        .map(|(value, column)| match (value, column.kind.as_str()) {
            (Value::Integer(number), "float") => render(ValueRef::Real(*number as f64), false),
            _ => render(ValueRef::from(value), column.kind == "boolean"),
        })
        .collect()
}

fn render(value: ValueRef, is_boolean: bool) -> Option<String> {
    match value {
        ValueRef::Null => None,
        ValueRef::Integer(number) if is_boolean => Some((number != 0).to_string()),
        ValueRef::Integer(number) => Some(number.to_string()),
        ValueRef::Real(number) if number.is_finite() && number.fract() == 0.0 => {
            Some(format!("{:.1}", number))
        }
        ValueRef::Real(number) => Some(number.to_string()),
        ValueRef::Text(text) => Some(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(bytes) => Some(hex(bytes)),
    }
}

fn message(err: rusqlite::Error) -> Error {
    match err {
        rusqlite::Error::SqlInputError { msg, .. } => msg.into(),
        err => err.into(),
    }
}

pub fn kind(declared: &str) -> &'static str {
    let name: String = declared.to_uppercase();
    let has = |part: &str| name.contains(part);

    if has("BOOL") {
        "boolean"
    } else if has("DATETIME") || has("TIMESTAMP") {
        "timestamp"
    } else if has("DATE") {
        "date"
    } else if has("TIME") {
        "time"
    } else if has("JSON") {
        "json"
    } else if has("UUID") {
        "uuid"
    } else if has("INT") {
        "integer"
    } else if has("CHAR") || has("CLOB") || has("TEXT") {
        "text"
    } else if has("BLOB") {
        "bytes"
    } else if has("REAL") || has("FLOA") || has("DOUB") {
        "float"
    } else if name.is_empty() {
        "other"
    } else {
        "decimal"
    }
}
