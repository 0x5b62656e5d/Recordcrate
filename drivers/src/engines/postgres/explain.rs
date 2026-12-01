use super::Flavor;
use crate::Error;
use crate::engines::plan::{self, Explanation, Node};
use serde_json::{Map, Value};

const BULLET: char = '•';
const NOISE: [&str; 24] = [
    "Actual Loops",
    "Actual Rows",
    "Actual Startup Time",
    "Actual Total Time",
    "Alias",
    "Async Capable",
    "CTE Name",
    "Disabled",
    "Function Name",
    "Index Name",
    "Inner Unique",
    "Join Type",
    "Node Type",
    "Operation",
    "Parallel Aware",
    "Parent Relationship",
    "Partial Mode",
    "Plan Rows",
    "Plan Width",
    "Relation Name",
    "Schema",
    "Startup Cost",
    "Strategy",
    "Total Cost",
];
const TIMES: [&str; 2] = ["Planning Time", "Execution Time"];
const TREE: [char; 6] = ['│', '├', '└', '─', ' ', BULLET];

pub fn sql(flavor: Flavor, statement: &str, analyze: bool) -> String {
    let prefix: &str = match (flavor, analyze) {
        (Flavor::Cockroach, false) => "EXPLAIN (PLAN)",
        (Flavor::Cockroach, true) => "EXPLAIN ANALYZE (PLAN)",
        (Flavor::Postgres | Flavor::Yugabyte, false) => "EXPLAIN (FORMAT JSON, VERBOSE false)",
        (Flavor::Postgres | Flavor::Yugabyte, true) => {
            "EXPLAIN (FORMAT JSON, VERBOSE false, ANALYZE, BUFFERS)"
        }
    };

    format!("{} {}", prefix, statement)
}

pub fn read(flavor: Flavor, text: String) -> Result<Explanation, Error> {
    let nodes: Vec<Node> = match flavor {
        Flavor::Cockroach => tree(&text),
        Flavor::Postgres | Flavor::Yugabyte => serde_json::from_str::<Vec<Value>>(&text)?
            .iter()
            .map(root)
            .collect(),
    };

    Ok(Explanation { nodes, text })
}

fn root(query: &Value) -> Node {
    let mut root: Node = match query["Plan"].as_object() {
        Some(plan) => node(plan),
        None => Node::new(query.as_str().unwrap_or("Utility Statement")),
    };
    for name in TIMES {
        if let Some(time) = query[name].as_f64() {
            root.detail(name, &format!("{} ms", time));
        }
    }

    root
}

fn node(plan: &Map<String, Value>) -> Node {
    let number = |name: &str| -> Option<f64> { plan.get(name).and_then(Value::as_f64) };
    let loops: f64 = number("Actual Loops").unwrap_or(1.0);
    let mut node: Node = Node {
        actual_rows: number("Actual Rows").map(|rows| (rows * loops).round()),
        children: plan
            .get("Plans")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .map(self::node)
            .collect(),
        cost: number("Total Cost"),
        rows: number("Plan Rows"),
        target: target(plan),
        time: number("Actual Total Time").map(|time| time * loops),
        title: title(plan),
        ..Node::default()
    };
    for (name, value) in plan {
        if NOISE.contains(&name.as_str()) {
            continue;
        }
        if let Some(value) = plan::fact(value) {
            node.detail(name, &value);
        }
    }
    if loops > 1.0 {
        node.detail("Loops", &loops.to_string());
    }

    node
}

fn title(plan: &Map<String, Value>) -> String {
    let text = |name: &str| -> &str { plan.get(name).and_then(Value::as_str).unwrap_or_default() };
    let kind: &str = text("Node Type");
    let mut title: String = match (kind, text("Join Type"), text("Strategy")) {
        ("ModifyTable", _, _) => text("Operation").to_string(),
        ("Nested Loop" | "Hash Join" | "Merge Join", "" | "Inner", _) => kind.to_string(),
        ("Nested Loop", join, _) => format!("Nested Loop {} Join", join),
        ("Hash Join", join, _) => format!("Hash {} Join", join),
        ("Merge Join", join, _) => format!("Merge {} Join", join),
        ("Aggregate", _, "Hashed") => "HashAggregate".to_string(),
        ("Aggregate", _, "Sorted") => "GroupAggregate".to_string(),
        ("Aggregate", _, "Mixed") => "MixedAggregate".to_string(),
        _ => kind.to_string(),
    };
    match text("Partial Mode") {
        "" | "Simple" => {}
        mode => title = format!("{} {}", mode, title),
    }
    if plan.get("Parallel Aware").and_then(Value::as_bool) == Some(true) {
        title = format!("Parallel {}", title);
    }

    title
}

fn target(plan: &Map<String, Value>) -> Option<String> {
    let text = |name: &str| -> Option<&str> { plan.get(name).and_then(Value::as_str) };
    let source: Option<&str> = text("Relation Name")
        .or_else(|| text("CTE Name"))
        .or_else(|| text("Function Name"));
    let named: Option<String> = match (source, text("Alias")) {
        (Some(source), Some(alias)) if alias != source => Some(format!("{} {}", source, alias)),
        (Some(source), _) => Some(source.to_string()),
        (None, alias) => alias.map(str::to_string),
    };

    match (named, text("Index Name")) {
        (Some(named), Some(index)) => Some(format!("{} using {}", named, index)),
        (None, Some(index)) => Some(index.to_string()),
        (named, None) => named,
    }
}

fn tree(text: &str) -> Vec<Node> {
    let mut lines: Vec<(usize, Node)> = Vec::new();
    let mut facts: Vec<(String, String)> = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let content: &str = line.trim_start_matches(TREE);
        if let Some(column) = line.chars().position(|character| character == BULLET) {
            lines.push((column, Node::new(content)));

            continue;
        }
        if content.is_empty() {
            continue;
        }

        let (name, value): (&str, &str) = content.split_once(": ").unwrap_or((content, "true"));
        match lines.last_mut() {
            Some((_, node)) if line.starts_with(TREE) => describe(node, name, value),
            _ => facts.push((plan::label(name), value.to_string())),
        }
    }
    let mut nodes: Vec<Node> = plan::indented(lines);
    if let Some(root) = nodes.first_mut() {
        for (name, value) in facts {
            root.detail(&name, &value);
        }
    }

    nodes
}

fn describe(node: &mut Node, name: &str, value: &str) {
    match name {
        "estimated row count" => node.rows = plan::number(value),
        "actual row count" => node.actual_rows = plan::number(value),
        "table" => node.target = Some(value.replacen('@', " using ", 1)),
        "into" | "from" => node.target = Some(value.to_string()),
        _ => {}
    }
    if !matches!(name, "actual row count" | "from" | "into" | "table") {
        node.detail(&plan::label(name), value);
    }
}
