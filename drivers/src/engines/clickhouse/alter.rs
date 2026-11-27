use super::structure::{INDEX_METHODS, PRIMARY};
use super::{Session, inside, literal, nullable, quote};
use crate::Error;
use crate::engines::structure::{
    self, Definition, Field, Index, existing, filled, given, label, list, named, need, numbered,
    unused,
};
use crate::params::Edit;

pub const FIXED_PRIMARY_KEY: &str = "ClickHouse can't change a table's primary key";
const DEFAULT_KINDS: [&str; 3] = ["ALIAS ", "EPHEMERAL", "MATERIALIZED "];
const GRANULARITY: u32 = 1;
const METHOD_DEFAULTS: [(&str, &str); 3] = [
    ("ngrambf_v1", "ngrambf_v1(3, 256, 2, 0)"),
    ("set", "set(100)"),
    ("tokenbf_v1", "tokenbf_v1(256, 2, 0)"),
];
const UNWRAPPABLE: [&str; 8] = [
    "Array(", "Dynamic", "JSON", "Map(", "Nested(", "Object(", "Tuple(", "Variant(",
];

pub struct Step {
    pub changes: Vec<usize>,
    pub sql: String,
}

struct Model {
    columns: Vec<Field>,
    indexes: Vec<String>,
}

enum Planned {
    Alone(String),
    Clause(String),
    Whole(String),
}

pub fn plan(
    database: &str,
    object: &str,
    current: Option<&Definition>,
    changes: &[Edit],
) -> Result<Vec<Step>, Error> {
    structure::alone(changes)?;
    let mut model: Model = match current {
        Some(current) => Model {
            columns: current.columns.clone(),
            indexes: current
                .indexes
                .iter()
                .filter(|index| !index.primary)
                .map(|index| index.name.clone())
                .collect(),
        },
        None => Model {
            columns: Vec::new(),
            indexes: Vec::new(),
        },
    };
    let table: String = format!("{}.{}", quote(database), quote(object));

    let mut steps: Vec<Step> = Vec::new();
    let mut clauses: Vec<(usize, String)> = Vec::new();
    for (index, change) in changes.iter().enumerate() {
        let number: usize = index + 1;
        for planned in numbered(number, step(&mut model, database, &table, change))? {
            match planned {
                Planned::Clause(sql) => clauses.push((number, sql)),
                Planned::Alone(sql) => {
                    flush(&mut steps, &mut clauses, &table);
                    steps.push(Step {
                        changes: vec![number],
                        sql: format!("ALTER TABLE {}\n    {}", table, sql),
                    });
                }
                Planned::Whole(sql) => steps.push(Step {
                    changes: vec![number],
                    sql,
                }),
            }
        }
    }
    flush(&mut steps, &mut clauses, &table);

    Ok(steps)
}

pub async fn run(session: &Session, database: &str, steps: &[Step]) -> Result<(), Error> {
    let mut applied: Vec<usize> = Vec::new();
    for step in steps {
        if let Err(err) = session.rows(database, &step.sql, &[]).await {
            let message: String = format!("{}: {}", label(&step.changes), err);
            if applied.is_empty() {
                return Err(message.into());
            }

            return Err(format!(
                "{} ({} already applied)",
                message,
                label(&applied).to_lowercase()
            )
            .into());
        }
        for number in &step.changes {
            if !applied.contains(number) {
                applied.push(*number);
            }
        }
    }

    Ok(())
}

fn flush(steps: &mut Vec<Step>, clauses: &mut Vec<(usize, String)>, table: &str) {
    if clauses.is_empty() {
        return;
    }

    let mut numbers: Vec<usize> = clauses.iter().map(|(number, _)| *number).collect();
    numbers.dedup();
    let parts: Vec<&str> = clauses.iter().map(|(_, sql)| sql.as_str()).collect();
    steps.push(Step {
        changes: numbers,
        sql: format!("ALTER TABLE {}\n    {}", table, parts.join(",\n    ")),
    });
    clauses.clear();
}

