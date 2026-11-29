use super::apply::types;
use super::{ID, Session, info, sample, values};
use crate::Error;
use crate::engines::import::{Imported, Partial};
use crate::engines::required;
use crate::params::Import;
use bson::{Bson, Document};
use mongodb::error::{ErrorKind, UNKNOWN_TRANSACTION_COMMIT_RESULT};
use mongodb::{ClientSession, Collection, Database};

pub async fn import(session: &Session, params: &Import) -> Result<Imported, Error> {
    let object: &str = required(&params.object, "object")?;
    let database: Database = session.client().await.database(&params.database);
    info(&database, object).await?;
    let collection: Collection<Document> = database.collection(object);
    let fields: Vec<(String, &str)> = types(&sample(&collection).await?);

    let mut documents: Vec<Document> = Vec::new();
    for (index, row) in params.rows.iter().enumerate() {
        documents.push(
            document(&params.columns, row, &fields)
                .map_err(|err| format!("Row {}: {}", index + 1, err))?,
        );
    }
    if documents.is_empty() {
        return Ok(Imported::all(0));
    }

    let mut client: ClientSession = session.client().await.start_session().await?;
    if session.transactions {
        client.start_transaction().await?;
    }
    if let Err(err) = collection
        .insert_many(&documents)
        .session(&mut client)
        .await
    {
        return Err(failed(err, session.transactions));
    }
    if session.transactions {
        client.commit_transaction().await.map_err(uncommitted)?;
    }
    log::info!("Imported {} rows into {}", documents.len(), object);

    Ok(Imported::all(documents.len()))
}

fn document(
    columns: &[String],
    row: &[Option<String>],
    fields: &[(String, &str)],
) -> Result<Document, Error> {
    let mut document: Document = Document::new();
    for (name, text) in columns.iter().zip(row) {
        let sampled: Option<&str> = fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, r#type)| *r#type);
        let value: Bson = match (text, sampled) {
            (Some(text), Some(_)) => {
                values::parse(text, sampled).map_err(|err| format!("{}: {}", name, err))?
            }
            (Some(text), None) => values::infer(text),
            (None, _) if name == ID => continue,
            (None, _) => Bson::Null,
        };
        document.insert(name.clone(), value);
    }

    Ok(document)
}

fn failed(err: mongodb::error::Error, undone: bool) -> Error {
    let row: Option<usize> = match err.kind.as_ref() {
        ErrorKind::InsertMany(failure) => failure
            .write_errors
            .as_ref()
            .and_then(|errors| errors.first())
            .map(|error| error.index + 1),
        _ => None,
    };
    let message: String = super::clean(err.into()).to_string();

    match row {
        Some(row) if undone => format!("Row {}: {}", row, message).into(),
        Some(row) => Partial::known(format!("Row {}: {}", row, message), row - 1),
        None if undone => message.into(),
        None => Partial::unknown(message),
    }
}

fn uncommitted(err: mongodb::error::Error) -> Error {
    let unknown: bool = err.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT);
    let message: String = super::clean(err.into()).to_string();

    match unknown {
        true => Partial::unknown(message),
        false => message.into(),
    }
}
