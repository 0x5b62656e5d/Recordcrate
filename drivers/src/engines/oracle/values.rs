use crate::Error;
use crate::engines::{Column, hex, unhex};
use oracledb::{
    DbType, JsonValue, Metadata, OracleIntervalDS, OracleIntervalYM, OracleNumber, OracleTimestamp,
    Row, ToDbValue, Vector, VectorData,
};
use serde_json::Value;

const TEXT_TYPES: [&str; 8] = [
    "CHAR",
    "CLOB",
    "LONG",
    "NCHAR",
    "NCLOB",
    "NVARCHAR2",
    "VARCHAR2",
    "ROWID",
];

pub enum Bind {
    Bytes(Vec<u8>),
    Flag(bool),
    Text(String),
}

impl Bind {
    pub fn value(&self) -> &dyn ToDbValue {
        match self {
            Bind::Bytes(bytes) => bytes,
            Bind::Flag(flag) => flag,
            Bind::Text(text) => text,
        }
    }
}

pub fn column(metadata: &Metadata) -> Column {
    let r#type: String = type_name(metadata);

    Column {
        editing: None,
        kind: kind(&r#type).to_string(),
        name: metadata.name().to_string(),
        r#type,
    }
}

// Without fetching LOB locators, which costs a round trip per value, the client reads CLOB and
// BLOB columns inline and reports them as LONG and LONG RAW.
pub fn type_name(metadata: &Metadata) -> String {
    let db_type: &DbType = metadata.db_type();
    if db_type == oracledb::DB_TYPE_LONG {
        return "CLOB".to_string();
    }
    if db_type == oracledb::DB_TYPE_LONG_RAW {
        return "BLOB".to_string();
    }
    if db_type == oracledb::DB_TYPE_LONG_NVARCHAR {
        return "NCLOB".to_string();
    }

    metadata.data_type()
}

pub fn kind(r#type: &str) -> &'static str {
    let upper: String = r#type.to_uppercase();
    let base: &str = upper.split('(').next().unwrap_or_default().trim();
    if base == "NUMBER" || base == "DECIMAL" || base == "NUMERIC" {
        return match scale(&upper) {
            Some(0) => "integer",
            _ => "decimal",
        };
    }

    match base {
        "INTEGER" | "INT" | "SMALLINT" | "PLS_INTEGER" | "BINARY_INTEGER" => "integer",
        "BINARY_FLOAT" | "BINARY_DOUBLE" | "FLOAT" | "REAL" | "DOUBLE PRECISION" => "float",
        "DATE" => "date",
        "BOOLEAN" => "boolean",
        "JSON" => "json",
        "RAW" | "LONG RAW" | "BLOB" => "bytes",
        _ if base.starts_with("TIMESTAMP") => "timestamp",
        _ if TEXT_TYPES.contains(&base) || base.starts_with("UROWID") => "text",
        _ if base.starts_with("VARCHAR") || base.starts_with("CHARACTER") => "text",
        _ => "other",
    }
}

fn scale(upper: &str) -> Option<i64> {
    let inside: &str = upper.split_once('(')?.1.trim_end_matches(')');
    match inside.split_once(',') {
        Some((_, scale)) => scale.trim().parse::<i64>().ok(),
        None => inside.trim().parse::<i64>().ok().map(|_| 0),
    }
}

pub fn cells(row: &Row, columns: &[Metadata]) -> Vec<Option<String>> {
    columns
        .iter()
        .enumerate()
        .map(|(index, metadata)| match cell(row, index, metadata) {
            Ok(value) => value,
            Err(err) => Some(format!("(unreadable {}: {})", type_name(metadata), err)),
        })
        .collect()
}

fn cell(row: &Row, index: usize, metadata: &Metadata) -> Result<Option<String>, oracledb::Error> {
    let db_type: &DbType = metadata.db_type();
    let scale: usize = metadata.scale().clamp(0, 9) as usize;
    if db_type == oracledb::DB_TYPE_NUMBER || db_type == oracledb::DB_TYPE_BINARY_INTEGER {
        let number: Option<OracleNumber> = row.get(index)?;

        return Ok(number.map(|number| number.to_string()));
    }
    if db_type == oracledb::DB_TYPE_BINARY_DOUBLE {
        let number: Option<f64> = row.get(index)?;

        return Ok(number.map(float));
    }
    if db_type == oracledb::DB_TYPE_BINARY_FLOAT {
        let number: Option<f32> = row.get(index)?;

        return Ok(number.map(float));
    }
    if db_type == oracledb::DB_TYPE_DATE {
        let date: Option<OracleTimestamp> = row.get(index)?;

        return Ok(date.map(|date| timestamp(&date, 0)));
    }
    if db_type == oracledb::DB_TYPE_TIMESTAMP {
        let time: Option<OracleTimestamp> = row.get(index)?;

        return Ok(time.map(|time| timestamp(&time, scale)));
    }
    if db_type == oracledb::DB_TYPE_TIMESTAMP_TZ || db_type == oracledb::DB_TYPE_TIMESTAMP_LTZ {
        let time: Option<OracleTimestamp> = row.get(index)?;

        return Ok(time.map(|time| zoned(&time, scale)));
    }
    if db_type == oracledb::DB_TYPE_INTERVAL_DS {
        let interval: Option<OracleIntervalDS> = row.get(index)?;

        return Ok(interval.map(|interval| days(&interval, metadata.precision(), scale)));
    }
    if db_type == oracledb::DB_TYPE_INTERVAL_YM {
        let interval: Option<OracleIntervalYM> = row.get(index)?;

        return Ok(interval.map(|interval| months(&interval, metadata.precision())));
    }
    if db_type == oracledb::DB_TYPE_RAW || db_type == oracledb::DB_TYPE_LONG_RAW {
        let bytes: Option<Vec<u8>> = row.get(index)?;

        return Ok(bytes.map(|bytes| hex(&bytes)));
    }
    if db_type == oracledb::DB_TYPE_BOOLEAN {
        let flag: Option<bool> = row.get(index)?;

        return Ok(flag.map(|flag| flag.to_string()));
    }
    if db_type == oracledb::DB_TYPE_JSON {
        let json: Option<JsonValue> = row.get(index)?;

        return Ok(json.map(|json| json_value(&json).to_string()));
    }
    if db_type == oracledb::DB_TYPE_VECTOR {
        let vector: Option<Vector> = row.get(index)?;

        return Ok(vector.map(|vector| vector_text(&vector)));
    }

    row.get::<Option<String>>(index)
}

fn float<T: Into<f64> + ToString + Copy>(number: T) -> String {
    let wide: f64 = number.into();
    if wide.is_nan() {
        return "Nan".to_string();
    }
    if wide.is_infinite() {
        return if wide > 0.0 { "Inf" } else { "-Inf" }.to_string();
    }

    number.to_string()
}

fn timestamp(time: &OracleTimestamp, scale: usize) -> String {
    let mut text: String = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        time.year(),
        time.month(),
        time.day(),
        time.hour(),
        time.minute(),
        time.second()
    );
    if scale > 0 {
        let fraction: String = format!("{:09}", time.nanoseconds());
        text.push('.');
        text.push_str(&fraction[..scale]);
    }

    text
}

