use super::db_error;
use super::structure::{INDEX_METHODS, Inspected};
use crate::Error;
use crate::engines::structure::{
    self, Check, Field, ForeignKey, Index, check_type, columns, existing, filled, given, label,
    list, named, need, numbered, unused,
};
use crate::engines::{quote, reconnect, string_literal};
use crate::params::Edit;
use oracledb::Connection;

const MAX_NAME: usize = 128;

pub struct Step {
    pub change: usize,
    pub sql: String,
}

struct Model {
    checks: Vec<String>,
    columns: Vec<(String, bool)>,
    copied: Vec<String>,
    defaults: Vec<(String, String)>,
    foreign_keys: Vec<String>,
    indexes: Vec<(String, Option<String>)>,
    keys: Vec<String>,
    primary: Option<String>,
    triggers: Vec<String>,
    uniques: Vec<Vec<String>>,
    plain: Vec<Index>,
    expressions: Vec<String>,
}

struct Names<'a> {
    object: &'a str,
    schema: &'a str,
    table: String,
}

pub fn plan(
    schema: &str,
    object: &str,
    current: Option<&Inspected>,
    changes: &[Edit],
) -> Result<Vec<Step>, Error> {
    structure::alone(changes)?;
    let mut model: Model = match current {
        Some(current) => model(current),
        None => Model {
            checks: Vec::new(),
            columns: Vec::new(),
            copied: Vec::new(),
            defaults: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            keys: Vec::new(),
            primary: None,
            triggers: Vec::new(),
            uniques: Vec::new(),
            plain: Vec::new(),
            expressions: Vec::new(),
        },
    };
    let names: Names = Names {
        object,
        schema,
        table: format!("{}.{}", quote(schema), quote(object)),
    };

    let mut steps: Vec<Step> = Vec::new();
    for (index, change) in changes.iter().enumerate() {
        let number: usize = index + 1;
        for sql in numbered(number, step(&mut model, &names, change))? {
            steps.push(Step {
                change: number,
                sql,
            });
        }
    }

    Ok(steps)
}

