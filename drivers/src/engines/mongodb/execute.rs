use super::literal::Parser;
use super::{clean, flatten, values};
use crate::Error;
use crate::engines::results::{CLOSED, Rest};
use crate::engines::{Batch, Column, Outcome};
use bson::{Bson, Document, doc};
use futures_util::TryStreamExt;
use mongodb::action::Find;
use mongodb::error::ErrorKind;
use mongodb::options::UpdateModifications;
use mongodb::results::{DatabaseSpecification, UpdateResult};
use mongodb::{Client, Collection, Cursor, Database};

const CHAINS: [&str; 3] = ["sort", "limit", "skip"];
const CURSOR_NOT_FOUND: i32 = 43;
const READ_COMMANDS: [&str; 18] = [
    "buildinfo",
    "collstats",
    "connectionstatus",
    "count",
    "currentop",
    "datasize",
    "dbstats",
    "distinct",
    "explain",
    "find",
    "getparameter",
    "hello",
    "hostinfo",
    "ismaster",
    "listcollections",
    "listdatabases",
    "listindexes",
    "ping",
];
const READ_METHODS: [&str; 7] = [
    "aggregate",
    "countDocuments",
    "distinct",
    "find",
    "findOne",
    "getCollectionNames",
    "showDatabases",
];
const UNSUPPORTED: &str = "Supported statements are db.<collection>.find(filter, projection) \
    with .sort(), .limit() and .skip(), findOne, aggregate, countDocuments, distinct, insertOne, \
    insertMany, updateOne, updateMany, replaceOne, deleteOne, deleteMany, createIndex, dropIndex \
    and drop(), plus db.aggregate([…]), db.runCommand({…}), db.getCollectionNames(), \
    show collections and show dbs";
const WRITE_STAGES: [&str; 2] = ["$out", "$merge"];

pub struct Call {
    pub arguments: Vec<Bson>,
    pub name: String,
}

pub struct Statement {
    pub calls: Vec<Call>,
    pub collection: Option<String>,
}

pub struct Tail {
    cursor: Cursor<Document>,
    names: Vec<String>,
    next: Option<Document>,
}

pub fn parse(text: &str) -> Result<Statement, Error> {
    let mut parser: Parser<'_> = Parser::new(text);
    let first: &str = parser.word().unwrap_or_default();
    if first == "show" {
        let name: &str = match parser.word().unwrap_or_default() {
            "collections" | "tables" => "getCollectionNames",
            "dbs" | "databases" => "showDatabases",
            _ => return Err(UNSUPPORTED.into()),
        };
        parser.eat(';');
        parser.finish()?;

        return Ok(Statement {
            calls: vec![Call {
                arguments: Vec::new(),
                name: name.to_string(),
            }],
            collection: None,
        });
    }
    if first != "db" {
        return Err(UNSUPPORTED.into());
    }

    let mut path: Vec<String> = Vec::new();
    let mut calls: Vec<Call> = Vec::new();
    while parser.eat('.') {
        let name: &str = match parser.word() {
            Some(name) => name,
            None => return Err(parser.error("a name")),
        };
        if parser.peek() != Some('(') {
            if !calls.is_empty() {
                return Err(parser.error("'('"));
            }
            path.push(name.to_string());

            continue;
        }

        let arguments: Vec<Bson> = parser.arguments()?;
        if calls.is_empty() && path.is_empty() && name == "getCollection" {
            match arguments.as_slice() {
                [Bson::String(collection)] => path.push(collection.clone()),
                _ => return Err("getCollection() takes a collection name".into()),
            }

            continue;
        }
        calls.push(Call {
            arguments,
            name: name.to_string(),
        });
    }
    parser.eat(';');
    parser.finish()?;
    if calls.is_empty() {
        return Err(UNSUPPORTED.into());
    }

    Ok(Statement {
        calls,
        collection: match path.is_empty() {
            true => None,
            false => Some(path.join(".")),
        },
    })
}

pub fn writes(statement: &Statement) -> bool {
    let call: &Call = &statement.calls[0];
    match call.name.as_str() {
        "aggregate" => match call.arguments.first() {
            Some(Bson::Array(stages)) => stages.iter().any(|stage| {
                stage
                    .as_document()
                    .is_some_and(|stage| WRITE_STAGES.iter().any(|name| stage.contains_key(name)))
            }),
            _ => false,
        },
        "runCommand" => match call.arguments.first() {
            Some(Bson::Document(command)) => command
                .keys()
                .next()
                .is_none_or(|name| !READ_COMMANDS.contains(&name.to_ascii_lowercase().as_str())),
            _ => true,
        },
        name => !READ_METHODS.contains(&name),
    }
}

