use super::literal;
use crate::Error;
use crate::engines::{hex, unhex};
use bson::spec::BinarySubtype;
use bson::{Binary, Bson, DateTime, Decimal128, Document, oid::ObjectId};
use serde_json::Value;
use std::str::FromStr;

const NUMBERS: [&str; 4] = ["int", "long", "double", "decimal"];
const SAFE_INTEGER: f64 = 9_007_199_254_740_992.0;

pub fn type_name(value: &Bson) -> &'static str {
    match value {
        Bson::Double(_) => "double",
        Bson::String(_) => "string",
        Bson::Array(_) => "array",
        Bson::Document(_) => "object",
        Bson::Boolean(_) => "bool",
        Bson::Null => "null",
        Bson::RegularExpression(_) => "regex",
        Bson::JavaScriptCode(_) => "javascript",
        Bson::JavaScriptCodeWithScope(_) => "javascriptWithScope",
        Bson::Int32(_) => "int",
        Bson::Int64(_) => "long",
        Bson::Timestamp(_) => "timestamp",
        Bson::Binary(_) => "binData",
        Bson::ObjectId(_) => "objectId",
        Bson::DateTime(_) => "date",
        Bson::Symbol(_) => "symbol",
        Bson::Decimal128(_) => "decimal",
        Bson::Undefined => "undefined",
        Bson::MaxKey => "maxKey",
        Bson::MinKey => "minKey",
        Bson::DbPointer(_) => "dbPointer",
    }
}

pub fn types<'a>(documents: &[Document], name: &str) -> Vec<&'a str> {
    let mut seen: Vec<&'a str> = Vec::new();
    for value in documents.iter().filter_map(|document| document.get(name)) {
        let name: &str = type_name(value);
        if !matches!(value, Bson::Null | Bson::Undefined) && !seen.contains(&name) {
            seen.push(name);
        }
    }

    seen
}

pub fn described(types: &[&str]) -> String {
    match types.is_empty() {
        true => "null".to_string(),
        false => types.join(" | "),
    }
}

pub fn kind(types: &[&str]) -> &'static str {
    if !types.is_empty() && types.iter().all(|name| NUMBERS.contains(name)) {
        if types.contains(&"decimal") {
            return "decimal";
        }
        if types.contains(&"double") {
            return "float";
        }

        return "integer";
    }
    if types
        .iter()
        .any(|name| *name == "object" || *name == "array")
    {
        return "json";
    }

    match types {
        ["string"] | ["objectId"] | ["symbol"] => "text",
        ["bool"] => "boolean",
        ["date"] => "timestamp",
        ["binData"] => "bytes",
        [] => "text",
        [_] => "other",
        _ => "text",
    }
}

pub fn cell(value: &Bson) -> Option<String> {
    match value {
        Bson::Null | Bson::Undefined => None,
        Bson::String(text) | Bson::Symbol(text) | Bson::JavaScriptCode(text) => Some(text.clone()),
        Bson::Int32(number) => Some(number.to_string()),
        Bson::Int64(number) => Some(number.to_string()),
        Bson::Double(number) => Some(number.to_string()),
        Bson::Decimal128(number) => Some(number.to_string()),
        Bson::Boolean(flag) => Some(flag.to_string()),
        Bson::ObjectId(id) => Some(id.to_hex()),
        Bson::DateTime(date) => Some(stamp(*date).unwrap_or_else(|| json(value))),
        Bson::Binary(binary) => Some(hex(&binary.bytes)),
        value => Some(json(value)),
    }
}

pub fn json(value: &Bson) -> String {
    value.clone().into_relaxed_extjson().to_string()
}

fn stamp(date: DateTime) -> Option<String> {
    let text: String = date.try_to_rfc3339_string().ok()?;

    Some(text.replacen('T', " ", 1).replace('Z', "+00:00"))
}

pub fn date(text: &str) -> Result<DateTime, Error> {
    let mut normalized: String = text.trim().replacen(' ', "T", 1);
    if normalized.len() == 10 {
        normalized.push_str("T00:00:00");
    }
    let time: usize = normalized.find('T').unwrap_or(normalized.len());
    match normalized[time..].rfind(['+', '-']) {
        Some(offset) => {
            let zone: String = normalized[time + offset + 1..].to_string();
            if zone.len() == 2 {
                normalized.push_str(":00");
            } else if zone.len() == 4 && !zone.contains(':') {
                normalized.insert(normalized.len() - 2, ':');
            }
        }
        None if !normalized.ends_with(['Z', 'z']) => normalized.push('Z'),
        None => {}
    }

    DateTime::parse_rfc3339_str(&normalized).map_err(|_| format!("Invalid date: {}", text).into())
}