// Oracle commits before and after every DDL statement, so nothing can be rolled back and an
// error says which changes already applied.
pub fn run(connection: &Connection, steps: &[Step]) -> Result<(), Error> {
    let mut applied: Vec<usize> = Vec::new();
    for step in steps {
        if let Err(err) = connection.execute(&step.sql, &[]) {
            let err: Error = db_error(err);
            if reconnect::is_lost(&err) {
                return Err(err);
            }
            if let Err(rollback) = connection.rollback() {
                log::debug!("Could not roll back after a failed change: {}", rollback);
            }
            applied.retain(|number| *number != step.change);
            let message: String = format!("Change {}: {}", step.change, err);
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
        if !applied.contains(&step.change) {
            applied.push(step.change);
        }
    }
    connection.commit().map_err(db_error)?;

    Ok(())
}

fn model(current: &Inspected) -> Model {
    let definition = &current.definition;
    let constraint = |name: &str| current.constraints.get(name).cloned();
    let uniques: Vec<Vec<String>> = definition
        .indexes
        .iter()
        .filter(|index| index.unique && !index.primary && constraint(&index.name).is_some())
        .map(|index| index.columns.clone())
        .collect();

    Model {
        checks: definition
            .checks
            .iter()
            .map(|check| check.name.clone())
            .collect(),
        columns: current
            .columns
            .iter()
            .map(|column| (column.name.clone(), column.nullable))
            .collect(),
        copied: current
            .columns
            .iter()
            .filter(|column| !column.virtual_column)
            .map(|column| column.name.clone())
            .collect(),
        defaults: current
            .columns
            .iter()
            .filter(|column| !column.virtual_column && column.identity.is_none())
            .filter_map(|column| {
                column
                    .default
                    .clone()
                    .map(|default| (column.name.clone(), default))
            })
            .collect(),
        foreign_keys: definition
            .foreign_keys
            .iter()
            .map(|key| key.name.clone())
            .collect(),
        indexes: definition
            .indexes
            .iter()
            .map(|index| (index.name.clone(), constraint(&index.name)))
            .collect(),
        keys: definition.primary_key.clone(),
        primary: definition
            .indexes
            .iter()
            .find(|index| index.primary)
            .and_then(|index| constraint(&index.name)),
        triggers: definition
            .triggers
            .iter()
            .map(|trigger| trigger.name.clone())
            .collect(),
        uniques,
        plain: definition
            .indexes
            .iter()
            .filter(|index| constraint(&index.name).is_none())
            .cloned()
            .collect(),
        expressions: definition
            .checks
            .iter()
            .map(|check| check.expression.clone())
            .collect(),
    }
}

fn column_names(model: &Model) -> Vec<String> {
    model.columns.iter().map(|(name, _)| name.clone()).collect()
}

fn step(model: &mut Model, names: &Names, change: &Edit) -> Result<Vec<String>, Error> {
    let table: &str = &names.table;
    let mut sql: Vec<String> = Vec::new();
    match change.op.as_str() {
        "add_column" => {
            let column: &Field = need(&change.column, "column")?;
            unused(&column_names(model), &column.name, "column")?;
            sql.push(format!("ALTER TABLE {} ADD ({})", table, field(column)?));
            if let Some(comment) = filled(&column.comment) {
                sql.push(comment_on_column(table, &column.name, comment));
            }
            model.columns.push((column.name.clone(), column.nullable));
        }
        "alter_column" => {
            let mut name: String = named(&change.name, "name")?.to_string();
            existing(&column_names(model), &name, "column")?;
            if let Some(rename) = filled(&change.rename).filter(|rename| *rename != name) {
                unused(&column_names(model), rename, "column")?;
                sql.push(format!(
                    "ALTER TABLE {} RENAME COLUMN {} TO {}",
                    table,
                    quote(&name),
                    quote(rename)
                ));
                for column in model
                    .columns
                    .iter_mut()
                    .filter(|(column, _)| *column == name)
                {
                    column.0 = rename.to_string();
                }
                name = rename.to_string();
            }

            let mut parts: Vec<String> = Vec::new();
            if let Some(r#type) = &change.r#type {
                check_type(r#type)?;
                parts.push(r#type.clone());
            }
            if let Some(default) = &change.default {
                match filled(&change.default) {
                    Some(_) => parts.push(format!("DEFAULT {}", default)),
                    None => parts.push("DEFAULT NULL".to_string()),
                }
            }
            if let Some(nullable) = change.nullable {
                let current: Option<&mut (String, bool)> = model
                    .columns
                    .iter_mut()
                    .find(|(column, held)| *column == name && *held != nullable);
                if let Some(current) = current {
                    parts.push(if nullable { "NULL" } else { "NOT NULL" }.to_string());
                    current.1 = nullable;
                }
            }
            if !parts.is_empty() {
                sql.push(format!(
                    "ALTER TABLE {} MODIFY ({} {})",
                    table,
                    quote(&name),
                    parts.join(" ")
                ));
            }
            if let Some(comment) = &change.comment {
                sql.push(comment_on_column(table, &name, comment));
            }
        }
        "drop_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&column_names(model), name, "column")?;
            sql.push(format!("ALTER TABLE {} DROP COLUMN {}", table, quote(name)));
            model.columns.retain(|(column, _)| column != name);
        }
        "set_primary_key" => {
            let keys: Vec<String> = list(&change.columns, "columns")?;
            for key in &keys {
                existing(&column_names(model), key, "column")?;
            }
            if let Some(primary) = model.primary.take() {
                sql.push(drop_constraint(table, &primary));
                model
                    .indexes
                    .retain(|(_, constraint)| constraint.as_deref() != Some(primary.as_str()));
            }
            if !keys.is_empty() {
                let primary: String = shortened(&format!("{}_PK", names.object));
                sql.push(format!(
                    "ALTER TABLE {} ADD CONSTRAINT {} PRIMARY KEY ({})",
                    table,
                    quote(&primary),
                    columns(&keys)
                ));
                model.indexes.push((primary.clone(), Some(primary.clone())));
                model.primary = Some(primary);
            }
        }
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            let indexes: Vec<String> = model.indexes.iter().map(|(name, _)| name.clone()).collect();
            unused(&indexes, &index.name, "index")?;
            covered(&column_names(model), &index.columns)?;
            if filled(&index.condition).is_some() {
                return Err("Oracle has no partial indexes".into());
            }
            let method: String = filled(&index.method)
                .unwrap_or("btree")
                .trim()
                .to_lowercase();
            if !INDEX_METHODS.contains(&method.as_str()) {
                return Err(format!("Unknown index method: {}", method).into());
            }
            if method == "bitmap" && index.unique {
                return Err("A bitmap index can't be unique".into());
            }
            let flavor: &str = match (index.unique, method.as_str()) {
                (true, _) => "UNIQUE ",
                (false, "bitmap") => "BITMAP ",
                _ => "",
            };
            sql.push(format!(
                "CREATE {}INDEX {}.{} ON {} ({})",
                flavor,
                quote(names.schema),
                quote(given(&index.name, "index name")?),
                table,
                columns(&index.columns)
            ));
            model.indexes.push((index.name.clone(), None));
        }
        "drop_index" => {
            let name: &str = named(&change.name, "name")?;
            let found: Option<(String, Option<String>)> = model
                .indexes
                .iter()
                .find(|(index, _)| index == name)
                .cloned();
            match found {
                Some((_, Some(constraint))) => {
                    sql.push(drop_constraint(table, &constraint));
                    if model.primary.as_deref() == Some(constraint.as_str()) {
                        model.primary = None;
                    }
                }
                Some((_, None)) => sql.push(format!(
                    "DROP INDEX {}.{}",
                    quote(names.schema),
                    quote(name)
                )),
                None => return Err(format!("No such index: {}", name).into()),
            }
            model.indexes.retain(|(index, _)| index != name);
        }
        "add_foreign_key" => {
            let key: &ForeignKey = need(&change.foreign_key, "foreign_key")?;
            let name: &str = given(&key.name, "foreign key name")?;
            unused(&model.foreign_keys, name, "foreign key")?;
            covered(&column_names(model), &key.columns)?;
            if key.references.columns.len() != key.columns.len() {
                return Err("A foreign key needs as many referenced columns as columns".into());
            }
            if !key.on_update.trim().eq_ignore_ascii_case("no action") {
                return Err("Oracle has no ON UPDATE actions".into());
            }
            let on_delete: &str = match key.on_delete.trim().to_lowercase().as_str() {
                "no action" | "restrict" => "",
                "cascade" => " ON DELETE CASCADE",
                "set null" => " ON DELETE SET NULL",
                action => return Err(format!("Oracle has no ON DELETE {}", action).into()),
            };
            let schema: &str = filled(&key.references.schema).unwrap_or(names.schema);
            sql.push(format!(
                "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}){}",
                table,
                quote(name),
                columns(&key.columns),
                quote(schema),
                quote(&key.references.table),
                columns(&key.references.columns),
                on_delete
            ));
            model.foreign_keys.push(name.to_string());
        }
        "drop_foreign_key" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.foreign_keys, name, "foreign key")?;
            sql.push(drop_constraint(table, name));
            model.foreign_keys.retain(|key| key != name);
        }
        "add_check" => {
            let check: &Check = need(&change.check, "check")?;
            let name: &str = given(&check.name, "check name")?;
            unused(&model.checks, name, "check")?;
            let expression: &str = given(&check.expression, "check expression")?;
            sql.push(format!(
                "ALTER TABLE {} ADD CONSTRAINT {} CHECK ({})",
                table,
                quote(name),
                expression
            ));
            model.checks.push(name.to_string());
        }
        "drop_check" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.checks, name, "check")?;
            sql.push(drop_constraint(table, name));
            model.checks.retain(|check| check != name);
        }
        "drop_trigger" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.triggers, name, "trigger")?;
            sql.push(format!(
                "DROP TRIGGER {}.{}",
                quote(names.schema),
                quote(name)
            ));
            model.triggers.retain(|trigger| trigger != name);
        }
        "set_comment" => {
            let comment: &str = change.comment.as_deref().unwrap_or_default();
            sql.push(format!(
                "COMMENT ON TABLE {} IS {}",
                table,
                string_literal(comment)
            ));
        }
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
                lines.push(format!("    {}", field(column)?));
            }
            let keys: Vec<String> = change.primary_key.clone().unwrap_or_default();
            for key in &keys {
                existing(&seen, key, "column")?;
            }
            if !keys.is_empty() {
                lines.push(format!(
                    "    CONSTRAINT {} PRIMARY KEY ({})",
                    quote(&shortened(&format!("{}_PK", names.object))),
                    columns(&keys)
                ));
            }
            sql.push(format!(
                "CREATE TABLE {} (\n{}\n)",
                table,
                lines.join(",\n")
            ));
            for column in &fields {
                if let Some(comment) = filled(&column.comment) {
                    sql.push(comment_on_column(table, &column.name, comment));
                }
            }
        }
        "rename_table" => {
            let name: &str = named(&change.name, "name")?;
            sql.push(format!("ALTER TABLE {} RENAME TO {}", table, quote(name)));
        }
        "copy_table" => {
            let name: &str = named(&change.name, "name")?;
            sql.extend(copy(model, names, name, change.data));
        }
        "drop_table" => sql.push(format!("DROP TABLE {}", table)),
        "truncate_table" => sql.push(format!("TRUNCATE TABLE {}", table)),
        op => return Err(format!("Unknown op: {}", op).into()),
    }

    Ok(sql)
}