pub async fn run(
    client: &Client,
    database: &str,
    statement: &Statement,
    limit: usize,
    comment: &str,
    keep: bool,
) -> Result<(Outcome, Option<Tail>), Error> {
    let mut tail: Option<Tail> = None;
    let outcome: Outcome = answer(
        client,
        database,
        statement,
        limit,
        comment,
        keep.then_some(&mut tail),
    )
    .await?;

    Ok((outcome, tail))
}

async fn answer(
    client: &Client,
    database: &str,
    statement: &Statement,
    limit: usize,
    comment: &str,
    tail: Option<&mut Option<Tail>>,
) -> Result<Outcome, Error> {
    let database: Database = client.database(database);
    let call: &Call = &statement.calls[0];
    let chain: &[Call] = &statement.calls[1..];
    if !chain.is_empty() && call.name != "find" {
        return Err(format!(
            "{}() can't be chained; only find() takes .sort(), .limit() and .skip()",
            call.name
        )
        .into());
    }
    let comment: Bson = Bson::String(comment.to_string());
    let collection: Collection<Document> = match &statement.collection {
        Some(name) => database.collection(name),
        None => return run_database(client, &database, call, limit, comment, tail).await,
    };

    match call.name.as_str() {
        "find" | "findOne" => {
            arity(call, 2)?;
            let projection: Document = optional(call, 1)?;
            let mut find: Find<'_, Document> = collection.find(optional(call, 0)?).comment(comment);
            if !projection.is_empty() {
                find = find.projection(projection);
            }
            let mut cap: Option<i64> = match (call.name.as_str(), &tail) {
                ("findOne", _) => Some(1),
                (_, Some(_)) => None,
                (_, None) => Some(limit as i64 + 1),
            };
            for link in chain {
                arity(link, 1)?;
                match link.name.as_str() {
                    "sort" => find = find.sort(document(link, 0)?),
                    "limit" if number(link)? > 0 => {
                        let most: i64 = number(link)?;
                        cap = Some(cap.map_or(most, |cap| cap.min(most)));
                    }
                    "limit" => {}
                    "skip" => find = find.skip(number(link)?.max(0) as u64),
                    name => {
                        return Err(format!(
                            "find() can't be followed by .{}(); use .{}()",
                            name,
                            CHAINS.join("(), .")
                        )
                        .into());
                    }
                }
            }

            if let Some(cap) = cap {
                find = find.limit(cap);
            }

            table(find.await?, limit, tail).await
        }
        "aggregate" => {
            arity(call, 1)?;
            let pipeline: Vec<Document> = stages(call)?;

            table(
                collection.aggregate(pipeline).comment(comment).await?,
                limit,
                tail,
            )
            .await
        }
        "countDocuments" => {
            arity(call, 1)?;
            let count: u64 = collection
                .count_documents(optional(call, 0)?)
                .comment(comment)
                .await?;

            Ok(summary(doc! { "count": count as i64 }, None))
        }
        "distinct" => {
            arity(call, 2)?;
            let field: String = match call.arguments.first() {
                Some(Bson::String(field)) => field.clone(),
                _ => return Err("distinct() takes a field name first".into()),
            };
            let found: Vec<Bson> = collection
                .distinct(&field, optional(call, 1)?)
                .comment(comment)
                .await?;
            let truncated: bool = found.len() > limit;
            let documents: Vec<Document> = found
                .into_iter()
                .take(limit)
                .map(|value| doc! { field.as_str(): value })
                .collect();

            Ok(rows(&documents, truncated))
        }
        "insertOne" => {
            arity(call, 1)?;
            let inserted: Bson = collection
                .insert_one(document(call, 0)?)
                .comment(comment)
                .await?
                .inserted_id;

            Ok(summary(doc! { "insertedId": inserted }, Some(1)))
        }
        "insertMany" => {
            arity(call, 1)?;
            let documents: Vec<Document> = stages(call)?;
            let mut inserted: Vec<(usize, Bson)> = collection
                .insert_many(documents)
                .comment(comment)
                .await?
                .inserted_ids
                .into_iter()
                .collect();
            inserted.sort_by_key(|(index, _)| *index);
            let count: u64 = inserted.len() as u64;
            let ids: Vec<Bson> = inserted.into_iter().map(|(_, id)| id).collect();

            Ok(summary(doc! { "insertedIds": ids }, Some(count)))
        }
        "updateOne" | "updateMany" | "replaceOne" => {
            arity(call, 3)?;
            let filter: Document = document(call, 0)?;
            let upsert: bool = upsert(call)?;
            let result: UpdateResult = match call.name.as_str() {
                "replaceOne" => {
                    collection
                        .replace_one(filter, document(call, 1)?)
                        .upsert(upsert)
                        .comment(comment)
                        .await?
                }
                "updateOne" => {
                    collection
                        .update_one(filter, modifications(call)?)
                        .upsert(upsert)
                        .comment(comment)
                        .await?
                }
                _ => {
                    collection
                        .update_many(filter, modifications(call)?)
                        .upsert(upsert)
                        .comment(comment)
                        .await?
                }
            };

            Ok(summary(
                doc! {
                    "matchedCount": result.matched_count as i64,
                    "modifiedCount": result.modified_count as i64,
                    "upsertedId": result.upserted_id.unwrap_or(Bson::Null),
                },
                Some(result.modified_count),
            ))
        }
        "deleteOne" | "deleteMany" => {
            arity(call, 1)?;
            let filter: Document = document(call, 0)?;
            let deleted: u64 = match call.name.as_str() {
                "deleteOne" => collection.delete_one(filter).comment(comment).await?,
                _ => collection.delete_many(filter).comment(comment).await?,
            }
            .deleted_count;

            Ok(summary(
                doc! { "deletedCount": deleted as i64 },
                Some(deleted),
            ))
        }
        "createIndex" => {
            arity(call, 2)?;
            let name: String = create_index(
                &database,
                collection.name(),
                document(call, 0)?,
                optional(call, 1)?,
            )
            .await?;

            Ok(summary(doc! { "name": name }, None))
        }
        "dropIndex" => {
            arity(call, 1)?;
            let index: Bson = match call.arguments.first() {
                Some(index @ (Bson::String(_) | Bson::Document(_))) => index.clone(),
                _ => return Err("dropIndex() takes an index name or its keys".into()),
            };
            database
                .run_command(doc! { "dropIndexes": collection.name(), "index": index })
                .await?;

            Ok(empty())
        }
        "drop" => {
            arity(call, 0)?;
            collection.drop().await?;

            Ok(empty())
        }
        _ => Err(UNSUPPORTED.into()),
    }
}

