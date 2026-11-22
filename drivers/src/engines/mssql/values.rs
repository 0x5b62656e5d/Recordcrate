use crate::engines::hex;
use tiberius::numeric::Numeric;
use tiberius::time::{Date, DateTime, DateTime2, DateTimeOffset, SmallDateTime, Time};
use tiberius::{ColumnData, ColumnType};

const DATE_EPOCH: i64 = -719_162;
const DATETIME_EPOCH: i64 = -25_567;
const SECONDS_PER_DAY: u64 = 86_400;

pub fn cell(data: &ColumnData<'static>) -> Option<String> {
    match data {
        ColumnData::U8(value) => value.map(|value| value.to_string()),
        ColumnData::I16(value) => value.map(|value| value.to_string()),
        ColumnData::I32(value) => value.map(|value| value.to_string()),
        ColumnData::I64(value) => value.map(|value| value.to_string()),
        ColumnData::F32(value) => value.map(|value| value.to_string()),
        ColumnData::F64(value) => value.map(|value| value.to_string()),
        ColumnData::Bit(value) => value.map(|value| value.to_string()),
        ColumnData::String(value) => value.as_ref().map(|value| value.to_string()),
        ColumnData::Guid(value) => value.map(|value| value.to_string().to_uppercase()),
        ColumnData::Binary(value) => value.as_ref().map(|value| hex(value)),
        ColumnData::Numeric(value) => value.map(numeric),
        ColumnData::Xml(value) => value.as_ref().map(|value| value.to_string()),
        ColumnData::DateTime(value) => value.map(datetime),
        ColumnData::SmallDateTime(value) => value.map(small_datetime),
        ColumnData::Time(value) => value.map(time),
        ColumnData::Date(value) => value.map(date),
        ColumnData::DateTime2(value) => value.map(datetime2),
        ColumnData::DateTimeOffset(value) => value.map(datetime_offset),
    }
}

pub fn typed(column_type: ColumnType, data: &ColumnData<'static>) -> Option<String> {
    match (column_type, data) {
        (ColumnType::Money | ColumnType::Money4, ColumnData::F64(value)) => {
            value.map(|value| format!("{:.4}", value))
        }
        _ => cell(data),
    }
}

pub fn integer(data: &ColumnData<'static>) -> Option<i64> {
    match data {
        ColumnData::U8(value) => value.map(i64::from),
        ColumnData::I16(value) => value.map(i64::from),
        ColumnData::I32(value) => value.map(i64::from),
        ColumnData::I64(value) => *value,
        ColumnData::Bit(value) => value.map(i64::from),
        ColumnData::Numeric(value) => value.map(|value| value.int_part() as i64),
        _ => None,
    }
}

pub fn kind(system: &str) -> &'static str {
    match system {
        "bit" => "boolean",
        "tinyint" | "smallint" | "int" | "bigint" => "integer",
        "real" | "float" => "float",
        "decimal" | "numeric" | "money" | "smallmoney" => "decimal",
        "date" => "date",
        "time" => "time",
        "datetime" | "datetime2" | "smalldatetime" | "datetimeoffset" => "timestamp",
        "binary" | "varbinary" | "image" | "timestamp" | "rowversion" => "bytes",
        "uniqueidentifier" => "uuid",
        "json" => "json",
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" | "sysname" | "xml" => "text",
        _ => "other",
    }
}

