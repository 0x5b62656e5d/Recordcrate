use crate::Error;
use crate::engines::quote;
use crate::params::Edit;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const WHOLE_TABLE_OPS: [&str; 5] = [
    "create_table",
    "drop_table",
    "truncate_table",
    "rename_table",
    "copy_table",
];
pub const ACTIONS: [&str; 5] = [
    "no action",
    "restrict",
    "cascade",
    "set null",
    "set default",
];
pub const SECTIONS: [&str; 6] = [
    "columns",
    "primary_key",
    "indexes",
    "foreign_keys",
    "checks",
    "triggers",
];

#[derive(Serialize)]
pub struct Definition {
    pub checks: Vec<Check>,
    pub columns: Vec<Field>,
    pub comment: Option<String>,
    pub ddl: String,
    pub foreign_keys: Vec<ForeignKey>,
    pub indexes: Vec<Index>,
    pub kind: String,
    pub options: Options,
    pub primary_key: Vec<String>,
    pub referenced_by: Vec<Reference>,
    pub size: Option<Size>,
    pub triggers: Vec<Trigger>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Field {
    pub comment: Option<String>,
    pub default: Option<String>,
    pub name: String,
    pub nullable: bool,
    pub r#type: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Index {
    pub columns: Vec<String>,
    pub condition: Option<String>,
    pub method: Option<String>,
    pub name: String,
    #[serde(default)]
    pub primary: bool,
    pub unique: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ForeignKey {
    pub columns: Vec<String>,
    pub name: String,
    pub on_delete: String,
    pub on_update: String,
    pub references: Target,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Target {
    pub columns: Vec<String>,
    pub schema: Option<String>,
    pub table: String,
}

#[derive(Serialize)]
pub struct Reference {
    pub columns: Vec<String>,
    pub name: String,
    pub on_delete: String,
    pub on_update: String,
    pub references: Vec<String>,
    pub schema: Option<String>,
    pub table: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Check {
    pub expression: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct Trigger {
    pub definition: String,
    pub enabled: bool,
    pub events: Vec<String>,
    pub name: String,
    pub timing: String,
}

#[derive(Serialize)]
pub struct Size {
    pub data: i64,
    pub indexes: i64,
    pub total: i64,
}

#[derive(Serialize)]
pub struct Options {
    pub actions: Vec<String>,
    pub comments: bool,
    pub index_methods: Vec<String>,
    pub sections: Vec<String>,
    pub types: Vec<String>,
}

#[derive(Serialize)]
pub struct Altered {
    pub statements: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Quoted,
    Symbol,
    Text,
    Word,
}

#[derive(Clone, Copy)]
pub struct Token {
    pub end: usize,
    pub kind: Kind,
    pub start: usize,
}

impl Token {
    pub fn text<'a>(&self, sql: &'a str) -> &'a str {
        &sql[self.start..self.end]
    }

    pub fn is(&self, sql: &str, word: &str) -> bool {
        self.kind == Kind::Word && self.text(sql).eq_ignore_ascii_case(word)
    }

    pub fn symbol(&self, sql: &str, symbol: char) -> bool {
        self.kind == Kind::Symbol && self.text(sql).starts_with(symbol)
    }

    pub fn identifier(&self, sql: &str) -> Option<String> {
        let text: &str = self.text(sql);
        match self.kind {
            Kind::Word => Some(text.to_string()),
            Kind::Quoted if text.len() >= 2 => {
                let quote: &str = &text[..1];
                let inner: &str = &text[1..text.len() - 1];
                match quote {
                    "[" => Some(inner.to_string()),
                    _ => Some(inner.replace(&quote.repeat(2), quote)),
                }
            }
            _ => None,
        }
    }
}

pub fn options(types: Vec<String>, index_methods: Vec<String>, comments: bool) -> Options {
    Options {
        actions: ACTIONS.iter().map(|action| action.to_string()).collect(),
        comments,
        index_methods,
        sections: SECTIONS.iter().map(|section| section.to_string()).collect(),
        types,
    }
}

pub fn alone(changes: &[Edit]) -> Result<(), Error> {
    if changes.is_empty() {
        return Err("No changes".into());
    }
    let whole: Option<&Edit> = changes
        .iter()
        .find(|change| WHOLE_TABLE_OPS.contains(&change.op.as_str()));
    match whole {
        Some(change) if changes.len() > 1 => {
            Err(format!("{} must be the only change", change.op).into())
        }
        _ => Ok(()),
    }
}

pub fn numbered<T>(number: usize, result: Result<T, Error>) -> Result<T, Error> {
    result.map_err(|err| format!("Change {}: {}", number, err).into())
}

pub fn label(changes: &[usize]) -> String {
    let numbers: Vec<String> = changes.iter().map(|number| number.to_string()).collect();
    if numbers.len() == 1 {
        return format!("Change {}", numbers[0]);
    }

    format!("Changes {}", numbers.join(", "))
}

pub fn need<'a, T>(value: &'a Option<T>, name: &str) -> Result<&'a T, Error> {
    value
        .as_ref()
        .ok_or_else(|| format!("Missing {}", name).into())
}

pub fn named<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str, Error> {
    given(value.as_deref().unwrap_or_default(), name)
}

pub fn given<'a>(value: &'a str, name: &str) -> Result<&'a str, Error> {
    if value.trim().is_empty() {
        return Err(format!("Missing {}", name).into());
    }

    Ok(value)
}

