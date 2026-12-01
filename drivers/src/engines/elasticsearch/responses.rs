use super::mapping::cell;
use crate::Error;
use crate::engines::Column;
use reqwest::StatusCode;
use serde_json::{Map, Value};
use std::collections::HashSet;

const BUCKET_KEYS: [&str; 6] = ["key", "key_as_string", "doc_count", "from", "to", "meta"];
const RESPONSE: &str = "response";
const WRITTEN: [&str; 3] = ["created", "deleted", "updated"];

pub type Record = Vec<(String, Value)>;

pub struct Shaped {
    pub affected: Option<u64>,
    pub columns: Vec<Column>,
    pub cursor: Option<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

pub fn shape(head: bool, status: StatusCode, body: &[u8]) -> Result<Shaped, Error> {
    if head {
        return Ok(table(vec![vec![(
            "status".to_string(),
            Value::String(status.to_string()),
        )]]));
    }

    let json: Value = match serde_json::from_slice::<Value>(body) {
        Ok(json) => json,
        Err(_) if !status.is_success() => return Err(failure(status, body)),
        Err(_) => {
            let text: String = String::from_utf8_lossy(body).into_owned();

            return Ok(Shaped {
                affected: None,
                columns: vec![column(RESPONSE, "text", "text")],
                cursor: None,
                rows: vec![vec![Some(text)]],
            });
        }
    };
    if !status.is_success() && json.get("error").is_some() {
        return Err(failure(status, body));
    }

    Ok(shaped(&json))
}

pub fn shaped(json: &Value) -> Shaped {
    if let Some(sql) = sql(json) {
        return sql;
    }

    let hits: Option<&Vec<Value>> = json["hits"]["hits"].as_array();
    let aggregations: Option<&Map<String, Value>> = json["aggregations"].as_object();
    match (hits, aggregations) {
        (Some(hits), Some(aggregations)) if hits.is_empty() => {
            return table(buckets(aggregations, Vec::new()));
        }
        (Some(hits), _) => return documents(hits),
        _ => {}
    }

    if let Some(docs) = json["docs"].as_array() {
        let found: Vec<Value> = docs
            .iter()
            .filter(|doc| doc["found"] == true)
            .cloned()
            .collect();

        return documents(&found);
    }
    if json["found"] == true && json.get("_source").is_some() {
        return documents(std::slice::from_ref(json));
    }
    if json["count"].is_number() && json.get("_shards").is_some() {
        return table(vec![vec![("count".to_string(), json["count"].clone())]]);
    }
    if let (Some(items), true) = (json["items"].as_array(), json["errors"].is_boolean()) {
        return bulk(items);
    }
    if let Some(items) = json.as_array() {
        return table(items.iter().map(listed).collect());
    }

    Shaped {
        affected: written(json),
        columns: vec![column(RESPONSE, "object", "json")],
        cursor: None,
        rows: vec![vec![Some(
            serde_json::to_string_pretty(json).unwrap_or_default(),
        )]],
    }
}

pub fn failure(status: StatusCode, body: &[u8]) -> Error {
    let json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    match reason(&json["error"]) {
        Some(reason) => reason.into(),
        None => {
            let text: String = String::from_utf8_lossy(body).trim().to_string();
            match text.is_empty() || text.len() > 500 {
                true => format!("The server answered {}", status).into(),
                false => format!("The server answered {}: {}", status, text).into(),
            }
        }
    }
}

pub fn reason(error: &Value) -> Option<String> {
    if let Some(text) = error.as_str() {
        return Some(text.to_string());
    }
    let error: &Value = match error["root_cause"]
        .as_array()
        .and_then(|causes| causes.first())
    {
        Some(cause) if cause["reason"].is_string() => cause,
        _ => error,
    };
    let reason: &str = error["reason"].as_str()?;

    Some(match error["type"].as_str() {
        Some(kind) => format!("{}: {}", kind, reason),
        None => reason.to_string(),
    })
}

fn sql(json: &Value) -> Option<Shaped> {
    let declared: &Vec<Value> = json["columns"]
        .as_array()
        .or_else(|| json["schema"].as_array())?;
    let rows: &Vec<Value> = json["rows"]
        .as_array()
        .or_else(|| json["datarows"].as_array())?;
    let columns: Vec<Column> = declared
        .iter()
        .map(|declared| {
            let name: &str = declared["alias"]
                .as_str()
                .or_else(|| declared["name"].as_str())
                .unwrap_or_default();
            let r#type: &str = declared["type"].as_str().unwrap_or("unknown");

            column(name, r#type, sql_kind(r#type))
        })
        .collect();

    Some(Shaped {
        affected: None,
        columns,
        cursor: json["cursor"].as_str().map(str::to_string),
        rows: sql_rows(rows),
    })
}

pub fn sql_rows(rows: &[Value]) -> Vec<Vec<Option<String>>> {
    rows.iter()
        .map(|row| {
            row.as_array()
                .map(|values| values.iter().map(cell).collect())
                .unwrap_or_default()
        })
        .collect()
}

pub fn sql_kind(r#type: &str) -> &'static str {
    match r#type.to_ascii_lowercase().as_str() {
        "long" | "integer" | "short" | "byte" | "unsigned_long" => "integer",
        "double" | "float" | "half_float" | "scaled_float" => "float",
        "boolean" => "boolean",
        "datetime" | "date" | "timestamp" | "date_nanos" => "timestamp",
        "time" => "time",
        "keyword" | "text" | "constant_keyword" | "wildcard" | "string" | "ip" | "version" => {
            "text"
        }
        "object" | "nested" | "geo_point" | "geo_shape" | "shape" | "array" | "struct" => "json",
        _ => "other",
    }
}

fn documents(hits: &[Value]) -> Shaped {
    let indices: HashSet<&str> = hits
        .iter()
        .filter_map(|hit| hit["_index"].as_str())
        .collect();
    let scored: bool = hits.iter().any(|hit| hit["_score"].is_number());
    let records: Vec<Record> = hits
        .iter()
        .map(|hit| {
            let mut record: Record = Vec::new();
            if indices.len() > 1 {
                record.push(("_index".to_string(), hit["_index"].clone()));
            }
            record.push(("_id".to_string(), hit["_id"].clone()));
            if scored {
                record.push(("_score".to_string(), hit["_score"].clone()));
            }
            if let Some(source) = hit["_source"].as_object() {
                flatten(source, "", &mut record);
            }
            if let Some(fields) = hit["fields"].as_object() {
                for (name, value) in fields {
                    if record.iter().any(|(existing, _)| existing == name) {
                        continue;
                    }
                    let value: Value = match value.as_array() {
                        Some(values) if values.len() == 1 => values[0].clone(),
                        _ => value.clone(),
                    };
                    record.push((name.clone(), value));
                }
            }

            record
        })
        .collect();
    let mut shaped: Shaped = table(records);
    if shaped.columns.is_empty() {
        shaped.columns.push(column("_id", "_id", "text"));
    }

    shaped
}

pub fn flatten(object: &Map<String, Value>, prefix: &str, record: &mut Record) {
    for (key, value) in object {
        let name: String = format!("{}{}", prefix, key);
        match value.as_object() {
            Some(inner) if !inner.is_empty() => flatten(inner, &format!("{}.", name), record),
            _ => record.push((name, value.clone())),
        }
    }
}

fn buckets(aggregations: &Map<String, Value>, base: Record) -> Vec<Record> {
    let mut record: Record = base;
    let mut nested: Vec<(&String, &Value)> = Vec::new();
    metrics(aggregations, &mut record, &mut nested);
    if nested.is_empty() {
        return vec![record];
    }

    let mut records: Vec<Record> = Vec::new();
    for (name, aggregation) in nested {
        let listed: Vec<(Option<&String>, &Value)> = match &aggregation["buckets"] {
            Value::Array(buckets) => buckets.iter().map(|bucket| (None, bucket)).collect(),
            Value::Object(buckets) => buckets
                .iter()
                .map(|(key, bucket)| (Some(key), bucket))
                .collect(),
            _ => Vec::new(),
        };
        for (keyed, bucket) in listed {
            let key: Value = match (keyed, bucket.get("key_as_string"), bucket.get("key")) {
                (Some(key), _, _) => Value::String(key.clone()),
                (None, Some(key), _) => key.clone(),
                (None, None, Some(key)) => key.clone(),
                (None, None, None) => Value::Null,
            };
            let mut row: Record = record.clone();
            row.push((name.clone(), key));
            row.push((format!("{}.doc_count", name), bucket["doc_count"].clone()));
            let inner: Map<String, Value> = match bucket.as_object() {
                Some(bucket) => bucket
                    .iter()
                    .filter(|(key, _)| !BUCKET_KEYS.contains(&key.as_str()))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
                None => Map::new(),
            };
            records.extend(buckets(&inner, row));
        }
    }

    records
}

fn metrics<'a>(
    aggregations: &'a Map<String, Value>,
    record: &mut Record,
    nested: &mut Vec<(&'a String, &'a Value)>,
) {
    for (name, aggregation) in aggregations {
        let object: &Map<String, Value> = match aggregation.as_object() {
            Some(object) if name != "meta" => object,
            _ => continue,
        };
        if object.contains_key("buckets") {
            nested.push((name, aggregation));

            continue;
        }
        if let Some(value) = object
            .get("value_as_string")
            .or_else(|| object.get("value"))
        {
            record.push((name.clone(), value.clone()));

            continue;
        }
        if object.contains_key("doc_count") {
            record.push((format!("{}.doc_count", name), object["doc_count"].clone()));
            metrics(object, record, nested);

            continue;
        }
        for (key, value) in object {
            if key == "meta" {
                continue;
            }
            match value.as_object() {
                Some(values) if values.values().all(|value| !value.is_object()) => {
                    for (inner, value) in values {
                        record.push((format!("{}.{}.{}", name, key, inner), value.clone()));
                    }
                }
                _ => record.push((format!("{}.{}", name, key), value.clone())),
            }
        }
    }
}