// The client hands over a value with a time zone already converted to UTC and drops its zone.
fn zoned(time: &OracleTimestamp, scale: usize) -> String {
    format!("{} +00:00", timestamp(time, scale))
}

fn days(interval: &OracleIntervalDS, precision: u8, scale: usize) -> String {
    let negative: bool = interval.days() < 0
        || interval.hours() < 0
        || interval.minutes() < 0
        || interval.seconds() < 0
        || interval.nanoseconds() < 0;
    let mut text: String = format!(
        "{}{:0width$} {:02}:{:02}:{:02}",
        if negative { '-' } else { '+' },
        interval.days().unsigned_abs(),
        interval.hours().unsigned_abs(),
        interval.minutes().unsigned_abs(),
        interval.seconds().unsigned_abs(),
        width = usize::from(precision.max(1))
    );
    if scale > 0 {
        let fraction: String = format!("{:09}", interval.nanoseconds().unsigned_abs());
        text.push('.');
        text.push_str(&fraction[..scale]);
    }

    text
}

fn months(interval: &OracleIntervalYM, precision: u8) -> String {
    let negative: bool = interval.years() < 0 || interval.months() < 0;

    format!(
        "{}{:0width$}-{:02}",
        if negative { '-' } else { '+' },
        interval.years().unsigned_abs(),
        interval.months().unsigned_abs(),
        width = usize::from(precision.max(1))
    )
}

