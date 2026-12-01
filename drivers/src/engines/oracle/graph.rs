use super::structure::split;
use super::{Cells, rows, text};
use crate::Error;
use crate::engines::graph::{self, Attribute, Diagram, Edge, End, Node, Place};
use oracledb::{Connection, ToDbValue};
use std::collections::HashMap;

const SCHEMAS: &str =
    "SELECT username FROM all_users WHERE oracle_maintained = 'N' OR username = USER";

const TABLES_SQL: &str = "SELECT o.owner, o.object_name, \
    CASE o.object_type WHEN 'VIEW' THEN 'view' WHEN 'MATERIALIZED VIEW' THEN 'materialized_view' \
    ELSE 'table' END \
    FROM all_objects o \
    WHERE o.owner IN ($owners) AND o.object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW') \
    AND o.object_name NOT LIKE 'BIN$%' \
    AND NOT (o.object_type = 'TABLE' AND EXISTS (SELECT 1 FROM all_mviews m \
        WHERE m.owner = o.owner AND m.mview_name = o.object_name)) \
    ORDER BY o.owner, o.object_name";

const COLUMNS_SQL: &str = "SELECT c.owner, c.table_name, c.column_name, c.data_type, c.nullable, \
    CASE WHEN EXISTS (SELECT 1 FROM all_constraints p JOIN all_cons_columns pc \
        ON pc.owner = p.owner AND pc.constraint_name = p.constraint_name \
        WHERE p.owner = c.owner AND p.table_name = c.table_name AND p.constraint_type = 'P' \
        AND pc.column_name = c.column_name) THEN 'Y' ELSE 'N' END \
    FROM all_tab_columns c WHERE c.owner IN ($owners) \
    ORDER BY c.owner, c.table_name, c.column_id";

const KEYS_SQL: &str = "SELECT c.owner, c.table_name, \
    LISTAGG(cc.column_name, ',') WITHIN GROUP (ORDER BY cc.position) \
    FROM all_constraints c JOIN all_cons_columns cc \
        ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
    WHERE c.owner IN ($owners) AND c.constraint_type IN ('P', 'U') \
    GROUP BY c.owner, c.table_name, c.constraint_name \
    UNION ALL \
    SELECT i.table_owner, i.table_name, \
    LISTAGG(ic.column_name, ',') WITHIN GROUP (ORDER BY ic.column_position) \
    FROM all_indexes i JOIN all_ind_columns ic ON ic.index_owner = i.owner AND ic.index_name = i.index_name \
    WHERE i.table_owner IN ($owners) AND i.uniqueness = 'UNIQUE' \
    GROUP BY i.table_owner, i.table_name, i.index_name";

const EDGES_SQL: &str = "SELECT c.constraint_name, c.owner, c.table_name, rc.owner, rc.table_name, \
    c.delete_rule, \
    (SELECT LISTAGG(cc.column_name, ',') WITHIN GROUP (ORDER BY cc.position) FROM all_cons_columns cc \
        WHERE cc.owner = c.owner AND cc.constraint_name = c.constraint_name), \
    (SELECT LISTAGG(rcc.column_name, ',') WITHIN GROUP (ORDER BY rcc.position) FROM all_cons_columns rcc \
        WHERE rcc.owner = rc.owner AND rcc.constraint_name = rc.constraint_name) \
    FROM all_constraints c \
    JOIN all_constraints rc ON rc.owner = c.r_owner AND rc.constraint_name = c.r_constraint_name \
    WHERE c.owner IN ($owners) AND c.constraint_type = 'R'";

pub fn inspect(connection: &Connection, schema: Option<&str>) -> Result<Diagram, Error> {
    let owners: String = match schema {
        Some(_) => ":1".to_string(),
        None => SCHEMAS.to_string(),
    };
    let owner: String = schema.unwrap_or_default().to_string();
    let binds: Vec<&dyn ToDbValue> = match schema {
        Some(_) => vec![&owner],
        None => Vec::new(),
    };
    let query = |sql: &str| rows(connection, &sql.replace("$owners", &owners), &binds);

    let mut tables: Vec<Node> = query(TABLES_SQL)?
        .iter()
        .map(|row| Node {
            columns: Vec::new(),
            kind: text(row, 2),
            name: text(row, 1),
            schema: Some(text(row, 0)),
        })
        .collect();
    let positions: HashMap<Place, usize> = tables
        .iter()
        .enumerate()
        .map(|(position, table)| ((table.schema.clone(), table.name.clone()), position))
        .collect();
    for row in query(COLUMNS_SQL)? {
        let place: Place = (Some(text(&row, 0)), text(&row, 1));
        if let Some(position) = positions.get(&place) {
            tables[*position].columns.push(Attribute {
                name: text(&row, 2),
                nullable: text(&row, 4) == "Y",
                primary_key: text(&row, 5) == "Y",
                r#type: text(&row, 3),
            });
        }
    }

    let mut keys: HashMap<Place, Vec<Vec<String>>> = HashMap::new();
    for row in query(KEYS_SQL)? {
        keys.entry((Some(text(&row, 0)), text(&row, 1)))
            .or_default()
            .push(split(&text(&row, 2)));
    }

    let edges: Vec<Edge> = query(EDGES_SQL)?
        .iter()
        .map(|row: &Cells| Edge {
            from: End {
                columns: split(&text(row, 6)),
                schema: Some(text(row, 1)),
                table: text(row, 2),
            },
            name: text(row, 0),
            nullable: false,
            on_delete: text(row, 5).to_lowercase(),
            to: End {
                columns: split(&text(row, 7)),
                schema: Some(text(row, 3)),
                table: text(row, 4),
            },
            unique: false,
        })
        .collect();

    Ok(graph::assemble(tables, keys, edges))
}
