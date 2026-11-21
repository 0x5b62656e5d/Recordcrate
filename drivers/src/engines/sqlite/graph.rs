use super::objects;
use super::structure::{FIELDS_SQL, INDEX_COLUMNS_SQL, foreign_keys};
use crate::Error;
use crate::engines::Object;
use crate::engines::graph::{Attribute, Diagram, Edge, End, Node, Place, assemble};
use rusqlite::{Connection, Rows, Statement};
use std::collections::HashMap;

const UNIQUE_INDEXES_SQL: &str =
    "SELECT name FROM pragma_index_list(?1) WHERE \"unique\" AND NOT partial ORDER BY name";

pub fn inspect(connection: &Connection) -> Result<Diagram, Error> {
    let found: Vec<Object> = objects(connection)?;
    let names: HashMap<String, String> = found
        .iter()
        .map(|object| (object.name.to_ascii_lowercase(), object.name.clone()))
        .collect();

    let mut tables: Vec<Node> = Vec::new();
    let mut keys: HashMap<Place, Vec<Vec<String>>> = HashMap::new();
    let mut edges: Vec<Edge> = Vec::new();
    for object in found {
        let (columns, primary_key): (Vec<Attribute>, Vec<String>) =
            match fields(connection, &object.name) {
                Ok(fields) => fields,
                Err(err) if object.kind == "view" => {
                    log::warn!("Could not read the columns of {}: {}", object.name, err);

                    (Vec::new(), Vec::new())
                }
                Err(err) => return Err(err),
            };

        let mut sets: Vec<Vec<String>> = unique_indexes(connection, &object.name)?;
        if !primary_key.is_empty() {
            sets.push(primary_key);
        }
        keys.insert((None, object.name.clone()), sets);

        for key in foreign_keys(connection, &object.name)? {
            let table: String = match names.get(&key.references.table.to_ascii_lowercase()) {
                Some(name) => name.clone(),
                None => key.references.table,
            };
            edges.push(Edge {
                from: End {
                    columns: key.columns,
                    schema: None,
                    table: object.name.clone(),
                },
                name: key.name,
                nullable: false,
                on_delete: key.on_delete,
                to: End {
                    columns: key.references.columns,
                    schema: None,
                    table,
                },
                unique: false,
            });
        }

        tables.push(Node {
            columns,
            kind: object.kind,
            name: object.name,
            schema: None,
        });
    }

    Ok(assemble(tables, keys, edges))
}

fn fields(connection: &Connection, object: &str) -> Result<(Vec<Attribute>, Vec<String>), Error> {
    let mut columns: Vec<Attribute> = Vec::new();
    let mut keys: Vec<(i64, String)> = Vec::new();
    let mut statement: Statement = connection.prepare(FIELDS_SQL)?;
    let mut rows: Rows = statement.query([object])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let not_null: bool = row.get(2)?;
        let position: i64 = row.get(4)?;
        if position > 0 {
            keys.push((position, name.clone()));
        }
        columns.push(Attribute {
            name,
            nullable: !not_null,
            primary_key: position > 0,
            r#type: row.get(1)?,
        });
    }
    keys.sort();

    Ok((columns, keys.into_iter().map(|(_, name)| name).collect()))
}

fn unique_indexes(connection: &Connection, object: &str) -> Result<Vec<Vec<String>>, Error> {
    let mut statement: Statement = connection.prepare(UNIQUE_INDEXES_SQL)?;
    let names: Vec<String> = statement
        .query_map([object], |row| row.get(0))?
        .collect::<Result<Vec<String>, rusqlite::Error>>()?;

    let mut sets: Vec<Vec<String>> = Vec::new();
    let mut columns: Statement = connection.prepare(INDEX_COLUMNS_SQL)?;
    for name in names {
        let found: Option<Vec<String>> = columns
            .query_map([&name], |row| row.get::<_, Option<String>>(0))?
            .collect::<Result<Vec<Option<String>>, rusqlite::Error>>()?
            .into_iter()
            .collect();
        if let Some(set) = found {
            sets.push(set);
        }
    }

    Ok(sets)
}
