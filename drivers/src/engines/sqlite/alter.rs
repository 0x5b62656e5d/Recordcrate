use super::message;
use super::structure::{Inspected, inspect, name_position};
use crate::Error;
use crate::engines::structure::{
    self, Altered, Check, Definition, Field, ForeignKey, Index, Token, action, check_type, columns,
    existing, filled, given, has, list, named, need, numbered, unused,
};
use crate::engines::{quote, required};
use crate::params::{Alter, Edit};
use rusqlite::{Connection, Statement};

const NO_COMMENTS: &str = "SQLite has no comments";
const REBUILD_PREFIX: &str = "recordcrate_rebuild_";

struct Model {
    autoincrement: bool,
    checks: Vec<Constraint>,
    columns: Vec<Column>,
    copied: Vec<String>,
    foreign_keys: Vec<ForeignKey>,
    indexes: Vec<Kept>,
    notes: Vec<String>,
    options: String,
    primary: Option<String>,
    primary_key: Vec<String>,
    sql: String,
    triggers: Vec<(String, String)>,
    uniques: Vec<Index>,
}

struct Column {
    default: Option<String>,
    name: String,
    nullable: bool,
    source: Option<String>,
    r#type: String,
}

struct Constraint {
    display: String,
    expression: String,
    name: Option<String>,
    original: bool,
}

struct Kept {
    index: Index,
    sql: Option<String>,
}

struct Plan {
    native: Vec<(usize, String)>,
    rebuild: Option<Rebuild>,
}

struct Rebuild {
    after: Vec<String>,
    batched: bool,
    before: Vec<String>,
    body: Vec<String>,
    checked: bool,
}

struct Pragmas {
    deferred: bool,
    foreign_keys: bool,
    legacy_alter_table: bool,
}

pub struct Batch {
    pub rebuilt: Option<String>,
    pub statements: Vec<String>,
}

pub fn alter(connection: &Connection, params: Alter) -> Result<Altered, Error> {
    let pragmas: Pragmas = Pragmas {
        deferred: false,
        foreign_keys: connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?,
        legacy_alter_table: connection
            .query_row("PRAGMA legacy_alter_table", [], |row| row.get(0))?,
    };
    let (object, plan): (&str, Plan) = prepare(connection, &params, &pragmas)?;
    let statements: Vec<String> = statements(&plan);
    if params.preview {
        return Ok(Altered { statements });
    }

    match &plan.rebuild {
        Some(rebuild) => run_rebuild(connection, object, rebuild)?,
        None => run_native(connection, &plan.native)?,
    }
    log::info!("Altered {} with {} statements", object, statements.len());

    Ok(Altered { statements })
}

pub fn batch(connection: &Connection, params: &Alter) -> Result<Batch, Error> {
    let pragmas: Pragmas = Pragmas {
        deferred: true,
        foreign_keys: true,
        legacy_alter_table: false,
    };
    let (object, plan): (&str, Plan) = prepare(connection, params, &pragmas)?;

    Ok(Batch {
        rebuilt: plan.rebuild.as_ref().map(|_| object.to_string()),
        statements: statements(&plan),
    })
}

fn prepare<'a>(
    connection: &Connection,
    params: &'a Alter,
    pragmas: &Pragmas,
) -> Result<(&'a str, Plan), Error> {
    let object: &str = required(&params.object, "object")?;
    structure::alone(&params.changes)?;
    let creating: bool = params
        .changes
        .first()
        .is_some_and(|change| change.op == "create_table");
    let current: Option<Inspected> = if creating {
        None
    } else {
        Some(inspect(connection, object)?)
    };
    if current
        .as_ref()
        .is_some_and(|current| current.definition.kind == "view")
    {
        return Err("Views can't be altered".into());
    }

    let plan: Plan = plan(object, current.as_ref(), pragmas, &params.changes)?;

    Ok((object, plan))
}

