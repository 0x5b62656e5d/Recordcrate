use crate::Error;
use crate::engines::structure::{Check, Field, ForeignKey, Index};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Deserialize)]
pub struct Connect {
    pub database: Option<String>,
    pub engine: String,
    pub fields: Option<HashMap<String, String>>,
    pub host: Option<String>,
    pub options: Option<HashMap<String, String>>,
    pub password: Option<String>,
    pub path: Option<String>,
    pub port: Option<u16>,
    #[serde(default)]
    pub read_only: bool,
    pub tls: Option<Tls>,
    pub user: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Tls {
    pub ca_file: Option<String>,
    pub cert_file: Option<String>,
    pub key_file: Option<String>,
    pub mode: String,
    pub server_name: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Schemas {
    pub database: String,
}

#[derive(Clone, Deserialize)]
pub struct Objects {
    pub database: String,
    pub schema: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Source {
    pub database: String,
    pub kind: String,
    pub object: String,
    pub schema: Option<String>,
    pub signature: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Browse {
    pub database: String,
    pub filter: Option<String>,
    pub limit: u32,
    pub object: Option<String>,
    pub page: Option<String>,
    pub schema: Option<String>,
    pub sort: Option<Vec<Sort>>,
}

#[derive(Clone, Deserialize)]
pub struct Sort {
    pub column: String,
    pub descending: bool,
}

#[derive(Clone, Deserialize)]
pub struct Apply {
    pub changes: Vec<Change>,
    pub database: String,
    pub object: Option<String>,
    #[serde(default)]
    pub preview: bool,
    pub schema: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Change {
    #[serde(default)]
    pub defaults: Vec<String>,
    pub r#match: Option<HashMap<String, Option<String>>>,
    pub op: String,
    #[serde(default)]
    pub values: HashMap<String, Option<String>>,
}

#[derive(Clone, Deserialize)]
pub struct Execute {
    pub database: String,
    #[serde(default)]
    pub keep: bool,
    pub limit: u32,
    pub query_id: String,
    pub session: Option<String>,
    pub statement: String,
}

#[derive(Deserialize)]
pub struct Fetch {
    pub limit: u32,
    pub query_id: String,
}

#[derive(Deserialize)]
pub struct CloseResult {
    pub query_id: String,
}

#[derive(Clone, Deserialize)]
pub struct Explain {
    #[serde(default)]
    pub analyze: bool,
    pub database: String,
    pub query_id: String,
    pub session: Option<String>,
    pub statement: String,
}

#[derive(Clone, Deserialize)]
pub struct Import {
    pub columns: Vec<String>,
    pub database: String,
    pub finish: Option<Finish>,
    pub object: Option<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub schema: Option<String>,
    pub transaction: Option<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Finish {
    Commit,
    Rollback,
}

#[derive(Deserialize)]
pub struct Cancel {
    pub query_id: String,
}

#[derive(Deserialize)]
pub struct EndSession {
    pub session: String,
}

#[derive(Clone, Deserialize)]
pub struct Structure {
    pub database: String,
    pub object: Option<String>,
    pub schema: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Graph {
    pub database: String,
    pub schema: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Alter {
    pub changes: Vec<Edit>,
    pub database: String,
    pub object: Option<String>,
    #[serde(default)]
    pub preview: bool,
    pub schema: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Edit {
    pub check: Option<Check>,
    pub column: Option<Field>,
    pub columns: Option<Value>,
    pub comment: Option<String>,
    #[serde(default)]
    pub data: bool,
    pub default: Option<String>,
    pub foreign_key: Option<ForeignKey>,
    pub index: Option<Index>,
    pub name: Option<String>,
    pub nullable: Option<bool>,
    pub op: String,
    pub primary_key: Option<Vec<String>>,
    pub rename: Option<String>,
    pub r#type: Option<String>,
}

pub fn parse<T: DeserializeOwned>(params: Option<Value>) -> Result<T, Error> {
    let value: Value = params.unwrap_or(Value::Null);

    serde_json::from_value(value).map_err(|err| format!("Invalid params: {}", err).into())
}
