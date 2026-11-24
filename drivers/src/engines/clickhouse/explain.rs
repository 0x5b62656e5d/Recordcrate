use super::http::Reader;
use super::{Request, Session, Slot, cell};
use crate::Error;
use crate::engines::plan::{self, Explanation, Node};
use crate::params::Explain;
use serde_json::{Map, Value};

const NOISE: [&str; 4] = ["Description", "Indexes", "Node Id", "Node Type"];
const READ: &str = "ReadFrom";

pub async fn explain(
    session: &Session,
    params: &Explain,
    slot: Option<&Slot>,
) -> Result<Explanation, Error> {
    let sql: String = format!("EXPLAIN json = 1, indexes = 1 {}", params.statement);
    let mut reader: Reader = session
        .open(Request {
            database: &params.database,
            parameters: &[],
            query_id: &params.query_id,
            session: slot.map(|slot| slot.id.as_str()),
            sql: &sql,
        })
        .await?;
    let lines: Vec<String> = reader
        .rows()
        .await?
        .iter()
        .map(|row| cell(row, 0))
        .collect();
    let text: String = lines.join("\n");
    let plans: Vec<Value> = serde_json::from_str(&text)?;

    Ok(Explanation {
        nodes: plans
            .iter()
            .filter_map(|query| query["Plan"].as_object())
            .map(node)
            .collect(),
        text,
    })
}

fn node(plan: &Map<String, Value>) -> Node {
    let text = |name: &str| -> &str { plan.get(name).and_then(Value::as_str).unwrap_or_default() };
    let title: &str = text("Node Type");
    let mut node: Node = Node::new(title);
    node.children = items(plan, "Plans").map(self::node).collect();
    match text("Description") {
        "" => {}
        description if title.starts_with(READ) => node.target = Some(description.to_string()),
        description => node.detail("Description", description),
    }
    for (name, value) in plan {
        if NOISE.contains(&name.as_str()) {
            continue;
        }
        if let Some(value) = plan::fact(value) {
            node.detail(name, &value);
        }
    }
    for index in items(plan, "Indexes") {
        let name: &str = index.get("Type").and_then(Value::as_str).unwrap_or("Index");
        node.detail(&format!("{} Index", name), &described(index));
    }

    node
}

fn items<'a>(
    plan: &'a Map<String, Value>,
    name: &str,
) -> impl Iterator<Item = &'a Map<String, Value>> {
    plan.get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

fn described(index: &Map<String, Value>) -> String {
    let mut parts: Vec<String> = ["Name", "Keys", "Condition"]
        .iter()
        .filter_map(|name| index.get(*name).and_then(plan::fact))
        .collect();
    for name in ["Parts", "Granules"] {
        let selected: Option<&Value> = index.get(&format!("Selected {}", name));
        let initial: Option<&Value> = index.get(&format!("Initial {}", name));
        if let (Some(selected), Some(initial)) = (selected, initial) {
            parts.push(format!("{} {}/{}", name.to_lowercase(), selected, initial));
        }
    }

    parts.join(", ")
}