fn bulk(items: &[Value]) -> Shaped {
    let mut affected: u64 = 0;
    let records: Vec<Record> = items
        .iter()
        .filter_map(|item| item.as_object()?.iter().next())
        .map(|(action, result)| {
            let status: u64 = result["status"].as_u64().unwrap_or_default();
            if (200..300).contains(&status) {
                affected += 1;
            }

            vec![
                ("action".to_string(), Value::String(action.clone())),
                ("_index".to_string(), result["_index"].clone()),
                ("_id".to_string(), result["_id"].clone()),
                ("status".to_string(), result["status"].clone()),
                ("result".to_string(), result["result"].clone()),
                (
                    "error".to_string(),
                    reason(&result["error"]).map_or(Value::Null, Value::String),
                ),
            ]
        })
        .collect();
    let mut shaped: Shaped = table(records);
    shaped.affected = Some(affected);

    shaped
}

fn listed(item: &Value) -> Record {
    match item.as_object() {
        Some(object) => object
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        None => vec![("value".to_string(), item.clone())],
    }
}

fn written(json: &Value) -> Option<u64> {
    if let Some(result) = json["result"].as_str() {
        return Some(match result {
            "created" | "updated" | "deleted" => 1,
            _ => 0,
        });
    }
    if json.get("total").is_none() || !WRITTEN.iter().any(|key| json.get(*key).is_some()) {
        return None;
    }

    Some(WRITTEN.iter().filter_map(|key| json[*key].as_u64()).sum())
}