fn statements(plan: &Plan) -> Vec<String> {
    let rebuild: &Rebuild = match &plan.rebuild {
        Some(rebuild) => rebuild,
        None => return plan.native.iter().map(|(_, sql)| sql.clone()).collect(),
    };

    let mut statements: Vec<String> = rebuild.before.clone();
    if !rebuild.batched {
        statements.push("BEGIN".to_string());
    }
    statements.extend(rebuild.body.iter().cloned());
    if rebuild.checked {
        statements.push("PRAGMA foreign_key_check".to_string());
    }
    if !rebuild.batched {
        statements.push("COMMIT".to_string());
    }
    statements.extend(rebuild.after.iter().cloned());

    statements
}

fn run_native(connection: &Connection, steps: &[(usize, String)]) -> Result<(), Error> {
    connection.execute_batch("BEGIN")?;
    for (number, sql) in steps {
        if let Err(err) = connection.execute(sql, []) {
            rollback(connection);

            return Err(format!("Change {}: {}", number, message(err)).into());
        }
    }
    connection.execute_batch("COMMIT")?;

    Ok(())
}

fn run_rebuild(connection: &Connection, object: &str, rebuild: &Rebuild) -> Result<(), Error> {
    for sql in &rebuild.before {
        connection.execute_batch(sql)?;
    }
    let outcome: Result<(), Error> = rebuild_table(connection, rebuild);
    for sql in &rebuild.after {
        if let Err(err) = connection.execute_batch(sql) {
            log::warn!("Could not restore {}: {}", sql, err);
        }
    }

    outcome.map_err(|err| format!("Rebuilding {}: {}", object, err).into())
}

fn rebuild_table(connection: &Connection, rebuild: &Rebuild) -> Result<(), Error> {
    connection.execute_batch("BEGIN")?;
    let outcome: Result<(), Error> = rebuild_steps(connection, rebuild);
    match outcome {
        Ok(()) => {
            connection.execute_batch("COMMIT")?;

            Ok(())
        }
        Err(err) => {
            rollback(connection);

            Err(err)
        }
    }
}

fn rebuild_steps(connection: &Connection, rebuild: &Rebuild) -> Result<(), Error> {
    for sql in &rebuild.body {
        if sql.starts_with("--") {
            continue;
        }
        connection.execute(sql, []).map_err(message)?;
    }
    if !rebuild.checked {
        return Ok(());
    }

    let mut statement: Statement = connection.prepare("PRAGMA foreign_key_check")?;
    let violations: Vec<(String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(2)?)))?
        .collect::<Result<Vec<(String, String)>, rusqlite::Error>>()?;
    match violations.first() {
        Some((table, parent)) => Err(format!(
            "foreign key check failed: {} rows have no match, the first in {} referencing {}",
            violations.len(),
            table,
            parent
        )
        .into()),
        None => Ok(()),
    }
}

fn rollback(connection: &Connection) {
    if let Err(err) = connection.execute_batch("ROLLBACK") {
        log::warn!("Could not roll back structure changes: {}", err);
    }
}

