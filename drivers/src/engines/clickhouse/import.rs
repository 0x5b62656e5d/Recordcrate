use super::http::Reader;
use super::{Request, Session, generated, kind, nullable, quote, unwrapped};
use crate::Error;
use crate::engines::import::{self, Imported, Partial};
use crate::engines::{Column, required};
use crate::params::Import;
use serde_json::Value;
use serde_json::value::RawValue;

const NULLABLE: [&str; 2] = ["Dynamic", "Variant("];
const ROW_MARKER: &str = ": (at row ";
const SETTINGS: &str = "async_insert = 0, date_time_input_format = 'best_effort'";

pub async fn import(session: &Session, params: &Import) -> Result<Imported, Error> {
    let object: &str = required(&params.object, "object")?;
    let database: &str = &params.database;
    session.table(database, object).await?;
    let columns: Vec<Column> = session
        .fields(database, object)
        .await?
        .into_iter()
        .map(|field| Column {
            editing: None,
            kind: kind(&field.r#type).to_string(),
            name: field.name,
            r#type: field.r#type,
        })
        .collect();
    let positions: Vec<usize> = import::positions(&columns, &params.columns)?;
    if params.rows.is_empty() {
        return Ok(Imported::all(0));
    }

    let names: Vec<String> = params.columns.iter().map(|name| quote(name)).collect();
    let mut sql: String = format!(
        "INSERT INTO {}.{} ({}) SETTINGS {} FORMAT JSONCompactEachRow",
        quote(database),
        quote(object),
        names.join(", "),
        SETTINGS
    );
    for (index, row) in params.rows.iter().enumerate() {
        let values: Vec<String> = positions
            .iter()
            .zip(row)
            .map(|(position, value)| json(value, &columns[*position]))
            .collect::<Result<Vec<String>, Error>>()
            .map_err(|err| format!("Row {}: {}", index + 1, err))?;
        sql.push_str(&format!("\n[{}]", values.join(", ")));
    }

    // A failed INSERT can still have written some partitions.
    insert(session, database, &sql)
        .await
        .map_err(|err| Partial::unknown(numbered(err).to_string()))?;
    log::info!("Imported {} rows", params.rows.len());

    Ok(Imported::all(params.rows.len()))
}

async fn insert(session: &Session, database: &str, sql: &str) -> Result<(), Error> {
    let query_id: String = generated();
    let mut reader: Reader = session
        .open(Request {
            database,
            parameters: &[],
            query_id: &query_id,
            session: None,
            sql,
        })
        .await?;
    reader.rows().await?;

    Ok(())
}

// ClickHouse itself stores null as zero or an empty string and wraps integers around instead of
// refusing them.
fn json(value: &Option<String>, column: &Column) -> Result<String, Error> {
    let text: &str = match value {
        Some(text) => text,
        None => {
            let accepts: bool = nullable(&column.r#type)
                || NULLABLE
                    .iter()
                    .any(|prefix| column.r#type.starts_with(prefix));
            if !accepts {
                return Err(format!("{} can't be NULL", column.name).into());
            }

            return Ok("null".to_string());
        }
    };
    let valid: bool = match column.kind.as_str() {
        "boolean" if matches!(text, "true" | "false") => return Ok(text.to_string()),
        "integer" => fits(text.trim(), unwrapped(&column.r#type)),
        "float" | "decimal" => text.trim().parse::<f64>().is_ok(),
        "json" => match serde_json::from_str::<&RawValue>(text) {
            Ok(raw) => return Ok(raw.get().replace(['\n', '\r'], " ")),
            Err(_) => false,
        },
        _ => true,
    };
    if !valid {
        return Err(format!("Invalid {} for {}: {}", column.r#type, column.name, text).into());
    }

    Ok(Value::from(text).to_string())
}

fn fits(text: &str, r#type: &str) -> bool {
    let (signed, bits): (bool, &str) = match r#type.strip_prefix("UInt") {
        Some(bits) => (false, bits),
        None => (true, r#type.trim_start_matches("Int")),
    };
    let bits: u32 = match bits.parse::<u32>() {
        Ok(bits) if bits <= 128 => bits,
        _ => {
            let digits: &str = text.strip_prefix('-').filter(|_| signed).unwrap_or(text);

            return !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
        }
    };
    if signed {
        return text
            .parse::<i128>()
            .is_ok_and(|number| matches!(number >> (bits - 1), 0 | -1));
    }

    text.parse::<u128>()
        .is_ok_and(|number| number.checked_shr(bits).unwrap_or_default() == 0)
}

fn numbered(err: Error) -> Error {
    let message: String = err.to_string();
    let found: Option<(&str, &str)> = message
        .split_once(ROW_MARKER)
        .and_then(|(reason, rest)| Some((reason, rest.split_once(')')?.0)));

    match found {
        Some((reason, row)) => format!("Row {}: {}", row, reason).into(),
        None => err,
    }
}
