use super::browse::{ID, load};
use super::console::text;
use super::mapping::{self, Mapping};
use super::responses::{failure, reason};
use super::{ELASTICSEARCH_TYPES, Flavor, Http, OPENSEARCH_TYPES, Reply, Session, segment};
use crate::Error;
use crate::engines::structure::{Altered, Definition, Field, Options, Size, alone, named, need};
use crate::engines::{required, unrenderable};
use crate::params::{Alter, Edit, Source};
use reqwest::{Method, StatusCode};
use serde_json::{Map, Value, json};

const GENERATED_SETTINGS: [&str; 8] = [
    "creation_date",
    "history",
    "provided_name",
    "resize",
    "routing",
    "uuid",
    "verified_before_close",
    "version",
];
const BATCH: u64 = 1_000;
const SECTIONS: [&str; 1] = ["columns"];
const UNCHANGEABLE: &str =
    "Elasticsearch can't change or remove a mapped field; only new fields can be added";

pub struct Step {
    pub body: Option<Value>,
    pub method: Method,
    pub path: String,
}

pub async fn structure(session: &Session, object: &str) -> Result<Definition, Error> {
    let http: Http = session.http();
    let mapping: Mapping = load(&http, object).await?;
    let index: bool = mapping.is_index(object);
    let ddl: String = match index {
        true => creation(&http, object).await?,
        false => view(&http, object).await?,
    };
    let settings: Value = match index {
        true => settings(&http, object).await?,
        false => Value::Null,
    };
    let size: Option<Size> = match index {
        true => size(&http, object).await,
        false => None,
    };

    let mut columns: Vec<Field> = vec![Field {
        comment: None,
        default: None,
        name: ID.to_string(),
        nullable: false,
        r#type: ID.to_string(),
    }];
    columns.extend(mapping.fields.iter().map(|field| Field {
        comment: field.detail.clone(),
        default: None,
        name: field.name.clone(),
        nullable: true,
        r#type: field.r#type.clone(),
    }));
    let types: &[&str] = match session.flavor {
        Flavor::Elasticsearch => &ELASTICSEARCH_TYPES,
        Flavor::Opensearch => &OPENSEARCH_TYPES,
    };

    Ok(Definition {
        checks: Vec::new(),
        columns,
        comment: summary(&settings),
        ddl,
        foreign_keys: Vec::new(),
        indexes: Vec::new(),
        kind: if index { "table" } else { "view" }.to_string(),
        options: Options {
            actions: Vec::new(),
            comments: false,
            index_methods: Vec::new(),
            sections: SECTIONS.iter().map(|section| section.to_string()).collect(),
            types: types.iter().map(|name| name.to_string()).collect(),
        },
        primary_key: match index {
            true => vec![ID.to_string()],
            false => Vec::new(),
        },
        referenced_by: Vec::new(),
        size,
        triggers: Vec::new(),
    })
}

pub async fn definition(session: &Session, params: &Source) -> Result<String, Error> {
    if params.kind != "view" {
        return Err(unrenderable("Elasticsearch", &params.kind));
    }

    view(&session.http(), &params.object).await
}

pub async fn alter(session: &Session, params: &Alter) -> Result<Altered, Error> {
    let object: &str = required(&params.object, "object")?;
    alone(&params.changes)?;
    let http: Http = session.http();
    let steps: Vec<Step> = plan(&http, object, &params.changes).await?;
    let statements: Vec<String> = steps
        .iter()
        .map(|step| text(step.method.as_str(), &step.path, step.body.as_ref()))
        .collect();
    if params.preview {
        return Ok(Altered { statements });
    }

    for (position, step) in steps.iter().enumerate() {
        let reply: Result<Value, Error> = http
            .json(step.method.clone(), &step.path, step.body.as_ref())
            .await;
        let failure: Option<String> = match &reply {
            Ok(reply) => failures(reply),
            Err(err) => Some(err.to_string()),
        };
        let message: String = match failure {
            Some(message) => message,
            None => continue,
        };
        if position == 0 {
            return Err(reply.err().unwrap_or_else(|| message.into()));
        }

        return Err(format!(
            "{} ({} already ran)",
            message,
            statements[..position]
                .iter()
                .filter_map(|statement| statement.lines().next())
                .collect::<Vec<&str>>()
                .join(", ")
        )
        .into());
    }
    log::info!("Altered {} with {} requests", object, steps.len());

    Ok(Altered { statements })
}

