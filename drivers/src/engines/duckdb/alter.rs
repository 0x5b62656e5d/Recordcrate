use super::structure::{Inspected, indexes, inspect};
use super::{PRODUCT, Place, rollback, single};
use crate::Error;
use crate::engines::sqlite::structure::index_parts;
use crate::engines::structure::{
    self, Altered, Field, Index, Token, check_type, columns, existing, filled, given, list, named,
    need, numbered, unused,
};
use crate::engines::{quote, required, string_literal};
use crate::params::{Alter, Edit};
use duckdb::Connection;

const FIXED_CHECKS: &str = "DuckDB can't add or drop checks on an existing table";
const FIXED_KEYS: &str = "DuckDB can't add or drop foreign keys on an existing table";
const FIXED_PRIMARY_KEY: &str =
    "DuckDB can't drop or change a primary key, only add one to a table without";
const NO_TRIGGERS: &str = "DuckDB has no triggers";

struct Model {
    columns: Vec<Field>,
    generated: Vec<String>,
    indexes: Vec<(Index, String)>,
    primary: Option<String>,
    primary_key: Vec<String>,
    sql: String,
    uniques: Vec<String>,
}

pub fn alter(connection: &Connection, params: Alter) -> Result<Altered, Error> {
    let place: Place<'_> = Place {
        database: &params.database,
        object: required(&params.object, "object")?,
        schema: required(&params.schema, "schema")?,
    };
    structure::alone(&params.changes)?;
    let creating: bool = params
        .changes
        .first()
        .is_some_and(|change| change.op == "create_table");
    let mut model: Model = if creating {
        Model {
            columns: Vec::new(),
            generated: Vec::new(),
            indexes: Vec::new(),
            primary: None,
            primary_key: Vec::new(),
            sql: String::new(),
            uniques: Vec::new(),
        }
    } else {
        model(connection, &place)?
    };

    let mut steps: Vec<(usize, String)> = Vec::new();
    for (index, change) in params.changes.iter().enumerate() {
        let number: usize = index + 1;
        let statements: Vec<String> = numbered(number, step(&mut model, &place, change))?;
        steps.extend(statements.into_iter().map(|sql| (number, sql)));
    }
    if let Some((number, _)) = steps.iter().find(|(_, sql)| !single(sql)) {
        return Err(format!(
            "Change {}: a default or type can't end the statement and start another",
            number
        )
        .into());
    }
    let statements: Vec<String> = steps.iter().map(|(_, sql)| sql.clone()).collect();
    if params.preview {
        return Ok(Altered { statements });
    }

    connection.execute_batch("BEGIN TRANSACTION")?;
    for (number, sql) in &steps {
        if let Err(err) = connection.execute_batch(sql) {
            rollback(connection);

            return Err(format!("Change {}: {}", number, err).into());
        }
    }
    if let Err(err) = connection.execute_batch("COMMIT") {
        rollback(connection);

        return Err(err.into());
    }
    log::info!(
        "Altered {} with {} statements",
        place.object,
        statements.len()
    );

    Ok(Altered { statements })
}

fn model(connection: &Connection, place: &Place<'_>) -> Result<Model, Error> {
    let inspected: Inspected = inspect(connection, place)?;
    if inspected.definition.kind == "view" {
        return Err("Views can't be altered".into());
    }
    let primary: Option<String> = inspected
        .definition
        .indexes
        .iter()
        .find(|index| index.primary)
        .map(|index| index.name.clone());

    Ok(Model {
        columns: inspected.definition.columns,
        generated: inspected.generated,
        indexes: indexes(connection, place)?,
        primary,
        primary_key: inspected.definition.primary_key,
        sql: inspected.sql,
        uniques: inspected.uniques,
    })
}

