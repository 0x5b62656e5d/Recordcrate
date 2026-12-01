use crate::engines::hex;
use duckdb::arrow::array::{Array, ArrayRef, AsArray, DictionaryArray, StructArray, UnionArray};
use duckdb::arrow::datatypes::{
    DataType, Date32Type, Decimal128Type, Float32Type, Float64Type, Int8Type, Int16Type, Int32Type,
    Int64Type, IntervalMonthDayNano, IntervalMonthDayNanoType, IntervalUnit, Time64MicrosecondType,
    Time64NanosecondType, TimeUnit, TimestampMicrosecondType, TimestampMillisecondType,
    TimestampNanosecondType, TimestampSecondType, UInt8Type, UInt16Type, UInt32Type, UInt64Type,
};
use duckdb::arrow::util::display::{ArrayFormatter, FormatOptions};
use duckdb::core::{LogicalTypeHandle, LogicalTypeId};

const DAY_MICROS: i64 = 86_400_000_000;
const QUOTED: &str = ",[]{}():='\"\\";

pub struct Shape {
    pub children: Vec<Shape>,
    pub id: LogicalTypeId,
    pub json: bool,
    pub name: String,
}

impl Shape {
    pub fn new(logical: &LogicalTypeHandle, data_type: &DataType) -> Shape {
        let id: LogicalTypeId = logical.id();
        let nested: Vec<&DataType> = inner(data_type);
        let children: Vec<Shape> = (0..logical.num_children())
            .map(|index| {
                let data_type: &DataType = nested.get(index).copied().unwrap_or(&DataType::Null);

                Shape::new(&logical.child(index), data_type)
            })
            .collect();
        let alias: Option<String> = logical.get_alias();
        let name: String = match &alias {
            Some(alias) => alias.clone(),
            None => name(logical, data_type, &children),
        };

        Shape {
            children,
            id,
            json: alias.is_some_and(|alias| alias.eq_ignore_ascii_case("JSON")),
            name,
        }
    }
}

fn inner(data_type: &DataType) -> Vec<&DataType> {
    match data_type {
        DataType::List(field) | DataType::LargeList(field) | DataType::FixedSizeList(field, _) => {
            vec![field.data_type()]
        }
        DataType::Struct(fields) => fields.iter().map(|field| field.data_type()).collect(),
        DataType::Map(entries, _) => inner(entries.data_type()),
        DataType::Union(fields, _) => fields.iter().map(|(_, field)| field.data_type()).collect(),
        _ => Vec::new(),
    }
}

fn name(logical: &LogicalTypeHandle, data_type: &DataType, children: &[Shape]) -> String {
    let child = |index: usize| -> &str { children.get(index).map_or("", |child| &child.name) };
    let members = || -> String {
        children
            .iter()
            .enumerate()
            .map(|(index, child)| {
                format!("{} {}", identifier(&logical.child_name(index)), child.name)
            })
            .collect::<Vec<String>>()
            .join(", ")
    };

    let fixed: &str = match logical.id() {
        LogicalTypeId::Boolean => "BOOLEAN",
        LogicalTypeId::Tinyint => "TINYINT",
        LogicalTypeId::Smallint => "SMALLINT",
        LogicalTypeId::Integer => "INTEGER",
        LogicalTypeId::Bigint => "BIGINT",
        LogicalTypeId::Hugeint => "HUGEINT",
        LogicalTypeId::UTinyint => "UTINYINT",
        LogicalTypeId::USmallint => "USMALLINT",
        LogicalTypeId::UInteger => "UINTEGER",
        LogicalTypeId::UBigint => "UBIGINT",
        LogicalTypeId::UHugeint => "UHUGEINT",
        LogicalTypeId::Bignum => "BIGNUM",
        LogicalTypeId::Float => "FLOAT",
        LogicalTypeId::Double => "DOUBLE",
        LogicalTypeId::Date => "DATE",
        LogicalTypeId::Time => "TIME",
        LogicalTypeId::TimeNs => "TIME_NS",
        LogicalTypeId::TimeTZ => "TIME WITH TIME ZONE",
        LogicalTypeId::Timestamp => "TIMESTAMP",
        LogicalTypeId::TimestampS => "TIMESTAMP_S",
        LogicalTypeId::TimestampMs => "TIMESTAMP_MS",
        LogicalTypeId::TimestampNs => "TIMESTAMP_NS",
        LogicalTypeId::TimestampTZ => "TIMESTAMP WITH TIME ZONE",
        LogicalTypeId::Interval => "INTERVAL",
        LogicalTypeId::Varchar => "VARCHAR",
        LogicalTypeId::Blob => "BLOB",
        LogicalTypeId::Bit => "BIT",
        LogicalTypeId::Uuid => "UUID",
        LogicalTypeId::Enum => "ENUM",
        LogicalTypeId::Geometry => "GEOMETRY",
        LogicalTypeId::Variant => "VARIANT",
        LogicalTypeId::SqlNull => "\"NULL\"",
        LogicalTypeId::Decimal => {
            return format!(
                "DECIMAL({},{})",
                logical.decimal_width(),
                logical.decimal_scale()
            );
        }
        LogicalTypeId::List => return format!("{}[]", child(0)),
        LogicalTypeId::Array => {
            let size: String = match data_type {
                DataType::FixedSizeList(_, size) => size.to_string(),
                _ => String::new(),
            };

            return format!("{}[{}]", child(0), size);
        }
        LogicalTypeId::Struct => return format!("STRUCT({})", members()),
        LogicalTypeId::Union => return format!("UNION({})", members()),
        LogicalTypeId::Map => return format!("MAP({}, {})", child(0), child(1)),
        _ => "UNKNOWN",
    };

    fixed.to_string()
}

