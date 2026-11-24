use super::{Session, db_error, single, statement_error, text};
use crate::Error;
use crate::engines::plan::{self, Explanation, Node};
use crate::params::Explain;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row};
use serde_json::{Map, Value};

const ANALYZE_SINCE: (u16, u16, u16) = (8, 0, 18);
const ARROW: &str = "-> ";
const ENGINE_STATS: &str = "r_engine_stats";
const NOISE: [&str; 15] = [
    "access_type",
    "cost",
    "filtered",
    "key",
    "key_length",
    "loops",
    "r_loops",
    "r_other_time_ms",
    "r_rows",
    "r_table_time_ms",
    "r_total_filtered",
    "r_total_time_ms",
    "rows",
    "select_id",
    "table_name",
];
const OPTIMIZATION: &str = "query_optimization";
const TREE_SINCE: (u16, u16, u16) = (8, 0, 16);
const UNSUPPORTED_TREE: &str = "<not executable";

pub async fn explain(
    session: &Session,
    conn: &mut Conn,
    params: &Explain,
) -> Result<Explanation, Error> {
    session.queries.start(&params.query_id, conn.id())?;
    // Preparing takes one statement only, so nothing can follow the EXPLAIN and run.
    single(conn, &params.statement).await?;
    if session.mariadb {
        let prefix: &str = match params.analyze {
            true => "ANALYZE FORMAT=JSON",
            false => "EXPLAIN FORMAT=JSON",
        };
        let text: String = first(conn, &format!("{} {}", prefix, params.statement)).await?;
        let plan: Value = serde_json::from_str(&text)?;

        return Ok(Explanation {
            nodes: plan.as_object().map(children).unwrap_or_default(),
            text,
        });
    }

    if params.analyze && session.version < ANALYZE_SINCE {
        return Err("Analyzing needs MySQL 8.0.18 or later".into());
    }
    if session.version < TREE_SINCE {
        return table(conn, &params.statement).await;
    }
    let prefix: &str = match params.analyze {
        true => "EXPLAIN ANALYZE FORMAT=TREE",
        false => "EXPLAIN FORMAT=TREE",
    };
    let text: String = first(conn, &format!("{} {}", prefix, params.statement)).await?;
    if text.contains(UNSUPPORTED_TREE) {
        return match params.analyze {
            true => Err("MySQL can't analyze this statement".into()),
            false => table(conn, &params.statement).await,
        };
    }

    Ok(Explanation {
        nodes: tree(&text),
        text,
    })
}

async fn first(conn: &mut Conn, sql: &str) -> Result<String, Error> {
    let row: Option<Row> = conn.query_first(sql).await.map_err(statement_error)?;

    row.and_then(|row| text(&row, 0))
        .ok_or_else(|| "The server sent no plan".into())
}

async fn table(conn: &mut Conn, statement: &str) -> Result<Explanation, Error> {
    let rows: Vec<Row> = conn
        .query(format!("EXPLAIN FORMAT=TRADITIONAL {}", statement))
        .await
        .map_err(db_error)?;
    let mut nodes: Vec<Node> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for row in &rows {
        let names: Vec<String> = row
            .columns_ref()
            .iter()
            .map(|column| column.name_str().into_owned())
            .collect();
        if lines.is_empty() {
            lines.push(names.join("\t"));
        }
        let cells: Vec<Option<String>> = (0..names.len()).map(|index| text(row, index)).collect();
        let shown: Vec<&str> = cells
            .iter()
            .map(|cell| cell.as_deref().unwrap_or("NULL"))
            .collect();
        lines.push(shown.join("\t"));

        let mut node: Node = Node::default();
        for (name, cell) in names.iter().zip(cells) {
            let cell: String = match cell {
                Some(cell) => cell,
                None => continue,
            };
            match name.as_str() {
                "id" => {}
                "rows" => node.rows = plan::number(&cell),
                "select_type" => node.title = plan::label(&cell.to_lowercase()),
                "table" => node.target = Some(cell),
                "type" => node.detail("Access", access(&cell)),
                name => node.detail(&plan::label(name), &cell),
            }
        }
        nodes.push(node);
    }

    Ok(Explanation {
        nodes,
        text: lines.join("\n"),
    })
}

fn tree(text: &str) -> Vec<Node> {
    let mut lines: Vec<(usize, Node)> = Vec::new();
    for line in text.lines() {
        match line.find(ARROW) {
            Some(depth) => lines.push((depth, step(&line[depth + ARROW.len()..]))),
            None => {
                if let Some((_, node)) = lines.last_mut() {
                    node.detail("Note", line.trim());
                }
            }
        }
    }

    plan::indented(lines)
}

