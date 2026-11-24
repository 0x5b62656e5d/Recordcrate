use super::{DIALECT, Session, bound, db_error, quote, relation, string};
use crate::Error;
use crate::engines::changes::Write;
use crate::engines::import::{self, Batches, Imported};
use crate::engines::{Column, required};
use crate::params::{Finish, Import};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row, Value};

const ENGINE_SQL: &str = "SELECT e.TRANSACTIONS FROM information_schema.TABLES t \
    JOIN information_schema.ENGINES e ON e.ENGINE = t.ENGINE \
    WHERE t.TABLE_SCHEMA = ? AND t.TABLE_NAME = ?";
const MAX_PARAMETERS: usize = 65_535;

pub async fn run(
    session: &Session,
    conn: &mut Conn,
    params: &Import,
    finish: Option<Finish>,
) -> Result<Imported, Error> {
    if finish == Some(Finish::Rollback) {
        conn.query_drop("ROLLBACK").await.map_err(db_error)?;

        return Ok(Imported { inserted: 0 });
    }

    if let Err(err) = load(session, conn, params).await {
        if let Err(rollback) = conn.query_drop("ROLLBACK").await {
            log::warn!("Could not roll back an import: {}", rollback);
        }

        return Err(err);
    }
    if finish == Some(Finish::Commit) {
        conn.query_drop("COMMIT").await.map_err(db_error)?;
    }
    log::info!("Imported {} rows", params.rows.len());

    Ok(Imported {
        inserted: params.rows.len() as u64,
    })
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

    while let Some(range) = batches.take()? {
        let rows: &[Vec<Option<String>>] = &params.rows[range.clone()];
        let write: Write = import::insert(&table, &columns, &positions, rows, &DIALECT);
        let values: Vec<Value> = write
            .parameters
            .iter()
            .map(|parameter| bound(&parameter.value, &columns[parameter.column]))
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