pub fn type_name(column_type: ColumnType) -> &'static str {
    match column_type {
        ColumnType::Null => "null",
        ColumnType::Bit | ColumnType::Bitn => "bit",
        ColumnType::Int1 => "tinyint",
        ColumnType::Int2 => "smallint",
        ColumnType::Int4 | ColumnType::Intn => "int",
        ColumnType::Int8 => "bigint",
        ColumnType::Datetime4 => "smalldatetime",
        ColumnType::Float4 => "real",
        ColumnType::Float8 | ColumnType::Floatn => "float",
        ColumnType::Money => "money",
        ColumnType::Money4 => "smallmoney",
        ColumnType::Datetime | ColumnType::Datetimen => "datetime",
        ColumnType::Guid => "uniqueidentifier",
        ColumnType::Decimaln => "decimal",
        ColumnType::Numericn => "numeric",
        ColumnType::Daten => "date",
        ColumnType::Timen => "time",
        ColumnType::Datetime2 => "datetime2",
        ColumnType::DatetimeOffsetn => "datetimeoffset",
        ColumnType::BigVarBin => "varbinary",
        ColumnType::BigVarChar => "varchar",
        ColumnType::BigBinary => "binary",
        ColumnType::BigChar => "char",
        ColumnType::NVarchar => "nvarchar",
        ColumnType::NChar => "nchar",
        ColumnType::Xml => "xml",
        ColumnType::Udt => "udt",
        ColumnType::Text => "text",
        ColumnType::Image => "image",
        ColumnType::NText => "ntext",
        ColumnType::SSVariant => "sql_variant",
    }
}

fn numeric(value: Numeric) -> String {
    if value.scale() == 0 {
        return value.int_part().to_string();
    }

    format!("{:?}", value)
}

fn date(value: Date) -> String {
    day(DATE_EPOCH + i64::from(value.days()))
}

fn time(value: Time) -> String {
    clock(value.increments(), value.scale())
}

fn datetime2(value: DateTime2) -> String {
    format!("{} {}", date(value.date()), time(value.time()))
}

fn datetime_offset(value: DateTimeOffset) -> String {
    let utc: DateTime2 = value.datetime2();
    let scale: u8 = utc.time().scale();
    let per_second: i64 = 10_i64.pow(u32::from(scale));
    let per_day: i64 = per_second * SECONDS_PER_DAY as i64;
    let offset: i64 = i64::from(value.offset());
    let mut days: i64 = DATE_EPOCH + i64::from(utc.date().days());
    let mut increments: i64 = utc.time().increments() as i64 + offset * 60 * per_second;
    if increments < 0 {
        increments += per_day;
        days -= 1;
    }
    if increments >= per_day {
        increments -= per_day;
        days += 1;
    }
    let sign: char = if offset < 0 { '-' } else { '+' };

    format!(
        "{} {} {}{:02}:{:02}",
        day(days),
        clock(increments as u64, scale),
        sign,
        offset.abs() / 60,
        offset.abs() % 60
    )
}

fn datetime(value: DateTime) -> String {
    let millis: u64 = (u64::from(value.seconds_fragments()) * 10 + 1) / 3;
    let seconds: u64 = millis / 1000;

    format!(
        "{} {:02}:{:02}:{:02}.{:03}",
        day(DATETIME_EPOCH + i64::from(value.days())),
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        millis % 1000
    )
}

fn small_datetime(value: SmallDateTime) -> String {
    let minutes: u16 = value.seconds_fragments();

    format!(
        "{} {:02}:{:02}:00",
        day(DATETIME_EPOCH + i64::from(value.days())),
        minutes / 60,
        minutes % 60
    )
}

fn clock(increments: u64, scale: u8) -> String {
    let per_second: u64 = 10_u64.pow(u32::from(scale));
    let seconds: u64 = increments / per_second;
    let mut text: String = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if scale > 0 {
        text.push_str(&format!(
            ".{:0width$}",
            increments % per_second,
            width = scale as usize
        ));
    }

    text
}

fn day(days: i64) -> String {
    let shifted: i64 = days + 719_468;
    let era: i64 = shifted.div_euclid(146_097);
    let of_era: i64 = shifted.rem_euclid(146_097);
    let year_of_era: i64 = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year: i64 = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month: i64 = (5 * of_year + 2) / 153;
    let day: i64 = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month: i64 = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year: i64 = year_of_era + era * 400 + i64::from(month <= 2);

    format!("{:04}-{:02}-{:02}", year, month, day)
}
