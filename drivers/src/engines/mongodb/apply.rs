use super::{ID, Session, sample, values};
use crate::Error;
use crate::engines::reconnect;
use crate::engines::structure::label;
use crate::engines::{Applied, required};
use crate::params::{Apply, Change};
use bson::{Bson, Document, doc, oid::ObjectId};
use futures_util::TryStreamExt;
use mongodb::{ClientSession, Collection};
use std::collections::HashMap;

const DEFAULTS: &str = "MongoDB fields have no defaults; only a new _id can be generated";

pub enum Operation {
    Delete(Bson),
    Insert(Document),
    Update(Bson, Document),
}

pub async fn apply(session: &Session, params: &Apply) -> Result<Applied, Error> {
    let object: &str = required(&params.object, "object")?;
    let collection: Collection<Document> = session
        .client()
        .await
        .database(&params.database)
        .collection(object);
    let sampled: Vec<Document> = sample(&collection).await?;
    let fields: Vec<(String, &str)> = types(&sampled);

    let mut operations: Vec<Operation> = Vec::new();
    for (index, change) in params.changes.iter().enumerate() {
        let operation: Result<Operation, Error> = plan(&collection, change, &fields).await;
        operations
            .push(operation.map_err(|err| format!("Change {}: {}", index + 1, super::clean(err)))?);
    }
    let statements: Vec<String> = operations
        .iter()
        .map(|operation| preview(object, operation))
        .collect();
    if params.preview {
        return Ok(Applied {
            affected: None,
            statements,
        });
    }

    let mut client: ClientSession = session.client().await.start_session().await?;
    if session.transactions {
        client.start_transaction().await?;
    }
    let mut applied: Vec<usize> = Vec::new();
    for (index, operation) in operations.iter().enumerate() {
        if let Err(err) = run(&collection, operation, &mut client).await {
            let err: Error = super::clean(err);
            if reconnect::is_lost(&err) && (session.transactions || applied.is_empty()) {
                return Err(err);
            }
            let message: String = format!("Change {}: {}", index + 1, err);
            if session.transactions || applied.is_empty() {
                return Err(message.into());
            }

            return Err(format!(
                "{} ({} already applied)",
                message,
                label(&applied).to_lowercase()
            )
            .into());
        }
        applied.push(index + 1);
    }
    if session.transactions {
        client.commit_transaction().await?;
    }
    log::info!("Applied {} changes to {}", operations.len(), object);

    Ok(Applied {
        affected: Some(operations.len() as u64),
        statements,
    })
}