pub fn parse(text: &str, r#type: Option<&str>) -> Result<Bson, Error> {
    let trimmed: &str = text.trim();
    let invalid = |name: &str| -> Error { format!("Invalid {}: {}", name, text).into() };
    let value: Bson = match r#type {
        Some("string") => Bson::String(text.to_string()),
        Some("int") => Bson::Int32(trimmed.parse().map_err(|_| invalid("int"))?),
        Some("long") => Bson::Int64(trimmed.parse().map_err(|_| invalid("long"))?),
        Some("double") => Bson::Double(trimmed.parse().map_err(|_| invalid("double"))?),
        Some("decimal") => {
            Bson::Decimal128(Decimal128::from_str(trimmed).map_err(|_| invalid("decimal"))?)
        }
        Some("bool") => match trimmed.to_ascii_lowercase().as_str() {
            "true" => Bson::Boolean(true),
            "false" => Bson::Boolean(false),
            _ => return Err(invalid("bool")),
        },
        Some("date") => Bson::DateTime(date(trimmed)?),
        Some("objectId") => {
            Bson::ObjectId(ObjectId::parse_str(trimmed).map_err(|_| invalid("objectId"))?)
        }
        Some("binData") => Bson::Binary(Binary {
            bytes: unhex(trimmed).ok_or_else(|| invalid("binData"))?,
            subtype: BinarySubtype::Generic,
        }),
        Some("null") | None => guess(text),
        Some(_) => structured(trimmed)?,
    };

    Ok(value)
}

pub fn guess(text: &str) -> Bson {
    match literal::value(text) {
        Ok(value) => value,
        Err(_) => Bson::String(text.to_string()),
    }
}

pub fn infer(text: &str) -> Bson {
    let value: Option<Bson> = match serde_json::from_str::<Value>(text) {
        Ok(Value::Bool(flag)) => Some(Bson::Boolean(flag)),
        Ok(Value::Number(_)) => literal::value(text).ok(),
        Ok(value @ (Value::Array(_) | Value::Object(_))) => Bson::try_from(value).ok(),
        _ => None,
    };

    value.unwrap_or_else(|| Bson::String(text.to_string()))
}

pub fn structured(text: &str) -> Result<Bson, Error> {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => Bson::try_from(value).map_err(|err| format!("Invalid JSON: {}", err).into()),
        Err(_) => literal::value(text),
    }
}

pub fn shell(value: &Bson) -> String {
    match value {
        Bson::Document(document) => object(document),
        Bson::Array(items) => {
            let items: Vec<String> = items.iter().map(shell).collect();

            format!("[{}]", items.join(", "))
        }
        Bson::String(text) => string(text),
        Bson::Int32(number) => number.to_string(),
        Bson::Int64(number) => format!("NumberLong({})", number),
        Bson::Double(number) if number.is_nan() => "NaN".to_string(),
        Bson::Double(number) if number.is_infinite() && *number > 0.0 => "Infinity".to_string(),
        Bson::Double(number) if number.is_infinite() => "-Infinity".to_string(),
        Bson::Double(number) if number.fract() == 0.0 && number.abs() < SAFE_INTEGER => {
            format!("{:.1}", number)
        }
        Bson::Double(number) => number.to_string(),
        Bson::Decimal128(number) => format!("NumberDecimal({})", string(&number.to_string())),
        Bson::Boolean(flag) => flag.to_string(),
        Bson::Null | Bson::Undefined => "null".to_string(),
        Bson::ObjectId(id) => format!("ObjectId({})", string(&id.to_hex())),
        Bson::DateTime(date) => match date.try_to_rfc3339_string() {
            Ok(text) => format!("ISODate({})", string(&text)),
            Err(_) => json(value),
        },
        Bson::RegularExpression(regex) => format!("/{}/{}", regex.pattern, regex.options),
        value => json(value),
    }
}

pub fn object(document: &Document) -> String {
    if document.is_empty() {
        return "{}".to_string();
    }

    let fields: Vec<String> = document
        .iter()
        .map(|(name, value)| format!("{}: {}", key(name), shell(value)))
        .collect();

    format!("{{ {} }}", fields.join(", "))
}

pub fn key(name: &str) -> String {
    let bare: bool = name.starts_with(|character: char| !character.is_ascii_digit())
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '$'
        });
    match bare {
        true => name.to_string(),
        false => string(name),
    }
}

pub fn string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}
