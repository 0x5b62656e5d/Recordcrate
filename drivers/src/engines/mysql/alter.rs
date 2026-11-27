use super::structure::{ACTIONS, Attributes, Inspected};
use super::{db_error, quote, text_literal};
use crate::Error;
use crate::engines::reconnect;
use crate::engines::structure::{
    self, Check, Definition, Field, ForeignKey, Index, existing, filled, given, label, list, named,
    need, numbered, unused,
};
use crate::params::Edit;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Statement};

pub struct Step {
    pub changes: Vec<usize>,
    pub prepared: bool,
    pub sql: String,
}

struct Model {
    checks: Vec<String>,
    columns: Vec<(Field, Attributes)>,
    foreign_keys: Vec<String>,
    indexes: Vec<String>,
    primary: bool,
    triggers: Vec<String>,
}

enum Planned {
    After(String),
    Clause(String),
    Whole(String),
}

pub fn plan(
    mariadb: bool,
    database: &str,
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
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            primary: false,
            triggers: Vec::new(),
        },
    };
    let table: String = format!("{}.{}", quote(database), quote(object));

    let mut clauses: Vec<(usize, String)> = Vec::new();
    let mut steps: Vec<Step> = Vec::new();
    let mut after: Vec<Step> = Vec::new();
    for (index, change) in changes.iter().enumerate() {
        let number: usize = index + 1;
        let planned: Vec<Planned> =
            numbered(number, step(&mut model, mariadb, database, &table, change))?;
        for planned in planned {
            match planned {
                Planned::After(sql) => after.push(Step {
                    changes: vec![number],
                    prepared: false,
                    sql,
                }),
                Planned::Clause(sql) => clauses.push((number, sql)),
                Planned::Whole(sql) => steps.push(Step {
                    changes: vec![number],
                    prepared: true,
                    sql,
                }),
            }
        }
    }

    if !clauses.is_empty() {
        let mut numbers: Vec<usize> = clauses.iter().map(|(number, _)| *number).collect();
        numbers.dedup();
        let parts: Vec<&str> = clauses.iter().map(|(_, sql)| sql.as_str()).collect();
        steps.push(Step {
            changes: numbers,
            prepared: true,
            sql: format!("ALTER TABLE {}\n    {}", table, parts.join(",\n    ")),
        });
    }
    steps.extend(after);

    Ok(steps)
}

pub async fn run(conn: &mut Conn, steps: &[Step]) -> Result<(), Error> {
    let mut applied: Vec<usize> = Vec::new();
    for step in steps {
        let outcome: Result<(), mysql_async::Error> = if step.prepared {
            prepared(conn, &step.sql).await
        } else {
            conn.query_drop(step.sql.as_str()).await
        };
        if let Err(err) = outcome {
            let err: Error = db_error(err);
            if reconnect::is_lost(&err) {
                return Err(err);
            }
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
        applied.extend(&step.changes);
    }

    Ok(())
}

async fn prepared(conn: &mut Conn, sql: &str) -> Result<(), mysql_async::Error> {
    let statement: Statement = conn.prep(sql).await?;
    let outcome: Result<(), mysql_async::Error> = conn.exec_drop(&statement, ()).await;
    conn.close(statement).await?;

    outcome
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
            .cloned()
            .zip(current.attributes.iter().cloned())
            .collect(),
        foreign_keys: definition
            .foreign_keys
            .iter()
            .map(|key| key.name.clone())
            .collect(),
        indexes: definition
            .indexes
            .iter()
            .filter(|index| !index.primary)
            .map(|index| index.name.clone())
            .collect(),
        primary: !definition.primary_key.is_empty(),
        triggers: definition
            .triggers
            .iter()
            .map(|trigger| trigger.name.clone())
            .collect(),
    }
}

