use super::execute::{Call, Statement, arity, document, number, optional, stages, upsert};
use super::values;
use crate::Error;
use crate::engines::plan::{self, Explanation, Node};
use bson::{Bson, Document, doc};
use mongodb::Database;
use std::collections::HashMap;

const CHILDREN: [&str; 7] = [
    "queryPlan",
    "inputStage",
    "inputStages",
    "outerStage",
    "innerStage",
    "thenStage",
    "elseStage",
];
const FACTS: [(&str, &str); 14] = [
    ("filter", "Filter"),
    ("parsedQuery", "Query"),
    ("keyPattern", "Key Pattern"),
    ("indexBounds", "Index Bounds"),
    ("direction", "Direction"),
    ("sortPattern", "Sort Key"),
    ("transformBy", "Projection"),
    ("limitAmount", "Limit"),
    ("skipAmount", "Skip"),
    ("keysExamined", "Keys Examined"),
    ("docsExamined", "Documents Examined"),
    ("totalDataSizeSorted", "Bytes Sorted"),
    ("memLimit", "Memory Limit"),
    ("usedDisk", "Used Disk"),
];
const PRIVATE: [&str; 3] = ["$clusterTime", "$gleStats", "operationTime"];

pub async fn explain(
    database: &Database,
    statement: &Statement,
    analyze: bool,
    comment: &str,
) -> Result<Explanation, Error> {
    let verbosity: &str = match analyze {
        true => "executionStats",
        false => "queryPlanner",
    };
    let mut reply: Document = database
        .run_command(doc! {
            "explain": command(statement)?,
            "verbosity": verbosity,
            "comment": comment,
        })
        .await?;
    for name in PRIVATE {
        reply.remove(name);
    }
    let text: String =
        serde_json::to_string_pretty(&Bson::Document(reply.clone()).into_relaxed_extjson())?;

    Ok(Explanation {
        nodes: nodes(&reply),
        text,
    })
}

fn command(statement: &Statement) -> Result<Document, Error> {
    let call: &Call = &statement.calls[0];
    let chain: &[Call] = &statement.calls[1..];
    if !chain.is_empty() && call.name != "find" {
        return Err(format!("{}() can't be chained", call.name).into());
    }
    let collection: &str = match &statement.collection {
        Some(name) => name,
        None => return database_command(call),
    };

    match call.name.as_str() {
        "find" | "findOne" => {
            arity(call, 2)?;
            let mut command: Document = doc! { "find": collection, "filter": optional(call, 0)? };
            let projection: Document = optional(call, 1)?;
            if !projection.is_empty() {
                command.insert("projection", projection);
            }
            if call.name == "findOne" {
                command.insert("limit", 1);
            }
            for link in chain {
                arity(link, 1)?;
                match link.name.as_str() {
                    "sort" => command.insert("sort", document(link, 0)?),
                    "limit" => command.insert("limit", number(link)?.max(0)),
                    "skip" => command.insert("skip", number(link)?.max(0)),
                    name => return Err(format!("find() can't be followed by .{}()", name).into()),
                };
            }

            Ok(command)
        }
        "aggregate" => {
            arity(call, 1)?;

            Ok(doc! { "aggregate": collection, "pipeline": stages(call)?, "cursor": {} })
        }
        "countDocuments" => {
            arity(call, 1)?;

            Ok(doc! {
                "aggregate": collection,
                "pipeline": [
                    { "$match": optional(call, 0)? },
                    { "$group": { "_id": 1, "n": { "$sum": 1 } } },
                ],
                "cursor": {},
            })
        }
        "distinct" => {
            arity(call, 2)?;
            let key: &Bson = match call.arguments.first() {
                Some(key @ Bson::String(_)) => key,
                _ => return Err("distinct() takes a field name first".into()),
            };

            Ok(doc! { "distinct": collection, "key": key, "query": optional(call, 1)? })
        }
        "updateOne" | "updateMany" | "replaceOne" => {
            arity(call, 3)?;
            let update: &Bson = match call.arguments.get(1) {
                Some(update @ (Bson::Document(_) | Bson::Array(_))) => update,
                _ => {
                    return Err(format!("{}() expects an update document second", call.name).into());
                }
            };

            Ok(doc! {
                "update": collection,
                "updates": [{
                    "q": document(call, 0)?,
                    "u": update,
                    "multi": call.name == "updateMany",
                    "upsert": upsert(call)?,
                }],
            })
        }
        "deleteOne" | "deleteMany" => {
            arity(call, 1)?;
            let limit: i32 = match call.name.as_str() {
                "deleteOne" => 1,
                _ => 0,
            };

            Ok(doc! {
                "delete": collection,
                "deletes": [{ "q": document(call, 0)?, "limit": limit }],
            })
        }
        name => Err(format!("MongoDB can't explain {}()", name).into()),
    }
}

fn database_command(call: &Call) -> Result<Document, Error> {
    match call.name.as_str() {
        "aggregate" => {
            arity(call, 1)?;

            Ok(doc! { "aggregate": 1, "pipeline": stages(call)?, "cursor": {} })
        }
        "runCommand" => {
            arity(call, 1)?;
            let command: Document = document(call, 0)?;
            match command.keys().next() {
                Some(name) if name == "explain" => {
                    Err("Remove explain from the command first".into())
                }
                _ => Ok(command),
            }
        }
        name => Err(format!("MongoDB can't explain {}()", name).into()),
    }
}

