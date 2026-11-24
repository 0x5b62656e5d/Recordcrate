use super::message;
use crate::Error;
use crate::engines::plan::{self, Explanation, Node, Step};
use rusqlite::{Connection, Rows, Statement};

const ACCESSES: [&str; 2] = ["SCAN", "SEARCH"];
const PREFIX: &str = "EXPLAIN QUERY PLAN ";

pub struct Line {
    pub detail: String,
    pub id: i64,
    pub parent: i64,
}

pub fn sql(statement: &str) -> String {
    format!("{}{}", PREFIX, statement)
}

pub fn explain(connection: &Connection, statement: &str) -> Result<Explanation, Error> {
    let mut statement: Statement = connection.prepare(&sql(statement)).map_err(message)?;
    let mut rows: Rows = statement.query([])?;
    let mut lines: Vec<Line> = Vec::new();
    while let Some(row) = rows.next()? {
        lines.push(Line {
            detail: row.get(3)?,
            id: row.get(0)?,
            parent: row.get(1)?,
        });
    }

    Ok(read(lines))
}

pub fn read(lines: Vec<Line>) -> Explanation {
    let steps: Vec<Step> = lines
        .iter()
        .map(|line| Step {
            id: line.id,
            node: node(&line.detail),
            parent: line.parent,
        })
        .collect();
    let mut text: Vec<String> = Vec::new();
    render(&lines, 0, 0, &mut text);

    Explanation {
        nodes: plan::nest(steps),
        text: text.join("\n"),
    }
}

fn render(lines: &[Line], parent: i64, depth: usize, text: &mut Vec<String>) {
    for line in lines.iter().filter(|line| line.parent == parent) {
        text.push(format!("{}{}", "  ".repeat(depth), line.detail));
        render(lines, line.id, depth + 1, text);
    }
}

fn node(detail: &str) -> Node {
    let (title, rest): (&str, &str) = match detail.split_once(' ') {
        Some((title, rest)) if ACCESSES.contains(&title) => (title, rest),
        _ => return Node::new(detail),
    };
    let mut node: Node = Node::new(title);
    match rest.split_once(" USING ") {
        Some((target, using)) => {
            node.target = Some(target.to_string());
            node.detail("Using", using);
        }
        None => node.target = Some(rest.to_string()),
    }

    node
}
