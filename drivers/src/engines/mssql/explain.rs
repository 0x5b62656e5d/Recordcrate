use super::execute::{Request, execute, outcome, run};
use super::{Connection, Link};
use crate::Error;
use crate::engines::plan::{self, Explanation, Node, Step};
use crate::engines::structure::{Token, closing, tokens};
use crate::engines::{Column, Outcome};
use crate::params::Explain;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tokio::sync::Notify;

const ANALYZE: &str = "STATISTICS PROFILE";
const PLAN: &str = "SHOWPLAN_ALL";
const LABELS: [(&str, &str); 9] = [
    ("DEFINE", "Defined Values"),
    ("GROUP BY", "Group By"),
    ("HASH", "Hash Keys"),
    ("ORDER BY", "Order By"),
    ("OUTER REFERENCES", "Outer References"),
    ("RESIDUAL", "Residual"),
    ("SEEK", "Seek"),
    ("SET", "Set"),
    ("WHERE", "Predicate"),
];
const OBJECT: &str = "OBJECT";

pub async fn explain(
    link: &Link,
    client: &mut Connection,
    params: &Explain,
    notify: &Notify,
    read_only: bool,
) -> Result<Explanation, Error> {
    let option: &str = match params.analyze {
        true => ANALYZE,
        false => PLAN,
    };
    let request: Request<'_> = Request {
        limit: usize::MAX,
        plans: true,
        statement: &params.statement,
    };

    execute(client, &format!("SET {} ON", option)).await?;
    let result: Result<Outcome, Error> = match params.analyze {
        true => run(link, client, &request, notify, read_only, None).await,
        false => outcome(link, client, &request, notify, false, None).await,
    };
    if !link.broken.load(Ordering::SeqCst)
        && let Err(err) = execute(client, &format!("SET {} OFF", option)).await
    {
        log::warn!("Could not turn {} off: {}", option, err);
        link.broken.store(true, Ordering::SeqCst);
    }

    Ok(read(result?))
}

fn read(outcome: Outcome) -> Explanation {
    let mut plans: Vec<Vec<Step>> = Vec::new();
    let mut text: Vec<String> = Vec::new();
    for row in &outcome.rows {
        let cells: HashMap<&str, &str> = outcome
            .columns
            .iter()
            .zip(row)
            .filter_map(|(column, cell): (&Column, _)| {
                Some((column.name.as_str(), cell.as_deref()?))
            })
            .collect();
        let id = |name: &str| -> i64 {
            cells
                .get(name)
                .and_then(|cell| cell.parse::<i64>().ok())
                .unwrap_or_default()
        };
        let step: Step = Step {
            id: id("NodeId"),
            node: node(&cells),
            parent: id("Parent"),
        };
        text.extend(cells.get("StmtText").map(|line| line.to_string()));
        match plans.last_mut() {
            Some(plan) if step.parent != 0 => plan.push(step),
            _ => plans.push(vec![step]),
        }
    }

    Explanation {
        nodes: plans.into_iter().flat_map(plan::nest).collect(),
        text: text.join("\n"),
    }
}

fn node(cells: &HashMap<&str, &str>) -> Node {
    let number =
        |name: &str| -> Option<f64> { cells.get(name).and_then(|cell| plan::number(cell)) };
    let physical: Option<&str> = cells.get("PhysicalOp").copied();
    let mut node: Node = Node {
        actual_rows: number("Rows"),
        cost: number("TotalSubtreeCost"),
        rows: number("EstimateRows"),
        ..Node::new(physical.or(cells.get("Type").copied()).unwrap_or_default())
    };
    if let Some(logical) = cells
        .get("LogicalOp")
        .filter(|name| Some(**name) != physical)
    {
        node.detail("Logical Operation", logical);
    }
    if let Some(argument) = cells.get("Argument").filter(|_| physical.is_some()) {
        describe(&mut node, argument);
    }
    if let Some(warnings) = cells.get("Warnings") {
        node.detail("Warnings", warnings);
    }
    if cells.get("Parallel").is_some_and(|flag| *flag == "true") {
        node.detail("Parallel", "true");
    }
    if let Some(executes) = cells.get("Executes").filter(|count| **count != "1") {
        node.detail("Executions", executes);
    }

    node
}

fn describe(node: &mut Node, argument: &str) {
    let found: Vec<Token> = tokens(argument);
    let mut start: usize = 0;
    let mut index: usize = 0;
    while index + 1 < found.len() {
        let opens: bool =
            found[index].symbol(argument, ':') && found[index + 1].symbol(argument, '(');
        let close: usize = match closing(argument, &found, index + 1).filter(|_| opens) {
            Some(close) => close,
            None => {
                index += 1;

                continue;
            }
        };
        let name: &str = argument[start..found[index].start].trim_matches([',', ' ']);
        let value: &str = &argument[found[index + 1].end..found[close].start];
        match LABELS.iter().find(|(known, _)| *known == name) {
            Some((_, label)) => node.detail(label, value),
            None if name == OBJECT => node.target = Some(target(value)),
            None => node.detail(&plan::label(&name.to_lowercase()), value),
        }
        start = found[close].end;
        index = close + 1;
    }
    if start == 0 && !argument.is_empty() {
        node.detail("Argument", argument);
    }
}

fn target(object: &str) -> String {
    let (path, alias): (&str, Option<&str>) = match object.split_once(" AS ") {
        Some((path, alias)) => (path, Some(alias)),
        None => (object, None),
    };
    let names = |text: &str| -> Vec<String> {
        tokens(text)
            .iter()
            .filter_map(|token| token.identifier(text))
            .collect()
    };
    let path: Vec<String> = names(path);
    let mut target: String = path
        .get(2)
        .or(path.last())
        .cloned()
        .unwrap_or_else(|| object.to_string());
    if let Some(alias) = alias.and_then(|alias| names(alias).into_iter().next()) {
        target = format!("{} {}", target, alias);
    }
    if let Some(index) = path.get(3) {
        target = format!("{} using {}", target, index);
    }

    target
}
