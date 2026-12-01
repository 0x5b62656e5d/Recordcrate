use super::cells::identifier;
use super::{COLUMNS_SQL, CONSTRAINTS_SQL, Place, names, unrendered};
use crate::Error;
use crate::engines::quote;
use crate::engines::sqlite::structure::index_parts;
use crate::engines::string_literal;
use crate::engines::structure::{
    self, Check, Definition, Field, ForeignKey, Index, Options, Reference, Target, Token, replacing,
};
use crate::params::Source;
use duckdb::{Connection, OptionalExt, Statement};

pub const TYPES: [&str; 26] = [
    "BIGINT",
    "BIGNUM",
    "BIT",
    "BLOB",
    "BOOLEAN",
    "DATE",
    "DECIMAL",
    "DOUBLE",
    "FLOAT",
    "HUGEINT",
    "INTEGER",
    "INTERVAL",
    "JSON",
    "SMALLINT",
    "TIME",
    "TIME WITH TIME ZONE",
    "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE",
    "TINYINT",
    "UBIGINT",
    "UHUGEINT",
    "UINTEGER",
    "USMALLINT",
    "UTINYINT",
    "UUID",
    "VARCHAR",
];
pub const SECTIONS: [&str; 3] = ["columns", "primary_key", "indexes"];
pub const ACTIONS: [&str; 2] = ["no action", "restrict"];

const OBJECT_SQL: &str = "SELECT kind, sql, comment FROM ( \
        SELECT 'table' AS kind, sql, comment FROM duckdb_tables() \
            WHERE database_name = $1 AND schema_name = $2 AND table_name = $3 \
        UNION ALL SELECT 'view', sql, comment FROM duckdb_views() \
            WHERE database_name = $1 AND schema_name = $2 AND view_name = $3 \
    )";

const INDEXES_SQL: &str = "SELECT index_name, is_unique, sql FROM duckdb_indexes() \
    WHERE database_name = $1 AND schema_name = $2 AND table_name = $3 ORDER BY index_name";

const REFERENCED_SQL: &str = "SELECT table_name, constraint_name, \
        to_json(constraint_column_names)::VARCHAR, to_json(referenced_column_names)::VARCHAR \
    FROM duckdb_constraints() \
    WHERE database_name = $1 AND schema_name = $2 AND constraint_type = 'FOREIGN KEY' \
        AND referenced_table = $3 AND table_name <> $3 \
    ORDER BY table_name, constraint_index";

const CUSTOM_TYPES_SQL: &str = "SELECT type_name FROM duckdb_types() \
    WHERE database_name = $1 AND schema_name = $2 AND NOT internal ORDER BY type_name";

const VIEW_SQL: &str = "SELECT sql FROM duckdb_views() \
    WHERE database_name = $1 AND schema_name = $2 AND view_name = $3 AND NOT internal";

const MACRO_SQL: &str = "SELECT function_type, array_to_string(parameters, ', '), macro_definition \
    FROM duckdb_functions() \
    WHERE database_name = $1 AND schema_name = $2 AND function_name = $3 \
        AND function_type IN ('macro', 'table_macro') AND NOT internal \
    ORDER BY len(parameters)";

const SEQUENCE_SQL: &str = "SELECT increment_by, min_value, max_value, last_value, start_value, cycle \
    FROM duckdb_sequences() WHERE database_name = $1 AND schema_name = $2 AND sequence_name = $3";

const TYPE_SQL: &str = "SELECT count(*) FROM duckdb_types() \
    WHERE database_name = $1 AND schema_name = $2 AND type_name = $3 AND NOT internal";

type Described = (String, String, bool, Option<String>, bool, Option<String>);

pub struct Inspected {
    pub definition: Definition,
    pub generated: Vec<String>,
    pub sql: String,
    pub uniques: Vec<String>,
}

pub struct Constraints {
    pub checks: Vec<Check>,
    pub foreign_keys: Vec<ForeignKey>,
    pub primary: Option<String>,
    pub primary_key: Vec<String>,
    pub uniques: Vec<Index>,
}

pub fn options(connection: &Connection, place: &Place<'_>) -> Result<Options, Error> {
    let mut statement: Statement = connection.prepare(CUSTOM_TYPES_SQL)?;
    let custom: Vec<String> = statement
        .query_map([place.database, place.schema], |row| row.get(0))?
        .collect::<Result<Vec<String>, duckdb::Error>>()?;
    let mut types: Vec<String> = TYPES.iter().map(|name| name.to_string()).collect();
    types.extend(custom.iter().map(|name| identifier(name)));

    Ok(Options {
        actions: ACTIONS.iter().map(|action| action.to_string()).collect(),
        comments: true,
        index_methods: Vec::new(),
        sections: SECTIONS.iter().map(|section| section.to_string()).collect(),
        types,
    })
}

