use crate::Error;
use crate::engines::string_literal;
use aws_sdk_dynamodb::primitives::Blob;
use aws_sdk_dynamodb::types::AttributeValue;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::value::RawValue;
use std::collections::HashMap;

pub type Item = HashMap<String, AttributeValue>;

const STRUCTURED: [&str; 5] = ["M", "L", "SS", "NS", "BS"];

pub fn type_name(value: &AttributeValue) -> &'static str {
    match value {
        AttributeValue::B(_) => "B",
        AttributeValue::Bool(_) => "BOOL",
        AttributeValue::Bs(_) => "BS",
        AttributeValue::L(_) => "L",
        AttributeValue::M(_) => "M",
        AttributeValue::N(_) => "N",
        AttributeValue::Ns(_) => "NS",
        AttributeValue::Null(_) => "NULL",
        AttributeValue::S(_) => "S",
        AttributeValue::Ss(_) => "SS",
        _ => "unknown",
    }
}

pub fn types(items: &[Item], name: &str) -> Vec<&'static str> {
    let mut types: Vec<&str> = Vec::new();
    for value in items.iter().filter_map(|item| item.get(name)) {
        let r#type: &str = type_name(value);
        if !types.contains(&r#type) {
            types.push(r#type);
        }
    }

    types
}

pub fn kind(types: &[&str]) -> &'static str {
    let set: Vec<&str> = types
        .iter()
        .copied()
        .filter(|name| *name != "NULL")
        .collect();
    if set.iter().any(|name| STRUCTURED.contains(name)) {
        return "json";
    }

    match set.as_slice() {
        ["N"] => "decimal",
        ["BOOL"] => "boolean",
        _ => "text",
    }
}

pub fn cell(value: &AttributeValue) -> Option<String> {
    match value {
        AttributeValue::S(text) => Some(text.clone()),
        AttributeValue::N(number) => Some(number.clone()),
        AttributeValue::Bool(flag) => Some(flag.to_string()),
        AttributeValue::Null(_) => None,
        AttributeValue::B(blob) => Some(encode(blob)),
        value => Some(json(value)),
    }
}

pub fn json(value: &AttributeValue) -> String {
    match value {
        AttributeValue::S(text) => quoted(text),
        AttributeValue::N(number) => number.clone(),
        AttributeValue::Bool(flag) => flag.to_string(),
        AttributeValue::B(blob) => quoted(&encode(blob)),
        AttributeValue::Ss(items) => list(items.iter().map(|item| quoted(item))),
        AttributeValue::Ns(items) => list(items.iter().cloned()),
        AttributeValue::Bs(items) => list(items.iter().map(|item| quoted(&encode(item)))),
        AttributeValue::L(items) => list(items.iter().map(json)),
        AttributeValue::M(map) => map_text(map, quoted, json),
        _ => "null".to_string(),
    }
}

pub fn literal(value: &AttributeValue) -> String {
    match value {
        AttributeValue::S(text) => string_literal(text),
        AttributeValue::N(number) => number.clone(),
        AttributeValue::Bool(flag) => flag.to_string(),
        AttributeValue::B(blob) => string_literal(&encode(blob)),
        AttributeValue::Ss(items) => set(items.iter().map(|item| string_literal(item))),
        AttributeValue::Ns(items) => set(items.iter().cloned()),
        AttributeValue::Bs(items) => set(items.iter().map(|item| string_literal(&encode(item)))),
        AttributeValue::L(items) => list(items.iter().map(literal)),
        AttributeValue::M(map) => map_text(map, string_literal, literal),
        _ => "NULL".to_string(),
    }
}

pub fn parse(text: &str, r#type: Option<&str>) -> Result<AttributeValue, Error> {
    match r#type.unwrap_or("S") {
        "N" => number(text).map(AttributeValue::N),
        "BOOL" => match text.trim().to_ascii_lowercase().as_str() {
            "true" => Ok(AttributeValue::Bool(true)),
            "false" => Ok(AttributeValue::Bool(false)),
            _ => Err(format!("Not a boolean: {}", text).into()),
        },
        "B" => decode(text).map(AttributeValue::B),
        "M" => match structured(text)? {
            value @ AttributeValue::M(_) => Ok(value),
            _ => Err("Expected a JSON object".into()),
        },
        "L" => match structured(text)? {
            value @ AttributeValue::L(_) => Ok(value),
            _ => Err("Expected a JSON array".into()),
        },
        r#type @ ("SS" | "NS" | "BS") => parse_set(text, r#type),
        _ => Ok(AttributeValue::S(text.to_string())),
    }
}