fn step(model: &mut Model, place: &Place<'_>, change: &Edit) -> Result<Vec<String>, Error> {
    let table: String = place.name();
    let names: Vec<String> = model
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    match change.op.as_str() {
        "add_column" => {
            let field: &Field = need(&change.column, "column")?;
            given(&field.name, "column name")?;
            unused(&names, &field.name, "column")?;
            let mut statements: Vec<String> = vec![format!(
                "ALTER TABLE {} ADD COLUMN {}",
                table,
                definition(field)?
            )];
            if let Some(comment) = filled(&field.comment) {
                statements.push(column_comment(&table, &field.name, comment));
            }
            model.columns.push(field.clone());

            Ok(statements)
        }
        "alter_column" => alter_column(model, &table, &names, change),
        "drop_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&names, name, "column")?;
            model.columns.retain(|column| column.name != name);

            Ok(vec![format!(
                "ALTER TABLE {} DROP COLUMN {}",
                table,
                quote(name)
            )])
        }
        "set_primary_key" => {
            let keys: Vec<String> = list(&change.columns, "columns")?;
            for key in &keys {
                existing(&names, key, "column")?;
            }
            if keys == model.primary_key {
                return Ok(Vec::new());
            }
            if !model.primary_key.is_empty() {
                return Err(FIXED_PRIMARY_KEY.into());
            }
            model.primary_key = keys.clone();

            Ok(vec![format!(
                "ALTER TABLE {} ADD PRIMARY KEY ({})",
                table,
                columns(&keys)
            )])
        }
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            given(&index.name, "index name")?;
            let mut taken: Vec<String> = model
                .indexes
                .iter()
                .map(|(index, _)| index.name.clone())
                .collect();
            taken.extend(model.uniques.iter().cloned());
            taken.extend(model.primary.iter().cloned());
            unused(&taken, &index.name, "index")?;
            if index.columns.is_empty() {
                return Err("Missing columns".into());
            }
            for column in &index.columns {
                existing(&names, column, "column")?;
            }
            if filled(&index.method).is_some() {
                return Err(format!("{} has only one kind of index", PRODUCT).into());
            }
            if filled(&index.condition).is_some() {
                return Err(format!("{} can't create partial indexes", PRODUCT).into());
            }
            let sql: String = format!(
                "CREATE {}INDEX {} ON {} ({})",
                if index.unique { "UNIQUE " } else { "" },
                quote(&index.name),
                table,
                columns(&index.columns)
            );
            model.indexes.push((index.clone(), sql.clone()));

            Ok(vec![sql])
        }
        "drop_index" => {
            let name: &str = named(&change.name, "name")?;
            if model.indexes.iter().any(|(index, _)| index.name == name) {
                model.indexes.retain(|(index, _)| index.name != name);
                let index: Place<'_> = Place {
                    database: place.database,
                    object: name,
                    schema: place.schema,
                };

                return Ok(vec![format!("DROP INDEX {}", index.name())]);
            }
            if model.uniques.iter().any(|unique| unique == name) {
                return Err(format!("{} can't drop a table's UNIQUE constraint", PRODUCT).into());
            }
            if model.primary.as_deref() == Some(name) {
                return Err(FIXED_PRIMARY_KEY.into());
            }

            Err(format!("No such index: {}", name).into())
        }
        "add_foreign_key" | "drop_foreign_key" => Err(FIXED_KEYS.into()),
        "add_check" | "drop_check" => Err(FIXED_CHECKS.into()),
        "drop_trigger" => Err(NO_TRIGGERS.into()),
        "set_comment" => {
            let comment: &str = change.comment.as_deref().unwrap_or_default();

            Ok(vec![format!(
                "COMMENT ON TABLE {} IS {}",
                table,
                comment_literal(comment)
            )])
        }
        "create_table" => {
            let fields: Vec<Field> = list(&change.columns, "columns")?;
            if fields.is_empty() {
                return Err("A table needs at least one column".into());
            }
            let mut created: Vec<String> = Vec::new();
            let mut parts: Vec<String> = Vec::new();
            for field in &fields {
                given(&field.name, "column name")?;
                unused(&created, &field.name, "column")?;
                created.push(field.name.clone());
                parts.push(definition(field)?);
            }
            let keys: Vec<String> = change.primary_key.clone().unwrap_or_default();
            for key in &keys {
                existing(&created, key, "column")?;
            }
            if !keys.is_empty() {
                parts.push(format!("PRIMARY KEY ({})", columns(&keys)));
            }

            let mut statements: Vec<String> =
                vec![format!("CREATE TABLE {} ({})", table, parts.join(", "))];
            for field in &fields {
                if let Some(comment) = filled(&field.comment) {
                    statements.push(column_comment(&table, &field.name, comment));
                }
            }
            model.columns = fields;
            model.primary_key = keys;

            Ok(statements)
        }
        "drop_table" => Ok(vec![format!("DROP TABLE {}", table)]),
        "truncate_table" => Ok(vec![format!("TRUNCATE {}", table)]),
        "rename_table" => {
            let name: &str = named(&change.name, "name")?;

            Ok(vec![format!(
                "ALTER TABLE {} RENAME TO {}",
                table,
                quote(name)
            )])
        }
        "copy_table" => {
            let name: &str = named(&change.name, "name")?;
            let copy: String = Place {
                database: place.database,
                object: name,
                schema: place.schema,
            }
            .name();
            let mut statements: Vec<String> = vec![copied(&model.sql, &copy)?];
            for (index, sql) in &model.indexes {
                let renamed: String = match index.name.strip_prefix(place.object) {
                    Some(rest) => format!("{}{}", name, rest),
                    None => format!("{}_{}", name, index.name),
                };
                let (entries, _): (Vec<String>, Option<String>) = index_parts(sql);
                statements.push(format!(
                    "CREATE {}INDEX {} ON {} ({})",
                    if index.unique { "UNIQUE " } else { "" },
                    quote(&renamed),
                    copy,
                    entries.join(", ")
                ));
            }
            if change.data {
                let kept: Vec<String> = names
                    .iter()
                    .filter(|name| !model.generated.contains(name))
                    .cloned()
                    .collect();
                let list: String = columns(&kept);
                statements.push(format!(
                    "INSERT INTO {} ({}) SELECT {} FROM {}",
                    copy, list, list, table
                ));
            }

            Ok(statements)
        }
        op => Err(format!("Unknown op: {}", op).into()),
    }
}

