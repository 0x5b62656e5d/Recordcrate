use super::{DIALECT, Flavor, columns, db_error, relation};
use crate::Error;
use crate::engines::changes::Write;
use crate::engines::import::{self, Batches, Imported, Partial};
use crate::engines::{Column, quote, required};
use crate::params::{Finish, Import};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Statement};

const MAX_PARAMETERS: usize = 65_535;

pub async fn run(
    client: &Client,
    flavor: Flavor,
    params: &Import,
    finish: Option<Finish>,
) -> Result<Imported, Error> {
    if finish == Some(Finish::Rollback) {
        client.batch_execute("ROLLBACK").await.map_err(db_error)?;

        return Ok(Imported::all(0));
    }

    if let Err(err) = load(client, flavor, params).await {
        if let Err(rollback) = client.batch_execute("ROLLBACK").await {
            log::warn!("Could not roll back an import: {}", rollback);
        }

        return Err(err);
    }
    if finish == Some(Finish::Commit) {
        client.batch_execute("COMMIT").await.map_err(uncommitted)?;
    }
    log::info!("Imported {} rows", params.rows.len());

    Ok(Imported::all(params.rows.len()))
}

// Only an answer from the server says the transaction is gone.
fn uncommitted(err: tokio_postgres::Error) -> Error {
    match err.as_db_error() {
        Some(_) => db_error(err),
        None => Partial::unknown(db_error(err).to_string()),
    }
}

async fn load(client: &Client, flavor: Flavor, params: &Import) -> Result<(), Error> {
    if params.columns.is_empty() {
        return Ok(());
    }

    let schema: &str = required(&params.schema, "schema")?;
    let object: &str = required(&params.object, "object")?;
    let oid: u32 = relation(client, schema, object).await?.get(0);
    let columns: Vec<Column> = columns(client, flavor, oid, true).await?;
    let positions: Vec<usize> = import::positions(&columns, &params.columns)?;
    let table: String = format!("{}.{}", quote(schema), quote(object));

    let mut batches: Batches<'_> = Batches::new(&params.rows, MAX_PARAMETERS / positions.len());
    while let Some(range) = batches.take()? {
        let rows: &[Vec<Option<String>>] = &params.rows[range.clone()];
        let write: Write = import::insert(&table, &columns, &positions, rows, &DIALECT);
        client
            .batch_execute("SAVEPOINT recordcrate")
            .await
            .map_err(db_error)?;
        let outcome: Result<(), Error> = insert(client, &write).await.map_err(db_error);
        if outcome.is_err()
            && let Err(rollback) = client
                .batch_execute("ROLLBACK TO SAVEPOINT recordcrate")
                .await
        {
            log::warn!("Could not look for the failing row: {}", rollback);

            return outcome;
        }
        batches.settle(range, outcome);
    }

    Ok(())
}

async fn insert(client: &Client, write: &Write) -> Result<(), tokio_postgres::Error> {
    let types: Vec<Type> = vec![Type::TEXT; write.parameters.len()];
    let values: Vec<&(dyn ToSql + Sync)> = write
        .parameters
        .iter()
        .map(|parameter| &parameter.value as &(dyn ToSql + Sync))
        .collect();
    let statement: Statement = client.prepare_typed(&write.sql, &types).await?;
    client.execute(&statement, &values).await?;

    Ok(())
}