fn step(
    model: &mut Model,
    mariadb: bool,
    database: &str,
    table: &str,
    change: &Edit,
) -> Result<Vec<Planned>, Error> {
    let names: Vec<String> = model
        .columns
        .iter()
        .map(|(column, _)| column.name.clone())
        .collect();
    let mut planned: Vec<Planned> = Vec::new();
    match change.op.as_str() {
        "add_column" => {
            let column: &Field = need(&change.column, "column")?;
            unused(&names, &column.name, "column")?;
            let attributes: Attributes = Attributes::default();
            planned.push(Planned::Clause(format!(
                "ADD COLUMN {}",
                definition(column, &attributes)?
            )));
            model.columns.push((column.clone(), attributes));
        }
        "alter_column" => {
            let name: &str = named(&change.name, "name")?;
            let position: usize = match names.iter().position(|column| column == name) {
                Some(position) => position,
                None => return Err(format!("No such column: {}", name).into()),
            };
            let (mut column, attributes): (Field, Attributes) = model.columns[position].clone();
            if let Some(rename) = filled(&change.rename).filter(|rename| *rename != name) {
                unused(&names, rename, "column")?;
                column.name = rename.to_string();
            }
            if let Some(r#type) = &change.r#type {
                column.r#type = r#type.clone();
            }
            if let Some(nullable) = change.nullable {
                column.nullable = nullable;
            }
            if change.default.is_some() {
                column.default = filled(&change.default).map(str::to_string);
            }
            if change.comment.is_some() {
                column.comment = filled(&change.comment).map(str::to_string);
            }
            planned.push(Planned::Clause(format!(
                "CHANGE COLUMN {} {}",
                quote(name),
                definition(&column, &attributes)?
            )));
            model.columns[position] = (column, attributes);
        }
        "drop_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&names, name, "column")?;
            planned.push(Planned::Clause(format!("DROP COLUMN {}", quote(name))));
            model.columns.retain(|(column, _)| column.name != name);
        }
        "set_primary_key" => {
            let keys: Vec<String> = list(&change.columns, "columns")?;
            for key in &keys {
                existing(&names, key, "column")?;
            }
            if model.primary {
                planned.push(Planned::Clause("DROP PRIMARY KEY".to_string()));
            }
            if !keys.is_empty() {
                planned.push(Planned::Clause(format!(
                    "ADD PRIMARY KEY ({})",
                    listed(&keys)
                )));
            }
            model.primary = !keys.is_empty();
        }
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            let name: &str = given(&index.name, "index name")?;
            unused(&model.indexes, name, "index")?;
            covered(&names, &index.columns)?;
            if filled(&index.condition).is_some() {
                return Err("MySQL indexes can't have a WHERE condition".into());
            }
            let unique: &str = if index.unique { "UNIQUE " } else { "" };
            let method: Option<String> =
                filled(&index.method).map(|method| method.trim().to_lowercase());
            let clause: String = match method.as_deref() {
                None => format!(
                    "ADD {}INDEX {} ({})",
                    unique,
                    quote(name),
                    listed(&index.columns)
                ),
                Some(method @ ("btree" | "hash")) => format!(
                    "ADD {}INDEX {} ({}) USING {}",
                    unique,
                    quote(name),
                    listed(&index.columns),
                    method.to_uppercase()
                ),
                Some(method @ ("fulltext" | "spatial")) if index.unique => {
                    return Err(format!("A {} index can't be unique", method).into());
                }
                Some(method @ ("fulltext" | "spatial")) => format!(
                    "ADD {} INDEX {} ({})",
                    method.to_uppercase(),
                    quote(name),
                    listed(&index.columns)
                ),
                Some(method) => return Err(format!("Unknown index method: {}", method).into()),
            };
            planned.push(Planned::Clause(clause));
            model.indexes.push(name.to_string());
        }
        "drop_index" => {
            let name: &str = named(&change.name, "name")?;
            if name == "PRIMARY" && model.primary {
                planned.push(Planned::Clause("DROP PRIMARY KEY".to_string()));
                model.primary = false;
            } else {
                existing(&model.indexes, name, "index")?;
                planned.push(Planned::Clause(format!("DROP INDEX {}", quote(name))));
                model.indexes.retain(|index| index != name);
            }
        }
        "add_foreign_key" => {
            let key: &ForeignKey = need(&change.foreign_key, "foreign_key")?;
            let name: &str = given(&key.name, "foreign key name")?;
            unused(&model.foreign_keys, name, "foreign key")?;
            covered(&names, &key.columns)?;
            if key.references.columns.len() != key.columns.len() {
                return Err("A foreign key needs as many referenced columns as columns".into());
            }
            let schema: &str = filled(&key.references.schema).unwrap_or(database);
            planned.push(Planned::Clause(format!(
                "ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}) ON UPDATE {} ON DELETE {}",
                quote(name),
                listed(&key.columns),
                quote(schema),
                quote(&key.references.table),
                listed(&key.references.columns),
                action(&key.on_update)?,
                action(&key.on_delete)?
            )));
            model.foreign_keys.push(name.to_string());
        }
        "drop_foreign_key" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.foreign_keys, name, "foreign key")?;
            planned.push(Planned::Clause(format!("DROP FOREIGN KEY {}", quote(name))));
            model.foreign_keys.retain(|key| key != name);
        }
        "add_check" => {
            let check: &Check = need(&change.check, "check")?;
            let name: &str = given(&check.name, "check name")?;
            unused(&model.checks, name, "check")?;
            let expression: &str = given(&check.expression, "check expression")?;
            planned.push(Planned::Clause(format!(
                "ADD CONSTRAINT {} CHECK ({})",
                quote(name),
                expression
            )));
            model.checks.push(name.to_string());
        }
        "drop_check" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.checks, name, "check")?;
            let keyword: &str = if mariadb { "CONSTRAINT" } else { "CHECK" };
            planned.push(Planned::Clause(format!("DROP {} {}", keyword, quote(name))));
            model.checks.retain(|check| check != name);
        }
        "drop_trigger" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.triggers, name, "trigger")?;
            planned.push(Planned::After(format!(
                "DROP TRIGGER {}.{}",
                quote(database),
                quote(name)
            )));
            model.triggers.retain(|trigger| trigger != name);
        }
        "set_comment" => {
            let comment: &str = filled(&change.comment).unwrap_or_default();
            planned.push(Planned::Clause(format!(
                "COMMENT = {}",
                text_literal(comment)
            )));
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
                    definition(column, &Attributes::default())?
                ));
            }
            let keys: Vec<String> = change.primary_key.clone().unwrap_or_default();
            for key in &keys {
                existing(&seen, key, "column")?;
            }
            if !keys.is_empty() {
                lines.push(format!("    PRIMARY KEY ({})", listed(&keys)));
            }
            planned.push(Planned::Whole(format!(
                "CREATE TABLE {} (\n{}\n)",
                table,
                lines.join(",\n")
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
                "CREATE TABLE {} LIKE {}",
                copy, table
            )));
            if change.data {
                let copied: Vec<String> = model
                    .columns
                    .iter()
                    .filter(|(_, attributes)| attributes.generated.is_none())
                    .map(|(column, _)| column.name.clone())
                    .collect();
                let copied: String = listed(&copied);
                planned.push(Planned::Whole(format!(
                    "INSERT INTO {} ({}) SELECT {} FROM {}",
                    copy, copied, copied, table
                )));
            }
        }
        "drop_table" => planned.push(Planned::Whole(format!("DROP TABLE {}", table))),
        "truncate_table" => planned.push(Planned::Whole(format!("TRUNCATE TABLE {}", table))),
        op => return Err(format!("Unknown op: {}", op).into()),
    }

    Ok(planned)
}

