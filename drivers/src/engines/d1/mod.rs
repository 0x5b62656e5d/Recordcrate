pub mod api;

use crate::Error;
use crate::engines::changes::Write;
use crate::engines::d1::api::{Answer, Api, Database, Query, Refused};
use crate::engines::graph::Diagram;
use crate::engines::import::{Batches, Imported, Partial};
use crate::engines::plan::Explanation;
use crate::engines::sqlite::alter::{self, Batch};
use crate::engines::sqlite::explain::{self, Line};
use crate::engines::sqlite::import::Target;
use crate::engines::sqlite::{self, COUNTED_COMMANDS, Listing, graph, structure};
use crate::engines::structure::{Altered, Definition, Token, tokens};
use crate::engines::{
    Applied, Column, Connected, Named, Object, Outcome, Page, READ_ONLY, keyword, required,
    unrenderable,
};
use crate::params::{Alter, Apply, Browse, Connect, Execute, Explain, Import, Source, Structure};
use rusqlite::Connection;
use rusqlite::types::Value;
use std::collections::HashMap;
use tokio::sync::Mutex;

pub const ACCOUNT_ID: &str = "account_id";
pub const API_TOKEN: &str = "api_token";
const GUARD_PREFIX: &str = "bad JSON path: '";
const MAX_PARAMETERS: usize = 100;
const SERVER: &str = "Cloudflare D1";
const WRITING_OPCODES: [&str; 3] = ["Checkpoint", "JournalMode", "Vacuum"];

const SCHEMA_SQL: &str = r"SELECT name, sql FROM sqlite_schema
    WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite\_%' ESCAPE '\' AND name NOT LIKE '\_cf\_%' ESCAPE '\'
    ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 WHEN 'view' THEN 2 ELSE 3 END, rowid";

pub struct Session {
    api: Api,
    databases: Mutex<HashMap<String, String>>,
    read_only: bool,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mut fields: HashMap<String, String> = params.fields.unwrap_or_default();
        let account: String = required(&fields.remove(ACCOUNT_ID), "Account ID")?.to_string();
        let token: String = required(&fields.remove(API_TOKEN), "API Token")?.to_string();
        let session: Session = Session {
            api: Api::new(&account, &token)?,
            databases: Mutex::new(HashMap::new()),
            read_only: params.read_only,
        };

        let names: Vec<Named> = session.databases().await?;
        let database: String = match params.database.filter(|name| !name.is_empty()) {
            Some(name) => {
                session.uuid(&name).await?;

                name
            }
            None => match names.into_iter().next() {
                Some(first) => first.name,
                None => return Err("This account has no D1 databases".into()),
            },
        };
        log::info!("Connected to {}", SERVER);

        Ok((
            session,
            Connected {
                database,
                import_limit: None,
                server: SERVER.to_string(),
            },
        ))
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        let mut found: Vec<Database> = self.api.databases().await?;
        found.sort_by(|left, right| left.name.cmp(&right.name));
        *self.databases.lock().await = found
            .iter()
            .map(|database| (database.name.clone(), database.uuid.clone()))
            .collect();