// Constraint and index names are unique per schema, so the copy's keys and checks are named by
// the server and its indexes get the copy's name in place of the original's.
fn copy(model: &Model, names: &Names, name: &str, data: bool) -> Vec<String> {
    let copy: String = format!("{}.{}", quote(names.schema), quote(name));
    let mut sql: Vec<String> = vec![format!(
        "CREATE TABLE {} AS SELECT * FROM {} WHERE 1 = 0",
        copy, names.table
    )];
    for (column, default) in &model.defaults {
        sql.push(format!(
            "ALTER TABLE {} MODIFY ({} DEFAULT {})",
            copy,
            quote(column),
            default
        ));
    }
    if !model.keys.is_empty() {
        sql.push(format!(
            "ALTER TABLE {} ADD PRIMARY KEY ({})",
            copy,
            columns(&model.keys)
        ));
    }
    for unique in &model.uniques {
        sql.push(format!(
            "ALTER TABLE {} ADD UNIQUE ({})",
            copy,
            columns(unique)
        ));
    }
    for expression in &model.expressions {
        sql.push(format!("ALTER TABLE {} ADD CHECK ({})", copy, expression));
    }
    for index in &model.plain {
        let renamed: String = match index.name.strip_prefix(names.object) {
            Some(rest) if !rest.is_empty() => format!("{}{}", name, rest),
            _ => format!("{}_{}", name, index.name),
        };
        let flavor: &str = match (index.unique, index.method.as_deref()) {
            (true, _) => "UNIQUE ",
            (false, Some("bitmap")) => "BITMAP ",
            _ => "",
        };
        sql.push(format!(
            "CREATE {}INDEX {}.{} ON {} ({})",
            flavor,
            quote(names.schema),
            quote(&shortened(&renamed)),
            copy,
            expressions(&index.columns, &column_names(model))
        ));
    }
    if data {
        let copied: String = columns(&model.copied);
        sql.push(format!(
            "INSERT INTO {} ({}) SELECT {} FROM {}",
            copy, copied, copied, names.table
        ));
    }

    sql
}