fn alter_column(
    model: &mut Model,
    table: &str,
    names: &[String],
    change: &Edit,
) -> Result<Vec<String>, Error> {
    let name: &str = named(&change.name, "name")?;
    existing(names, name, "column")?;
    let position: usize = model
        .columns
        .iter()
        .position(|column| column.name == name)
        .ok_or("Column disappeared")?;
    let column: Field = model.columns[position].clone();
    let target: String = format!("ALTER TABLE {} ALTER COLUMN {}", table, quote(name));

    let mut statements: Vec<String> = Vec::new();
    if let Some(r#type) = &change.r#type {
        check_type(r#type)?;
        if !same_type(r#type, &column.r#type) {
            statements.push(format!("{} SET DATA TYPE {}", target, r#type));
            model.columns[position].r#type = r#type.clone();
        }
    }
    if change.default.is_some() {
        let wanted: Option<&str> = filled(&change.default);
        if wanted != column.default.as_deref() {
            statements.push(match wanted {
                Some(default) => format!("{} SET DEFAULT {}", target, default),
                None => format!("{} DROP DEFAULT", target),
            });
            model.columns[position].default = wanted.map(str::to_string);
        }
    }
    if let Some(nullable) = change
        .nullable
        .filter(|nullable| *nullable != column.nullable)
    {
        let verb: &str = if nullable { "DROP" } else { "SET" };
        statements.push(format!("{} {} NOT NULL", target, verb));
        model.columns[position].nullable = nullable;
    }
    if change.comment.is_some() {
        let wanted: Option<&str> = filled(&change.comment);
        if wanted != column.comment.as_deref() {
            statements.push(column_comment(table, name, wanted.unwrap_or_default()));
            model.columns[position].comment = wanted.map(str::to_string);
        }
    }
    if let Some(rename) = filled(&change.rename).filter(|rename| *rename != name) {
        unused(names, rename, "column")?;
        statements.push(format!(
            "ALTER TABLE {} RENAME COLUMN {} TO {}",
            table,
            quote(name),
            quote(rename)
        ));
        model.columns[position].name = rename.to_string();
        for key in model.primary_key.iter_mut().filter(|key| *key == name) {
            *key = rename.to_string();
        }
    }

    Ok(statements)
}

fn definition(field: &Field) -> Result<String, Error> {
    check_type(&field.r#type)?;
    let mut sql: String = format!("{} {}", quote(&field.name), field.r#type);
    if let Some(default) = filled(&field.default) {
        sql.push_str(&format!(" DEFAULT {}", default));
    }
    if !field.nullable {
        sql.push_str(" NOT NULL");
    }

    Ok(sql)
}

fn column_comment(table: &str, column: &str, comment: &str) -> String {
    format!(
        "COMMENT ON COLUMN {}.{} IS {}",
        table,
        quote(column),
        comment_literal(comment)
    )
}

fn comment_literal(comment: &str) -> String {
    if comment.is_empty() {
        return "NULL".to_string();
    }

    string_literal(comment)
}

fn same_type(left: &str, right: &str) -> bool {
    let plain = |text: &str| -> String {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>()
            .to_uppercase()
    };

    plain(left) == plain(right)
}

fn copied(sql: &str, copy: &str) -> Result<String, Error> {
    let tokens: Vec<Token> = structure::tokens(sql);
    let open: usize = tokens
        .iter()
        .position(|token| token.symbol(sql, '('))
        .ok_or("Could not read the table's definition")?;
    let (body, _): (&str, usize) = structure::parenthesized(sql, &tokens, open)
        .ok_or("Could not read the table's definition")?;
    let kept: Vec<&str> = structure::split(body)
        .into_iter()
        .filter(|entry| !foreign(entry))
        .collect();

    Ok(format!("CREATE TABLE {} ({})", copy, kept.join(", ")))
}

fn foreign(entry: &str) -> bool {
    let tokens: Vec<Token> = structure::tokens(entry);
    let start: usize = match tokens.first() {
        Some(token) if token.is(entry, "CONSTRAINT") => 2,
        _ => 0,
    };

    tokens
        .get(start)
        .is_some_and(|token| token.is(entry, "FOREIGN"))
}