async fn plan(http: &Http, object: &str, changes: &[Edit]) -> Result<Vec<Step>, Error> {
    let index: String = segment(object);
    let first: &Edit = &changes[0];
    match first.op.as_str() {
        "create_table" => {
            let columns: Vec<Field> = match &first.columns {
                Some(columns) => serde_json::from_value(columns.clone())?,
                None => Vec::new(),
            };
            let mut fields: Vec<(String, String)> = Vec::new();
            for column in columns.iter().filter(|column| column.name != ID) {
                fields.push((column.name.clone(), checked(column)?));
            }

            return Ok(vec![Step {
                body: Some(json!({ "mappings": { "properties": mapping::properties(&fields) } })),
                method: Method::PUT,
                path: format!("/{}", index),
            }]);
        }
        "drop_table" => {
            return Ok(vec![Step {
                body: None,
                method: Method::DELETE,
                path: format!("/{}", index),
            }]);
        }
        "truncate_table" => {
            return Ok(vec![Step {
                body: Some(json!({ "query": { "match_all": {} } })),
                method: Method::POST,
                path: format!(
                    "/{}/_delete_by_query?refresh=true&conflicts=proceed&scroll_size={}",
                    index,
                    batch(&settings(http, object).await?["index"])
                ),
            }]);
        }
        "rename_table" => {
            return Err(
                "Elasticsearch can't rename an index; copy it and drop the original instead".into(),
            );
        }
        "copy_table" => {
            let name: &str = named(&first.name, "name")?;
            let index: Value = settings(http, object).await?["index"].clone();
            let batch: u64 = batch(&index);
            let mut body: Value = json!({
                "mappings": load(http, object).await?.raw,
                "settings": { "index": index },
            });
            if body["mappings"].is_null() {
                body["mappings"] = json!({});
            }
            let mut steps: Vec<Step> = vec![Step {
                body: Some(body),
                method: Method::PUT,
                path: format!("/{}", segment(name)),
            }];
            if first.data {
                steps.push(Step {
                    body: Some(json!({
                        "source": { "index": object, "size": batch },
                        "dest": { "index": name },
                    })),
                    method: Method::POST,
                    path: "/_reindex?refresh=true".to_string(),
                });
            }

            return Ok(steps);
        }
        _ => {}
    }

    let mut fields: Vec<(String, String)> = Vec::new();
    for (position, change) in changes.iter().enumerate() {
        let field: Result<(String, String), Error> = match change.op.as_str() {
            "add_column" => need(&change.column, "column").and_then(|column| {
                if column.name.starts_with('_') {
                    return Err(format!("{} is reserved for Elasticsearch", column.name).into());
                }

                Ok((column.name.clone(), checked(column)?))
            }),
            _ => Err(UNCHANGEABLE.into()),
        };
        fields.push(field.map_err(|err| format!("Change {}: {}", position + 1, err))?);
    }

    Ok(vec![Step {
        body: Some(json!({ "properties": mapping::properties(&fields) })),
        method: Method::PUT,
        path: format!("/{}/_mapping", index),
    }])
}