pub fn expressions(parts: &[String], known: &[String]) -> String {
    parts
        .iter()
        .map(|part| {
            if known.contains(part) {
                quote(part)
            } else {
                part.clone()
            }
        })
        .collect::<Vec<String>>()
        .join(", ")
}

fn field(column: &Field) -> Result<String, Error> {
    let name: &str = given(&column.name, "column name")?;
    check_type(&column.r#type)?;
    let mut sql: String = format!("{} {}", quote(name), column.r#type);
    if let Some(default) = filled(&column.default) {
        if default
            .trim_start()
            .to_uppercase()
            .starts_with("GENERATED ")
        {
            sql.push_str(&format!(" {}", default));
        } else {
            sql.push_str(&format!(" DEFAULT {}", default));
        }
    }
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }

    Ok(sql)
}

fn covered(known: &[String], names: &[String]) -> Result<(), Error> {
    if names.is_empty() {
        return Err("Missing columns".into());
    }
    for name in names {
        existing(known, name, "column")?;
    }

    Ok(())
}

fn comment_on_column(table: &str, column: &str, comment: &str) -> String {
    format!(
        "COMMENT ON COLUMN {}.{} IS {}",
        table,
        quote(column),
        string_literal(comment)
    )
}

fn drop_constraint(table: &str, name: &str) -> String {
    format!("ALTER TABLE {} DROP CONSTRAINT {}", table, quote(name))
}

fn shortened(name: &str) -> String {
    let mut end: usize = name.len().min(MAX_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }

    name[..end].to_string()
}
