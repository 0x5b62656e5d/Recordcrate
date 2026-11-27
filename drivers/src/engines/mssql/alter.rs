use super::execute::execute;
use super::structure::{ACTIONS, INDEX_METHODS, Inspected, describe, listed};
use super::{Connection, describe_error, quote, unicode_literal};
use crate::Error;
use crate::engines::structure::{
    self, Check, Definition, Field, ForeignKey, Index, check_type, existing, filled, given, list,
    named, need, numbered, unused,
};
use crate::params::Edit;

const IDENTITY_FIXED: &str =
    "Microsoft SQL Server can't add or remove IDENTITY on an existing column";

pub struct Step {
    pub change: usize,
    pub sql: String,
}

struct Model {
    checks: Vec<String>,
    columns: Vec<Spot>,
    comment: bool,
    constraints: Vec<String>,
    foreign_keys: Vec<String>,
    indexes: Vec<String>,
    primary: Option<String>,
    triggers: Vec<String>,
}

struct Spot {
    comment: bool,
    default: Option<String>,
    default_name: Option<String>,
    name: String,
    nullable: bool,
    r#type: String,
}

struct Names<'a> {
    current: Option<&'a Inspected>,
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
            comment: false,
            constraints: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            primary: None,
            triggers: Vec::new(),
        },
    };
    let names: Names = Names {
        current,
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

pub async fn run(client: &mut Connection, steps: &[Step]) -> Result<(), Error> {
    execute(client, "BEGIN TRANSACTION").await?;
    for step in steps {
        if let Err(err) = execute(client, &step.sql).await {
            if let Err(rollback) = execute(client, "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION").await
            {
                log::warn!("Could not roll back structure changes: {}", rollback);
            }

            return Err(match err.downcast::<tiberius::error::Error>() {
                Ok(err) => match *err {
                    tiberius::error::Error::Server(token) => format!(
                        "Change {}: {}",
                        step.change,
                        describe_error(tiberius::error::Error::Server(token))
                    )
                    .into(),
                    err => err.into(),
                },
                Err(err) => err,
            });
        }
    }
    execute(client, "COMMIT TRANSACTION").await?;

    Ok(())
}

fn model(current: &Inspected) -> Model {
    let definition: &Definition = &current.definition;

    Model {
        checks: definition
            .checks
            .iter()
            .map(|check| check.name.clone())
            .collect(),
        columns: definition
            .columns
            .iter()
            .map(|column| Spot {
                comment: current
                    .comments
                    .get(&column.name)
                    .copied()
                    .unwrap_or_default(),
                default: column.default.clone(),
                default_name: current.defaults.get(&column.name).cloned(),
                name: column.name.clone(),
                nullable: column.nullable,
                r#type: column.r#type.clone(),
            })
            .collect(),
        comment: definition.comment.is_some(),
        constraints: current.constraints.clone(),
        foreign_keys: definition
            .foreign_keys
            .iter()
            .map(|key| key.name.clone())
            .collect(),
        indexes: definition
            .indexes
            .iter()
            .map(|index| index.name.clone())
            .collect(),
        primary: current.primary.clone(),
        triggers: definition
            .triggers
            .iter()
            .map(|trigger| trigger.name.clone())
            .collect(),
    }
}

fn step(model: &mut Model, names: &Names, change: &Edit) -> Result<Vec<String>, Error> {
    let table: &str = &names.table;
    let mut sql: Vec<String> = Vec::new();
    match change.op.as_str() {
        "add_column" => {
            let column: &Field = need(&change.column, "column")?;
            unused(&column_names(model), &column.name, "column")?;
            let constraint: String = default_name(names.object, &column.name);
            let filled_in: bool = column.nullable
                && filled(&column.default).is_some_and(|default| identity(default).is_none());
            sql.push(format!(
                "ALTER TABLE {} ADD {}{}",
                table,
                field(column, &constraint)?,
                if filled_in { " WITH VALUES" } else { "" }
            ));
            if let Some(comment) = filled(&column.comment) {
                sql.push(describe(
                    names.schema,
                    "TABLE",
                    names.object,
                    Some(&column.name),
                    Some(comment),
                    false,
                ));
            }
            model.columns.push(Spot {
                comment: filled(&column.comment).is_some(),
                default: filled(&column.default).map(str::to_string),
                default_name: match filled(&column.default) {
                    Some(default) if identity(default).is_none() => Some(constraint),
                    _ => None,
                },
                name: column.name.clone(),
                nullable: column.nullable,
                r#type: column.r#type.clone(),
            });
        }
        "alter_column" => {
            let mut name: String = named(&change.name, "name")?.to_string();
            existing(&column_names(model), &name, "column")?;
            if let Some(rename) = filled(&change.rename).filter(|rename| *rename != name) {
                unused(&column_names(model), rename, "column")?;
                sql.push(format!(
                    "EXEC sp_rename {}, {}, N'COLUMN'",
                    unicode_literal(&format!("{}.{}", table, quote(&name))),
                    unicode_literal(rename)
                ));
                for column in model
                    .columns
                    .iter_mut()
                    .filter(|column| column.name == name)
                {
                    column.name = rename.to_string();
                }
                name = rename.to_string();
            }
            let position: usize = model
                .columns
                .iter()
                .position(|column| column.name == name)
                .ok_or_else(|| format!("No such column: {}", name))?;

            let current: &Spot = &model.columns[position];
            let was_identity: bool = current.default.as_deref().and_then(identity).is_some();
            let default: Option<Option<String>> = change
                .default
                .as_ref()
                .map(|_| filled(&change.default).map(str::to_string));
            if let Some(default) = &default {
                let wants_identity: bool = default.as_deref().and_then(identity).is_some();
                let same: bool = default.as_deref() == current.default.as_deref();
                if (was_identity || wants_identity) && !same {
                    return Err(IDENTITY_FIXED.into());
                }
            }
            let retyped: Option<String> = match &change.r#type {
                Some(r#type) if *r#type != current.r#type => {
                    check_type(r#type)?;
                    Some(r#type.clone())
                }
                _ => None,
            };
            let renullable: Option<bool> = change
                .nullable
                .filter(|nullable| *nullable != current.nullable);
            let redefault: bool = match &default {
                Some(default) => default.as_deref() != current.default.as_deref() && !was_identity,
                None => false,
            };
            let moving: bool = redefault || (retyped.is_some() && current.default_name.is_some());

            let column: &mut Spot = &mut model.columns[position];
            let dropped: Option<String> = if moving {
                column.default_name.take()
            } else {
                None
            };
            if let Some(constraint) = &dropped {
                sql.push(drop_constraint(table, constraint));
            }
            if retyped.is_some() || renullable.is_some() {
                if let Some(r#type) = &retyped {
                    column.r#type = r#type.clone();
                }
                if let Some(nullable) = renullable {
                    column.nullable = nullable;
                }
                sql.push(format!(
                    "ALTER TABLE {} ALTER COLUMN {} {} {}",
                    table,
                    quote(&column.name),
                    column.r#type,
                    if column.nullable { "NULL" } else { "NOT NULL" }
                ));
            }
            if redefault {
                column.default = default.clone().flatten();
            }
            let restored: Option<String> = if moving { column.default.clone() } else { None };
            if let Some(expression) = restored {
                let constraint: String =
                    dropped.unwrap_or_else(|| default_name(names.object, &column.name));
                sql.push(format!(
                    "ALTER TABLE {} ADD CONSTRAINT {} DEFAULT {} FOR {}",
                    table,
                    quote(&constraint),
                    expression,
                    quote(&column.name)
                ));
                column.default_name = Some(constraint);
            }
            if change.comment.is_some() {
                let comment: Option<&str> = filled(&change.comment);
                if comment.is_some() || column.comment {
                    sql.push(describe(
                        names.schema,
                        "TABLE",
                        names.object,
                        Some(&column.name),
                        comment,
                        column.comment,
                    ));
                }
                column.comment = comment.is_some();
            }
        }
        "drop_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&column_names(model), name, "column")?;
            let constraint: Option<String> = model
                .columns
                .iter()
                .find(|column| column.name == name)
                .and_then(|column| column.default_name.clone());
            if let Some(constraint) = constraint {
                sql.push(drop_constraint(table, &constraint));
            }
            sql.push(format!("ALTER TABLE {} DROP COLUMN {}", table, quote(name)));
            model.columns.retain(|column| column.name != name);
        }
        "set_primary_key" => {
            let keys: Vec<String> = list(&change.columns, "columns")?;
            for key in &keys {
                existing(&column_names(model), key, "column")?;
            }
            let constraint: String = match model.primary.take() {
                Some(primary) => {
                    sql.push(drop_constraint(table, &primary));
                    model.indexes.retain(|index| *index != primary);
                    model.constraints.retain(|index| *index != primary);

                    primary
                }
                None => format!("PK_{}", names.object),
            };
            if !keys.is_empty() {
                sql.push(format!(
                    "ALTER TABLE {} ADD CONSTRAINT {} PRIMARY KEY ({})",
                    table,
                    quote(&constraint),
                    listed(&keys)
                ));
                model.indexes.push(constraint.clone());
                model.constraints.push(constraint.clone());
                model.primary = Some(constraint);
            }
        }
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            let name: &str = given(&index.name, "index name")?;
            unused(&model.indexes, name, "index")?;
            covered(&column_names(model), &index.columns)?;
            let method: String = match filled(&index.method) {
                Some(method) => {
                    let method: String = method.trim().to_lowercase();
                    if !INDEX_METHODS.contains(&method.as_str()) {
                        return Err(format!("Unknown index method: {}", method).into());
                    }

                    format!("{} ", method.to_uppercase())
                }
                None => String::new(),
            };
            let mut create: String = format!(
                "CREATE {}{}INDEX {} ON {} ({})",
                if index.unique { "UNIQUE " } else { "" },
                method,
                quote(name),
                table,
                listed(&index.columns)
            );
            if let Some(condition) = filled(&index.condition) {
                create.push_str(&format!(" WHERE {}", condition));
            }
            sql.push(create);
            model.indexes.push(name.to_string());
        }
        "drop_index" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.indexes, name, "index")?;
            if model.constraints.iter().any(|index| index == name) {
                sql.push(drop_constraint(table, name));
                if model.primary.as_deref() == Some(name) {
                    model.primary = None;
                }
            } else {
                sql.push(format!("DROP INDEX {} ON {}", quote(name), table));
            }
            model.indexes.retain(|index| index != name);
            model.constraints.retain(|index| index != name);
        }
        "add_foreign_key" => {
            let key: &ForeignKey = need(&change.foreign_key, "foreign_key")?;
            let name: &str = given(&key.name, "foreign key name")?;
            unused(&model.foreign_keys, name, "foreign key")?;
            covered(&column_names(model), &key.columns)?;
            if key.references.columns.len() != key.columns.len() {
                return Err("A foreign key needs as many referenced columns as columns".into());
            }
            let schema: &str = filled(&key.references.schema).unwrap_or(names.schema);
            sql.push(format!(
                "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}) \
                 ON UPDATE {} ON DELETE {}",
                table,
                quote(name),
                listed(&key.columns),
                quote(schema),
                quote(&key.references.table),
                listed(&key.references.columns),
                action(&key.on_update)?,
                action(&key.on_delete)?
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
            let comment: Option<&str> = filled(&change.comment);
            if comment.is_some() || model.comment {
                sql.push(describe(
                    names.schema,
                    "TABLE",
                    names.object,
                    None,
                    comment,
                    model.comment,
                ));
            }
            model.comment = comment.is_some();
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
                lines.push(format!(
                    "    {}",
                    field(column, &default_name(names.object, &column.name))?
                ));
            }
            let keys: Vec<String> = change.primary_key.clone().unwrap_or_default();
            for key in &keys {
                existing(&seen, key, "column")?;
            }
            if !keys.is_empty() {
                lines.push(format!(
                    "    CONSTRAINT {} PRIMARY KEY ({})",
                    quote(&format!("PK_{}", names.object)),
                    listed(&keys)
                ));
            }
            sql.push(format!(
                "CREATE TABLE {} (\n{}\n)",
                table,
                lines.join(",\n")
            ));
            for column in &fields {
                if let Some(comment) = filled(&column.comment) {
                    sql.push(describe(
                        names.schema,
                        "TABLE",
                        names.object,
                        Some(&column.name),
                        Some(comment),
                        false,
                    ));
                }
            }
        }
        "rename_table" => {
            let name: &str = named(&change.name, "name")?;
            sql.push(format!(
                "EXEC sp_rename {}, {}",
                unicode_literal(table),
                unicode_literal(name)
            ));
        }
        "copy_table" => {
            let name: &str = named(&change.name, "name")?;
            let definition: &Definition = &names.current.ok_or("Nothing to copy")?.definition;
            let copy: String = format!("{}.{}", quote(names.schema), quote(name));
            let rows: &str = if change.data { "" } else { " WHERE 1 = 0" };
            sql.push(format!("SELECT * INTO {} FROM {}{}", copy, table, rows));
            for index in &definition.indexes {
                let method: String = match index.method.as_deref() {
                    Some(method @ ("clustered" | "nonclustered")) => {
                        format!("{} ", method.to_uppercase())
                    }
                    Some("columnstore") => continue,
                    _ => String::new(),
                };
                if index.primary {
                    sql.push(format!(
                        "ALTER TABLE {} ADD PRIMARY KEY {}({})",
                        copy,
                        method,
                        listed(&index.columns)
                    ));

                    continue;
                }
                let mut create: String = format!(
                    "CREATE {}{}INDEX {} ON {} ({})",
                    if index.unique { "UNIQUE " } else { "" },
                    method,
                    quote(&index.name),
                    copy,
                    listed(&index.columns)
                );
                if let Some(condition) = filled(&index.condition) {
                    create.push_str(&format!(" WHERE {}", condition));
                }
                sql.push(create);
            }
            for column in &definition.columns {
                let default: Option<&str> =
                    filled(&column.default).filter(|default| !default.starts_with("IDENTITY("));
                if let Some(default) = default {
                    sql.push(format!(
                        "ALTER TABLE {} ADD DEFAULT ({}) FOR {}",
                        copy,
                        default,
                        quote(&column.name)
                    ));
                }
            }
            for check in &definition.checks {
                sql.push(format!(
                    "ALTER TABLE {} ADD CHECK ({})",
                    copy, check.expression
                ));
            }
        }
        "drop_table" => sql.push(format!("DROP TABLE {}", table)),
        "truncate_table" => sql.push(format!("TRUNCATE TABLE {}", table)),
        op => return Err(format!("Unknown op: {}", op).into()),
    }

    Ok(sql)
}

