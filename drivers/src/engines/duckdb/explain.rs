use super::single;
use crate::Error;
use crate::engines::plan::{self, Explanation, Node};
use duckdb::{Connection, Statement};
use serde_json::Value;

const ANALYZE_PREFIX: &str = "EXPLAIN ANALYZE (FORMAT JSON) ";
const PLAN_PREFIX: &str = "EXPLAIN (FORMAT JSON) ";
const CARDINALITY: &str = "Estimated Cardinality";
const TARGET: &str = "Table";
const WRAPPERS: [&str; 3] = ["EXPLAIN_ANALYZE", "EXECUTE", "RESULT_COLLECTOR"];

pub fn explain(
    connection: &Connection,
    statement: &str,
    analyze: bool,
) -> Result<Explanation, Error> {
    if !single(statement) {
        return Err("Explain one statement at a time".into());
    }

    let prefix: &str = if analyze { ANALYZE_PREFIX } else { PLAN_PREFIX };
    let mut prepared: Statement = connection.prepare(&format!("{}{}", prefix, statement))?;
    let text: String = prepared.query_row([], |row| row.get(1))?;
    let parsed: Value = serde_json::from_str(&text)?;
    let roots: &Vec<Value> = match &parsed {
        Value::Array(roots) => roots,
        Value::Object(fields) => match fields.get("operator") {
            Some(Value::Array(roots)) => roots,
            _ => return Err("DuckDB returned a plan without operators".into()),
        },
        _ => return Err("DuckDB returned a plan that isn't JSON".into()),
    };

    let mut nodes: Vec<Node> = Vec::new();
    for root in roots {
        unwrap(root, analyze, &mut nodes);
    }
    if let (Some(first), Some(latency)) = (nodes.first_mut(), latency(&parsed)) {
        first.detail("Total time", &format!("{:.3} ms", latency));
    }

    Ok(Explanation { nodes, text })
}

fn unwrap(value: &Value, analyze: bool, nodes: &mut Vec<Node>) {
    let name: &str = value["name"].as_str().unwrap_or_default();
    if !WRAPPERS.contains(&name) {
        nodes.push(node(value, analyze));

        return;
    }

    for child in children(value) {
        unwrap(child, analyze, nodes);
    }
}

fn children(value: &Value) -> &[Value] {
    value["children"].as_array().map_or(&[], Vec::as_slice)
}

fn node(value: &Value, analyze: bool) -> Node {
    let mut node: Node = Node::new(value["name"].as_str().unwrap_or("?"));
    if let Value::Object(extra) = &value["extra_info"] {
        for (label, fact) in extra {
            match label.as_str() {
                TARGET => node.target = plan::fact(fact),
                CARDINALITY => node.rows = fact.as_str().and_then(plan::number),
                _ => {
                    if let Some(text) = plan::fact(fact) {
                        node.detail(label, &text);
                    }
                }
            }
        }
    }
    node.children = children(value)
        .iter()
        .map(|child| self::node(child, analyze))
        .collect();
    if analyze {
        node.actual_rows = value["intermediate_rows"].as_f64();
        let own: f64 = value["timing"].as_f64().unwrap_or_default() * 1000.0;
        let below: f64 = node.children.iter().filter_map(|child| child.time).sum();
        node.time = Some(own + below);
    }

    node
}

fn latency(parsed: &Value) -> Option<f64> {
    let seconds: f64 = parsed
        .get("query")
        .and_then(|query| query.get("latency").or_else(|| query.get("total_time")))
        .and_then(Value::as_f64)?;

    Some(seconds * 1000.0)
}
