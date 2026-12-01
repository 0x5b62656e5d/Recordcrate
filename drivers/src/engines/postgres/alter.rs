use super::structure::Inspected;
use super::{Flavor, db_error};
use crate::Error;
use crate::engines::reconnect;
use crate::engines::structure::{
    self, Check, Definition, Field, ForeignKey, Index, action, check_type, columns, existing,
    filled, given, label, list, named, need, numbered, unused,
};
use crate::engines::{quote, string_literal};
use crate::params::Edit;
use tokio_postgres::Client;

pub struct Step {
    pub change: usize,
    pub sql: String,
}

struct Model {
    checks: Vec<String>,
    columns: Vec<String>,
    copied: Vec<String>,
    foreign_keys: Vec<String>,
    identities: Vec<String>,
    serials: Vec<String>,
    indexes: Vec<(String, Option<String>)>,
    methods: Vec<String>,
    primary: Option<String>,
    triggers: Vec<String>,
}

struct Names<'a> {
    flavor: Flavor,
    object: &'a str,
    schema: &'a str,
    table: String,
}

pub fn plan(
    flavor: Flavor,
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
            foreign_keys: Vec::new(),
            identities: Vec::new(),
            serials: Vec::new(),
            indexes: Vec::new(),
            methods: Vec::new(),
            primary: None,
            triggers: Vec::new(),
        },
    };
    let names: Names = Names {
        flavor,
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

pub async fn run(client: &Client, flavor: Flavor, steps: &[Step]) -> Result<(), Error> {
    // CockroachDB and YugabyteDB commit each schema change on its own, even inside a transaction.
    if flavor != Flavor::Postgres {
        return run_each(client, steps).await;
    }

    client.batch_execute("BEGIN").await.map_err(db_error)?;
    for step in steps {
        if let Err(err) = client.execute(step.sql.as_str(), &[]).await {
            if let Err(rollback) = client.batch_execute("ROLLBACK").await {
                log::warn!("Could not roll back structure changes: {}", rollback);
            }

            return Err(reconnect::labelled(
                format!("Change {}", step.change),
                db_error(err),
            ));
        }
    }
    client.batch_execute("COMMIT").await.map_err(db_error)?;

    Ok(())
}

async fn run_each(client: &Client, steps: &[Step]) -> Result<(), Error> {
    let mut applied: Vec<usize> = Vec::new();
    for step in steps {
        if let Err(err) = client.batch_execute(&step.sql).await {
            let err: Error = db_error(err);
            if reconnect::is_lost(&err) {
                return Err(err);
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

    Ok(())
}

fn model(current: &Inspected) -> Model {
    let definition: &Definition = &current.definition;
    let constraint = |name: &str| {
        current
            .constraints
            .iter()
            .find(|(index, _)| index == name)
            .map(|(_, constraint)| constraint.clone())
    };

    Model {
        checks: definition
            .checks
            .iter()
            .map(|check| check.name.clone())
            .collect(),
        columns: definition
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect(),
        copied: definition
            .columns
            .iter()
            .filter(|column| !current.generated.contains(&column.name))
            .map(|column| column.name.clone())
            .collect(),
        foreign_keys: definition
            .foreign_keys
            .iter()
            .map(|key| key.name.clone())
            .collect(),
        identities: current.identities.clone(),
        serials: current.serials.clone(),
        indexes: definition
            .indexes
            .iter()
            .map(|index| (index.name.clone(), constraint(&index.name)))
            .collect(),
        methods: definition.options.index_methods.clone(),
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
    }
}

fn step(model: &mut Model, names: &Names, change: &Edit) -> Result<Vec<String>, Error> {
    let table: &str = &names.table;
    let mut sql: Vec<String> = Vec::new();
    match change.op.as_str() {
        "add_column" => {
            let column: &Field = need(&change.column, "column")?;
            unused(&model.columns, &column.name, "column")?;
            sql.push(format!(
                "ALTER TABLE {} ADD COLUMN {}",
                table,
                field(column)?
            ));
            if let Some(comment) = filled(&column.comment) {
                sql.push(comment_on_column(table, &column.name, Some(comment)));
            }
            model.columns.push(column.name.clone());
        }
        "alter_column" => {
            let mut name: String = named(&change.name, "name")?.to_string();
            existing(&model.columns, &name, "column")?;
            if let Some(rename) = filled(&change.rename).filter(|rename| *rename != name) {
                unused(&model.columns, rename, "column")?;
                sql.push(format!(
                    "ALTER TABLE {} RENAME COLUMN {} TO {}",
                    table,
                    quote(&name),
                    quote(rename)
                ));
                for column in model.columns.iter_mut().filter(|column| **column == name) {
                    *column = rename.to_string();
                }
                name = rename.to_string();
            }
            let target: String = format!("ALTER TABLE {} ALTER COLUMN {}", table, quote(&name));
            if let Some(r#type) = &change.r#type {
                check_type(r#type)?;
                sql.push(format!(
                    "{} TYPE {} USING {}::{}",
                    target,
                    r#type,
                    quote(&name),
                    r#type
                ));
            }
            match change.nullable {
                Some(true) => sql.push(format!("{} DROP NOT NULL", target)),
                Some(false) => sql.push(format!("{} SET NOT NULL", target)),
                None => {}
            }
            if let Some(default) = &change.default {
                match filled(&change.default) {
                    Some(_) => sql.push(format!("{} SET DEFAULT {}", target, default)),
                    None => sql.push(format!("{} DROP DEFAULT", target)),
                }
            }
            if change.comment.is_some() {
                sql.push(comment_on_column(table, &name, filled(&change.comment)));
            }
        }
        "drop_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&model.columns, name, "column")?;
            sql.push(format!("ALTER TABLE {} DROP COLUMN {}", table, quote(name)));
            model.columns.retain(|column| column != name);
        }
        "set_primary_key" => {
            let keys: Vec<String> = list(&change.columns, "columns")?;
            for key in &keys {
                existing(&model.columns, key, "column")?;
            }
            if names.flavor == Flavor::Cockroach {
                if keys.is_empty() {
                    return Err("CockroachDB tables always have a primary key".into());
                }
                sql.push(format!(
                    "ALTER TABLE {} ALTER PRIMARY KEY USING COLUMNS ({})",
                    table,
                    columns(&keys)
                ));

                return Ok(sql);
            }
            if let Some(primary) = model.primary.take() {
                sql.push(format!(
                    "ALTER TABLE {} DROP CONSTRAINT {}",
                    table,
                    quote(&primary)
                ));
                model
                    .indexes
                    .retain(|(_, constraint)| constraint.as_deref() != Some(primary.as_str()));
            }
            if !keys.is_empty() {
                sql.push(format!(
                    "ALTER TABLE {} ADD PRIMARY KEY ({})",
                    table,
                    columns(&keys)
                ));
                let primary: String = format!("{}_pkey", names.object);
                model.indexes.push((primary.clone(), Some(primary.clone())));
                model.primary = Some(primary);
            }
        }
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            let indexes: Vec<String> = model.indexes.iter().map(|(name, _)| name.clone()).collect();
            unused(&indexes, &index.name, "index")?;
            covered(&model.columns, &index.columns)?;
            let mut create: String = format!(
                "CREATE {}INDEX {} ON {}",
                if index.unique { "UNIQUE " } else { "" },
                quote(given(&index.name, "index name")?),
                table
            );
            if let Some(method) = filled(&index.method) {
                let method: String = method.trim().to_lowercase();
                if !model.methods.contains(&method) {
                    return Err(format!("Unknown index method: {}", method).into());
                }
                create.push_str(&format!(" USING {}", method));
            }
            create.push_str(&format!(" ({})", columns(&index.columns)));
            if let Some(condition) = filled(&index.condition) {
                create.push_str(&format!(" WHERE ({})", condition));
            }
            sql.push(create);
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
                    sql.push(format!(
                        "ALTER TABLE {} DROP CONSTRAINT {}",
                        table,
                        quote(&constraint)
                    ));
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
            covered(&model.columns, &key.columns)?;
            if key.references.columns.len() != key.columns.len() {
                return Err("A foreign key needs as many referenced columns as columns".into());
            }
            let schema: &str = filled(&key.references.schema).unwrap_or(names.schema);
            sql.push(format!(
                "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}) \
                 ON UPDATE {} ON DELETE {}",
                table,
                quote(name),
                columns(&key.columns),
                quote(schema),
                quote(&key.references.table),
                columns(&key.references.columns),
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
            sql.push(format!("DROP TRIGGER {} ON {}", quote(name), table));
            model.triggers.retain(|trigger| trigger != name);
        }
        "set_comment" => {
            let comment: String = match filled(&change.comment) {
                Some(comment) => string_literal(comment),
                None => "NULL".to_string(),
            };
            sql.push(format!("COMMENT ON TABLE {} IS {}", table, comment));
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
                lines.push(format!("    PRIMARY KEY ({})", columns(&keys)));
            }
            sql.push(format!(
                "CREATE TABLE {} (\n{}\n)",
                table,
                lines.join(",\n")
            ));
            for column in &fields {
                if let Some(comment) = filled(&column.comment) {
                    sql.push(comment_on_column(table, &column.name, Some(comment)));
                }
            }
        }
        "rename_table" => {
            let name: &str = named(&change.name, "name")?;
            sql.push(format!("ALTER TABLE {} RENAME TO {}", table, quote(name)));
        }
        "copy_table" => {
            let name: &str = named(&change.name, "name")?;
            let copy: String = format!("{}.{}", quote(names.schema), quote(name));
            sql.push(format!(
                "CREATE TABLE {} (LIKE {} INCLUDING ALL)",
                copy, table
            ));
            for serial in &model.serials {
                let sequence: String = format!(
                    "{}.{}",
                    quote(names.schema),
                    quote(&format!("{}_{}_seq", name, serial))
                );
                sql.push(format!(
                    "CREATE SEQUENCE {} OWNED BY {}.{}",
                    sequence,
                    copy,
                    quote(serial)
                ));
                sql.push(format!(
                    "ALTER TABLE {} ALTER COLUMN {} SET DEFAULT nextval({})",
                    copy,
                    quote(serial),
                    string_literal(&sequence)
                ));
            }
            if change.data {
                let copied: String = columns(&model.copied);
                sql.push(format!(
                    "INSERT INTO {} ({}) OVERRIDING SYSTEM VALUE SELECT {} FROM {}",
                    copy, copied, copied, table
                ));
                if names.flavor != Flavor::Cockroach {
                    for identity in model.identities.iter().chain(&model.serials) {
                        sql.push(format!(
                            "SELECT setval(pg_get_serial_sequence({}, {}), max({})) FROM {}",
                            string_literal(&copy),
                            string_literal(identity),
                            quote(identity),
                            copy
                        ));
                    }
                }
            }
        }
        "drop_table" => sql.push(format!("DROP TABLE {}", table)),
        "truncate_table" => sql.push(format!("TRUNCATE TABLE {}", table)),
        op => return Err(format!("Unknown op: {}", op).into()),
    }

    Ok(sql)
}

fn field(column: &Field) -> Result<String, Error> {
    let name: &str = given(&column.name, "column name")?;
    check_type(&column.r#type)?;
    let mut sql: String = format!("{} {}", quote(name), column.r#type);
    if let Some(default) = filled(&column.default) {
        sql.push_str(&format!(" DEFAULT {}", default));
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

fn comment_on_column(table: &str, column: &str, comment: Option<&str>) -> String {
    let comment: String = match comment {
        Some(comment) => string_literal(comment),
        None => "NULL".to_string(),
    };

    format!(
        "COMMENT ON COLUMN {}.{} IS {}",
        table,
        quote(column),
        comment
    )
}

fn drop_constraint(table: &str, name: &str) -> String {
    format!("ALTER TABLE {} DROP CONSTRAINT {}", table, quote(name))
}