fn field(column: &Field, constraint: &str) -> Result<String, Error> {
    let name: &str = given(&column.name, "column name")?;
    check_type(&column.r#type)?;
    let mut sql: String = format!("{} {}", quote(name), column.r#type);
    let default: Option<&str> = filled(&column.default);
    if let Some(identity) = default.and_then(identity) {
        sql.push_str(&format!(" {}", identity));
    }
    sql.push_str(if column.nullable {
        " NULL"
    } else {
        " NOT NULL"
    });
    if let Some(default) = default.filter(|default| identity(default).is_none()) {
        sql.push_str(&format!(
            " CONSTRAINT {} DEFAULT {}",
            quote(constraint),
            default
        ));
    }

    Ok(sql)
}

fn identity(default: &str) -> Option<String> {
    let compact: String = default
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>()
        .to_uppercase();
    let arguments: &str = compact.strip_prefix("IDENTITY")?;
    if arguments.is_empty() {
        return Some("IDENTITY".to_string());
    }
    let inner: &str = arguments.strip_prefix('(')?.strip_suffix(')')?;
    let valid: bool = inner.split(',').count() == 2
        && inner.split(',').all(|part| {
            let digits: &str = part.strip_prefix('-').unwrap_or(part);
            !digits.is_empty() && digits.chars().all(|character| character.is_ascii_digit())
        });
    if !valid {
        return None;
    }

    Some(format!("IDENTITY({})", inner))
}

fn column_names(model: &Model) -> Vec<String> {
    model
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect()
}

fn default_name(object: &str, column: &str) -> String {
    format!("DF_{}_{}", object, column)
}

fn drop_constraint(table: &str, name: &str) -> String {
    format!("ALTER TABLE {} DROP CONSTRAINT {}", table, quote(name))
}

fn action(action: &str) -> Result<String, Error> {
    let lower: String = action.trim().to_lowercase();
    if !ACTIONS.contains(&lower.as_str()) {
        return Err(format!("Invalid action: {}", action).into());
    }

    Ok(lower.to_uppercase())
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
