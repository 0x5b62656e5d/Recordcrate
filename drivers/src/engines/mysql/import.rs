use super::{DIALECT, Session, bound, db_error, quote, relation, string};
use crate::Error;
use crate::engines::changes::Write;
use crate::engines::import::{self, Batches, Imported, Partial};
use crate::engines::{Column, required};
use crate::params::{Finish, Import};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row, Value};

const ENGINE_SQL: &str = "SELECT e.TRANSACTIONS FROM information_schema.TABLES t \
    JOIN information_schema.ENGINES e ON e.ENGINE = t.ENGINE \
    WHERE t.TABLE_SCHEMA = ? AND t.TABLE_NAME = ?";
const MAX_PARAMETERS: usize = 65_535;

struct Target<'a> {
    columns: &'a [Column],
    positions: &'a [usize],
    table: &'a str,
}

pub async fn run(
    session: &Session,
    conn: &mut Conn,
    params: &Import,
    finish: Option<Finish>,
) -> Result<Imported, Error> {
    if finish == Some(Finish::Rollback) {
        conn.query_drop("ROLLBACK").await.map_err(db_error)?;

        return Ok(Imported::all(0));
    }

    if let Err(err) = load(session, conn, params).await {
        if let Err(rollback) = conn.query_drop("ROLLBACK").await {
            log::warn!("Could not roll back an import: {}", rollback);
        }

        return Err(err);
    }
    if finish == Some(Finish::Commit) {
        conn.query_drop("COMMIT").await.map_err(uncommitted)?;
    }
    log::info!("Imported {} rows", params.rows.len());

    Ok(Imported::all(params.rows.len()))
}

// Only an answer from the server says the transaction is gone.
fn uncommitted(err: mysql_async::Error) -> Error {
    match err {
        mysql_async::Error::Server(_) => db_error(err),
        err => Partial::unknown(db_error(err).to_string()),
    }
}

async fn load(session: &Session, conn: &mut Conn, params: &Import) -> Result<(), Error> {
    if params.columns.is_empty() {
        return Ok(());
    }

    let object: &str = required(&params.object, "object")?;
    let database: &str = &params.database;
    relation(conn, database, object).await?;
    let columns: Vec<Column> = session.columns(conn, database, object).await?;
    let positions: Vec<usize> = import::positions(&columns, &params.columns)?;
    let table: String = format!("{}.{}", quote(database), quote(object));

    let engine: Option<Row> = conn
        .exec_first(ENGINE_SQL, (database, object))
        .await
        .map_err(db_error)?;
    let transactional: bool = engine.is_none_or(|row| string(&row, 0) == "YES");
    if !transactional && params.transaction.is_some() {
        return Err(format!("{} doesn't support transactions", object).into());
    }
    let mut batches: Batches<'_> = Batches::new(&params.rows, MAX_PARAMETERS / positions.len());
    if !transactional {
        batches = batches.inexact();
    }

    let target: Target<'_> = Target {
        columns: &columns,
        positions: &positions,
        table: &table,
    };
    match insert(conn, &target, &params.rows, &mut batches).await {
        Err(err) if !transactional && !err.is::<Partial>() => {
            Err(Partial::unknown(err.to_string()))
        }
        outcome => outcome,
    }
}

async fn insert(
    conn: &mut Conn,
    target: &Target<'_>,
    rows: &[Vec<Option<String>>],
    batches: &mut Batches<'_>,
) -> Result<(), Error> {
    while let Some(range) = batches.take()? {
        let write: Write = import::insert(
            target.table,
            target.columns,
            target.positions,
            &rows[range.clone()],
            &DIALECT,
        );
        let values: Vec<Value> = write
            .parameters
            .iter()
            .map(|parameter| bound(&parameter.value, &target.columns[parameter.column]))
            .collect();
        conn.query_drop("SAVEPOINT recordcrate")
            .await
            .map_err(db_error)?;
        let outcome: Result<(), Error> = conn
            .exec_drop(write.sql.as_str(), values)
            .await
            .map_err(|err| unnumbered(&db_error(err).to_string()).into());
        // The savepoint is gone when the server rolled everything back, such as after a deadlock.
        if outcome.is_err()
            && let Err(rollback) = conn.query_drop("ROLLBACK TO SAVEPOINT recordcrate").await
        {
            log::warn!("Could not look for the failing row: {}", rollback);

            return outcome;
        }
        batches.settle(range, outcome);
    }

    Ok(())
}

/// Drops the server's row number, which counts from the start of the failed statement.
fn unnumbered(message: &str) -> &str {
    match message.rsplit_once(" at row ") {
        Some((message, row)) if row.bytes().all(|byte| byte.is_ascii_digit()) => message,
        _ => message,
    }
}
