use super::apply::{DIALECT, bind, writable};
use super::execute::{execute, transactions};
use super::{Connection, describe_error, infos, quote, relation};
use crate::Error;
use crate::engines::changes::Write;
use crate::engines::import::{self, Batches, Imported, Partial};
use crate::engines::{Column, required};
use crate::params::{Finish, Import};
use futures_util::StreamExt;
use tiberius::{Query, QueryStream};

pub const BEGIN: &str = "BEGIN TRANSACTION";
const MAX_PARAMETERS: usize = 2_000;
const MAX_ROWS: usize = 1_000;
const ROLLBACK: &str = "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION";

pub async fn run(
    client: &mut Connection,
    params: &Import,
    finish: Option<Finish>,
) -> Result<Imported, Error> {
    if finish == Some(Finish::Rollback) {
        execute(client, ROLLBACK).await?;

        return Ok(Imported::all(0));
    }

    if let Err(err) = load(client, params).await {
        if let Err(rollback) = execute(client, ROLLBACK).await {
            log::warn!("Could not roll back an import: {}", rollback);
        }

        return Err(err);
    }
    if finish == Some(Finish::Commit) {
        execute(client, "COMMIT TRANSACTION")
            .await
            .map_err(uncommitted)?;
    }
    log::info!("Imported {} rows", params.rows.len());

    Ok(Imported::all(params.rows.len()))
}

// Only an answer from the server says the transaction is gone.
fn uncommitted(err: Error) -> Error {
    match err.downcast_ref::<tiberius::error::Error>() {
        Some(tiberius::error::Error::Server(_)) => err,
        _ => Partial::unknown(err.to_string()),
    }
}

async fn load(client: &mut Connection, params: &Import) -> Result<(), Error> {
    if params.columns.is_empty() {
        return Ok(());
    }

    let schema: &str = required(&params.schema, "schema")?;
    let object: &str = required(&params.object, "object")?;
    let id: i32 = relation(client, schema, object).await?.id;
    let columns: Vec<Column> = writable(&infos(client, id).await?);
    let positions: Vec<usize> = import::positions(&columns, &params.columns)?;
    let table: String = format!("{}.{}", quote(schema), quote(object));

    let most: usize = (MAX_PARAMETERS / positions.len()).min(MAX_ROWS);
    let mut batches: Batches<'_> = Batches::new(&params.rows, most);
    while let Some(range) = batches.take()? {
        let rows: &[Vec<Option<String>>] = &params.rows[range.clone()];
        let write: Write = import::insert(&table, &columns, &positions, rows, &DIALECT);
        execute(client, "SAVE TRANSACTION recordcrate").await?;
        let outcome: Result<(), Error> = match insert(client, &write, &columns).await {
            Ok(()) => Ok(()),
            Err(err) => match err.downcast::<tiberius::error::Error>() {
                Ok(err) if !matches!(*err, tiberius::error::Error::Server(_)) => return Err(err),
                Ok(err) => Err(describe_error(*err).into()),
                Err(err) => Err(err),
            },
        };
        if outcome.is_err() {
            // A failed conversion ends the transaction; a new one is only there to find its row,
            // and the caller rolls it back.
            match transactions(client).await? {
                0 => execute(client, BEGIN).await?,
                _ => execute(client, "ROLLBACK TRANSACTION recordcrate").await?,
            }
        }
        batches.settle(range, outcome);
    }

    Ok(())
}

async fn insert(client: &mut Connection, write: &Write, columns: &[Column]) -> Result<(), Error> {
    let mut query: Query<'_> = Query::new(write.sql.as_str());
    bind(&mut query, write, columns)?;
    let mut stream: QueryStream<'_> = query.query(client).await?;
    while let Some(item) = stream.next().await {
        item?;
    }

    Ok(())
}