fn step(
    model: &mut Model,
    database: &str,
    table: &str,
    change: &Edit,
) -> Result<Vec<Planned>, Error> {
    let names: Vec<String> = model
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    let mut planned: Vec<Planned> = Vec::new();
    match change.op.as_str() {
        "add_column" => {
            let column: &Field = need(&change.column, "column")?;
            unused(&names, &column.name, "column")?;
            planned.push(Planned::Clause(format!(
                "ADD COLUMN {}",
                definition(column)?
            )));
            model.columns.push(column.clone());
        }
        "alter_column" => {
            let name: &str = named(&change.name, "name")?;
            let position: usize = match names.iter().position(|column| column == name) {
                Some(position) => position,
                None => return Err(format!("No such column: {}", name).into()),
            };
            let mut column: Field = model.columns[position].clone();
            let r#type: Option<String> = match (&change.r#type, change.nullable) {
                (None, None) => None,
                (Some(r#type), None) => Some(r#type.clone()),
                (r#type, Some(nullable)) => {
                    Some(typed(r#type.as_deref().unwrap_or(&column.r#type), nullable))
                }
            };
            let default: Option<&str> = filled(&change.default);
            match (&r#type, default) {
                (None, None) => {}
                (Some(r#type), default) => {
                    check_type(r#type)?;
                    let mut clause: String = format!("MODIFY COLUMN {} {}", quote(name), r#type);
                    if let Some(default) = default {
                        clause.push_str(&format!(" {}", defaulted(default)));
                    }
                    planned.push(Planned::Clause(clause));
                    column.nullable = nullable(r#type);
                    column.r#type = r#type.clone();
                }
                (None, Some(default)) => planned.push(Planned::Clause(format!(
                    "MODIFY COLUMN {} {}",
                    quote(name),
                    defaulted(default)
                ))),
            }
            if change.default.is_some() && default.is_none() && column.default.is_some() {
                planned.push(Planned::Clause(format!(
                    "MODIFY COLUMN {} REMOVE DEFAULT",
                    quote(name)
                )));
            }
            if change.default.is_some() {
                column.default = default.map(str::to_string);
            }
            if change.comment.is_some() {
                let comment: &str = filled(&change.comment).unwrap_or_default();
                planned.push(Planned::Clause(format!(
                    "COMMENT COLUMN {} {}",
                    quote(name),
                    literal(comment)
                )));
                column.comment = filled(&change.comment).map(str::to_string);
            }
            if let Some(rename) = filled(&change.rename).filter(|rename| *rename != name) {
                unused(&names, rename, "column")?;
                planned.push(Planned::Alone(format!(
                    "RENAME COLUMN {} TO {}",
                    quote(name),
                    quote(rename)
                )));
                column.name = rename.to_string();
            }
            model.columns[position] = column;
        }
        "drop_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&names, name, "column")?;
            planned.push(Planned::Clause(format!("DROP COLUMN {}", quote(name))));
            model.columns.retain(|column| column.name != name);
        }
        "set_comment" => {
            let comment: &str = filled(&change.comment).unwrap_or_default();
            planned.push(Planned::Clause(format!(
                "MODIFY COMMENT {}",
                literal(comment)
            )));
        }
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            let name: &str = given(&index.name, "index name")?;
            unused(&model.indexes, name, "index")?;
            if name == PRIMARY {
                return Err(FIXED_PRIMARY_KEY.into());
            }
            if index.unique {
                return Err("ClickHouse indexes can't be unique".into());
            }
            if filled(&index.condition).is_some() {
                return Err("ClickHouse indexes can't have a WHERE condition".into());
            }
            let parts: Vec<String> = index
                .columns
                .iter()
                .map(|part| {
                    if names.contains(part) {
                        quote(part)
                    } else {
                        part.trim().to_string()
                    }
                })
                .filter(|part| !part.is_empty())
                .collect();
            let expression: String = match parts.as_slice() {
                [] => return Err("Missing index expression".into()),
                [part] => part.clone(),
                parts => format!("({})", parts.join(", ")),
            };
            planned.push(Planned::Clause(format!(
                "ADD INDEX {} {} TYPE {} GRANULARITY {}",
                quote(name),
                expression,
                method(filled(&index.method).unwrap_or(INDEX_METHODS[0]))?,
                GRANULARITY
            )));
            model.indexes.push(name.to_string());
        }
        "drop_index" => {
            let name: &str = named(&change.name, "name")?;
            if name == PRIMARY {
                return Err(FIXED_PRIMARY_KEY.into());
            }
            existing(&model.indexes, name, "index")?;
            planned.push(Planned::Clause(format!("DROP INDEX {}", quote(name))));
            model.indexes.retain(|index| index != name);
        }
        "set_primary_key" => return Err(FIXED_PRIMARY_KEY.into()),
        "add_foreign_key" | "drop_foreign_key" => {
            return Err("ClickHouse has no foreign keys".into());
        }
        "add_check" | "drop_check" => {
            return Err("ClickHouse check constraints aren't supported".into());
        }
        "drop_trigger" => return Err("ClickHouse has no triggers".into()),
        "create_table" => {
            let fields: Vec<Field> = list(&change.columns, "columns")?;
            if fields.is_empty() {
                return Err("A table needs at least one column".into());
            }
            let mut lines: Vec<String> = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            for column in &fields {
                unused(&seen, &column.name, "column")?;
                seen.push(column.name.clone());
                lines.push(format!("    {}", definition(column)?));
            }
            let keys: Vec<String> = change.primary_key.clone().unwrap_or_default();
            for key in &keys {
                existing(&seen, key, "column")?;
            }
            let order: String = if keys.is_empty() {
                "tuple()".to_string()
            } else {
                format!(
                    "({})",
                    keys.iter()
                        .map(|key| quote(key))
                        .collect::<Vec<String>>()
                        .join(", ")
                )
            };
            planned.push(Planned::Whole(format!(
                "CREATE TABLE {} (\n{}\n)\nENGINE = MergeTree\nORDER BY {}",
                table,
                lines.join(",\n"),
                order
            )));
        }
        "rename_table" => {
            let name: &str = named(&change.name, "name")?;
            planned.push(Planned::Whole(format!(
                "RENAME TABLE {} TO {}.{}",
                table,
                quote(database),
                quote(name)
            )));
        }
        "copy_table" => {
            let name: &str = named(&change.name, "name")?;
            let copy: String = format!("{}.{}", quote(database), quote(name));
            planned.push(Planned::Whole(format!(
                "CREATE TABLE {} AS {}",
                copy, table
            )));
            if change.data {
                planned.push(Planned::Whole(format!(
                    "INSERT INTO {} SELECT * FROM {}",
                    copy, table
                )));
            }
        }
        "drop_table" => planned.push(Planned::Whole(format!("DROP TABLE {}", table))),
        "truncate_table" => planned.push(Planned::Whole(format!("TRUNCATE TABLE {}", table))),
        op => return Err(format!("Unknown op: {}", op).into()),
    }

    Ok(planned)
}

fn definition(column: &Field) -> Result<String, Error> {
    let name: &str = given(&column.name, "column name")?;
    check_type(&column.r#type)?;
    let mut sql: String = format!("{} {}", quote(name), typed(&column.r#type, column.nullable));
    if let Some(default) = filled(&column.default) {
        sql.push_str(&format!(" {}", defaulted(default)));
    }
    if let Some(comment) = filled(&column.comment) {
        sql.push_str(&format!(" COMMENT {}", literal(comment)));
    }

    Ok(sql)
}

pub fn typed(r#type: &str, nullable: bool) -> String {
    let r#type: &str = r#type.trim();
    if let Some(inner) = inside(r#type, "LowCardinality") {
        return format!("LowCardinality({})", typed(inner, nullable));
    }

    match (inside(r#type, "Nullable"), nullable) {
        (Some(inner), false) => inner.to_string(),
        (None, true) if wrappable(r#type) => format!("Nullable({})", r#type),
        _ => r#type.to_string(),
    }
}

fn wrappable(r#type: &str) -> bool {
    !UNWRAPPABLE.iter().any(|prefix| {
        r#type
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    })
}

fn defaulted(default: &str) -> String {
    let upper: String = default.trim_start().to_ascii_uppercase();
    if DEFAULT_KINDS.iter().any(|kind| upper.starts_with(kind)) {
        return default.trim().to_string();
    }

    format!("DEFAULT {}", default)
}

fn method(method: &str) -> Result<String, Error> {
    let method: &str = method.trim();
    check_type(method)?;
    let known: Option<&(&str, &str)> = METHOD_DEFAULTS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(method));

    Ok(match known {
        Some((_, default)) => default.to_string(),
        None => method.to_string(),
    })
}

fn check_type(r#type: &str) -> Result<(), Error> {
    let allowed = |character: char| character.is_alphanumeric() || " _.,()=-".contains(character);
    let mut quoted: bool = false;
    let mut characters = r#type.chars();
    let mut valid: bool = !r#type.trim().is_empty();
    while let Some(character) = characters.next() {
        match (quoted, character) {
            (false, '\'') => quoted = true,
            (true, '\\') => {
                characters.next();
            }
            (true, '\'') => quoted = false,
            (true, _) => {}
            (false, character) => valid = valid && allowed(character),
        }
    }
    if !valid || quoted {
        return Err(format!("Invalid type: {}", r#type).into());
    }

    Ok(())
}
