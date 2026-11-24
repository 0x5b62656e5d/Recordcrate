use super::{DIALECT, Table, arguments, message, table};
use crate::Error;
use crate::engines::changes::Write;
use crate::engines::import::{self, Batches, Imported};
use crate::engines::{Column, quote, required};
use crate::params::{Finish, Import};
use rusqlite::{Connection, params_from_iter};
use std::ops::Range;

const MAX_PARAMETERS: usize = 32_766;

pub struct Target {
    pub columns: Vec<Column>,
    pub positions: Vec<usize>,
    pub table: String,
}

impl Target {
    pub fn new(connection: &Connection, params: &Import) -> Result<Target, Error> {
        let object: &str = required(&params.object, "object")?;
        let Table { columns, .. } = table(connection, object)?;

        Ok(Target {
            positions: import::positions(&columns, &params.columns)?,
            columns,
            table: quote(object),
        })
    }

    pub fn insert(&self, params: &Import, range: Range<usize>) -> Write {
        import::insert(
            &self.table,
            &self.columns,
            &self.positions,
            &params.rows[range],
            &DIALECT,
        )
    }
}

pub fn run(
    connection: &Connection,
    params: &Import,
    finish: Option<Finish>,
) -> Result<Imported, Error> {
    if finish == Some(Finish::Rollback) {
        connection.execute_batch("ROLLBACK")?;

        return Ok(Imported { inserted: 0 });
    }

    let loaded: Result<(), Error> = match (load(connection, params), finish) {
        (Ok(()), Some(Finish::Commit)) => connection.execute_batch("COMMIT").map_err(Error::from),
        (loaded, _) => loaded,
    };
    if let Err(err) = loaded {
        if !connection.is_autocommit()
            && let Err(rollback) = connection.execute_batch("ROLLBACK")
        {
            log::warn!("Could not roll back an import: {}", rollback);
        }

        return Err(err);
    }
    log::info!("Imported {} rows", params.rows.len());

    Ok(Imported {
        inserted: params.rows.len() as u64,
    })
}

fn load(connection: &Connection, params: &Import) -> Result<(), Error> {
    if params.columns.is_empty() {
        return Ok(());
    }

    let target: Target = Target::new(connection, params)?;
    let most: usize = MAX_PARAMETERS / target.positions.len();
    let mut batches: Batches<'_> = Batches::new(&params.rows, most);
    while let Some(range) = batches.take()? {
        let write: Write = target.insert(params, range.clone());
        let outcome: Result<(), Error> = connection
            .execute(
                &write.sql,
                params_from_iter(arguments(&write, &target.columns)),
            )
            .map(|_| ())
            .map_err(message);
        // A trigger or conflict clause can end the whole transaction, not just the statement.
        if outcome.is_err() && connection.is_autocommit() {
            return outcome;
        }
        batches.settle(range, outcome);
    }

    Ok(())
}