fn step(line: &str) -> Node {
    let estimates: Option<usize> = line.find("  (");
    let (head, measures): (&str, &str) = line.split_at(estimates.unwrap_or(line.len()));
    let mut node: Node = head_of(head.trim());
    let mut loops: f64 = 1.0;
    for group in measures.split(['(', ')']) {
        let actual: bool = group.starts_with("actual ");
        for part in group.split_whitespace() {
            let (name, value): (&str, &str) = part.split_once('=').unwrap_or((part, ""));
            let last: Option<f64> = value.rsplit("..").next().and_then(plan::number);
            match name {
                "cost" => node.cost = last,
                "rows" if actual => node.actual_rows = last,
                "rows" => node.rows = last,
                "time" => node.time = last,
                "loops" => loops = last.unwrap_or(1.0),
                _ => {}
            }
        }
        if group == "never executed" {
            node.detail("Executed", "never");
        }
    }
    node.actual_rows = node.actual_rows.map(|rows| (rows * loops).round());
    node.time = node.time.map(|time| time * loops);
    if loops > 1.0 {
        node.detail("Loops", &loops.to_string());
    }

    node
}

fn head_of(head: &str) -> Node {
    let mut node: Node = Node::default();
    let place: usize = head.find(" on ").unwrap_or(head.len());
    let colon: usize = head.find(": ").unwrap_or(head.len());
    if colon < place {
        node.title = head[..colon].to_string();
        node.detail(&head[..colon], &head[colon + 2..]);

        return node;
    }
    if place < head.len() {
        let rest: &str = &head[place + 4..];
        let end: usize = [" (", " over ", ", "]
            .iter()
            .filter_map(|mark| rest.find(mark))
            .min()
            .unwrap_or(rest.len());
        let condition: &str = rest[end..].trim_start_matches(',').trim();
        node.title = head[..place].to_string();
        node.target = Some(rest[..end].to_string());
        if !condition.is_empty() {
            node.detail("Condition", condition);
        }

        return node;
    }

    match head.split_once(" (") {
        Some((title, condition)) if head.ends_with(')') => {
            node.title = title.to_string();
            node.detail("Condition", condition.trim_end_matches(')'));
        }
        _ => node.title = head.to_string(),
    }

    node
}

fn children(object: &Map<String, Value>) -> Vec<Node> {
    let mut nodes: Vec<Node> = Vec::new();
    for (name, value) in object {
        match value {
            Value::Object(inner) if name != ENGINE_STATS && name != OPTIMIZATION => {
                nodes.push(node(name, inner));
            }
            Value::Array(items) if items.iter().any(Value::is_object) => {
                let mut group: Node = Node::new(&plan::label(name));
                group.children = items
                    .iter()
                    .filter_map(Value::as_object)
                    .flat_map(children)
                    .collect();
                nodes.push(group);
            }
            _ => {}
        }
    }

    nodes
}

fn node(name: &str, object: &Map<String, Value>) -> Node {
    let number = |name: &str| -> Option<f64> { object.get(name).and_then(Value::as_f64) };
    let text = |name: &str| -> Option<&str> { object.get(name).and_then(Value::as_str) };
    let loops: f64 = number("r_loops").unwrap_or(1.0);
    let table: Option<&str> = text("table_name");
    let mut node: Node = Node {
        actual_rows: number("r_rows").map(|rows| (rows * loops).round()),
        children: children(object),
        cost: number("cost"),
        rows: number("rows"),
        target: match (table, text("key")) {
            (Some(table), Some(key)) => Some(format!("{} using {}", table, key)),
            (table, _) => table.map(str::to_string),
        },
        time: number("r_total_time_ms").or_else(|| {
            number("r_table_time_ms")
                .map(|time| time + number("r_other_time_ms").unwrap_or_default())
        }),
        title: match text("access_type") {
            Some(kind) => access(kind).to_string(),
            None => plan::label(name),
        },
        ..Node::default()
    };
    let stats: Option<&Map<String, Value>> = object.get(ENGINE_STATS).and_then(Value::as_object);
    for (name, value) in object.iter().chain(stats.into_iter().flatten()) {
        if NOISE.contains(&name.as_str()) {
            continue;
        }
        if let Some(value) = plan::fact(value) {
            node.detail(&plan::label(name.trim_start_matches("r_")), &value);
        }
    }
    if loops > 1.0 {
        node.detail("Loops", &loops.to_string());
    }

    node
}

fn access(kind: &str) -> &str {
    match kind {
        "ALL" => "Table Scan",
        "const" | "eq_ref" => "Unique Lookup",
        "fulltext" => "Full-Text Lookup",
        "index" => "Index Scan",
        "range" => "Index Range Scan",
        "ref" | "ref_or_null" => "Index Lookup",
        "system" => "Single Row",
        kind => kind,
    }
}