fn definition(column: &Field, attributes: &Attributes) -> Result<String, Error> {
    let name: &str = given(&column.name, "column name")?;
    check_type(&column.r#type)?;
    let mut sql: String = format!("{} {}", quote(name), column.r#type);
    if let Some(generated) = &attributes.generated {
        sql.push_str(&format!(" {}", generated));
    }
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    if let Some(default) = filled(&column.default) {
        sql.push_str(&format!(" DEFAULT {}", default));
    }
    if let Some(on_update) = &attributes.on_update {
        sql.push_str(&format!(" ON UPDATE {}", on_update));
    }
    if attributes.increments {
        sql.push_str(" AUTO_INCREMENT");
    }
    if attributes.invisible {
        sql.push_str(" INVISIBLE");
    }
    if let Some(comment) = filled(&column.comment) {
        sql.push_str(&format!(" COMMENT {}", text_literal(comment)));
    }
    if let Some(check) = &attributes.check {
        sql.push_str(&format!(" CHECK ({})", check));
    }

    Ok(sql)
}

fn check_type(r#type: &str) -> Result<(), Error> {
    let mut outside: String = String::new();
    let mut quoted: bool = false;
    let mut characters = r#type.chars().peekable();
    while let Some(character) = characters.next() {
        match (quoted, character) {
            (false, '\'') => quoted = true,
            (true, '\'') if characters.peek() == Some(&'\'') => {
                characters.next();
            }
            (true, '\'') => {
                quoted = false;
                outside.push('x');
            }
            (true, _) => {}
            (false, character) => outside.push(character),
        }
    }
    if r#type.trim().is_empty() {
        return Err("Missing type".into());
    }
    if quoted || structure::check_type(&outside).is_err() {
        return Err(format!("Invalid type: {}", r#type).into());
    }

    Ok(())
}

fn action(action: &str) -> Result<String, Error> {
    let lower: String = action.trim().to_lowercase();
    if !ACTIONS.contains(&lower.as_str()) {
        return Err(format!("Invalid action: {}", action).into());
    }

    Ok(lower.to_uppercase())
}

fn listed(names: &[String]) -> String {
    names
        .iter()
        .map(|name| quote(name))
        .collect::<Vec<String>>()
        .join(", ")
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