fn json_value(json: &JsonValue) -> Value {
    match json {
        JsonValue::Null => Value::Null,
        JsonValue::Boolean(flag) => Value::Bool(*flag),
        JsonValue::String(text) => Value::String(text.clone()),
        JsonValue::Number(number) => number
            .to_string()
            .parse::<serde_json::Number>()
            .map_or_else(|_| Value::String(number.to_string()), Value::Number),
        JsonValue::BinaryDouble(number) => json_float(*number),
        JsonValue::BinaryFloat(number) => json_float(f64::from(*number)),
        JsonValue::Timestamp(time) => Value::String(timestamp(time, 9)),
        JsonValue::IntervalDS(interval) => Value::String(days(interval, 9, 9)),
        JsonValue::IntervalYM(interval) => Value::String(months(interval, 9)),
        JsonValue::Raw(bytes) | JsonValue::JsonId(bytes) => {
            Value::String(bytes.iter().map(|byte| format!("{:02X}", byte)).collect())
        }
        JsonValue::Vector(vector) => Value::String(vector_text(vector)),
        JsonValue::JsonArray(items) => Value::Array(items.iter().map(json_value).collect()),
        JsonValue::JsonObject(fields) => {
            let mut names: Vec<&String> = fields.keys().collect();
            names.sort();

            Value::Object(
                names
                    .into_iter()
                    .map(|name| (name.clone(), json_value(&fields[name])))
                    .collect(),
            )
        }
    }
}

fn json_float(number: f64) -> Value {
    serde_json::Number::from_f64(number).map_or(Value::Null, Value::Number)
}

fn vector_text(vector: &Vector) -> String {
    match vector {
        Vector::Dense(data) => format!("[{}]", elements(data).join(",")),
        Vector::Sparse(sparse) => format!(
            "[{},[{}],[{}]]",
            sparse.num_dimensions(),
            sparse
                .indices()
                .iter()
                .map(|index| index.to_string())
                .collect::<Vec<String>>()
                .join(","),
            elements(sparse.values()).join(",")
        ),
    }
}

fn elements(data: &VectorData) -> Vec<String> {
    match data {
        VectorData::Float32(values) => values.iter().map(|value| float(*value)).collect(),
        VectorData::Float64(values) => values.iter().map(|value| float(*value)).collect(),
        VectorData::Int8(values) => values.iter().map(|value| value.to_string()).collect(),
        VectorData::Binary(values) => values.iter().map(|value| value.to_string()).collect(),
    }
}

pub fn bind(value: &str, column: &Column) -> Result<Bind, Error> {
    match column.kind.as_str() {
        "bytes" => match unhex(value) {
            Some(bytes) => Ok(Bind::Bytes(bytes)),
            None => Err(format!(
                "{} takes bytes written as \\x followed by hex digits",
                column.name
            )
            .into()),
        },
        "boolean" => match value.trim().to_lowercase().as_str() {
            "true" | "t" | "1" | "yes" | "y" => Ok(Bind::Flag(true)),
            "false" | "f" | "0" | "no" | "n" => Ok(Bind::Flag(false)),
            _ => Err(format!("{} takes true or false", column.name).into()),
        },
        _ => Ok(Bind::Text(value.to_string())),
    }
}

pub fn literal(value: &str, column: &Column) -> String {
    match column.kind.as_str() {
        "bytes" => match unhex(value) {
            Some(bytes) => format!(
                "HEXTORAW('{}')",
                bytes
                    .iter()
                    .map(|byte| format!("{:02X}", byte))
                    .collect::<String>()
            ),
            None => crate::engines::string_literal(value),
        },
        "boolean" => match value.trim().to_lowercase().as_str() {
            "true" | "t" | "1" | "yes" | "y" => "TRUE".to_string(),
            "false" | "f" | "0" | "no" | "n" => "FALSE".to_string(),
            _ => crate::engines::string_literal(value),
        },
        _ => crate::engines::string_literal(value),
    }
}