pub fn identifier(name: &str) -> String {
    let plain: bool = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        });
    if plain {
        return name.to_string();
    }

    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn cell(array: &dyn Array, row: usize, shape: &Shape) -> Option<String> {
    if array.is_null(row) || array.data_type() == &DataType::Null {
        return None;
    }

    let text: String = match array.data_type() {
        DataType::Boolean => array.as_boolean().value(row).to_string(),
        DataType::Int8 => array.as_primitive::<Int8Type>().value(row).to_string(),
        DataType::Int16 => array.as_primitive::<Int16Type>().value(row).to_string(),
        DataType::Int32 => array.as_primitive::<Int32Type>().value(row).to_string(),
        DataType::Int64 => array.as_primitive::<Int64Type>().value(row).to_string(),
        DataType::UInt8 => array.as_primitive::<UInt8Type>().value(row).to_string(),
        DataType::UInt16 => array.as_primitive::<UInt16Type>().value(row).to_string(),
        DataType::UInt32 => array.as_primitive::<UInt32Type>().value(row).to_string(),
        DataType::UInt64 => array.as_primitive::<UInt64Type>().value(row).to_string(),
        DataType::Float32 => real(format!(
            "{:?}",
            array.as_primitive::<Float32Type>().value(row)
        )),
        DataType::Float64 => real(format!(
            "{:?}",
            array.as_primitive::<Float64Type>().value(row)
        )),
        DataType::Decimal128(_, _) if shape.id == LogicalTypeId::UHugeint => {
            (array.as_primitive::<Decimal128Type>().value(row) as u128).to_string()
        }
        DataType::Decimal128(_, _) => array.as_primitive::<Decimal128Type>().value_as_string(row),
        DataType::Utf8 => array.as_string::<i32>().value(row).to_string(),
        DataType::LargeUtf8 => array.as_string::<i64>().value(row).to_string(),
        DataType::Utf8View => array.as_string_view().value(row).to_string(),
        DataType::Binary => bytes(array.as_binary::<i32>().value(row), shape),
        DataType::LargeBinary => bytes(array.as_binary::<i64>().value(row), shape),
        DataType::BinaryView => bytes(array.as_binary_view().value(row), shape),
        DataType::FixedSizeBinary(_) => hex(array.as_fixed_size_binary().value(row)),
        DataType::Date32 => date(array.as_primitive::<Date32Type>().value(row)),
        DataType::Time64(TimeUnit::Microsecond) => {
            clock(i128::from(array.as_primitive::<Time64MicrosecondType>().value(row)) * 1000)
        }
        DataType::Time64(TimeUnit::Nanosecond) => clock(i128::from(
            array.as_primitive::<Time64NanosecondType>().value(row),
        )),
        DataType::Timestamp(unit, zone) => {
            let value: i64 = match unit {
                TimeUnit::Second => array.as_primitive::<TimestampSecondType>().value(row),
                TimeUnit::Millisecond => {
                    array.as_primitive::<TimestampMillisecondType>().value(row)
                }
                TimeUnit::Microsecond => {
                    array.as_primitive::<TimestampMicrosecondType>().value(row)
                }
                TimeUnit::Nanosecond => array.as_primitive::<TimestampNanosecondType>().value(row),
            };

            timestamp(value, *unit, zone.is_some())
        }
        DataType::Interval(IntervalUnit::MonthDayNano) => {
            let value: IntervalMonthDayNano =
                array.as_primitive::<IntervalMonthDayNanoType>().value(row);

            interval(value.months, value.days, value.nanoseconds)
        }
        DataType::List(_) => list(&array.as_list::<i32>().value(row), shape),
        DataType::LargeList(_) => list(&array.as_list::<i64>().value(row), shape),
        DataType::FixedSizeList(_, _) => list(&array.as_fixed_size_list().value(row), shape),
        DataType::Struct(_) => members(array.as_struct(), row, shape),
        DataType::Map(_, _) => map(&array.as_map().value(row), shape),
        DataType::Union(fields, _) => {
            let union: &UnionArray = array.as_union();
            let id: i8 = union.type_id(row);
            let position: usize = fields
                .iter()
                .position(|(candidate, _)| candidate == id)
                .unwrap_or_default();
            let member: &Shape = shape.children.get(position).unwrap_or(shape);

            return cell(union.child(id).as_ref(), union.value_offset(row), member);
        }
        DataType::Dictionary(key, _) => {
            let (values, index): (&ArrayRef, usize) = match key.as_ref() {
                DataType::UInt8 => {
                    let dictionary: &DictionaryArray<UInt8Type> =
                        array.as_dictionary::<UInt8Type>();
                    (
                        dictionary.values(),
                        usize::from(dictionary.keys().value(row)),
                    )
                }
                DataType::UInt16 => {
                    let dictionary: &DictionaryArray<UInt16Type> =
                        array.as_dictionary::<UInt16Type>();
                    (
                        dictionary.values(),
                        usize::from(dictionary.keys().value(row)),
                    )
                }
                DataType::UInt32 => {
                    let dictionary: &DictionaryArray<UInt32Type> =
                        array.as_dictionary::<UInt32Type>();
                    (dictionary.values(), dictionary.keys().value(row) as usize)
                }
                _ => return formatted(array, row),
            };

            return cell(values.as_ref(), index, shape);
        }
        _ => return formatted(array, row),
    };

    Some(text)
}

