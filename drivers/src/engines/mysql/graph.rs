use super::{db_error, flag, string};
use crate::Error;
use crate::engines::graph::{Attribute, Diagram, Edge, End, Node, Place, assemble};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row};
use std::collections::{HashMap, HashSet};

const PRIMARY: &str = "PRIMARY";

const NODES_SQL: &str = "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
    WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('BASE TABLE', 'VIEW', 'SYSTEM VERSIONED')";

const ATTRIBUTES_SQL: &str = "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE = 'YES' \
    FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? \
    ORDER BY TABLE_NAME, ORDINAL_POSITION";

const KEYS_SQL: &str = "SELECT TABLE_NAME, INDEX_NAME, COLUMN_NAME \
    FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND NON_UNIQUE = 0 \
    ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX";

const EDGES_SQL: &str = "SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, \
    k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, r.DELETE_RULE \
    FROM information_schema.KEY_COLUMN_USAGE k \
    JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
        ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
        AND r.TABLE_NAME = k.TABLE_NAME \
    WHERE k.TABLE_SCHEMA = ? AND k.REFERENCED_TABLE_NAME IS NOT NULL \
    ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION";

pub async fn inspect(conn: &mut Conn, database: &str) -> Result<Diagram, Error> {
    let scope: (&str,) = (database,);
    let nodes: Vec<Row> = conn.exec(NODES_SQL, scope).await.map_err(db_error)?;
    let attributes: Vec<Row> = conn.exec(ATTRIBUTES_SQL, scope).await.map_err(db_error)?;
    let keys: Vec<Row> = conn.exec(KEYS_SQL, scope).await.map_err(db_error)?;
    let links: Vec<Row> = conn.exec(EDGES_SQL, scope).await.map_err(db_error)?;

    let mut sets: HashMap<Place, Vec<Vec<String>>> = HashMap::new();
    let mut primary: HashSet<(String, String)> = HashSet::new();
    let mut previous: Option<(String, String)> = None;
    for row in &keys {
        let table: String = string(row, 0);
        let index: String = string(row, 1);
        let column: String = string(row, 2);
        if index == PRIMARY {
            primary.insert((table.clone(), column.clone()));
        }
        let entry: &mut Vec<Vec<String>> = sets.entry((None, table.clone())).or_default();
        let current: Option<(String, String)> = Some((table, index));
        match entry.last_mut() {
            Some(set) if previous == current => set.push(column),
            _ => entry.push(vec![column]),
        }
        previous = current;
    }

    let mut positions: HashMap<String, usize> = HashMap::new();
    let mut tables: Vec<Node> = Vec::new();
    for row in &nodes {
        let name: String = string(row, 0);
        positions.insert(name.clone(), tables.len());
        tables.push(Node {
            columns: Vec::new(),
            kind: if string(row, 1) == "VIEW" {
                "view"
            } else {
                "table"
            }
            .to_string(),
            name,
            schema: None,
        });
    }

    for row in &attributes {
        let table: String = string(row, 0);
        let position: usize = match positions.get(&table) {
            Some(position) => *position,
            None => continue,
        };
        let name: String = string(row, 1);
        tables[position].columns.push(Attribute {
            nullable: flag(row, 3),
            primary_key: primary.contains(&(table, name.clone())),
            name,
            r#type: string(row, 2),
        });
    }

    let mut edges: Vec<Edge> = Vec::new();
    for row in &links {
        let table: String = string(row, 0);
        let name: String = string(row, 1);
        match edges.last_mut() {
            Some(edge) if edge.name == name && edge.from.table == table => {
                edge.from.columns.push(string(row, 2));
                edge.to.columns.push(string(row, 4));
            }
            _ => edges.push(Edge {
                from: End {
                    columns: vec![string(row, 2)],
                    schema: None,
                    table,
                },
                name,
                nullable: false,
                on_delete: string(row, 5).to_lowercase(),
                to: End {
                    columns: vec![string(row, 4)],
                    schema: None,
                    table: string(row, 3),
                },
                unique: false,
            }),
        }
    }

    Ok(assemble(tables, sets, edges))
}
