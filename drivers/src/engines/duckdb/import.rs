use super::{DIALECT, Place, Table, arguments, rollback, table};
use crate::Error;
use crate::engines::changes::Write;
use crate::engines::import::{self, Imported};
use crate::engines::{Column, required};
use crate::params::{Finish, Import};
use duckdb::Connection;

const MAX_PARAMETERS: usize = 32_766;

struct Target {
    columns: Vec<Column>,
    positions: Vec<usize>,
    table: String,
}

pub fn run(
    connection: &Connection,
    params: &Import,
    finish: Option<Finish>,
) -> Result<Imported, Error> {
    if finish == Some(Finish::Rollback) {
        connection.execute_batch("ROLLBACK")?;

        return Ok(Imported::all(0));
    }

    let target: Option<Target> = match target(connection, params) {
        Ok(target) => target,
        Err(err) => {
            rollback(connection);

            return Err(err);
        }
    };
    let loaded: Result<(), Error> = match &target {
        Some(target) => load(connection, target, &params.rows),
        None => Ok(()),
    };
    if let Err(err) = loaded {
        rollback(connection);
        let located: Option<String> = target
            .as_ref()
            .and_then(|target| locate(connection, target, &params.rows));

        return Err(located.unwrap_or_else(|| err.to_string()).into());
    }
    let committed: Result<(), duckdb::Error> = match finish {
        Some(Finish::Commit) => connection.execute_batch("COMMIT"),
        _ => Ok(()),
    };
    if let Err(err) = committed {
        rollback(connection);

        return Err(err.into());
    }
    log::info!("Imported {} rows", params.rows.len());

    Ok(Imported::all(params.rows.len()))
}

fn target(connection: &Connection, params: &Import) -> Result<Option<Target>, Error> {
    if params.columns.is_empty() {
        return Ok(None);
    }

    let place: Place<'_> = Place {
        database: &params.database,
        object: required(&params.object, "object")?,
        schema: required(&params.schema, "schema")?,
    };
    let Table { columns, .. } = table(connection, &place)?;

    Ok(Some(Target {
        positions: import::positions(&columns, &params.columns)?,
        columns,
        table: place.name(),
    }))
}

fn load(
    connection: &Connection,
    target: &Target,
    rows: &[Vec<Option<String>>],
) -> Result<(), Error> {
    let most: usize = (MAX_PARAMETERS / target.positions.len()).max(1);
    for chunk in rows.chunks(most) {
        let write: Write = import::insert(
            &target.table,
            &target.columns,
            &target.positions,
            chunk,
            &DIALECT,
        );
        connection.execute(
            &write.sql,
            duckdb::params_from_iter(arguments(&write, &target.columns)),
        )?;
    }

    Ok(())
}

// A failed statement aborts DuckDB's whole transaction, so the row is found by trying ever
// shorter runs of the call's rows in transactions that are always rolled back.
fn locate(
    connection: &Connection,
    target: &Target,
    rows: &[Vec<Option<String>>],
) -> Option<String> {
    let probe = |count: usize| -> Option<String> {
        if let Err(err) = connection.execute_batch("BEGIN TRANSACTION") {
            log::warn!("Could not start a probe of an import: {}", err);

            return None;
        }
        let outcome: Result<(), Error> = load(connection, target, &rows[..count]);
        rollback(connection);

        outcome.err().map(|err| err.to_string())
    };

    let mut failure: String = probe(rows.len())?;
    let mut low: usize = 0;
    let mut high: usize = rows.len();
    while high - low > 1 {
        let middle: usize = low + (high - low) / 2;
        match probe(middle) {
            Some(err) => {
                high = middle;
                failure = err;
            }
            None => low = middle,
        }
    }

    Some(format!("Row {}: {}", high, failure))
}