fn nodes(reply: &Document) -> Vec<Node> {
    if let Ok(shards) = reply.get_document("shards") {
        return shards
            .iter()
            .filter_map(|(name, reply)| {
                let mut shard: Node = Node::new("Shard");
                shard.target = Some(name.clone());
                shard.children = nodes(reply.as_document()?);

                Some(shard)
            })
            .collect();
    }

    let pipeline: Vec<&Document> = match reply.get_array("stages") {
        Ok(stages) => stages.iter().filter_map(Bson::as_document).collect(),
        Err(_) => return planned(reply).into_iter().collect(),
    };
    let mut current: Option<Node> = None;
    for stage in pipeline {
        let (name, body): (&String, &Bson) = match stage.iter().next() {
            Some(first) => first,
            None => continue,
        };
        let mut node: Node = match body.as_document().filter(|_| name == "$cursor") {
            Some(cursor) => planned(cursor).unwrap_or_else(|| Node::new(name)),
            None => {
                let mut node: Node = Node::new(name);
                node.detail("Stage", &values::shell(body));

                node
            }
        };
        if name != "$cursor" {
            measure(&mut node, stage);
        }
        node.children.extend(current.take());
        current = Some(node);
    }

    current.into_iter().collect()
}

fn planned(reply: &Document) -> Option<Node> {
    let planner: &Document = reply.get_document("queryPlanner").ok()?;
    let namespace: &str = planner.get_str("namespace").unwrap_or_default();
    let collection: &str = namespace
        .split_once('.')
        .map_or(namespace, |(_, name)| name);
    let stats: Option<&Document> = reply.get_document("executionStats").ok();
    let stages: Option<&Document> =
        stats.and_then(|stats| stats.get_document("executionStages").ok());
    let winner: Option<&Document> = planner.get_document("winningPlan").ok();

    // The slot-based engine runs stages of its own, which say by number what they plan for.
    let query: Option<&Document> = winner.and_then(|plan| plan.get_document("queryPlan").ok());
    let mut root: Node = match (stages, query) {
        (Some(stages), Some(query)) => {
            let mut running: HashMap<i32, &Document> = HashMap::new();
            slots(stages, &mut running);

            stage(query, collection, &running)
        }
        (Some(stages), None) => stage(stages, collection, &HashMap::new()),
        (None, _) => stage(winner?, collection, &HashMap::new()),
    };
    if let Some(stats) = stats {
        for (name, label) in [
            ("executionTimeMillis", "Execution Time"),
            ("totalKeysExamined", "Total Keys Examined"),
            ("totalDocsExamined", "Total Documents Examined"),
        ] {
            if let Some(value) = stats.get(name).and_then(values::cell) {
                let unit: &str = if name == "executionTimeMillis" {
                    " ms"
                } else {
                    ""
                };
                root.detail(label, &format!("{}{}", value, unit));
            }
        }
    }

    Some(root)
}

fn slots<'a>(stage: &'a Document, running: &mut HashMap<i32, &'a Document>) {
    if let Some(id) = stage.get("planNodeId").and_then(Bson::as_i32) {
        running.entry(id).or_insert(stage);
    }
    for child in CHILDREN.iter().filter_map(|name| stage.get(*name)) {
        match child {
            Bson::Document(child) => slots(child, running),
            Bson::Array(children) => children
                .iter()
                .filter_map(Bson::as_document)
                .for_each(|child| slots(child, running)),
            _ => {}
        }
    }
}

fn stage(plan: &Document, collection: &str, running: &HashMap<i32, &Document>) -> Node {
    if let Ok(inner) = plan.get_document("queryPlan") {
        return stage(inner, collection, running);
    }

    let title: &str = plan.get_str("stage").unwrap_or("Plan");
    let mut node: Node = Node::new(title);
    node.target = match (title, plan.get_str("indexName")) {
        (_, Ok(index)) => Some(index.to_string()),
        ("COLLSCAN" | "FETCH", _) => Some(collection.to_string()),
        _ => None,
    };
    for (name, label) in FACTS {
        let value: Option<String> = match plan.get(name) {
            Some(Bson::Document(document)) if document.is_empty() => None,
            Some(value @ (Bson::Document(_) | Bson::Array(_))) => Some(values::shell(value)),
            Some(Bson::String(text)) if text == "forward" => None,
            Some(Bson::Boolean(false)) => None,
            Some(value) => values::cell(value),
            None => None,
        };
        if let Some(value) = value {
            node.detail(label, &value);
        }
    }
    let id: Option<i32> = plan.get("planNodeId").and_then(Bson::as_i32);
    measure(
        &mut node,
        id.and_then(|id| running.get(&id)).copied().unwrap_or(plan),
    );
    for name in CHILDREN {
        match plan.get(name) {
            Some(Bson::Document(child)) => node.children.push(stage(child, collection, running)),
            Some(Bson::Array(children)) => node.children.extend(
                children
                    .iter()
                    .filter_map(Bson::as_document)
                    .map(|child| stage(child, collection, running)),
            ),
            _ => {}
        }
    }
    for shard in plan.get_array("shards").into_iter().flatten() {
        let shard: &Document = match shard.as_document() {
            Some(shard) => shard,
            None => continue,
        };
        let mut part: Node = Node::new("Shard");
        part.target = shard.get_str("shardName").ok().map(str::to_string);
        part.children = shard
            .get_document("executionStages")
            .or_else(|_| shard.get_document("winningPlan"))
            .map(|plan| vec![stage(plan, collection, running)])
            .unwrap_or_default();
        node.children.push(part);
    }

    node
}

fn measure(node: &mut Node, plan: &Document) {
    let number = |name: &str| -> Option<f64> {
        plan.get(name)
            .and_then(values::cell)
            .and_then(|text| plan::number(&text))
    };
    node.actual_rows = number("nReturned");
    node.cost = number("costEstimate");
    node.rows = number("cardinalityEstimate");
    node.time = number("executionTimeMillisEstimate");
}