pub fn infer(text: &str) -> AttributeValue {
    match structured(text) {
        Ok(
            value @ (AttributeValue::Bool(_)
            | AttributeValue::L(_)
            | AttributeValue::M(_)
            | AttributeValue::N(_)),
        ) => value,
        _ => AttributeValue::S(text.to_string()),
    }
}

pub fn structured(text: &str) -> Result<AttributeValue, Error> {
    let raw: Box<RawValue> =
        serde_json::from_str(text).map_err(|err| format!("Invalid JSON: {}", err))?;

    from_raw(&raw)
}

fn from_raw(raw: &RawValue) -> Result<AttributeValue, Error> {
    let text: &str = raw.get().trim();
    match text.as_bytes().first() {
        Some(b'{') => {
            let fields: HashMap<String, Box<RawValue>> = serde_json::from_str(text)?;
            let mut map: Item = HashMap::new();
            for (name, value) in fields {
                map.insert(name, from_raw(&value)?);
            }

            Ok(AttributeValue::M(map))
        }
        Some(b'[') => {
            let items: Vec<Box<RawValue>> = serde_json::from_str(text)?;
            let values: Vec<AttributeValue> = items
                .iter()
                .map(|item| from_raw(item))
                .collect::<Result<Vec<AttributeValue>, Error>>()?;

            Ok(AttributeValue::L(values))
        }
        Some(b'"') => Ok(AttributeValue::S(serde_json::from_str::<String>(text)?)),
        Some(b't') => Ok(AttributeValue::Bool(true)),
        Some(b'f') => Ok(AttributeValue::Bool(false)),
        Some(b'n') => Ok(AttributeValue::Null(true)),
        _ => Ok(AttributeValue::N(text.to_string())),
    }
}

fn parse_set(text: &str, r#type: &str) -> Result<AttributeValue, Error> {
    let items: Vec<AttributeValue> = match structured(text)? {
        AttributeValue::L(items) if !items.is_empty() => items,
        AttributeValue::L(_) => return Err("A DynamoDB set can't be empty".into()),
        _ => return Err("Expected a JSON array".into()),
    };
    let strings: Vec<String> = items
        .into_iter()
        .map(|item| match (r#type, item) {
            ("NS", AttributeValue::N(number)) => Ok(number),
            ("SS" | "BS", AttributeValue::S(text)) => Ok(text),
            _ => Err(format!("{} holds only {}", r#type, element(r#type)).into()),
        })
        .collect::<Result<Vec<String>, Error>>()?;

    match r#type {
        "SS" => Ok(AttributeValue::Ss(strings)),
        "NS" => Ok(AttributeValue::Ns(strings)),
        _ => strings
            .iter()
            .map(|text| decode(text))
            .collect::<Result<Vec<Blob>, Error>>()
            .map(AttributeValue::Bs),
    }
}

fn element(r#type: &str) -> &'static str {
    match r#type {
        "NS" => "numbers",
        "BS" => "base64 strings",
        _ => "strings",
    }
}

fn number(text: &str) -> Result<String, Error> {
    let trimmed: &str = text.trim();
    let valid: bool = trimmed
        .chars()
        .all(|character| character.is_ascii_digit() || "+-.eE".contains(character))
        && trimmed.parse::<f64>().is_ok_and(f64::is_finite);
    if !valid {
        return Err(format!("Not a number: {}", text).into());
    }

    Ok(trimmed.to_string())
}

fn decode(text: &str) -> Result<Blob, Error> {
    STANDARD
        .decode(text.trim())
        .map(Blob::new)
        .map_err(|_| format!("Not base64: {}", text).into())
}

fn encode(blob: &Blob) -> String {
    STANDARD.encode(blob.as_ref())
}

fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn list(items: impl Iterator<Item = String>) -> String {
    format!("[{}]", items.collect::<Vec<String>>().join(", "))
}

fn set(items: impl Iterator<Item = String>) -> String {
    format!("<<{}>>", items.collect::<Vec<String>>().join(", "))
}

fn map_text(map: &Item, key: fn(&str) -> String, value: fn(&AttributeValue) -> String) -> String {
    let mut names: Vec<&String> = map.keys().collect();
    names.sort();
    let fields: Vec<String> = names
        .into_iter()
        .map(|name| format!("{}: {}", key(name), value(&map[name])))
        .collect();

    format!("{{{}}}", fields.join(", "))
}