pub fn types(documents: &[Document]) -> Vec<(String, &'static str)> {
    let mut fields: Vec<(String, &'static str)> = Vec::new();
    for document in documents {
        for (name, value) in document {
            if !matches!(value, Bson::Null) && !fields.iter().any(|(field, _)| field == name) {
                fields.push((name.clone(), values::type_name(value)));
            }
        }
    }

    fields
}

async fn plan(
    collection: &Collection<Document>,
    change: &Change,
    fields: &[(String, &str)],
) -> Result<Operation, Error> {
    let sampled = |name: &str| -> Option<&str> {
        fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, r#type)| *r#type)
    };
    let generated: bool = change.defaults.iter().any(|name| name == ID);
    if change.defaults.iter().any(|name| name != ID) || (generated && change.op != "insert") {
        return Err(DEFAULTS.into());
    }

    match change.op.as_str() {
        "insert" => {
            let mut names: Vec<&String> = change.values.keys().collect();
            names.sort_by_key(|name| {
                let position: Option<usize> = fields.iter().position(|(field, _)| field == *name);
                (*name != ID, position.is_none(), position, name.to_string())
            });
            let mut document: Document = Document::new();
            for name in names {
                let value: Bson = match &change.values[name] {
                    Some(text) => values::parse(text, sampled(name))?,
                    None => Bson::Null,
                };
                document.insert(name.clone(), value);
            }

            Ok(Operation::Insert(document))
        }
        "update" => {
            let original: Document = find(collection, change).await?;
            if change.values.contains_key(ID) {
                return Err("_id can't be changed".into());
            }
            if change.values.is_empty() {
                return Err("Nothing to update".into());
            }
            let mut names: Vec<&String> = change.values.keys().collect();
            names.sort_by_key(|name| {
                original
                    .keys()
                    .position(|key| key == *name)
                    .unwrap_or(usize::MAX)
            });
            let mut set: Document = Document::new();
            for name in names {
                let current: Option<&str> = original
                    .get(name)
                    .filter(|value| !matches!(value, Bson::Null))
                    .map(values::type_name);
                let value: Bson = match &change.values[name] {
                    Some(text) => values::parse(text, current.or_else(|| sampled(name)))?,
                    None => Bson::Null,
                };
                set.insert(name.clone(), value);
            }

            Ok(Operation::Update(
                original.get(ID).cloned().unwrap_or(Bson::Null),
                set,
            ))
        }
        "delete" => {
            let original: Document = find(collection, change).await?;

            Ok(Operation::Delete(
                original.get(ID).cloned().unwrap_or(Bson::Null),
            ))
        }
        op => Err(format!("Unknown op: {}", op).into()),
    }
}

async fn find(collection: &Collection<Document>, change: &Change) -> Result<Document, Error> {
    let matched: &HashMap<String, Option<String>> = match &change.r#match {
        Some(matched) => matched,
        None => return Err("Missing match".into()),
    };
    let text: &str = match matched.get(ID) {
        Some(Some(text)) => text,
        _ => return Err("Missing _id".into()),
    };

    let mut found: Vec<Document> = collection
        .find(doc! { ID: { "$in": candidates(text) } })
        .limit(2)
        .await?
        .try_collect()
        .await?;
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!("No document has _id {}", text).into()),
        count => Err(format!("{} documents match _id {}", count, text).into()),
    }
}

fn candidates(text: &str) -> Vec<Bson> {
    let mut candidates: Vec<Bson> = vec![Bson::String(text.to_string())];
    if let Ok(id) = ObjectId::parse_str(text) {
        candidates.push(Bson::ObjectId(id));
    }
    if let Ok(number) = text.parse::<i64>() {
        candidates.push(Bson::Int64(number));
    } else if let Ok(number) = text.parse::<f64>() {
        candidates.push(Bson::Double(number));
    }
    let structured: Option<Bson> = match text.starts_with(['{', '[']) {
        true => values::structured(text).ok(),
        false => None,
    };
    candidates.extend(structured);

    candidates
}

async fn run(
    collection: &Collection<Document>,
    operation: &Operation,
    client: &mut ClientSession,
) -> Result<(), Error> {
    let hit: u64 = match operation {
        Operation::Insert(document) => {
            collection
                .insert_one(document)
                .session(&mut *client)
                .await?;
            1
        }
        Operation::Update(id, set) => {
            collection
                .update_one(doc! { ID: id.clone() }, doc! { "$set": set.clone() })
                .session(&mut *client)
                .await?
                .matched_count
        }
        Operation::Delete(id) => {
            collection
                .delete_one(doc! { ID: id.clone() })
                .session(&mut *client)
                .await?
                .deleted_count
        }
    };
    if hit == 0 {
        return Err("The document no longer exists".into());
    }

    Ok(())
}

fn preview(object: &str, operation: &Operation) -> String {
    let target: String = target(object);
    match operation {
        Operation::Insert(document) => {
            format!("{}.insertOne({})", target, values::object(document))
        }
        Operation::Update(id, set) => format!(
            "{}.updateOne({}, {})",
            target,
            values::object(&doc! { ID: id.clone() }),
            values::object(&doc! { "$set": set.clone() })
        ),
        Operation::Delete(id) => format!(
            "{}.deleteOne({})",
            target,
            values::object(&doc! { ID: id.clone() })
        ),
    }
}

pub fn target(object: &str) -> String {
    match values::key(object) == object && !object.starts_with('$') {
        true => format!("db.{}", object),
        false => format!("db.getCollection({})", values::string(object)),
    }
}
