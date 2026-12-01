use super::browse::{ID, load};
use super::console::lines_of;
use super::mapping::{self, Mapping};
use super::responses::reason;
use super::{Http, Session};
use crate::Error;
use crate::engines::import::{Imported, Partial};
use crate::engines::structure::label;
use crate::engines::{Applied, required};
use crate::params::{Apply, Change, Import};
use serde_json::{Value, json};

const BULK: &str = "/_bulk?refresh=wait_for";
const DEFAULTS: &str = "Elasticsearch fields have no defaults; only a new _id can be generated";
const MAX_BULK_BYTES: usize = 10 << 20;
const READ_ONLY_OBJECT: &str =
    "Aliases and data streams can't be edited here; open one of their indices instead";

pub async fn apply(session: &Session, params: &Apply) -> Result<Applied, Error> {
    let object: &str = required(&params.object, "object")?;
    let http: Http = session.http();
    let mapping: Mapping = load(&http, object).await?;
    if !mapping.is_index(object) {
        return Err(READ_ONLY_OBJECT.into());
    }

    let mut lines: Vec<Value> = Vec::new();
    for (index, change) in params.changes.iter().enumerate() {
        let planned: Vec<Value> = plan(object, change, &mapping)
            .map_err(|err| format!("Change {}: {}", index + 1, err))?;
        lines.extend(planned);
    }
    let statements: Vec<String> = vec![format!("POST {}\n{}", BULK, lines_of(&lines).trim_end())];
    if params.preview {
        return Ok(Applied {
            affected: None,
            statements,
        });
    }

    let reply: Value = http.bulk(BULK, lines_of(&lines)).await?;
    let mut applied: Vec<usize> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for (index, item) in reply["items"].as_array().into_iter().flatten().enumerate() {
        let result: &Value = match item.as_object().and_then(|item| item.values().next()) {
            Some(result) => result,
            None => continue,
        };
        let status: u64 = result["status"].as_u64().unwrap_or_default();
        if (200..300).contains(&status) {
            applied.push(index + 1);

            continue;
        }
        let message: String = match (status, result["result"].as_str()) {
            (404, Some("not_found")) | (404, None) => "matched no document".to_string(),
            _ => reason(&result["error"]).unwrap_or_else(|| format!("status {}", status)),
        };
        failed.push(format!("Change {}: {}", index + 1, message));
    }
    if failed.is_empty() {
        log::info!("Applied {} changes to {}", applied.len(), object);

        return Ok(Applied {
            affected: Some(applied.len() as u64),
            statements,
        });
    }

    let message: String = failed.join("; ");
    if applied.is_empty() {
        return Err(message.into());
    }

    Err(format!("{} ({} applied)", message, label(&applied).to_lowercase()).into())
}

fn plan(object: &str, change: &Change, mapping: &Mapping) -> Result<Vec<Value>, Error> {
    let generated: bool = change.defaults.iter().any(|name| name == ID);
    if change.defaults.iter().any(|name| name != ID) || (generated && change.op != "insert") {
        return Err(DEFAULTS.into());
    }

    match change.op.as_str() {
        "insert" => {
            let id: Option<&str> = match generated {
                true => None,
                false => change
                    .values
                    .get(ID)
                    .and_then(Option::as_deref)
                    .filter(|id| !id.is_empty()),
            };
            let document: Value = source(
                change.values.iter().filter(|(name, _)| name.as_str() != ID),
                mapping,
            );
            let action: Value = match id {
                Some(id) => json!({ "create": { "_index": object, "_id": id } }),
                None => json!({ "index": { "_index": object } }),
            };

            Ok(vec![action, document])
        }
        "update" => {
            let id: &str = matched(change)?;
            if change.values.contains_key(ID) {
                return Err("_id can't be changed".into());
            }
            let document: Value = source(change.values.iter(), mapping);

            Ok(vec![
                json!({ "update": { "_index": object, "_id": id } }),
                json!({ "doc": document }),
            ])
        }
        "delete" => {
            let id: &str = matched(change)?;

            Ok(vec![json!({ "delete": { "_index": object, "_id": id } })])
        }
        op => Err(format!("Unknown change: {}", op).into()),
    }
}

fn matched(change: &Change) -> Result<&str, Error> {
    change
        .r#match
        .as_ref()
        .and_then(|matched| matched.get(ID))
        .and_then(Option::as_deref)
        .ok_or_else(|| "A document is matched by its _id".into())
}

fn source<'a>(
    values: impl Iterator<Item = (&'a String, &'a Option<String>)>,
    mapping: &Mapping,
) -> Value {
    let typed: Vec<(String, Value)> = values
        .map(|(name, value)| {
            let r#type: Option<&str> = mapping.field(name).map(|field| field.r#type.as_str());

            (name.clone(), mapping::typed(r#type, value.as_deref()))
        })
        .collect();

    mapping::unflatten(typed)
}

pub async fn import(session: &Session, params: &Import) -> Result<Imported, Error> {
    let object: &str = required(&params.object, "object")?;
    let http: Http = session.http();
    let mapping: Mapping = load(&http, object).await?;
    if !mapping.is_index(object) {
        return Err(READ_ONLY_OBJECT.into());
    }

    let id: Option<usize> = params.columns.iter().position(|name| name == ID);
    let mut inserted: u64 = 0;
    let mut start: usize = 0;
    while start < params.rows.len() {
        let mut lines: Vec<Value> = Vec::new();
        let mut bytes: usize = 0;
        let mut end: usize = start;
        while end < params.rows.len() && (end == start || bytes < MAX_BULK_BYTES) {
            let row: &Vec<Option<String>> = &params.rows[end];
            let key: Option<&str> = id
                .and_then(|position| row[position].as_deref())
                .filter(|key| !key.is_empty());
            let values: Vec<(&String, &Option<String>)> = params
                .columns
                .iter()
                .zip(row)
                .filter(|(name, _)| name.as_str() != ID)
                .collect();
            let document: Value = source(values.into_iter(), &mapping);
            let action: Value = match key {
                Some(key) => json!({ "create": { "_index": object, "_id": key } }),
                None => json!({ "index": { "_index": object } }),
            };
            bytes += action.to_string().len() + document.to_string().len();
            lines.push(action);
            lines.push(document);
            end += 1;
        }

        let reply: Value = match http.bulk(BULK, lines_of(&lines)).await {
            Ok(reply) => reply,
            Err(err) if inserted == 0 => return Err(err),
            Err(err) => {
                return Err(Partial::unknown(format!(
                    "Rows {}–{}: {}",
                    start + 1,
                    end,
                    err
                )));
            }
        };
        let mut first: Option<String> = None;
        for (offset, item) in reply["items"].as_array().into_iter().flatten().enumerate() {
            let result: &Value = match item.as_object().and_then(|item| item.values().next()) {
                Some(result) => result,
                None => continue,
            };
            let status: u64 = result["status"].as_u64().unwrap_or_default();
            if (200..300).contains(&status) {
                inserted += 1;
            } else if first.is_none() {
                let message: String =
                    reason(&result["error"]).unwrap_or_else(|| format!("status {}", status));
                first = Some(format!("Row {}: {}", start + offset + 1, message));
            }
        }
        if let Some(message) = first {
            if inserted == 0 {
                return Err(message.into());
            }

            return Err(Partial::known(message, inserted as usize));
        }
        start = end;
    }
    log::info!("Imported {} documents into {}", inserted, object);

    Ok(Imported {
        error: None,
        inserted: Some(inserted),
    })
}
