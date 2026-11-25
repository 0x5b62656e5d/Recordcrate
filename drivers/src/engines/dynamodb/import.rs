use super::apply::{Planned, TRANSACTION_LIMIT, Table, insertion, reasons, rejected, request};
use super::{Session, clean, values};
use crate::Error;
use crate::engines::import::{Batches, Imported, Partial};
use crate::engines::required;
use crate::params::Import;
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::operation::execute_transaction::ExecuteTransactionError;
use std::collections::HashMap;
use std::time::Duration;

const BUSY: [&str; 4] = [
    "None",
    "ProvisionedThroughputExceeded",
    "ThrottlingError",
    "TransactionConflict",
];
const MAX_RETRIES: u32 = 6;
const RETRY_WAIT: Duration = Duration::from_millis(250);

pub async fn import(session: &Session, params: &Import) -> Result<Imported, Error> {
    let object: &str = required(&params.object, "object")?;
    let table: Table<'_> = Table::new(session, object).await?;
    let mut planned: Vec<Planned> = Vec::new();
    for (index, row) in params.rows.iter().enumerate() {
        let attributes: HashMap<String, Option<String>> = params
            .columns
            .iter()
            .cloned()
            .zip(row.iter().cloned())
            .collect();
        let plan: Result<Planned, Error> = insertion(&table, &attributes, values::infer);
        planned.push(plan.map_err(|err| format!("Row {}: {}", index + 1, err))?);
    }

    let mut batches: Batches<'_> = Batches::new(&params.rows, TRANSACTION_LIMIT);
    while let Some(range) = batches.take()? {
        if let Err(err) = send(session, &planned[range.clone()]).await? {
            let refused: bool = err.as_service_error().is_some();
            let message: String = match rejected(&err) {
                Some((index, message)) => format!("Row {}: {}", range.start + index + 1, message),
                None => format!("Rows {}–{}: {}", range.start + 1, range.end, clean(err)),
            };

            return Err(match refused {
                true => Partial::known(message, range.start),
                false => Partial::unknown(message),
            });
        }
        batches.settle(range, Ok(()));
    }
    log::info!("Imported {} rows into {}", params.rows.len(), object);

    Ok(Imported::all(params.rows.len()))
}

async fn send(
    session: &Session,
    planned: &[Planned],
) -> Result<Result<(), SdkError<ExecuteTransactionError>>, Error> {
    let mut retries: u32 = 0;
    loop {
        let sent = session
            .client
            .execute_transaction()
            .set_transact_statements(Some(request(planned)?))
            .send()
            .await;
        let err: SdkError<ExecuteTransactionError> = match sent {
            Ok(_) => return Ok(Ok(())),
            Err(err) => err,
        };
        let reasons = reasons(&err);
        let busy: bool = !reasons.is_empty()
            && reasons
                .iter()
                .all(|reason| reason.code().is_some_and(|code| BUSY.contains(&code)));
        if !busy || retries == MAX_RETRIES {
            return Ok(Err(err));
        }
        tokio::time::sleep(RETRY_WAIT * 2_u32.pow(retries)).await;
        retries += 1;
    }
}
