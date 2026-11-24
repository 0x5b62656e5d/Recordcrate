use crate::Error;
use crate::engines::keyword;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const EXPLAINING: [&str; 4] = ["ANALYZE", "DESC", "DESCRIBE", "EXPLAIN"];

#[derive(Serialize)]
pub struct Explanation {
    pub nodes: Vec<Node>,
    pub text: String,
}

#[derive(Default, Serialize)]
pub struct Node {
    pub actual_rows: Option<f64>,
    pub children: Vec<Node>,
    pub cost: Option<f64>,
    pub details: Vec<Detail>,
    pub rows: Option<f64>,
    pub target: Option<String>,
    pub time: Option<f64>,
    pub title: String,
}

#[derive(Serialize)]
pub struct Detail {
    pub label: String,
    pub value: String,
}

pub struct Step {
    pub id: i64,
    pub node: Node,
    pub parent: i64,
}

impl Node {
    pub fn new(title: &str) -> Node {
        Node {
            title: title.to_string(),
            ..Node::default()
        }
    }

    pub fn detail(&mut self, label: &str, value: &str) {
        self.details.push(Detail {
            label: label.to_string(),
            value: value.to_string(),
        });
    }
}

pub fn check(statement: &str) -> Result<(), Error> {
    let keyword: String = keyword(statement);
    if EXPLAINING.contains(&keyword.as_str()) {
        return Err(format!("Remove {} from the start of the statement first", keyword).into());
    }

    Ok(())
}

pub fn nest(steps: Vec<Step>) -> Vec<Node> {
    let known: HashSet<i64> = steps.iter().map(|step| step.id).collect();
    let mut children: HashMap<i64, Vec<Node>> = HashMap::new();
    let mut roots: Vec<Node> = Vec::new();
    for mut step in steps.into_iter().rev() {
        step.node.children = children.remove(&step.id).unwrap_or_default();
        step.node.children.reverse();
        match known.contains(&step.parent) {
            true => children.entry(step.parent).or_default().push(step.node),
            false => roots.push(step.node),
        }
    }
    roots.reverse();

    roots
}

pub fn indented(lines: Vec<(usize, Node)>) -> Vec<Node> {
    let mut open: Vec<(usize, i64)> = Vec::new();
    let mut steps: Vec<Step> = Vec::new();
    for (depth, node) in lines {
        while open.last().is_some_and(|(above, _)| *above >= depth) {
            open.pop();
        }
        let id: i64 = steps.len() as i64;
        steps.push(Step {
            id,
            node,
            parent: open.last().map_or(-1, |(_, parent)| *parent),
        });
        open.push((depth, id));
    }

    nest(steps)
}

pub fn fact(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) if number.as_f64() != Some(0.0) => Some(number.to_string()),
        Value::Bool(true) => Some("true".to_string()),
        Value::Array(items) => {
            let facts: Vec<String> = items.iter().filter_map(fact).collect();

            (!facts.is_empty()).then(|| facts.join(", "))
        }
        _ => None,
    }
}

pub fn label(name: &str) -> String {
    let words: String = name.replace(['_', '-'], " ");
    let mut characters = words.chars();

    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => words,
    }
}

pub fn number(text: &str) -> Option<f64> {
    text.split_whitespace()
        .next()?
        .replace(',', "")
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}
