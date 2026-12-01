use super::structure::indexes;
use super::{HIDDEN_SCHEMAS, Place, names};
use crate::Error;
use crate::engines::graph::{Attribute, Diagram, Edge, End, Node, Place as Key, assemble};
use crate::params::Graph;
use duckdb::{Connection, Statement};
use std::collections::HashMap;

const TABLES_SQL: &str = "SELECT schema_name, name, kind FROM ( \
        SELECT schema_name, table_name AS name, 'table' AS kind FROM duckdb_tables() \
            WHERE database_name = $1 AND NOT internal \
        UNION ALL SELECT schema_name, view_name, 'view' FROM duckdb_views() \
            WHERE database_name = $1 AND NOT internal \
    ) WHERE ($2 = '' OR schema_name = $2) AND schema_name NOT IN ($3, $4) \
    ORDER BY schema_name, name";

const COLUMNS_SQL: &str = "SELECT schema_name, table_name, column_name, data_type, is_nullable \
    FROM duckdb_columns() WHERE database_name = $1 AND ($2 = '' OR schema_name = $2) \
    ORDER BY schema_name, table_name, column_index";

const KEYS_SQL: &str = "SELECT schema_name, table_name, constraint_type, constraint_name, \
        to_json(constraint_column_names)::VARCHAR, referenced_table, \
        to_json(referenced_column_names)::VARCHAR \
    FROM duckdb_constraints() \
    WHERE database_name = $1 AND ($2 = '' OR schema_name = $2) \
        AND constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY') \
    ORDER BY schema_name, table_name, constraint_index";

struct Constraint {
    columns: Vec<String>,
    kind: String,
    name: String,
    referenced: Option<String>,
    schema: String,
    table: String,
    targets: Vec<String>,
}

pub fn inspect(connection: &Connection, params: &Graph) -> Result<Diagram, Error> {
    let database: &str = &params.database;
    let scope: &str = params.schema.as_deref().unwrap_or_default();

    let mut statement: Statement = connection.prepare(TABLES_SQL)?;
    let found: Vec<(String, String, String)> = statement
        .query_map(
            [database, scope, HIDDEN_SCHEMAS[0], HIDDEN_SCHEMAS[1]],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?
        .collect::<Result<Vec<(String, String, String)>, duckdb::Error>>()?;

    let mut statement: Statement = connection.prepare(KEYS_SQL)?;
    let constraints: Vec<Constraint> = statement
        .query_map([database, scope], |row| {
            let columns: String = row.get(4)?;
            let targets: Option<String> = row.get(6)?;

            Ok(Constraint {
                columns: names(&columns),
                kind: row.get(2)?,
                name: row.get(3)?,
                referenced: row.get(5)?,
                schema: row.get(0)?,
                table: row.get(1)?,
                targets: names(targets.as_deref().unwrap_or("[]")),
            })
        })?
        .collect::<Result<Vec<Constraint>, duckdb::Error>>()?;

    let mut primary: HashMap<Key, Vec<String>> = HashMap::new();
    let mut keys: HashMap<Key, Vec<Vec<String>>> = HashMap::new();
    let mut edges: Vec<Edge> = Vec::new();
    for constraint in constraints {
        let place: Key = (Some(constraint.schema.clone()), constraint.table.clone());
        match constraint.kind.as_str() {
            "PRIMARY KEY" => {
                primary.insert(place.clone(), constraint.columns.clone());
                keys.entry(place).or_default().push(constraint.columns);
            }
            "UNIQUE" => keys.entry(place).or_default().push(constraint.columns),
            _ => edges.push(Edge {
                from: End {
                    columns: constraint.columns,
                    schema: Some(constraint.schema.clone()),
                    table: constraint.table,
                },
                name: constraint.name,
                nullable: false,
                on_delete: "no action".to_string(),
                to: End {
                    columns: constraint.targets,
                    schema: Some(constraint.schema),
                    table: constraint.referenced.unwrap_or_default(),
                },
                unique: false,
            }),
        }
    }

    let mut statement: Statement = connection.prepare(COLUMNS_SQL)?;
    let rows: Vec<(String, String, String, String, bool)> = statement
        .query_map([database, scope], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<Result<Vec<(String, String, String, String, bool)>, duckdb::Error>>()?;
    let mut columns: HashMap<Key, Vec<Attribute>> = HashMap::new();
    for (schema, table, name, r#type, nullable) in rows {
        let place: Key = (Some(schema), table);
        let primary_key: bool = primary.get(&place).is_some_and(|key| key.contains(&name));
        columns.entry(place).or_default().push(Attribute {
            name,
            nullable,
            primary_key,
            r#type,
        });
    }

    let mut tables: Vec<Node> = Vec::new();
    for (schema, name, kind) in found {
        let place: Key = (Some(schema.clone()), name.clone());
        if kind == "table" {
            let table: Place<'_> = Place {
                database,
                object: &name,
                schema: &schema,
            };
            let unique: Vec<Vec<String>> = indexes(connection, &table)?
                .into_iter()
                .filter(|(index, _)| index.unique)
                .map(|(index, _)| index.columns)
                .collect();
            keys.entry(place.clone()).or_default().extend(unique);
        }
        tables.push(Node {
            columns: columns.remove(&place).unwrap_or_default(),
            kind,
            name,
            schema: Some(schema),
        });
    }

    Ok(assemble(tables, keys, edges))
}