fn plan(
    object: &str,
    current: Option<&Inspected>,
    pragmas: &Pragmas,
    changes: &[Edit],
) -> Result<Plan, Error> {
    let mut model: Model = match current {
        Some(current) => model(current),
        None => Model {
            autoincrement: false,
            checks: Vec::new(),
            columns: Vec::new(),
            copied: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            notes: Vec::new(),
            options: String::new(),
            primary: None,
            primary_key: Vec::new(),
            sql: String::new(),
            triggers: Vec::new(),
            uniques: Vec::new(),
        },
    };

    let mut native: Vec<(usize, String)> = Vec::new();
    let mut rebuilding: bool = false;
    for (index, change) in changes.iter().enumerate() {
        let number: usize = index + 1;
        match numbered(number, step(&mut model, object, change))? {
            Some(statements) => {
                native.extend(statements.into_iter().map(|sql| (number, sql)));
            }
            None => rebuilding = true,
        }
    }
    if !rebuilding {
        return Ok(Plan {
            native,
            rebuild: None,
        });
    }

    let current: &Inspected = current.ok_or("Nothing to rebuild")?;
    if !current.generated.is_empty() {
        return Err("Tables with generated columns can't be rebuilt yet".into());
    }
    let original: Vec<String> = current
        .definition
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();

    let referenced: bool = !current.definition.referenced_by.is_empty()
        || current
            .definition
            .foreign_keys
            .iter()
            .any(|key| key.references.table.eq_ignore_ascii_case(object));
    if pragmas.deferred && referenced {
        return Err(format!(
            "{} can't be rebuilt while foreign keys reference it, because dropping the old table would fire them",
            object
        )
        .into());
    }

    let mut before: Vec<String> = Vec::new();
    let mut after: Vec<String> = Vec::new();
    if pragmas.deferred {
        before.push("PRAGMA defer_foreign_keys = ON".to_string());
    } else if pragmas.foreign_keys {
        before.push("PRAGMA foreign_keys = OFF".to_string());
        after.push("PRAGMA foreign_keys = ON".to_string());
    }
    if !pragmas.legacy_alter_table {
        before.push("PRAGMA legacy_alter_table = ON".to_string());
        after.insert(0, "PRAGMA legacy_alter_table = OFF".to_string());
    }

    Ok(Plan {
        native: Vec::new(),
        rebuild: Some(Rebuild {
            after,
            batched: pragmas.deferred,
            before,
            body: rebuild(&model, object, &original),
            checked: pragmas.foreign_keys && !pragmas.deferred,
        }),
    })
}

fn model(current: &Inspected) -> Model {
    let definition: &Definition = &current.definition;
    let mut indexes: Vec<Kept> = Vec::new();
    let mut uniques: Vec<Index> = Vec::new();
    let mut primary: Option<String> = None;
    for (index, saved) in definition.indexes.iter().zip(&current.indexes) {
        match saved.origin.as_str() {
            "pk" => primary = Some(index.name.clone()),
            "u" => uniques.push(index.clone()),
            _ => indexes.push(Kept {
                index: index.clone(),
                sql: saved.sql.clone(),
            }),
        }
    }

    Model {
        autoincrement: current.autoincrement,
        checks: definition
            .checks
            .iter()
            .zip(&current.check_names)
            .map(|(check, name)| Constraint {
                display: check.name.clone(),
                expression: check.expression.clone(),
                name: name.clone(),
                original: true,
            })
            .collect(),
        columns: definition
            .columns
            .iter()
            .map(|column| Column {
                default: column.default.clone(),
                name: column.name.clone(),
                nullable: column.nullable,
                source: Some(column.name.clone()),
                r#type: column.r#type.clone(),
            })
            .collect(),
        copied: definition
            .columns
            .iter()
            .filter(|column| !current.generated.contains(&column.name))
            .map(|column| column.name.clone())
            .collect(),
        foreign_keys: definition.foreign_keys.clone(),
        indexes,
        notes: Vec::new(),
        options: current.options.clone(),
        primary,
        primary_key: definition.primary_key.clone(),
        sql: current.sql.clone(),
        triggers: definition
            .triggers
            .iter()
            .map(|trigger| (trigger.name.clone(), trigger.definition.clone()))
            .collect(),
        uniques,
    }
}