pub fn constraints(connection: &Connection, place: &Place<'_>) -> Result<Constraints, Error> {
    let mut found: Constraints = Constraints {
        checks: Vec::new(),
        foreign_keys: Vec::new(),
        primary: None,
        primary_key: Vec::new(),
        uniques: Vec::new(),
    };
    let mut statement: Statement = connection.prepare(CONSTRAINTS_SQL)?;
    let rows: Vec<Row> = statement
        .query_map(place.keys(), |row| {
            Ok(Row {
                columns: row.get(2)?,
                expression: row.get(5)?,
                kind: row.get(0)?,
                name: row.get(1)?,
                referenced: row.get(3)?,
                targets: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<Row>, duckdb::Error>>()?;
    for row in rows {
        let columns: Vec<String> = names(&row.columns);
        match row.kind.as_str() {
            "PRIMARY KEY" => {
                found.primary = Some(row.name);
                found.primary_key = columns;
            }
            "UNIQUE" => found.uniques.push(Index {
                columns,
                condition: None,
                method: None,
                name: row.name,
                primary: false,
                unique: true,
            }),
            "FOREIGN KEY" => found.foreign_keys.push(ForeignKey {
                columns,
                name: row.name,
                on_delete: "no action".to_string(),
                on_update: "no action".to_string(),
                references: Target {
                    columns: names(row.targets.as_deref().unwrap_or("[]")),
                    schema: Some(place.schema.to_string()),
                    table: row.referenced.unwrap_or_default(),
                },
            }),
            "CHECK" => found.checks.push(Check {
                expression: row.expression.unwrap_or_default(),
                name: row.name,
            }),
            _ => {}
        }
    }

    Ok(found)
}

struct Row {
    columns: String,
    expression: Option<String>,
    kind: String,
    name: String,
    referenced: Option<String>,
    targets: Option<String>,
}

pub fn indexes(connection: &Connection, place: &Place<'_>) -> Result<Vec<(Index, String)>, Error> {
    let mut statement: Statement = connection.prepare(INDEXES_SQL)?;
    let rows: Vec<(String, bool, Option<String>)> = statement
        .query_map(place.keys(), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<Vec<(String, bool, Option<String>)>, duckdb::Error>>()?;

    Ok(rows
        .into_iter()
        .map(|(name, unique, sql)| {
            let sql: String = sql.unwrap_or_default();
            let (entries, _): (Vec<String>, Option<String>) = index_parts(&sql);
            let index: Index = Index {
                columns: entries.iter().map(|entry| unquoted(entry)).collect(),
                condition: None,
                method: None,
                name,
                primary: false,
                unique,
            };

            (index, sql)
        })
        .collect())
}

fn unquoted(entry: &str) -> String {
    let tokens: Vec<Token> = structure::tokens(entry);
    match tokens.as_slice() {
        [token] => token.identifier(entry).unwrap_or_else(|| entry.to_string()),
        _ => entry.to_string(),
    }
}

pub fn inspect(connection: &Connection, place: &Place<'_>) -> Result<Inspected, Error> {
    let found: Option<(String, Option<String>, Option<String>)> = connection
        .query_row(OBJECT_SQL, place.keys(), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let (kind, sql, comment): (String, String, Option<String>) = match found {
        Some((kind, sql, comment)) => (kind, sql.unwrap_or_default(), comment),
        None => return Err(format!("No such table: {}", place.object).into()),
    };

    let mut generated: Vec<String> = Vec::new();
    let mut statement: Statement = connection.prepare(COLUMNS_SQL)?;
    let rows: Vec<Described> = statement
        .query_map(place.keys(), |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?
        .collect::<Result<Vec<Described>, duckdb::Error>>()?;
    let mut columns: Vec<Field> = Vec::new();
    for (name, r#type, nullable, default, is_generated, column_comment) in rows {
        if is_generated {
            generated.push(name.clone());
        }
        columns.push(Field {
            comment: filled(column_comment),
            default: if is_generated { None } else { default },
            name,
            nullable,
            r#type,
        });
    }

    let constraints: Constraints = constraints(connection, place)?;
    let mut all: Vec<Index> = Vec::new();
    if let Some(name) = &constraints.primary {
        all.push(Index {
            columns: constraints.primary_key.clone(),
            condition: None,
            method: None,
            name: name.clone(),
            primary: true,
            unique: true,
        });
    }
    all.extend(constraints.uniques.iter().cloned());
    let created: Vec<(Index, String)> = indexes(connection, place)?;
    all.extend(created.iter().map(|(index, _)| index.clone()));

    let comment: Option<String> = filled(comment);
    let mut parts: Vec<String> = vec![sql.clone()];
    parts.extend(created.iter().map(|(_, sql)| sql.clone()));
    if let Some(comment) = &comment {
        parts.push(format!(
            "COMMENT ON {} {} IS {}",
            kind.to_uppercase(),
            place.name(),
            string_literal(comment)
        ));
    }
    for column in &columns {
        if let Some(text) = &column.comment {
            parts.push(format!(
                "COMMENT ON COLUMN {}.{} IS {}",
                place.name(),
                quote(&column.name),
                string_literal(text)
            ));
        }
    }
    let ddl: String = parts
        .iter()
        .map(|part| format!("{};", part.trim_end().trim_end_matches(';')))
        .collect::<Vec<String>>()
        .join("\n\n");

    let uniques: Vec<String> = constraints
        .uniques
        .iter()
        .map(|unique| unique.name.clone())
        .collect();
    let view: bool = kind == "view";

    Ok(Inspected {
        definition: Definition {
            checks: constraints.checks,
            columns,
            comment,
            ddl,
            foreign_keys: constraints.foreign_keys,
            indexes: all,
            kind,
            options: options(connection, place)?,
            primary_key: constraints.primary_key,
            referenced_by: if view {
                Vec::new()
            } else {
                referenced_by(connection, place)?
            },
            size: None,
            triggers: Vec::new(),
        },
        generated,
        sql,
        uniques,
    })
}

fn filled(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.is_empty())
}

fn referenced_by(connection: &Connection, place: &Place<'_>) -> Result<Vec<Reference>, Error> {
    let mut statement: Statement = connection.prepare(REFERENCED_SQL)?;
    let rows: Vec<(String, String, String, String)> = statement
        .query_map(place.keys(), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<Vec<(String, String, String, String)>, duckdb::Error>>()?;

    Ok(rows
        .into_iter()
        .map(|(table, name, columns, references)| Reference {
            columns: names(&columns),
            name,
            on_delete: "no action".to_string(),
            on_update: "no action".to_string(),
            references: names(&references),
            schema: Some(place.schema.to_string()),
            table,
        })
        .collect())
}

pub fn definition(connection: &Connection, params: &Source) -> Result<String, Error> {
    let schema: &str = params.schema.as_deref().unwrap_or("main");
    let place: Place<'_> = Place {
        database: &params.database,
        object: &params.object,
        schema,
    };
    let missing = || -> Error {
        format!(
            "No such {}: {}.{}",
            params.kind.replace('_', " "),
            schema,
            params.object
        )
        .into()
    };

    match params.kind.as_str() {
        "view" => {
            let sql: Option<Option<String>> = connection
                .query_row(VIEW_SQL, place.keys(), |row| row.get(0))
                .optional()?;
            let sql: String = sql.flatten().ok_or_else(missing)?;

            Ok(replacing(
                sql.trim_end().trim_end_matches(';'),
                "OR REPLACE",
            ))
        }
        "function" => {
            let mut statement: Statement = connection.prepare(MACRO_SQL)?;
            let overloads: Vec<(String, String, String)> = statement
                .query_map(place.keys(), |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<Result<Vec<(String, String, String)>, duckdb::Error>>()?;
            match (overloads.len(), params.signature.as_deref()) {
                (0, _) => return Err(missing()),
                (_, Some(signature)) => {
                    if !overloads.iter().any(|(_, found, _)| found == signature) {
                        return Err(format!("No function {}({})", params.object, signature).into());
                    }
                }
                (1, None) => {}
                (_, None) => {
                    return Err(format!(
                        "Several functions are named {}, so a signature is needed",
                        params.object
                    )
                    .into());
                }
            }
            let bodies: Vec<String> = overloads
                .iter()
                .map(|(kind, parameters, body)| {
                    let table: &str = if kind == "table_macro" { "TABLE " } else { "" };

                    format!("({}) AS {}{}", parameters, table, body)
                })
                .collect();

            Ok(format!(
                "CREATE OR REPLACE MACRO {}.{}{}",
                quote(schema),
                quote(&params.object),
                bodies.join(", ")
            ))
        }
        "sequence" => {
            let found: Option<(i64, i64, i64, Option<i64>, i64, bool)> = connection
                .query_row(SEQUENCE_SQL, place.keys(), |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                })
                .optional()?;
            let (increment, min, max, last, start, cycle) = found.ok_or_else(missing)?;
            let next: i64 = match last {
                Some(last) => last.saturating_add(increment),
                None => start,
            };

            Ok(format!(
                "CREATE SEQUENCE {}.{} INCREMENT BY {} MINVALUE {} MAXVALUE {} START WITH {} {}",
                quote(schema),
                quote(&params.object),
                increment,
                min,
                max,
                next,
                if cycle { "CYCLE" } else { "NO CYCLE" }
            ))
        }
        "type" => {
            let found: i64 = connection.query_row(TYPE_SQL, place.keys(), |row| row.get(0))?;
            if found == 0 {
                return Err(missing());
            }
            let name: String = format!("{}.{}", quote(schema), quote(&params.object));
            let declared: String = connection.query_row(
                &format!("SELECT typeof(NULL::{})", place.name()),
                [],
                |row| row.get(0),
            )?;

            Ok(format!("CREATE TYPE {} AS {}", name, declared))
        }
        kind => Err(unrendered(kind)),
    }
}