fn formatted(array: &dyn Array, row: usize) -> Option<String> {
    let options: FormatOptions<'_> = FormatOptions::default();
    match ArrayFormatter::try_new(array, &options) {
        Ok(formatter) => Some(formatter.value(row).to_string()),
        Err(err) => {
            log::warn!("Could not render a {} value: {}", array.data_type(), err);

            None
        }
    }
}

fn nested(array: &dyn Array, row: usize, shape: &Shape) -> String {
    let text: String = match cell(array, row, shape) {
        Some(text) => text,
        None => return "NULL".to_string(),
    };
    let structured: bool = matches!(
        shape.id,
        LogicalTypeId::List
            | LogicalTypeId::Array
            | LogicalTypeId::Struct
            | LogicalTypeId::Map
            | LogicalTypeId::Union
    );
    if structured || shape.json {
        return text;
    }

    quoted(&text)
}

fn quoted(text: &str) -> String {
    let needs: bool = text.is_empty()
        || text.eq_ignore_ascii_case("null")
        || text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || text.chars().any(|character| QUOTED.contains(character));
    if !needs {
        return text.to_string();
    }

    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn list(items: &ArrayRef, shape: &Shape) -> String {
    let item: &Shape = shape.children.first().unwrap_or(shape);
    let texts: Vec<String> = (0..items.len())
        .map(|index| nested(items.as_ref(), index, item))
        .collect();

    format!("[{}]", texts.join(", "))
}

fn members(array: &StructArray, row: usize, shape: &Shape) -> String {
    let texts: Vec<String> = array
        .column_names()
        .iter()
        .zip(array.columns())
        .enumerate()
        .map(|(index, (name, column))| {
            let member: &Shape = shape.children.get(index).unwrap_or(shape);
            let key: String = format!("'{}'", name.replace('\\', "\\\\").replace('\'', "\\'"));

            format!("{}: {}", key, nested(column.as_ref(), row, member))
        })
        .collect();

    format!("{{{}}}", texts.join(", "))
}

fn map(entries: &StructArray, shape: &Shape) -> String {
    let key: &Shape = shape.children.first().unwrap_or(shape);
    let value: &Shape = shape.children.get(1).unwrap_or(shape);
    let texts: Vec<String> = (0..entries.len())
        .map(|index| {
            format!(
                "{}={}",
                nested(entries.column(0).as_ref(), index, key),
                nested(entries.column(1).as_ref(), index, value)
            )
        })
        .collect();

    format!("{{{}}}", texts.join(", "))
}

fn real(debug: String) -> String {
    match debug.as_str() {
        "NaN" => return "nan".to_string(),
        "inf" | "-inf" => return debug,
        _ => {}
    }
    let (mantissa, exponent): (&str, &str) = match debug.split_once('e') {
        Some(parts) => parts,
        None => return debug,
    };
    let (sign, digits): (&str, &str) = match exponent.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("+", exponent),
    };

    format!("{}e{}{:0>2}", mantissa, sign, digits)
}

fn bytes(value: &[u8], shape: &Shape) -> String {
    match shape.id {
        LogicalTypeId::Bit => bits(value),
        LogicalTypeId::Bignum => bignum(value),
        _ => hex(value),
    }
}

