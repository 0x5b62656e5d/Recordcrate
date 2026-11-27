use super::execute::execute;
use super::{
    Connection, Info, describe_error, infos, integer, primary_key, quote, relation,
    unicode_literal, values,
};
use crate::Error;
use crate::engines::changes::{self, Dialect, Write};
use crate::engines::{Applied, Column, hex, unhex};
use crate::params::Apply;
use tiberius::{Query, Row, Uuid};

const INCOMPARABLE_TEXT: [&str; 3] = ["text", "ntext", "xml"];
const SPATIAL: [&str; 2] = ["geometry", "geography"];

pub const DIALECT: Dialect = Dialect {
    default,
    default_values: "DEFAULT VALUES",
    literal,
    omits_defaults: true,
    placeholder,
    quote,
    target,
};

enum Value {
    Bit(bool),
    Bytes(Vec<u8>),
    Guid(Uuid),
    Text(String),
}

pub async fn apply(
    client: &mut Connection,
    schema: &str,
    object: &str,
    params: &Apply,
) -> Result<Applied, Error> {
    let id: i32 = relation(client, schema, object).await?.id;
    let columns: Vec<Column> = writable(&infos(client, id).await?);
    let primary_key: Vec<String> = primary_key(client, id).await?;
    let table: String = format!("{}.{}", quote(schema), quote(object));
    let writes: Vec<Write> =
        changes::plan(&table, &columns, &primary_key, &params.changes, &DIALECT)?;
    let statements: Vec<String> = writes.iter().map(|write| write.preview.clone()).collect();
    if params.preview {
        return Ok(Applied {
            affected: None,
            statements,
        });
    }

    execute(client, "BEGIN TRANSACTION").await?;
    let affected: u64 = match write(client, &writes, &columns).await {
        Ok(affected) => affected,
        Err(err) => {
            if let Err(rollback) = execute(client, "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION").await
            {
                log::warn!("Could not roll back changes: {}", rollback);
            }

            return Err(err);
        }
    };
    execute(client, "COMMIT TRANSACTION").await?;
    log::info!("Applied {} changes to {}", writes.len(), table);

    Ok(Applied {
        affected: Some(affected),
        statements,
    })
}

pub fn writable(infos: &[Info]) -> Vec<Column> {
    infos
        .iter()
        .map(|info| Column {
            editing: None,
            kind: values::kind(&info.system).to_string(),
            name: info.name.clone(),
            r#type: info.cast.clone(),
        })
        .collect()
}

async fn write(
    client: &mut Connection,
    writes: &[Write],
    columns: &[Column],
) -> Result<u64, Error> {
    let mut affected: u64 = 0;
    for (index, write) in writes.iter().enumerate() {
        let number: usize = index + 1;
        let sql: String = format!("{}; SELECT @@ROWCOUNT", write.sql);
        let mut query: Query<'_> = Query::new(sql);
        bind(&mut query, write, columns).map_err(|err| format!("Change {}: {}", number, err))?;
        let results: Vec<Vec<Row>> = match query.query(client).await {
            Ok(stream) => stream.into_results().await,
            Err(err) => Err(err),
        }
        .map_err(|err| -> Error {
            match err {
                tiberius::error::Error::Server(_) => {
                    format!("Change {}: {}", number, describe_error(err)).into()
                }
                err => err.into(),
            }
        })?;
        let count: u64 = results
            .last()
            .and_then(|rows| rows.first())
            .and_then(|row| integer(row, 0))
            .unwrap_or_default() as u64;
        if write.checked && count != 1 {
            return Err(format!("Change {} matched {} rows", number, count).into());
        }
        affected += count;
    }

    Ok(affected)
}

pub fn bind(query: &mut Query<'_>, write: &Write, columns: &[Column]) -> Result<(), Error> {
    for parameter in &write.parameters {
        match value(&parameter.value, &columns[parameter.column])? {
            Value::Bit(value) => query.bind(value),
            Value::Bytes(value) => query.bind(value),
            Value::Guid(value) => query.bind(value),
            Value::Text(value) => query.bind(value),
        }
    }

    Ok(())
}

fn value(text: &str, column: &Column) -> Result<Value, Error> {
    match column.kind.as_str() {
        "boolean" => match text.trim().to_lowercase().as_str() {
            "true" | "1" => Ok(Value::Bit(true)),
            "false" | "0" => Ok(Value::Bit(false)),
            _ => Err(format!("Invalid boolean for {}: {}", column.name, text).into()),
        },
        "bytes" => match unhex(text) {
            Some(bytes) => Ok(Value::Bytes(bytes)),
            None => Err(format!("Invalid bytes for {}: {}", column.name, text).into()),
        },
        "uuid" => match Uuid::parse_str(text.trim()) {
            Ok(uuid) => Ok(Value::Guid(uuid)),
            Err(_) => Err(format!("Invalid uuid for {}: {}", column.name, text).into()),
        },
        _ => Ok(Value::Text(text.to_string())),
    }
}

fn incomparable(column: &Column) -> bool {
    INCOMPARABLE_TEXT.contains(&column.r#type.as_str())
        || column.r#type == "image"
        || SPATIAL.contains(&column.r#type.as_str())
}

fn uncast(column: &Column) -> bool {
    matches!(
        column.kind.as_str(),
        "boolean" | "bytes" | "uuid" | "text" | "json"
    )
}

fn placeholder(position: usize, column: &Column, typed: bool) -> String {
    if uncast(column) || (!typed && incomparable(column)) {
        return format!("@P{}", position);
    }

    format!("CAST(@P{} AS {})", position, column.r#type)
}

fn literal(value: &str, column: &Column, typed: bool) -> String {
    let text: String = unicode_literal(value);
    if !typed && incomparable(column) {
        return text;
    }

    match column.kind.as_str() {
        "boolean" => match value.trim().to_lowercase().as_str() {
            "true" | "1" => "1".to_string(),
            "false" | "0" => "0".to_string(),
            _ => text,
        },
        "bytes" => match unhex(value) {
            Some(bytes) => format!("0x{}", &hex(&bytes)[2..]),
            None => text,
        },
        "text" | "json" | "uuid" => text,
        "integer" | "float" | "decimal" if numeric(value) => value.to_string(),
        _ => format!("CAST({} AS {})", text, column.r#type),
    }
}

fn target(column: &Column, typed: bool) -> String {
    let name: String = quote(&column.name);
    if typed || !incomparable(column) {
        return name;
    }

    match column.r#type.as_str() {
        "image" => format!("CAST({} AS varbinary(max))", name),
        "geometry" | "geography" => format!("{}.ToString()", name),
        _ => format!("CAST({} AS nvarchar(max))", name),
    }
}

fn default(_column: &Column) -> String {
    "DEFAULT".to_string()
}

fn numeric(value: &str) -> bool {
    !value.is_empty()
        && value.parse::<f64>().is_ok_and(f64::is_finite)
        && value
            .chars()
            .all(|character| character.is_ascii_digit() || "+-.eE".contains(character))
}