pub fn table(records: Vec<Record>) -> Shaped {
    let mut names: Vec<String> = Vec::new();
    for record in &records {
        for (name, _) in record {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    let columns: Vec<Column> = names
        .iter()
        .map(|name| {
            let values: Vec<&Value> = records
                .iter()
                .filter_map(|record| record.iter().find(|(key, _)| key == name))
                .map(|(_, value)| value)
                .collect();
            let (r#type, kind): (String, &str) = inferred(&values);

            column(name, &r#type, kind)
        })
        .collect();
    let rows: Vec<Vec<Option<String>>> = records
        .iter()
        .map(|record| {
            names
                .iter()
                .map(|name| {
                    record
                        .iter()
                        .find(|(key, _)| key == name)
                        .and_then(|(_, value)| cell(value))
                })
                .collect()
        })
        .collect();

    Shaped {
        affected: None,
        columns,
        cursor: None,
        rows,
    }
}

pub fn inferred(values: &[&Value]) -> (String, &'static str) {
    let mut types: Vec<&str> = Vec::new();
    for value in values {
        let name: &str = match value {
            Value::Null => continue,
            Value::Bool(_) => "boolean",
            Value::Number(number) if number.is_f64() => "double",
            Value::Number(_) => "long",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        if !types.contains(&name) {
            types.push(name);
        }
    }
    let kind: &str = match types.as_slice() {
        [] => "text",
        ["long"] => "integer",
        ["double"] | ["long", "double"] | ["double", "long"] => "float",
        ["boolean"] => "boolean",
        ["string"] => "text",
        types
            if types
                .iter()
                .any(|name| *name == "array" || *name == "object") =>
        {
            "json"
        }
        _ => "text",
    };
    let r#type: String = match types.is_empty() {
        true => "null".to_string(),
        false => types.join(" | "),
    };

    (r#type, kind)
}

pub fn column(name: &str, r#type: &str, kind: &str) -> Column {
    Column {
        editing: None,
        kind: kind.to_string(),
        name: name.to_string(),
        r#type: r#type.to_string(),
    }
}