        Ok(found
            .into_iter()
            .map(|database| Named {
                name: database.name,
            })
            .collect())
    }

    pub async fn objects(&self, database: &str) -> Result<Vec<Object>, Error> {
        let uuid: String = self.uuid(database).await?;

        sqlite::objects(&self.mirror(&uuid).await?)
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let uuid: String = self.uuid(&params.database).await?;
        let listing: Listing = sqlite::listing(&self.mirror(&uuid).await?, &params)?;
        if several(&listing.count) {
            return Err("A filter can't end the statement".into());
        }

        let queries: Vec<Query> = vec![
            Query::new(&listing.select, listing.arguments()),
            Query::new(&listing.count, Vec::new()),
        ];
        let mut answers: Vec<Answer> = self.api.batch(&uuid, queries).await?;
        let count: i64 = match answers.last().and_then(|answer| answer.rows.first()) {
            Some(row) => match row.first() {
                Some(Value::Integer(count)) => *count,
                _ => 0,
            },
            None => 0,
        };

        Ok(listing.page(answers.swap_remove(0).rows, count))
    }

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let uuid: String = self.uuid(&params.database).await?;
        let (columns, writes): (Vec<Column>, Vec<Write>) =
            sqlite::writes(&self.mirror(&uuid).await?, &params)?;
        let statements: Vec<String> = writes.iter().map(|write| write.preview.clone()).collect();
        if params.preview {
            return Ok(Applied {
                affected: None,
                statements,
            });
        }

        let mut queries: Vec<Query> = Vec::new();
        let mut positions: Vec<usize> = Vec::new();
        for (index, write) in writes.iter().enumerate() {
            positions.push(queries.len());
            queries.push(Query::new(&write.sql, sqlite::arguments(write, &columns)));
            if write.checked {
                queries.push(Query::new(&guard(index + 1), Vec::new()));
            }
        }
        let answers: Vec<Answer> = self.api.batch(&uuid, queries).await.map_err(guarded)?;
        let affected: u64 = positions
            .iter()
            .filter_map(|position| answers.get(*position))
            .map(|answer| answer.changes)
            .sum();
        log::info!("Applied {} changes", writes.len());

        Ok(Applied {
            affected: Some(affected),
            statements,
        })
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        if params.kind != "view" {
            return Err(unrenderable(SERVER, &params.kind));
        }
        let uuid: String = self.uuid(&params.database).await?;

        sqlite::definition(
            &self.mirror(&uuid).await?,
            SERVER,
            &params.kind,
            &params.object,
        )
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let object: &str = required(&params.object, "object")?;
        let uuid: String = self.uuid(&params.database).await?;
        let mut definition: Definition =
            structure::inspect(&self.mirror(&uuid).await?, object)?.definition;
        definition.size = None;

        Ok(definition)
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        let uuid: String = self.uuid(&params.database).await?;
        let batch: Batch = alter::batch(&self.mirror(&uuid).await?, &params)?;
        if params.preview {
            return Ok(Altered {
                statements: batch.statements,
            });
        }

        let queries: Vec<Query> = batch
            .statements
            .iter()
            .filter(|sql| !sql.starts_with("--"))
            .map(|sql| Query::new(sql, Vec::new()))
            .collect();
        if let Err(err) = self.api.batch(&uuid, queries).await {
            return Err(match batch.rebuilt {
                Some(object) => format!("Rebuilding {}: {}", object, err).into(),
                None => err,
            });
        }

        Ok(Altered {
            statements: batch.statements,
        })
    }

    pub async fn graph(&self, database: &str) -> Result<Diagram, Error> {
        let uuid: String = self.uuid(database).await?;

        graph::inspect(&self.mirror(&uuid).await?)
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        let uuid: String = self.uuid(&params.database).await?;
        if self.read_only {
            self.check(&uuid, &params.statement).await?;
        }

        let answer: Answer = self
            .api
            .batch(&uuid, vec![Query::new(&params.statement, Vec::new())])
            .await?
            .pop()
            .ok_or("Cloudflare sent no result")?;
        let columns: Vec<Column> = answer
            .columns
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let classes: Vec<&str> = answer
                    .rows
                    .iter()
                    .filter_map(|row| row.get(index).and_then(storage_class))
                    .collect();
                let class: &str = if classes.contains(&"REAL") {
                    "REAL"
                } else {
                    classes.first().copied().unwrap_or_default()
                };

                Column {
                    editing: None,
                    kind: sqlite::kind(class).to_string(),
                    name: name.clone(),
                    r#type: class.to_string(),
                }
            })
            .collect();
        let limit: usize = params.limit as usize;
        let rows: Vec<Vec<Option<String>>> = answer
            .rows
            .iter()
            .take(limit)
            .map(|row| sqlite::cells(row, &columns))
            .collect();
        let affected: Option<u64> = if columns.is_empty()
            && COUNTED_COMMANDS.contains(&keyword(&params.statement).as_str())
        {
            Some(answer.changes)
        } else {
            None
        };

        Ok(Outcome {
            affected,
            columns,
            rows,
            truncated: answer.rows.len() > limit,
        })
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        if params.analyze {
            return Err("Cloudflare D1 can't analyze statements".into());
        }
        if several(&params.statement) {
            return Err("Only one statement can be explained at a time".into());
        }

        let uuid: String = self.uuid(&params.database).await?;
        let query: Query = Query::new(&explain::sql(&params.statement), Vec::new());
        let answers: Vec<Answer> = self.api.batch(&uuid, vec![query]).await?;
        let lines: Vec<Line> = answers
            .iter()
            .flat_map(|answer| &answer.rows)
            .filter_map(|row| match row.as_slice() {
                [
                    Value::Integer(id),
                    Value::Integer(parent),
                    _,
                    Value::Text(detail),
                ] => Some(Line {
                    detail: detail.clone(),
                    id: *id,
                    parent: *parent,
                }),
                _ => None,
            })
            .collect();

        Ok(explain::read(lines))
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        if self.read_only {
            return Err(READ_ONLY.into());
        }

        let uuid: String = self.uuid(&params.database).await?;
        let target: Target = Target::new(&self.mirror(&uuid).await?, &params)?;
        let most: usize = MAX_PARAMETERS / target.positions.len();
        let mut batches: Batches<'_> = Batches::new(&params.rows, most);
        let mut queries: Vec<Query> = Vec::new();
        while let Some(range) = batches.take()? {
            let write: Write = target.insert(&params, range.clone());
            queries.push(Query::new(
                &write.sql,
                sqlite::arguments(&write, &target.columns),
            ));
            batches.settle(range, Ok(()));
        }
        if let Err(err) = self.api.batch(&uuid, queries).await {
            return Err(match err.is::<Refused>() {
                true => err,
                false => Partial::unknown(err.to_string()),
            });
        }
        log::info!("Imported {} rows", params.rows.len());

        Ok(Imported::all(params.rows.len()))
    }

    async fn check(&self, uuid: &str, statement: &str) -> Result<(), Error> {
        if several(statement) {
            return Err("Read-only connections run one statement at a time".into());
        }
        if keyword(statement) == "EXPLAIN" {
            return Ok(());
        }

        let explained: String = format!("EXPLAIN {}", statement);
        let answers: Vec<Answer> = self
            .api
            .batch(uuid, vec![Query::new(&explained, Vec::new())])
            .await?;
        let writes: bool = answers.iter().flat_map(|answer| &answer.rows).any(|row| {
            match (row.get(1), row.get(3)) {
                (Some(Value::Text(opcode)), Some(Value::Integer(write))) => {
                    (opcode == "Transaction" && *write != 0)
                        || WRITING_OPCODES.contains(&opcode.as_str())
                }
                _ => false,
            }
        });
        if writes {
            return Err(READ_ONLY.into());
        }

        Ok(())
    }

    async fn uuid(&self, name: &str) -> Result<String, Error> {
        if let Some(uuid) = self.databases.lock().await.get(name) {
            return Ok(uuid.clone());
        }

        self.databases().await?;
        self.databases
            .lock()
            .await
            .get(name)
            .cloned()
            .ok_or_else(|| format!("No such database: {}", name).into())
    }

    async fn mirror(&self, uuid: &str) -> Result<Connection, Error> {
        let answers: Vec<Answer> = self
            .api
            .batch(uuid, vec![Query::new(SCHEMA_SQL, Vec::new())])
            .await?;
        let connection: Connection = Connection::open_in_memory()?;
        for row in answers.iter().flat_map(|answer| &answer.rows) {
            let (name, sql): (&String, &String) = match (row.first(), row.get(1)) {
                (Some(Value::Text(name)), Some(Value::Text(sql))) => (name, sql),
                _ => continue,
            };
            if let Err(err) = connection.execute_batch(sql) {
                log::debug!("Could not mirror {}: {}", name, err);
            }
        }

        Ok(connection)
    }
}

fn several(sql: &str) -> bool {
    let found: Vec<Token> = tokens(sql);

    found
        .iter()
        .enumerate()
        .any(|(index, token)| token.symbol(sql, ';') && index + 1 < found.len())
}

fn guard(number: usize) -> String {
    format!(
        "SELECT CASE changes() WHEN 1 THEN NULL ELSE json_extract('{{}}', 'Change {} matched ' || changes() || ' rows') END",
        number
    )
}

fn guarded(err: Error) -> Error {
    let message: String = err.to_string();
    match message
        .strip_prefix(GUARD_PREFIX)
        .and_then(|rest| rest.strip_suffix('\''))
    {
        Some(text) if text.starts_with("Change ") => text.into(),
        _ => err,
    }
}

fn storage_class(value: &Value) -> Option<&'static str> {
    match value {
        Value::Null => None,
        Value::Integer(_) => Some("INTEGER"),
        Value::Real(_) => Some("REAL"),
        Value::Text(_) => Some("TEXT"),
        Value::Blob(_) => Some("BLOB"),
    }
}
