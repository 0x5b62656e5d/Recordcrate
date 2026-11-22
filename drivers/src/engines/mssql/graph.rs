use super::{Connection, declared_type, fetch, integer, text};
use crate::Error;
use crate::engines::graph::{Attribute, Diagram, Edge, End, Node, Place, assemble};
use std::collections::HashMap;
use tiberius::Row;

const SEPARATOR: char = '\u{1f}';

const NODES_SQL: &str = "SELECT o.object_id, SCHEMA_NAME(o.schema_id), o.name, \
    CAST(CASE o.type WHEN 'V' THEN 1 ELSE 0 END AS bit) \
    FROM sys.objects o \
    WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 \
    AND SCHEMA_NAME(o.schema_id) NOT IN (N'sys', N'INFORMATION_SCHEMA') \
    AND (@P1 IS NULL OR SCHEMA_NAME(o.schema_id) = @P1)";

const ATTRIBUTES_SQL: &str = "SELECT c.name, t.name, b.name, CAST(c.max_length AS int), \
    CAST(c.precision AS int), CAST(c.scale AS int), c.is_nullable, \
    CAST(t.is_user_defined AS bit), SCHEMA_NAME(t.schema_id), c.object_id, \
    CAST(CASE WHEN EXISTS (SELECT 1 FROM sys.indexes i \
        JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id \
        WHERE i.object_id = c.object_id AND i.is_primary_key = 1 \
        AND k.column_id = c.column_id) THEN 1 ELSE 0 END AS bit) \
    FROM sys.columns c \
    JOIN sys.objects o ON o.object_id = c.object_id \
    JOIN sys.types t ON t.user_type_id = c.user_type_id \
    LEFT JOIN sys.types b ON b.user_type_id = c.system_type_id \
    WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 \
    AND SCHEMA_NAME(o.schema_id) NOT IN (N'sys', N'INFORMATION_SCHEMA') \
    AND (@P1 IS NULL OR SCHEMA_NAME(o.schema_id) = @P1) \
    ORDER BY c.object_id, c.column_id";

const KEYS_SQL: &str = "SELECT SCHEMA_NAME(o.schema_id), o.name, \
    STRING_AGG(c.name, NCHAR(31)) WITHIN GROUP (ORDER BY k.key_ordinal) \
    FROM sys.indexes i \
    JOIN sys.objects o ON o.object_id = i.object_id \
    JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id \
    JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id \
    WHERE i.is_unique = 1 AND i.has_filter = 0 AND k.key_ordinal > 0 \
    AND o.type = 'U' AND o.is_ms_shipped = 0 \
    AND (@P1 IS NULL OR SCHEMA_NAME(o.schema_id) = @P1) \
    GROUP BY o.schema_id, o.name, i.index_id";

const EDGES_SQL: &str = "SELECT f.name, SCHEMA_NAME(p.schema_id), p.name, \
    (SELECT STRING_AGG(c.name, NCHAR(31)) WITHIN GROUP (ORDER BY k.constraint_column_id) \
        FROM sys.foreign_key_columns k \
        JOIN sys.columns c ON c.object_id = k.parent_object_id AND c.column_id = k.parent_column_id \
        WHERE k.constraint_object_id = f.object_id), \
    SCHEMA_NAME(r.schema_id), r.name, \
    (SELECT STRING_AGG(c.name, NCHAR(31)) WITHIN GROUP (ORDER BY k.constraint_column_id) \
        FROM sys.foreign_key_columns k \
        JOIN sys.columns c ON c.object_id = k.referenced_object_id \
            AND c.column_id = k.referenced_column_id \
        WHERE k.constraint_object_id = f.object_id), \
    f.delete_referential_action_desc \
    FROM sys.foreign_keys f \
    JOIN sys.objects p ON p.object_id = f.parent_object_id \
    JOIN sys.objects r ON r.object_id = f.referenced_object_id \
    WHERE p.is_ms_shipped = 0 \
    AND (@P1 IS NULL OR SCHEMA_NAME(p.schema_id) = @P1)";

pub async fn inspect(client: &mut Connection, schema: Option<&str>) -> Result<Diagram, Error> {
    let nodes: Vec<Row> = fetch(client, NODES_SQL, &[&schema]).await?;
    let attributes: Vec<Row> = fetch(client, ATTRIBUTES_SQL, &[&schema]).await?;
    let keys: Vec<Row> = fetch(client, KEYS_SQL, &[&schema]).await?;
    let links: Vec<Row> = fetch(client, EDGES_SQL, &[&schema]).await?;

    let mut positions: HashMap<i64, usize> = HashMap::new();
    let mut tables: Vec<Node> = Vec::new();
    for row in &nodes {
        positions.insert(integer(row, 0).unwrap_or_default(), tables.len());
        tables.push(Node {
            columns: Vec::new(),
            kind: if integer(row, 3) == Some(1) {
                "view"
            } else {
                "table"
            }
            .to_string(),
            name: text(row, 2).unwrap_or_default(),
            schema: text(row, 1),
        });
    }

    for row in &attributes {
        let position: usize = match positions.get(&integer(row, 9).unwrap_or_default()) {
            Some(position) => *position,
            None => continue,
        };
        let (_, _, r#type): (String, String, String) = declared_type(row);
        tables[position].columns.push(Attribute {
            name: text(row, 0).unwrap_or_default(),
            nullable: integer(row, 6) == Some(1),
            primary_key: integer(row, 10) == Some(1),
            r#type,
        });
    }

    let mut sets: HashMap<Place, Vec<Vec<String>>> = HashMap::new();
    for row in &keys {
        sets.entry((text(row, 0), text(row, 1).unwrap_or_default()))
            .or_default()
            .push(split(text(row, 2)));
    }

    let edges: Vec<Edge> = links
        .iter()
        .map(|row| Edge {
            from: End {
                columns: split(text(row, 3)),
                schema: text(row, 1),
                table: text(row, 2).unwrap_or_default(),
            },
            name: text(row, 0).unwrap_or_default(),
            nullable: false,
            on_delete: text(row, 7)
                .unwrap_or_default()
                .replace('_', " ")
                .to_lowercase(),
            to: End {
                columns: split(text(row, 6)),
                schema: text(row, 4),
                table: text(row, 5).unwrap_or_default(),
            },
            unique: false,
        })
        .collect();

    Ok(assemble(tables, sets, edges))
}

fn split(joined: Option<String>) -> Vec<String> {
    match joined {
        Some(joined) if !joined.is_empty() => joined.split(SEPARATOR).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}
