use serde::Serialize;
use std::collections::{BTreeSet, HashMap};

const STAND_IN_KIND: &str = "table";

pub type Place = (Option<String>, String);

#[derive(Serialize)]
pub struct Diagram {
    pub edges: Vec<Edge>,
    pub tables: Vec<Node>,
}

#[derive(Serialize)]
pub struct Node {
    pub columns: Vec<Attribute>,
    pub kind: String,
    pub name: String,
    pub schema: Option<String>,
}

#[derive(Serialize)]
pub struct Attribute {
    pub name: String,
    pub nullable: bool,
    pub primary_key: bool,
    pub r#type: String,
}

#[derive(Serialize)]
pub struct Edge {
    pub from: End,
    pub name: String,
    pub nullable: bool,
    pub on_delete: String,
    pub to: End,
    pub unique: bool,
}

#[derive(Serialize)]
pub struct End {
    pub columns: Vec<String>,
    pub schema: Option<String>,
    pub table: String,
}

pub fn assemble(
    mut tables: Vec<Node>,
    keys: HashMap<Place, Vec<Vec<String>>>,
    mut edges: Vec<Edge>,
) -> Diagram {
    let positions: HashMap<Place, usize> = tables
        .iter()
        .enumerate()
        .map(|(position, table)| ((table.schema.clone(), table.name.clone()), position))
        .collect();

    let mut stand_ins: BTreeSet<Place> = BTreeSet::new();
    for edge in &mut edges {
        let source: Place = (edge.from.schema.clone(), edge.from.table.clone());
        edge.nullable = match positions.get(&source) {
            Some(position) => tables[*position]
                .columns
                .iter()
                .any(|column| column.nullable && edge.from.columns.contains(&column.name)),
            None => false,
        };
        edge.unique = keys
            .get(&source)
            .is_some_and(|sets| sets.iter().any(|set| same(set, &edge.from.columns)));

        let target: Place = (edge.to.schema.clone(), edge.to.table.clone());
        if !positions.contains_key(&target) {
            stand_ins.insert(target);
        }
    }

    for (schema, name) in stand_ins {
        tables.push(Node {
            columns: Vec::new(),
            kind: STAND_IN_KIND.to_string(),
            name,
            schema,
        });
    }
    tables.sort_by(|left, right| (&left.schema, &left.name).cmp(&(&right.schema, &right.name)));
    edges.sort_by(|left, right| {
        (&left.from.schema, &left.from.table, &left.name).cmp(&(
            &right.from.schema,
            &right.from.table,
            &right.name,
        ))
    });

    Diagram { edges, tables }
}

fn same(key: &[String], columns: &[String]) -> bool {
    key.len() == columns.len() && key.iter().all(|name| columns.contains(name))
}