fn step(model: &mut Model, object: &str, change: &Edit) -> Result<Option<Vec<String>>, Error> {
    let table: String = quote(object);
    let names: Vec<String> = model
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    match change.op.as_str() {
        "add_column" => {
            let field: &Field = need(&change.column, "column")?;
            unused(&names, &field.name, "column")?;
            if filled(&field.comment).is_some() {
                return Err(NO_COMMENTS.into());
            }
            let column: Column = column(field)?;
            let constant: bool = column.default.as_deref().is_none_or(constant);
            let has_default: bool = column
                .default
                .as_deref()
                .is_some_and(|default| !default.eq_ignore_ascii_case("NULL"));
            let simple: bool = constant && (column.nullable || has_default);
            let sql: String = format!(
                "ALTER TABLE {} ADD COLUMN {}",
                table,
                definition(&column, false)
            );
            model.columns.push(column);

            Ok(simple.then(|| vec![sql]))
        }
        "alter_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&names, name, "column")?;
            if filled(&change.comment).is_some() {
                return Err(NO_COMMENTS.into());
            }
            let mut statements: Vec<String> = Vec::new();
            let mut current: String = name.to_string();
            if let Some(rename) = filled(&change.rename).filter(|rename| *rename != name) {
                unused(&names, rename, "column")?;
                statements.push(format!(
                    "ALTER TABLE {} RENAME COLUMN {} TO {}",
                    table,
                    quote(name),
                    quote(rename)
                ));
                rename_column(model, name, rename);
                current = rename.to_string();
            }
            if let Some(r#type) = &change.r#type {
                check_type(r#type)?;
            }
            let column: &mut Column = model
                .columns
                .iter_mut()
                .find(|column| column.name == current)
                .ok_or("Column disappeared")?;
            if let Some(r#type) = &change.r#type {
                column.r#type = r#type.clone();
            }
            if let Some(nullable) = change.nullable {
                column.nullable = nullable;
            }
            if change.default.is_some() {
                column.default = filled(&change.default).map(default);
            }
            let simple: bool =
                change.r#type.is_none() && change.nullable.is_none() && change.default.is_none();

            Ok(simple.then_some(statements))
        }
        "drop_column" => {
            let name: &str = named(&change.name, "name")?;
            existing(&names, name, "column")?;
            if has(&model.primary_key, name) {
                return Err(format!(
                    "{} is part of the primary key, change the primary key first",
                    name
                )
                .into());
            }
            let indexed: bool = model.indexes.iter().any(|kept| uses(&kept.index, name))
                || model.indexes.iter().any(|kept| {
                    kept.sql
                        .as_deref()
                        .is_some_and(|sql| mentions(sql, Some("INDEX"), &[name.to_string()]))
                });
            let constrained: bool = model
                .uniques
                .iter()
                .any(|unique| has(&unique.columns, name))
                || model.foreign_keys.iter().any(|key| has(&key.columns, name))
                || model
                    .checks
                    .iter()
                    .any(|check| mentions(&check.expression, None, &[name.to_string()]))
                || model
                    .triggers
                    .iter()
                    .any(|(_, sql)| mentions(sql, Some("TRIGGER"), &[name.to_string()]));
            drop_column(model, name);

            Ok((!indexed && !constrained)
                .then(|| vec![format!("ALTER TABLE {} DROP COLUMN {}", table, quote(name))]))
        }
        "set_primary_key" => {
            let keys: Vec<String> = list(&change.columns, "columns")?;
            for key in &keys {
                existing(&names, key, "column")?;
            }
            model.primary_key = keys;

            Ok(None)
        }
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            given(&index.name, "index name")?;
            let taken: Vec<String> = model
                .indexes
                .iter()
                .map(|kept| &kept.index)
                .chain(&model.uniques)
                .map(|index| index.name.clone())
                .collect();
            unused(&taken, &index.name, "index")?;
            covered(&names, &index.columns)?;
            if filled(&index.method).is_some() {
                return Err("SQLite has only one kind of index".into());
            }
            let sql: String = create_index(index, object);
            model.indexes.push(Kept {
                index: index.clone(),
                sql: None,
            });

            Ok(Some(vec![sql]))
        }
        "drop_index" => {
            let name: &str = named(&change.name, "name")?;
            if model.indexes.iter().any(|kept| kept.index.name == name) {
                model.indexes.retain(|kept| kept.index.name != name);

                return Ok(Some(vec![format!("DROP INDEX {}", quote(name))]));
            }
            if model.uniques.iter().any(|unique| unique.name == name) {
                model.uniques.retain(|unique| unique.name != name);

                return Ok(None);
            }
            if model.primary.as_deref() == Some(name) {
                return Err("Change the primary key to drop its index".into());
            }

            Err(format!("No such index: {}", name).into())
        }
        "add_foreign_key" => {
            let key: &ForeignKey = need(&change.foreign_key, "foreign_key")?;
            covered(&names, &key.columns)?;
            given(&key.references.table, "referenced table")?;
            if key.references.columns.len() != key.columns.len() {
                return Err("A foreign key needs as many referenced columns as columns".into());
            }
            action(&key.on_update)?;
            action(&key.on_delete)?;
            let taken: Vec<String> = model
                .foreign_keys
                .iter()
                .map(|key| key.name.clone())
                .collect();
            if !key.name.is_empty() {
                unused(&taken, &key.name, "foreign key")?;
            }
            model.foreign_keys.push(key.clone());

            Ok(None)
        }
        "drop_foreign_key" => {
            let name: &str = named(&change.name, "name")?;
            let taken: Vec<String> = model
                .foreign_keys
                .iter()
                .map(|key| key.name.clone())
                .collect();
            existing(&taken, name, "foreign key")?;
            model.foreign_keys.retain(|key| key.name != name);

            Ok(None)
        }
        "add_check" => {
            let check: &Check = need(&change.check, "check")?;
            let name: &str = given(&check.name, "check name")?;
            let taken: Vec<String> = model
                .checks
                .iter()
                .map(|check| check.display.clone())
                .collect();
            unused(&taken, name, "check")?;
            model.checks.push(Constraint {
                display: name.to_string(),
                expression: given(&check.expression, "check expression")?.to_string(),
                name: Some(name.to_string()),
                original: false,
            });

            Ok(None)
        }
        "drop_check" => {
            let name: &str = named(&change.name, "name")?;
            let taken: Vec<String> = model
                .checks
                .iter()
                .map(|check| check.display.clone())
                .collect();
            existing(&taken, name, "check")?;
            model.checks.retain(|check| check.display != name);

            Ok(None)
        }
        "drop_trigger" => {
            let name: &str = named(&change.name, "name")?;
            let taken: Vec<String> = model
                .triggers
                .iter()
                .map(|(name, _)| name.clone())
                .collect();
            existing(&taken, name, "trigger")?;
            model.triggers.retain(|(trigger, _)| trigger != name);

            Ok(Some(vec![format!("DROP TRIGGER {}", quote(name))]))
        }
        "set_comment" => Err(NO_COMMENTS.into()),
        "create_table" => {
            let fields: Vec<Field> = list(&change.columns, "columns")?;
            if fields.is_empty() {
                return Err("A table needs at least one column".into());
            }
            for field in &fields {
                let taken: Vec<String> = model
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect();
                unused(&taken, &field.name, "column")?;
                if filled(&field.comment).is_some() {
                    return Err(NO_COMMENTS.into());
                }
                model.columns.push(column(field)?);
            }
            let keys: Vec<String> = change.primary_key.clone().unwrap_or_default();
            let taken: Vec<String> = model
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect();
            for key in &keys {
                existing(&taken, key, "column")?;
            }
            model.primary_key = keys;

            Ok(Some(vec![create_table(model, &table, &[])]))
        }
        "drop_table" => Ok(Some(vec![format!("DROP TABLE {}", table)])),
        "truncate_table" => Ok(Some(vec![format!("DELETE FROM {}", table)])),
        "rename_table" => {
            let name: &str = named(&change.name, "name")?;

            Ok(Some(vec![format!(
                "ALTER TABLE {} RENAME TO {}",
                table,
                quote(name)
            )]))
        }
        "copy_table" => {
            let name: &str = named(&change.name, "name")?;
            let copy: String = quote(name);
            let mut statements: Vec<String> = vec![renamed(&model.sql, "TABLE", &copy)];
            for kept in &model.indexes {
                if let Some(sql) = &kept.sql {
                    let index: String = match kept.index.name.strip_prefix(object) {
                        Some(rest) => format!("{}{}", name, rest),
                        None => format!("{}_{}", name, kept.index.name),
                    };
                    let created: String = renamed(sql, "INDEX", &quote(&index));
                    statements.push(retargeted(&created, &copy));
                }
            }
            if change.data {
                let copied: String = columns(&model.copied);
                statements.push(format!(
                    "INSERT INTO {} ({}) SELECT {} FROM {}",
                    copy, copied, copied, table
                ));
            }

            Ok(Some(statements))
        }
        op => Err(format!("Unknown op: {}", op).into()),
    }
}

