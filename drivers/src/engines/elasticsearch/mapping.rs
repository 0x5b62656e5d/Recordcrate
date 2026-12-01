use serde_json::{Map, Value};

const FLOAT_TYPES: [&str; 4] = ["double", "float", "half_float", "scaled_float"];
const INTEGER_TYPES: [&str; 5] = ["byte", "integer", "long", "short", "unsigned_long"];
const JSON_TYPES: [&str; 11] = [
    "dense_vector",
    "flat_object",
    "flattened",
    "geo_point",
    "geo_shape",
    "knn_vector",
    "nested",
    "object",
    "point",
    "shape",
    "sparse_vector",
];
const TEXT_TYPES: [&str; 3] = ["match_only_text", "search_as_you_type", "text"];
const TIMESTAMP_TYPES: [&str; 2] = ["date", "date_nanos"];
const UNSOURCED_TYPES: [&str; 1] = ["alias"];

#[derive(Clone)]
pub struct Field {
    pub detail: Option<String>,
    pub name: String,
    pub sort: Option<String>,
    pub r#type: String,
}

pub struct Mapping {
    pub fields: Vec<Field>,
    pub indices: Vec<String>,
    pub raw: Value,
}

impl Mapping {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|field| field.name == name)
    }

    pub fn covers(&self, key: &str) -> bool {
        let prefix: String = format!("{}.", key);

        self.fields
            .iter()
            .any(|field| field.name == key || field.name.starts_with(&prefix))
    }

    pub fn is_index(&self, object: &str) -> bool {
        self.indices.len() == 1 && self.indices[0] == object
    }
}

pub fn parse(body: &Value) -> Mapping {
    let mut fields: Vec<Field> = Vec::new();
    let mut indices: Vec<String> = Vec::new();
    let mut raw: Value = Value::Null;
    if let Some(found) = body.as_object() {
        for (index, definition) in found {
            indices.push(index.clone());
            let mappings: &Value = &definition["mappings"];
            if raw.is_null() {
                raw = mappings.clone();
            }
            if let Some(properties) = mappings["properties"].as_object() {
                flatten(properties, "", &mut fields);
            }
        }
    }

    Mapping {
        fields,
        indices,
        raw,
    }
}

fn flatten(properties: &Map<String, Value>, prefix: &str, fields: &mut Vec<Field>) {
    for (name, definition) in properties {
        let path: String = format!("{}{}", prefix, name);
        let r#type: &str = match definition["type"].as_str() {
            Some(r#type) => r#type,
            None => "object",
        };
        if UNSOURCED_TYPES.contains(&r#type) {
            continue;
        }
        if let ("object", Some(inner)) = (r#type, definition["properties"].as_object()) {
            flatten(inner, &format!("{}.", path), fields);

            continue;
        }
        if fields.iter().any(|field| field.name == path) {
            continue;
        }

        fields.push(Field {
            detail: detail(definition),
            name: path.clone(),
            sort: sortable(&path, r#type, definition),
            r#type: r#type.to_string(),
        });
    }
}

fn sortable(path: &str, r#type: &str, definition: &Value) -> Option<String> {
    if JSON_TYPES.contains(&r#type) {
        return None;
    }
    if !TEXT_TYPES.contains(&r#type) {
        return Some(path.to_string());
    }

    definition["fields"].as_object().and_then(|subfields| {
        subfields
            .iter()
            .find(|(_, subfield)| subfield["type"] == "keyword")
            .map(|(name, _)| format!("{}.{}", path, name))
    })
}

fn detail(definition: &Value) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for key in ["analyzer", "search_analyzer", "normalizer", "format"] {
        if let Some(value) = definition[key].as_str() {
            parts.push(format!("{} {}", key.replace('_', " "), value));
        }
    }
    if let Some(subfields) = definition["fields"].as_object() {
        let listed: Vec<String> = subfields
            .iter()
            .map(|(name, subfield)| {
                format!(
                    "{} ({})",
                    name,
                    subfield["type"].as_str().unwrap_or("object")
                )
            })
            .collect();
        parts.push(format!("fields {}", listed.join(", ")));
    }
    for key in ["index", "doc_values", "enabled"] {
        if definition[key] == false {
            parts.push(format!("{} false", key.replace('_', " ")));
        }
    }

    match parts.is_empty() {
        true => None,
        false => Some(parts.join(", ")),
    }
}