async fn run_database(
    client: &Client,
    database: &Database,
    call: &Call,
    limit: usize,
    comment: Bson,
    tail: Option<&mut Option<Tail>>,
) -> Result<Outcome, Error> {
    match call.name.as_str() {
        "getCollectionNames" => {
            arity(call, 0)?;
            let mut names: Vec<String> = database.list_collection_names().await?;
            names.retain(|name| !name.starts_with("system."));
            names.sort();
            let documents: Vec<Document> = names
                .into_iter()
                .map(|name| doc! { "name": name })
                .collect();

            Ok(rows(&documents, false))
        }
        "showDatabases" => {
            let databases: Vec<DatabaseSpecification> = client.list_databases().await?;
            let documents: Vec<Document> = databases
                .into_iter()
                .map(|database| {
                    doc! {
                        "name": database.name,
                        "sizeOnDisk": database.size_on_disk as i64,
                        "empty": database.empty,
                    }
                })
                .collect();

            Ok(rows(&documents, false))
        }
        "runCommand" => {
            arity(call, 1)?;
            let mut command: Document = document(call, 0)?;
            if !command.contains_key("comment") {
                command.insert("comment", comment);
            }

            Ok(summary(database.run_command(command).await?, None))
        }
        "aggregate" => {
            arity(call, 1)?;
            let pipeline: Vec<Document> = stages(call)?;

            table(
                database.aggregate(pipeline).comment(comment).await?,
                limit,
                tail,
            )
            .await
        }
        _ => Err(UNSUPPORTED.into()),
    }
}

pub async fn create_index(
    database: &Database,
    collection: &str,
    keys: Document,
    options: Document,
) -> Result<String, Error> {
    if keys.is_empty() {
        return Err("An index needs at least one key".into());
    }
    let name: String = match options.get_str("name") {
        Ok(name) => name.to_string(),
        Err(_) => keys
            .iter()
            .map(|(key, value)| {
                format!("{}_{}", key, super::values::cell(value).unwrap_or_default())
            })
            .collect::<Vec<String>>()
            .join("_"),
    };
    let mut index: Document = doc! { "key": keys, "name": name.as_str() };
    index.extend(options);
    database
        .run_command(doc! { "createIndexes": collection, "indexes": [index] })
        .await?;

    Ok(name)
}