fn bits(value: &[u8]) -> String {
    let (padding, data): (&u8, &[u8]) = match value.split_first() {
        Some(parts) => parts,
        None => return String::new(),
    };

    data.iter()
        .flat_map(|byte| (0..8).rev().map(move |shift| (byte >> shift) & 1))
        .skip(usize::from(*padding))
        .map(|bit| if bit == 1 { '1' } else { '0' })
        .collect()
}

fn bignum(value: &[u8]) -> String {
    if value.len() < 3 {
        return hex(value);
    }

    let negative: bool = value[0] & 0x80 == 0;
    let mut magnitude: Vec<u8> = value[3..]
        .iter()
        .map(|byte| if negative { !byte } else { *byte })
        .collect();
    let mut digits: Vec<u8> = Vec::new();
    while magnitude.iter().any(|byte| *byte != 0) {
        let mut remainder: u32 = 0;
        for byte in magnitude.iter_mut() {
            let current: u32 = (remainder << 8) | u32::from(*byte);
            *byte = (current / 10) as u8;
            remainder = current % 10;
        }
        digits.push(b'0' + remainder as u8);
    }
    if digits.is_empty() {
        return "0".to_string();
    }
    if negative {
        digits.push(b'-');
    }
    digits.reverse();

    String::from_utf8_lossy(&digits).into_owned()
}

fn civil(days: i64) -> (i64, i64, i64) {
    let shifted: i64 = days + 719_468;
    let era: i64 = shifted.div_euclid(146_097);
    let day_of_era: i64 = shifted.rem_euclid(146_097);
    let year_of_era: i64 =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year: i64 = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month: i64 = (5 * day_of_year + 2) / 153;
    let day: i64 = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month: i64 = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year: i64 = year_of_era + era * 400 + i64::from(month <= 2);

    (year, month, day)
}

fn calendar(days: i64) -> (String, bool) {
    let (year, month, day): (i64, i64, i64) = civil(days);
    if year <= 0 {
        return (format!("{:04}-{:02}-{:02}", 1 - year, month, day), true);
    }

    (format!("{:04}-{:02}-{:02}", year, month, day), false)
}

fn date(days: i32) -> String {
    match days {
        i32::MAX => "infinity".to_string(),
        days if days == -i32::MAX => "-infinity".to_string(),
        days => {
            let (text, before): (String, bool) = calendar(i64::from(days));
            if before {
                return format!("{} (BC)", text);
            }

            text
        }
    }
}

fn clock(nanos: i128) -> String {
    let negative: bool = nanos < 0;
    let nanos: i128 = nanos.abs();
    let seconds: i128 = nanos / 1_000_000_000;
    let fraction: i128 = nanos % 1_000_000_000;
    let mut text: String = format!(
        "{}{:02}:{:02}:{:02}",
        if negative { "-" } else { "" },
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fraction != 0 {
        let digits: String = format!("{:09}", fraction);
        text.push('.');
        text.push_str(digits.trim_end_matches('0'));
    }

    text
}

fn timestamp(value: i64, unit: TimeUnit, zoned: bool) -> String {
    if value == i64::MAX {
        return "infinity".to_string();
    }
    if value == -i64::MAX {
        return "-infinity".to_string();
    }

    let per_second: i128 = match unit {
        TimeUnit::Second => 1,
        TimeUnit::Millisecond => 1_000,
        TimeUnit::Microsecond => 1_000_000,
        TimeUnit::Nanosecond => 1_000_000_000,
    };
    let nanos_per_day: i128 = i128::from(DAY_MICROS) * 1000;
    let nanos: i128 = i128::from(value) * (1_000_000_000 / per_second);
    let days: i128 = nanos.div_euclid(nanos_per_day);
    let (day, before): (String, bool) = calendar(days as i64);
    let mut text: String = format!("{} {}", day, clock(nanos.rem_euclid(nanos_per_day)));
    if zoned {
        text.push_str("+00");
    }
    if before {
        text.push_str(" (BC)");
    }

    text
}

fn interval(months: i32, days: i32, nanos: i64) -> String {
    let plural = |count: i32, unit: &str| -> String {
        let suffix: &str = if count == 1 || count == -1 { "" } else { "s" };

        format!("{} {}{}", count, unit, suffix)
    };

    let mut parts: Vec<String> = Vec::new();
    if months / 12 != 0 {
        parts.push(plural(months / 12, "year"));
    }
    if months % 12 != 0 {
        parts.push(plural(months % 12, "month"));
    }
    if days != 0 {
        parts.push(plural(days, "day"));
    }
    if nanos != 0 || parts.is_empty() {
        parts.push(clock(i128::from(nanos)));
    }

    parts.join(" ")
}