pub fn kind(r#type: &str) -> &'static str {
    if INTEGER_TYPES.contains(&r#type) {
        return "integer";
    }
    if FLOAT_TYPES.contains(&r#type) {
        return "float";
    }
    if TIMESTAMP_TYPES.contains(&r#type) {
        return "timestamp";
    }
    if JSON_TYPES.contains(&r#type) {
        return "json";
    }

    match r#type {
        "boolean" => "boolean",
        "keyword" | "constant_keyword" | "wildcard" | "ip" | "binary" | "version" => "text",
        r#type if TEXT_TYPES.contains(&r#type) => "text",
        _ => "other",
    }
}

pub fn lookup(value: &Value, path: &str) -> Option<Value> {
    if let Value::Array(items) = value {
        let found: Vec<Value> = items.iter().filter_map(|item| lookup(item, path)).collect();

        return match found.is_empty() {
            true => None,
            false => Some(Value::Array(found)),
        };
    }

    let object: &Map<String, Value> = value.as_object()?;
    if let Some(found) = object.get(path) {
        return Some(found.clone());
    }
    for (dot, _) in path.match_indices('.') {
        let found: Option<Value> = object
            .get(&path[..dot])
            .and_then(|inner| lookup(inner, &path[dot + 1..]));
        if found.is_some() {
            return found;
        }
    }

    None
}

pub fn cell(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        value => Some(value.to_string()),
    }
}

pub fn typed(r#type: Option<&str>, text: Option<&str>) -> Value {
    let text: &str = match text {
        Some(text) => text,
        None => return Value::Null,
    };
    let parsed: Option<Value> = serde_json::from_str::<Value>(text.trim()).ok();
    let kind: &str = match r#type {
        Some(r#type) => kind(r#type),
        None => "unknown",
    };

    match (kind, parsed) {
        (_, Some(Value::Array(items))) => Value::Array(items),
        ("integer" | "float", Some(Value::Number(number))) => Value::Number(number),
        ("boolean", Some(Value::Bool(flag))) => Value::Bool(flag),
        ("json", Some(parsed)) => parsed,
        ("unknown", Some(parsed)) if !parsed.is_null() => parsed,
        _ => Value::String(text.to_string()),
    }
}

pub fn unflatten(values: Vec<(String, Value)>) -> Value {
    let mut document: Map<String, Value> = Map::new();
    for (name, value) in values {
        place(&mut document, &name, value);
    }

    Value::Object(document)
}

fn place(document: &mut Map<String, Value>, name: &str, value: Value) {
    let (head, rest): (&str, &str) = match name.split_once('.') {
        Some((head, rest)) if !head.is_empty() && !rest.is_empty() => (head, rest),
        _ => {
            document.insert(name.to_string(), value);

            return;
        }
    };
    let entry: &mut Value = document
        .entry(head.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Value::Object(inner) = entry {
        place(inner, rest, value);
    }
}

pub fn properties(fields: &[(String, String)]) -> Value {
    let mut root: Map<String, Value> = Map::new();
    for (name, r#type) in fields {
        let mut current: &mut Map<String, Value> = &mut root;
        let parts: Vec<&str> = name.split('.').collect();
        for (position, part) in parts.iter().enumerate() {
            if position + 1 == parts.len() {
                current.insert(
                    part.to_string(),
                    serde_json::json!({ "type": r#type.as_str() }),
                );

                break;
            }
            let entry: &mut Value = current
                .entry(part.to_string())
                .or_insert_with(|| serde_json::json!({ "properties": {} }));
            if !entry["properties"].is_object() {
                entry["properties"] = Value::Object(Map::new());
            }
            current = match entry["properties"].as_object_mut() {
                Some(inner) => inner,
                None => break,
            };
        }
    }

    Value::Object(root)
}