async fn table(
    mut cursor: Cursor<Document>,
    limit: usize,
    tail: Option<&mut Option<Tail>>,
) -> Result<Outcome, Error> {
    let mut documents: Vec<Document> = Vec::new();
    while let Some(document) = cursor.try_next().await? {
        if documents.len() == limit {
            let outcome: Outcome = rows(&documents, true);
            if let Some(tail) = tail {
                *tail = Some(Tail {
                    cursor,
                    names: outcome
                        .columns
                        .iter()
                        .map(|column| column.name.clone())
                        .collect(),
                    next: Some(document),
                });
            }

            return Ok(outcome);
        }
        documents.push(document);
    }

    Ok(rows(&documents, false))
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        let mut documents: Vec<Document> = self.next.take().into_iter().collect();
        loop {
            let document: Document = match self.cursor.try_next().await {
                Ok(Some(document)) => document,
                Ok(None) => break,
                Err(err) => return Err(closed(err)),
            };
            if documents.len() == limit {
                self.next = Some(document);

                break;
            }
            documents.push(document);
        }

        let rows: Vec<Vec<Option<String>>> = documents
            .iter()
            .map(|document| {
                self.names
                    .iter()
                    .map(|name| document.get(name).and_then(values::cell))
                    .collect()
            })
            .collect();

        Ok(Batch {
            more: self.next.is_some(),
            rows,
        })
    }

    async fn release(self) {}
}

fn closed(err: mongodb::error::Error) -> Error {
    match err.kind.as_ref() {
        ErrorKind::Command(command) if command.code == CURSOR_NOT_FOUND => CLOSED.into(),
        _ => clean(err.into()),
    }
}

fn rows(documents: &[Document], truncated: bool) -> Outcome {
    let (columns, rows): (Vec<Column>, Vec<Vec<Option<String>>>) = flatten(documents, false);

    Outcome {
        affected: None,
        columns,
        rows,
        truncated,
    }
}

fn summary(document: Document, affected: Option<u64>) -> Outcome {
    let mut outcome: Outcome = rows(&[document], false);
    outcome.affected = affected;

    outcome
}

fn empty() -> Outcome {
    Outcome {
        affected: None,
        columns: Vec::new(),
        rows: Vec::new(),
        truncated: false,
    }
}

pub fn arity(call: &Call, most: usize) -> Result<(), Error> {
    if call.arguments.len() > most {
        return Err(format!("{}() takes at most {} arguments", call.name, most).into());
    }

    Ok(())
}

pub fn optional(call: &Call, index: usize) -> Result<Document, Error> {
    match call.arguments.get(index) {
        None | Some(Bson::Null) => Ok(Document::new()),
        Some(_) => document(call, index),
    }
}

pub fn document(call: &Call, index: usize) -> Result<Document, Error> {
    match call.arguments.get(index) {
        Some(Bson::Document(document)) => Ok(document.clone()),
        _ => Err(format!(
            "{}() expects a document as argument {}",
            call.name,
            index + 1
        )
        .into()),
    }
}

pub fn stages(call: &Call) -> Result<Vec<Document>, Error> {
    let items: &Vec<Bson> = match call.arguments.first() {
        Some(Bson::Array(items)) => items,
        _ => return Err(format!("{}() expects an array of documents", call.name).into()),
    };

    items
        .iter()
        .map(|item| match item {
            Bson::Document(document) => Ok(document.clone()),
            _ => Err(format!("{}() expects an array of documents", call.name).into()),
        })
        .collect()
}

fn modifications(call: &Call) -> Result<UpdateModifications, Error> {
    match call.arguments.get(1) {
        Some(Bson::Document(update)) => Ok(UpdateModifications::Document(update.clone())),
        Some(Bson::Array(_)) => Ok(UpdateModifications::Pipeline(stages(&Call {
            arguments: call.arguments[1..].to_vec(),
            name: call.name.clone(),
        })?)),
        _ => Err(format!("{}() expects an update document second", call.name).into()),
    }
}

pub fn upsert(call: &Call) -> Result<bool, Error> {
    let options: Document = optional(call, 2)?;
    if options.keys().any(|key| key != "upsert") {
        return Err(format!("{}() only takes the upsert option", call.name).into());
    }

    Ok(options.get_bool("upsert").unwrap_or(false))
}

pub fn number(call: &Call) -> Result<i64, Error> {
    match call.arguments.first() {
        Some(Bson::Int32(number)) => Ok(i64::from(*number)),
        Some(Bson::Int64(number)) => Ok(*number),
        Some(Bson::Double(number)) if number.fract() == 0.0 => Ok(*number as i64),
        _ => Err(format!("{}() takes a number", call.name).into()),
    }
}