pub fn list<T: DeserializeOwned>(value: &Option<Value>, name: &str) -> Result<Vec<T>, Error> {
    let value: &Value = need(value, name)?;

    serde_json::from_value(value.clone()).map_err(|err| format!("Invalid {}: {}", name, err).into())
}

pub fn check_type(r#type: &str) -> Result<(), Error> {
    let allowed = |character: char| character.is_alphanumeric() || " _.\"[](),".contains(character);
    if r#type.trim().is_empty() {
        return Err("Missing type".into());
    }
    if !r#type.chars().all(allowed) {
        return Err(format!("Invalid type: {}", r#type).into());
    }

    Ok(())
}

pub fn action(action: &str) -> Result<String, Error> {
    let lower: String = action.trim().to_lowercase();
    if !ACTIONS.contains(&lower.as_str()) {
        return Err(format!("Invalid action: {}", action).into());
    }

    Ok(lower.to_uppercase())
}

pub fn columns(names: &[String]) -> String {
    names
        .iter()
        .map(|name| quote(name))
        .collect::<Vec<String>>()
        .join(", ")
}

pub fn filled(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.trim().is_empty())
}

pub fn has(names: &[String], name: &str) -> bool {
    names.iter().any(|candidate| candidate == name)
}

pub fn existing(names: &[String], name: &str, what: &str) -> Result<(), Error> {
    if !has(names, name) {
        return Err(format!("No such {}: {}", what, name).into());
    }

    Ok(())
}

pub fn unused(names: &[String], name: &str, what: &str) -> Result<(), Error> {
    if has(names, name) {
        return Err(format!("The {} {} already exists", what, name).into());
    }

    Ok(())
}

pub fn replacing(sql: &str, clause: &str) -> String {
    let tokens: Vec<Token> = tokens(sql);
    let create: &Token = match tokens.first() {
        Some(token) if token.is(sql, "CREATE") => token,
        _ => return sql.to_string(),
    };
    if tokens.get(1).is_some_and(|token| token.is(sql, "OR")) {
        return sql.to_string();
    }

    format!(
        "{} {} {}",
        &sql[..create.end],
        clause,
        sql[create.end..].trim_start()
    )
}

pub fn tokens(sql: &str) -> Vec<Token> {
    let bytes: &[u8] = sql.as_bytes();
    let mut tokens: Vec<Token> = Vec::new();
    let mut index: usize = 0;
    while index < bytes.len() {
        let byte: u8 = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;

            continue;
        }
        if bytes[index..].starts_with(b"--") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }

            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            index = match sql[index + 2..].find("*/") {
                Some(offset) => index + 2 + offset + 2,
                None => bytes.len(),
            };

            continue;
        }

        let (kind, end): (Kind, usize) = match byte {
            b'\'' => (Kind::Text, quoted(bytes, index, b'\'')),
            b'"' | b'`' => (Kind::Quoted, quoted(bytes, index, byte)),
            b'[' => (Kind::Quoted, quoted(bytes, index, b']')),
            _ if is_word(byte) => {
                let mut end: usize = index;
                while end < bytes.len() && is_word(bytes[end]) {
                    end += 1;
                }

                (Kind::Word, end)
            }
            _ => (Kind::Symbol, index + 1),
        };
        tokens.push(Token {
            end,
            kind,
            start: index,
        });
        index = end;
    }

    tokens
}

pub fn closing(sql: &str, tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth: usize = 0;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.symbol(sql, '(') {
            depth += 1;
        } else if token.symbol(sql, ')') {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index);
            }
        }
    }

    None
}

pub fn parenthesized<'a>(sql: &'a str, tokens: &[Token], open: usize) -> Option<(&'a str, usize)> {
    let close: usize = closing(sql, tokens, open)?;

    Some((sql[tokens[open].end..tokens[close].start].trim(), close))
}

pub fn split(sql: &str) -> Vec<&str> {
    let tokens: Vec<Token> = tokens(sql);
    let mut parts: Vec<&str> = Vec::new();
    let mut depth: usize = 0;
    let mut start: usize = 0;
    for token in &tokens {
        if token.symbol(sql, '(') {
            depth += 1;
        } else if token.symbol(sql, ')') {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && token.symbol(sql, ',') {
            parts.push(sql[start..token.start].trim());
            start = token.end;
        }
    }
    parts.push(sql[start..].trim());

    parts.into_iter().filter(|part| !part.is_empty()).collect()
}

fn quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut index: usize = start + 1;
    while index < bytes.len() {
        if bytes[index] == quote {
            if quote != b']' && bytes.get(index + 1) == Some(&quote) {
                index += 2;

                continue;
            }

            return index + 1;
        }
        index += 1;
    }

    bytes.len()
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}
