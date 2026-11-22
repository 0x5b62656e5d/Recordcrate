use super::structure::action;
use super::{Flavor, db_error};
use crate::Error;
use crate::engines::graph::{Attribute, Diagram, Edge, End, Node, Place, assemble};
use std::collections::HashMap;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Row};

const NODES_SQL: &str = "SELECT c.oid, n.nspname, c.relname, c.relkind IN ('v', 'm') \
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm') AND NOT coalesce(c.relispartition, false) \
    AND left(n.nspname, 3) <> 'pg_' \
    AND n.nspname NOT IN ('information_schema', 'crdb_internal') \
    AND ($1::text IS NULL OR n.nspname = $1::text)";

const ATTRIBUTES_SQL: &str = "SELECT a.attrelid, a.attname, \
    format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
    coalesce(a.attnum = ANY(p.indkey), false) \
    FROM pg_attribute a \
    JOIN pg_class c ON c.oid = a.attrelid \
    JOIN pg_namespace n ON n.oid = c.relnamespace \
    LEFT JOIN pg_index p ON p.indrelid = a.attrelid AND p.indisprimary \
    WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm') AND NOT coalesce(c.relispartition, false) \
    AND left(n.nspname, 3) <> 'pg_' \
    AND n.nspname NOT IN ('information_schema', 'crdb_internal') \
    AND ($1::text IS NULL OR n.nspname = $1::text) \
    AND a.attnum > 0 AND NOT a.attisdropped AND NOT $hidden \
    ORDER BY a.attrelid, a.attnum";

const KEYS_SQL: &str = "SELECT n.nspname, c.relname, \
    ARRAY(SELECT a.attname::text FROM unnest(i.indkey) k(attnum) \
        JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum) \
    FROM pg_index i \
    JOIN pg_class c ON c.oid = i.indrelid \
    JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE i.indisunique AND i.indpred IS NULL AND NOT 0 = ANY(i.indkey) \
    AND left(n.nspname, 3) <> 'pg_' \
    AND n.nspname NOT IN ('information_schema', 'crdb_internal') \
    AND ($1::text IS NULL OR n.nspname = $1::text)";

const EDGES_SQL: &str = "SELECT c.conname, sn.nspname, sc.relname, \
    ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k(attnum, n) \
        JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum ORDER BY k.n), \
    rn.nspname, rc.relname, \
    ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY k(attnum, n) \
        JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum ORDER BY k.n), \
    c.confdeltype::text \
    FROM pg_constraint c \
    JOIN pg_class sc ON sc.oid = c.conrelid \
    JOIN pg_namespace sn ON sn.oid = sc.relnamespace \
    JOIN pg_class rc ON rc.oid = c.confrelid \
    JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
    WHERE c.contype = 'f' AND c.conparentid = 0 AND NOT coalesce(sc.relispartition, false) \
    AND left(sn.nspname, 3) <> 'pg_' \
    AND sn.nspname NOT IN ('information_schema', 'crdb_internal') \
    AND ($1::text IS NULL OR sn.nspname = $1::text)";

pub async fn inspect(
    client: &Client,
    flavor: Flavor,
    schema: Option<&str>,
) -> Result<Diagram, Error> {
    let scope: [&(dyn ToSql + Sync); 1] = [&schema];
    let attributes_sql: String = flavor.sql(ATTRIBUTES_SQL);
    let (nodes, attributes, keys, links): (Vec<Row>, Vec<Row>, Vec<Row>, Vec<Row>) =
        tokio::try_join!(
            client.query(NODES_SQL, &scope),
            client.query(&attributes_sql, &scope),
            client.query(KEYS_SQL, &scope),
            client.query(EDGES_SQL, &scope),
        )
        .map_err(db_error)?;

    let mut positions: HashMap<u32, usize> = HashMap::new();
    let mut tables: Vec<Node> = Vec::new();
    for row in &nodes {
        let view: bool = row.get(3);
        positions.insert(row.get(0), tables.len());
        tables.push(Node {
            columns: Vec::new(),
            kind: if view { "view" } else { "table" }.to_string(),
            name: row.get(2),
            schema: Some(row.get(1)),
        });
    }

    for row in &attributes {
        let oid: u32 = row.get(0);
        let position: usize = match positions.get(&oid) {
            Some(position) => *position,
            None => continue,
        };
        tables[position].columns.push(Attribute {
            name: row.get(1),
            nullable: row.get(3),
            primary_key: row.get(4),
            r#type: row.get(2),
        });
    }

    let mut sets: HashMap<Place, Vec<Vec<String>>> = HashMap::new();
    for row in &keys {
        sets.entry((Some(row.get(0)), row.get(1)))
            .or_default()
            .push(row.get(2));
    }

    let edges: Vec<Edge> = links
        .iter()
        .map(|row| Edge {
            from: End {
                columns: row.get(3),
                schema: Some(row.get(1)),
                table: row.get(2),
            },
            name: row.get(0),
            nullable: false,
            on_delete: action(row.get(7)).to_string(),
            to: End {
                columns: row.get(6),
                schema: Some(row.get(4)),
                table: row.get(5),
            },
            unique: false,
        })
        .collect();

    Ok(assemble(tables, sets, edges))
}
