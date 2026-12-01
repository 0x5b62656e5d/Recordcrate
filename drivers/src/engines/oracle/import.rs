use super::values::{self, Bind};
use super::{Table, db_error, table};
use crate::Error;
use crate::engines::import::{self, Batches, Imported, Partial};
use crate::engines::{Column, quote, reconnect};
use crate::params::{Finish, Import};
use oracledb::{Connection, ToDbValue};
use std::ops::Range;

const MOST_ROWS: usize = 5_000;
const SAVEPOINT: &str = "RC_IMPORT";

enum Slot {
    Bytes(Option<Vec<u8>>),
    Flag(Option<bool>),
    Text(Option<String>),
}

impl Slot {
    fn value(&self) -> &dyn ToDbValue {
        match self {
            Slot::Bytes(bytes) => bytes,
            Slot::Flag(flag) => flag,
            Slot::Text(text) => text,
        }
    }
}

// Each range is one array insert; a failed range is rolled back to its savepoint and halved until
// the failing row is found, then the whole call is rolled back.
pub fn run(
    connection: &Connection,
    params: &Import,
    finish: Option<Finish>,
) -> Result<Imported, Error> {
    if finish == Some(Finish::Rollback) {
        connection.rollback().map_err(db_error)?;

        return Ok(Imported::all(0));
    }

    let inserted: Result<usize, Error> = insert(connection, params);
    let inserted: usize = match inserted {
        Ok(inserted) => inserted,
        Err(err) => {
            if let Err(rollback) = connection.rollback() {
                log::warn!("Could not roll back the import: {}", rollback);
            }

            return Err(err);
        }
    };
    let committed: Result<(), oracledb::Error> = match finish {
        Some(Finish::Commit) => connection.commit(),
        _ => Ok(()),
    };
    if let Err(err) = committed {
        let err: Error = db_error(err);
        if reconnect::is_lost(&err) {
            return Err(Partial::unknown(err.to_string()));
        }

        return Err(err);
    }

    Ok(Imported::all(inserted))
}

fn insert(connection: &Connection, params: &Import) -> Result<usize, Error> {
    if params.rows.is_empty() {
        return Ok(0);
    }

    let schema: &str = params.schema.as_deref().ok_or("Missing schema")?;
    let object: &str = params.object.as_deref().ok_or("Missing object")?;
    let found: Table = table(connection, schema, object, false)?;
    let positions: Vec<usize> = import::positions(&found.columns, &params.columns)?;
    let names: Vec<String> = positions
        .iter()
        .map(|position| quote(&found.columns[*position].name))
        .collect();
    let placeholders: Vec<String> = (1..=positions.len())
        .map(|position| format!(":{}", position))
        .collect();
    let sql: String = format!(
        "INSERT INTO {}.{} ({}) VALUES ({})",
        quote(schema),
        quote(object),
        names.join(", "),
        placeholders.join(", ")
    );

    let mut batches: Batches<'_> = Batches::new(&params.rows, MOST_ROWS);
    while let Some(range) = batches.take()? {
        let outcome: Result<(), Error> = batch(
            connection,
            &sql,
            &found.columns,
            &positions,
            params,
            range.clone(),
        );
        let outcome: Result<(), Error> = match outcome {
            Err(err) if reconnect::is_lost(&err) => return Err(reconnect::plain(err)),
            Err(err) => {
                connection
                    .execute(&format!("ROLLBACK TO SAVEPOINT {}", SAVEPOINT), &[])
                    .map_err(db_error)?;

                Err(err)
            }
            Ok(()) => Ok(()),
        };
        batches.settle(range, outcome);
    }

    Ok(params.rows.len())
}

fn batch(
    connection: &Connection,
    sql: &str,
    columns: &[Column],
    positions: &[usize],
    params: &Import,
    range: Range<usize>,
) -> Result<(), Error> {
    let slots: Vec<Vec<Slot>> = params.rows[range]
        .iter()
        .map(|row| {
            positions
                .iter()
                .zip(row)
                .map(|(position, value)| slot(value, &columns[*position]))
                .collect::<Result<Vec<Slot>, Error>>()
        })
        .collect::<Result<Vec<Vec<Slot>>, Error>>()?;
    let values: Vec<Vec<&dyn ToDbValue>> = slots
        .iter()
        .map(|row| row.iter().map(Slot::value).collect())
        .collect();
    let rows: Vec<&[&dyn ToDbValue]> = values.iter().map(Vec::as_slice).collect();

    connection
        .execute(&format!("SAVEPOINT {}", SAVEPOINT), &[])
        .map_err(db_error)?;
    connection
        .execute_batch(sql, rows.as_slice())
        .map_err(db_error)?;

    Ok(())
}

fn slot(value: &Option<String>, column: &Column) -> Result<Slot, Error> {
    let bound: Option<Bind> = match value {
        Some(value) => Some(values::bind(value, column)?),
        None => None,
    };

    Ok(match (column.kind.as_str(), bound) {
        (_, Some(Bind::Bytes(bytes))) => Slot::Bytes(Some(bytes)),
        (_, Some(Bind::Flag(flag))) => Slot::Flag(Some(flag)),
        (_, Some(Bind::Text(text))) => Slot::Text(Some(text)),
        ("bytes", None) => Slot::Bytes(None),
        ("boolean", None) => Slot::Flag(None),
        (_, None) => Slot::Text(None),
    })
}