fn checked(column: &Field) -> Result<String, Error> {
    if column
        .default
        .as_deref()
        .is_some_and(|default| !default.is_empty())
    {
        return Err("Elasticsearch fields have no defaults".into());
    }
    let r#type: &str = column.r#type.trim();
    let valid: bool = !r#type.is_empty()
        && r#type
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !valid {
        return Err(format!("Invalid field type: {}", column.r#type).into());
    }

    Ok(r#type.to_string())
}

fn failures(reply: &Value) -> Option<String> {
    let failures: &Vec<Value> = reply["failures"].as_array()?;
    let first: &Value = failures.first()?;
    let cause: String = reason(&first["cause"]).unwrap_or_else(|| first.to_string());

    Some(format!("{} documents failed: {}", failures.len(), cause))
}

async fn creation(http: &Http, object: &str) -> Result<String, Error> {
    let path: String = format!("/{}", segment(object));
    let reply: Value = http.json(Method::GET, &path, None).await?;
    let definition: &Value = reply
        .as_object()
        .and_then(|indices| indices.values().next())
        .ok_or_else(|| format!("No such index: {}", object))?;
    let mut body: Map<String, Value> = Map::new();
    if definition["aliases"]
        .as_object()
        .is_some_and(|aliases| !aliases.is_empty())
    {
        body.insert("aliases".to_string(), definition["aliases"].clone());
    }
    body.insert("mappings".to_string(), definition["mappings"].clone());
    body.insert(
        "settings".to_string(),
        json!({ "index": cleaned(&definition["settings"]["index"]) }),
    );

    Ok(text("PUT", &path, Some(&Value::Object(body))))
}

async fn view(http: &Http, object: &str) -> Result<String, Error> {
    let path: String = format!("/_alias/{}", segment(object));
    let reply: Reply = http.send(Method::GET, &path, None, None).await?;
    if reply.status.is_success() {
        let aliases: Value = serde_json::from_slice(&reply.body)?;
        let mut actions: Vec<Value> = Vec::new();
        for (index, entry) in aliases.as_object().into_iter().flatten() {
            let mut add: Map<String, Value> = Map::new();
            add.insert("index".to_string(), Value::String(index.clone()));
            add.insert("alias".to_string(), Value::String(object.to_string()));
            if let Some(options) = entry["aliases"][object].as_object() {
                add.extend(options.clone());
            }
            actions.push(json!({ "add": add }));
        }

        return Ok(text(
            "POST",
            "/_aliases",
            Some(&json!({ "actions": actions })),
        ));
    }
    if reply.status != StatusCode::NOT_FOUND {
        return Err(failure(reply.status, &reply.body));
    }

    let path: String = format!("/_data_stream/{}", segment(object));
    let reply: Value = http.json(Method::GET, &path, None).await?;
    let stream: &Value = reply["data_streams"]
        .as_array()
        .and_then(|streams| streams.first())
        .ok_or_else(|| format!("No such alias or data stream: {}", object))?;
    let template: &str = stream["template"].as_str().unwrap_or("unknown");

    Ok(format!(
        "# Needs the index template {}\n{}",
        template,
        text("PUT", &path, None)
    ))
}

async fn settings(http: &Http, object: &str) -> Result<Value, Error> {
    let path: String = format!("/{}/_settings", segment(object));
    let reply: Value = http.json(Method::GET, &path, None).await?;
    let settings: Value = reply
        .as_object()
        .and_then(|indices| indices.values().next())
        .map(|index| index["settings"].clone())
        .unwrap_or(Value::Null);

    Ok(json!({ "index": cleaned(&settings["index"]) }))
}

async fn size(http: &Http, object: &str) -> Option<Size> {
    let path: String = format!("/{}/_stats/store", segment(object));
    let reply: Value = match http.json(Method::GET, &path, None).await {
        Ok(reply) => reply,
        Err(err) => {
            log::info!("Could not read the size of {}: {}", object, err);

            return None;
        }
    };
    let bytes: i64 = reply["_all"]["primaries"]["store"]["size_in_bytes"].as_i64()?;

    Some(Size {
        data: bytes,
        indexes: 0,
        total: bytes,
    })
}

fn batch(index: &Value) -> u64 {
    let window: u64 = match &index["max_result_window"] {
        Value::String(window) => window.parse::<u64>().unwrap_or(BATCH),
        _ => BATCH,
    };

    window.min(BATCH)
}

pub fn cleaned(settings: &Value) -> Value {
    match settings.as_object() {
        Some(settings) => Value::Object(
            settings
                .iter()
                .filter(|(key, _)| !GENERATED_SETTINGS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        None => json!({}),
    }
}

pub fn summary(settings: &Value) -> Option<String> {
    let index: &Value = &settings["index"];
    let shards: &str = index["number_of_shards"].as_str()?;
    let replicas: &str = index["number_of_replicas"].as_str().unwrap_or("0");
    let mut parts: Vec<String> = vec![
        format!(
            "{} {}",
            shards,
            if shards == "1" { "shard" } else { "shards" }
        ),
        format!(
            "{} {}",
            replicas,
            if replicas == "1" {
                "replica"
            } else {
                "replicas"
            }
        ),
    ];
    if let Some(interval) = index["refresh_interval"].as_str() {
        parts.push(format!("refresh every {}", interval));
    }
    if index["analysis"].is_object() {
        parts.push("custom analysis".to_string());
    }

    Some(parts.join(", "))
}