fn renamed(sql: &str, keyword: &str, name: &str) -> String {
    let tokens: Vec<Token> = structure::tokens(sql);
    let position: Option<usize> = name_position(sql, &tokens, keyword);
    match position {
        Some(position) => {
            let start: usize = match position {
                2.. if tokens[position - 1].symbol(sql, '.') => tokens[position - 2].start,
                _ => tokens[position].start,
            };

            format!("{}{}{}", &sql[..start], name, &sql[tokens[position].end..])
        }
        None => sql.to_string(),
    }
}

fn retargeted(sql: &str, table: &str) -> String {
    let tokens: Vec<Token> = structure::tokens(sql);
    let on: Option<usize> = tokens
        .iter()
        .position(|token| token.is(sql, "ON"))
        .filter(|on| *on + 1 < tokens.len());
    match on {
        Some(on) => {
            let target: Token = tokens[on + 1];

            format!("{}{}{}", &sql[..target.start], table, &sql[target.end..])
        }
        None => sql.to_string(),
    }
}

fn column(field: &Field) -> Result<Column, Error> {
    given(&field.name, "column name")?;
    check_type(&field.r#type)?;

    Ok(Column {
        default: filled(&field.default).map(default),
        name: field.name.clone(),
        nullable: field.nullable,
        source: None,
        r#type: field.r#type.clone(),
    })
}

fn rename_column(model: &mut Model, from: &str, to: &str) {
    let swap = |names: &mut Vec<String>| {
        for name in names.iter_mut().filter(|name| *name == from) {
            *name = to.to_string();
        }
    };
    for column in model
        .columns
        .iter_mut()
        .filter(|column| column.name == from)
    {
        column.name = to.to_string();
    }
    swap(&mut model.primary_key);
    for unique in &mut model.uniques {
        swap(&mut unique.columns);
    }
    for key in &mut model.foreign_keys {
        swap(&mut key.columns);
    }
    for kept in model.indexes.iter_mut().filter(|kept| kept.sql.is_none()) {
        swap(&mut kept.index.columns);
    }
}

fn drop_column(model: &mut Model, name: &str) {
    model.columns.retain(|column| column.name != name);
    let mut notes: Vec<String> = Vec::new();
    model.uniques.retain(|unique| {
        let keep: bool = !has(&unique.columns, name);
        if !keep {
            notes.push(format!(
                "-- Dropped the unique constraint on dropped column {}",
                quote(name)
            ));
        }

        keep
    });
    model.foreign_keys.retain(|key| {
        let keep: bool = !has(&key.columns, name);
        if !keep {
            notes.push(format!(
                "-- Dropped foreign key {} on dropped column {}",
                quote(&key.name),
                quote(name)
            ));
        }

        keep
    });
    model.indexes.retain(|kept| {
        let keep: bool = kept.sql.is_some() || !uses(&kept.index, name);
        if !keep {
            notes.push(format!(
                "-- Dropped index {} on dropped column {}",
                quote(&kept.index.name),
                quote(name)
            ));
        }

        keep
    });
    model.notes.extend(notes);
}

fn rebuild(model: &Model, object: &str, original: &[String]) -> Vec<String> {
    let table: String = quote(object);
    let temporary: String = quote(&format!("{}{}", REBUILD_PREFIX, object));
    let renames: Vec<(String, String)> = model
        .columns
        .iter()
        .filter_map(|column| match &column.source {
            Some(source) if *source != column.name => Some((source.clone(), column.name.clone())),
            _ => None,
        })
        .collect();
    let dropped: Vec<String> = original
        .iter()
        .filter(|name| {
            !model
                .columns
                .iter()
                .any(|column| column.source.as_deref() == Some(name.as_str()))
        })
        .cloned()
        .collect();

    let mut notes: Vec<String> = model.notes.clone();
    let mut checks: Vec<String> = Vec::new();
    for check in &model.checks {
        if check.original && mentions(&check.expression, None, &dropped) {
            notes.push(format!(
                "-- Dropped check {} because it uses a dropped column",
                quote(&check.display)
            ));

            continue;
        }
        let expression: String = if check.original {
            rewrite(&check.expression, None, &renames)
        } else {
            check.expression.clone()
        };
        let named: String = match &check.name {
            Some(name) => format!("CONSTRAINT {} ", quote(name)),
            None => String::new(),
        };
        checks.push(format!("{}CHECK ({})", named, expression));
    }

    let mut body: Vec<String> = vec![create_table(model, &temporary, &checks)];
    let copied: Vec<(&str, &str)> = model
        .columns
        .iter()
        .filter_map(|column| match &column.source {
            Some(source) if has(original, source) => Some((column.name.as_str(), source.as_str())),
            _ => None,
        })
        .collect();
    if !copied.is_empty() {
        let targets: Vec<String> = copied.iter().map(|(name, _)| name.to_string()).collect();
        let sources: Vec<String> = copied
            .iter()
            .map(|(_, source)| source.to_string())
            .collect();
        body.push(format!(
            "INSERT INTO {} ({}) SELECT {} FROM {}",
            temporary,
            columns(&targets),
            columns(&sources),
            table
        ));
    }
    body.push(format!("DROP TABLE {}", table));
    body.push(format!("ALTER TABLE {} RENAME TO {}", temporary, table));

    let mut recreated: Vec<String> = Vec::new();
    for kept in &model.indexes {
        match &kept.sql {
            Some(sql) if mentions(sql, Some("INDEX"), &dropped) => notes.push(format!(
                "-- Dropped index {} because it uses a dropped column",
                quote(&kept.index.name)
            )),
            Some(sql) => recreated.push(rewrite(sql, Some("INDEX"), &renames)),
            None => recreated.push(create_index(&kept.index, object)),
        }
    }
    for (name, sql) in &model.triggers {
        if mentions(sql, Some("TRIGGER"), &dropped) {
            notes.push(format!(
                "-- Dropped trigger {} because it uses a dropped column",
                quote(name)
            ));
        } else {
            recreated.push(rewrite(sql, Some("TRIGGER"), &renames));
        }
    }
    body.extend(notes);
    body.extend(recreated);

    body
}

fn create_table(model: &Model, table: &str, checks: &[String]) -> String {
    let inline: bool = model.autoincrement
        && model.primary_key.len() == 1
        && model.columns.iter().any(|column| {
            column.name == model.primary_key[0] && column.r#type.eq_ignore_ascii_case("INTEGER")
        });
    let mut lines: Vec<String> = model
        .columns
        .iter()
        .map(|column| {
            let primary: bool = inline && column.name == model.primary_key[0];
            format!("    {}", definition(column, primary))
        })
        .collect();
    if !inline && !model.primary_key.is_empty() {
        lines.push(format!("    PRIMARY KEY ({})", columns(&model.primary_key)));
    }
    for unique in &model.uniques {
        lines.push(format!("    UNIQUE ({})", columns(&unique.columns)));
    }
    for key in &model.foreign_keys {
        lines.push(format!(
            "    FOREIGN KEY ({}) REFERENCES {} ({}) ON UPDATE {} ON DELETE {}",
            columns(&key.columns),
            quote(&key.references.table),
            columns(&key.references.columns),
            key.on_update.to_uppercase(),
            key.on_delete.to_uppercase()
        ));
    }
    for check in checks {
        lines.push(format!("    {}", check));
    }
    let options: String = if model.options.is_empty() {
        String::new()
    } else {
        format!(" {}", model.options)
    };

    format!(
        "CREATE TABLE {} (\n{}\n){}",
        table,
        lines.join(",\n"),
        options
    )
}

fn definition(column: &Column, primary: bool) -> String {
    let mut sql: String = quote(&column.name);
    if !column.r#type.is_empty() {
        sql.push_str(&format!(" {}", column.r#type));
    }
    if primary {
        sql.push_str(" PRIMARY KEY AUTOINCREMENT");
    }
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    if let Some(default) = &column.default {
        sql.push_str(&format!(" DEFAULT {}", default));
    }

    sql
}

fn create_index(index: &Index, object: &str) -> String {
    let mut sql: String = format!(
        "CREATE {}INDEX {} ON {} ({})",
        if index.unique { "UNIQUE " } else { "" },
        quote(&index.name),
        quote(object),
        columns(&index.columns)
    );
    if let Some(condition) = filled(&index.condition) {
        sql.push_str(&format!(" WHERE {}", condition));
    }

    sql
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

fn uses(index: &Index, name: &str) -> bool {
    has(&index.columns, name)
        || index
            .condition
            .as_deref()
            .is_some_and(|condition| mentions(condition, None, &[name.to_string()]))
}

fn default(value: &str) -> String {
    let value: &str = value.trim();
    if constant(value) || value.starts_with('(') {
        return value.to_string();
    }

    format!("({})", value)
}

fn constant(value: &str) -> bool {
    let value: &str = value.trim();
    let unsigned: &str = value.trim_start_matches(['+', '-']);
    let numeric: bool = !unsigned.is_empty()
        && unsigned
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.');
    let quoted: bool = value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'');
    let blob: bool = value.len() >= 3
        && (value.starts_with("x'") || value.starts_with("X'"))
        && value.ends_with('\'');
    let word: bool = ["NULL", "TRUE", "FALSE"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word));

    numeric || quoted || blob || word
}

fn candidates(sql: &str, tokens: &[Token], keyword: Option<&str>) -> Vec<usize> {
    let start: usize = match keyword {
        Some(keyword) => match name_position(sql, tokens, keyword) {
            Some(position) => position + 1,
            None => return Vec::new(),
        },
        None => 0,
    };
    let mut table: Option<usize> = None;
    if keyword.is_some() {
        table = (start..tokens.len())
            .find(|index| tokens[*index].is(sql, "ON"))
            .map(|index| index + 1);
    }

    (start..tokens.len())
        .filter(|index| Some(*index) != table && tokens[*index].identifier(sql).is_some())
        .collect()
}

fn mentions(sql: &str, keyword: Option<&str>, names: &[String]) -> bool {
    let tokens: Vec<Token> = structure::tokens(sql);
    candidates(sql, &tokens, keyword).into_iter().any(|index| {
        let identifier: String = tokens[index].identifier(sql).unwrap_or_default();
        names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&identifier))
    })
}

fn rewrite(sql: &str, keyword: Option<&str>, renames: &[(String, String)]) -> String {
    if renames.is_empty() {
        return sql.to_string();
    }
    let tokens: Vec<Token> = structure::tokens(sql);
    let mut rewritten: String = String::new();
    let mut last: usize = 0;
    for index in candidates(sql, &tokens, keyword) {
        let token: Token = tokens[index];
        let identifier: String = token.identifier(sql).unwrap_or_default();
        let renamed: Option<&(String, String)> = renames
            .iter()
            .find(|(from, _)| from.eq_ignore_ascii_case(&identifier));
        if let Some((_, to)) = renamed {
            rewritten.push_str(&sql[last..token.start]);
            rewritten.push_str(&quote(to));
            last = token.end;
        }
    }
    rewritten.push_str(&sql[last..]);

    rewritten
}
