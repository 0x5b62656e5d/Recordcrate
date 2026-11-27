pub mod hrana;

use crate::Error;
use crate::engines::changes::Write;
use crate::engines::graph::Diagram;
use crate::engines::import::{Batches, Imported, Partial};
use crate::engines::plan::Explanation;
use crate::engines::reconnect;
use crate::engines::sqlite::alter::{self, Batch};
use crate::engines::sqlite::explain::{self, Line};
use crate::engines::sqlite::import::Target;
use crate::engines::sqlite::{self, COUNTED_COMMANDS, Listing, graph, structure};
use crate::engines::structure::{Altered, Definition, Token, tokens};
use crate::engines::turso::hrana::{
    Answer, Api, Reply, Request, Stale, Statement, Step, Steps, Stream, failed, ok,
};
use crate::engines::{
    Applied, Column, Connected, Named, Object, Outcome, Page, READ_ONLY, keyword, required,
    unrenderable,
};
use crate::params::{Alter, Apply, Browse, Connect, Execute, Explain, Import, Source, Structure};
use reqwest::Url;
use rusqlite::Connection;
use rusqlite::types::Value;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use tokio::sync::Mutex;

pub const AUTH_TOKEN: &str = "auth_token";
pub const URL: &str = "url";
const ENDED: &str = "Turso closed this session after it sat idle, rolling back its transaction";
const GUARD_PREFIX: &str = "bad JSON path: '";
const MAX_PARAMETERS: usize = 32_766;

// libsql-server refuses this pragma, so a rebuild renames the table the modern way.
const LEGACY_ALTER_TABLE: &str = "PRAGMA legacy_alter_table";
const NO_RESULT: &str = "Turso sent no result";
const QUERY_ONLY_OFF: &str = "PRAGMA query_only = 0";
const QUERY_ONLY_ON: &str = "PRAGMA query_only = 1";
const READ_ONLY_FAILURE: &str = "attempt to write a readonly database";
const VERSION_SQL: &str = "SELECT sqlite_version()";
const WRITING_OPCODES: [&str; 3] = ["Checkpoint", "JournalMode", "Vacuum"];

const SCHEMA_SQL: &str = r"SELECT name, sql FROM sqlite_schema
    WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite\_%' ESCAPE '\' AND name NOT LIKE 'libsql\_%' ESCAPE '\'
    ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 WHEN 'view' THEN 2 ELSE 3 END, rowid";

pub struct Session {
    api: Api,
    database: String,
    guard: Guard,
    sessions: Mutex<HashMap<String, Arc<Mutex<Stream>>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Guard {
    Explained,
    QueryOnly,
    Writable,
}

struct Failed {
    message: String,
    statement: Option<usize>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mut fields: HashMap<String, String> = params.fields.unwrap_or_default();
        let url: String = required(&fields.remove(URL), "URL")?.trim().to_string();
        let token: String = required(&fields.remove(AUTH_TOKEN), "Auth Token")?
            .trim()
            .to_string();
        let (endpoint, database): (String, String) = endpoint(&url)?;
        let mut session: Session = Session {
            api: Api::new(&endpoint, &token)?,
            database,
            guard: Guard::Writable,
            sessions: Mutex::new(HashMap::new()),
        };

        let mut requests: Vec<Request> = vec![execute(VERSION_SQL)];
        if params.read_only {
            requests.push(execute(QUERY_ONLY_ON));
            requests.push(execute("PRAGMA query_only"));
        }
        let replies: Vec<Result<Reply, Error>> = session.once(requests).await?;
        let version: String = match replies.first() {
            Some(Ok(Reply::Answer(answer))) => {
                match answer.rows.first().and_then(|row| row.first()) {
                    Some(Value::Text(version)) => version.clone(),
                    _ => return Err("The server didn't report its version".into()),
                }
            }
            Some(Err(err)) => return Err(err.to_string().into()),
            _ => return Err(NO_RESULT.into()),
        };
        if params.read_only {
            let honoured: bool = matches!(
                replies.get(2),
                Some(Ok(Reply::Answer(answer)))
                    if answer.rows.first().and_then(|row| row.first()) == Some(&Value::Integer(1))
            );
            session.guard = if honoured {
                Guard::QueryOnly
            } else {
                log::info!("The server ignores PRAGMA query_only, checking plans instead");
                Guard::Explained
            };
        }
        let server: String = format!("Turso (SQLite {})", version);
        log::info!("Connected to {}", server);

        let connected: Connected = Connected {
            database: session.database.clone(),
            import_limit: None,
            server,
        };

        Ok((session, connected))
    }

    pub fn databases(&self) -> Vec<Named> {
        vec![Named {
            name: self.database.clone(),
        }]
    }

    pub async fn objects(&self, database: &str) -> Result<Vec<Object>, Error> {
        self.named(database)?;

        sqlite::objects(&self.mirror().await?)
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        self.named(&params.database)?;
        let listing: Listing = sqlite::listing(&self.mirror().await?, &params)?;
        if several(&listing.count) {
            return Err("A filter can't end the statement".into());
        }

        let mut answers: Vec<Answer> = self
            .run(vec![
                Statement::new(&listing.select, listing.arguments()),
                Statement::new(&listing.count, Vec::new()),
            ])
            .await?;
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
        if self.guard != Guard::Writable && !params.preview {
            return Err(READ_ONLY.into());
        }

        self.named(&params.database)?;
        let (columns, writes): (Vec<Column>, Vec<Write>) =
            sqlite::writes(&self.mirror().await?, &params)?;
        let statements: Vec<String> = writes.iter().map(|write| write.preview.clone()).collect();
        if params.preview {
            return Ok(Applied {
                affected: None,
                statements,
            });
        }

        let mut queries: Vec<Statement> = Vec::new();
        let mut owners: Vec<(usize, bool)> = Vec::new();
        for (index, write) in writes.iter().enumerate() {
            owners.push((index + 1, false));
            queries.push(Statement::new(
                &write.sql,
                sqlite::arguments(write, &columns),
            ));
            if write.checked {
                owners.push((index + 1, true));
                queries.push(Statement::new(&guard(index + 1), Vec::new()));
            }
        }

        let answers: Vec<Answer> = match self.transact(queries).await? {
            Ok(answers) => answers,
            Err(failed) => {
                return Err(match failed.statement.and_then(|index| owners.get(index)) {
                    Some((_, true)) => guarded(&failed.message),
                    Some((number, false)) => {
                        format!("Change {}: {}", number, failed.message).into()
                    }
                    None => failed.message.into(),
                });
            }
        };
        let affected: u64 = owners
            .iter()
            .zip(&answers)
            .filter(|((_, is_guard), _)| !is_guard)
            .map(|(_, answer)| answer.affected)
            .sum();
        log::info!("Applied {} changes", writes.len());

        Ok(Applied {
            affected: Some(affected),
            statements,
        })
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        self.named(&params.database)?;
        if params.kind != "view" {
            return Err(unrenderable("Turso", &params.kind));
        }

        sqlite::definition(&self.mirror().await?, "Turso", &params.kind, &params.object)
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let object: &str = required(&params.object, "object")?;
        self.named(&params.database)?;
        let mut definition: Definition =
            structure::inspect(&self.mirror().await?, object)?.definition;
        definition.size = None;

        Ok(definition)
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.guard != Guard::Writable && !params.preview {
            return Err(READ_ONLY.into());
        }

        self.named(&params.database)?;
        let batch: Batch = alter::batch(&self.mirror().await?, &params)?;
        let statements: Vec<String> = batch
            .statements
            .into_iter()
            .filter(|sql| !sql.starts_with(LEGACY_ALTER_TABLE))
            .collect();
        if params.preview {
            return Ok(Altered { statements });
        }

        let queries: Vec<Statement> = statements
            .iter()
            .filter(|sql| !sql.starts_with("--"))
            .map(|sql| Statement::new(sql, Vec::new()))
            .collect();
        if let Err(failed) = self.transact(queries).await? {
            return Err(match batch.rebuilt {
                Some(object) => format!("Rebuilding {}: {}", object, failed.message).into(),
                None => failed.message.into(),
            });
        }

        Ok(Altered { statements })
    }

    pub async fn graph(&self, database: &str) -> Result<Diagram, Error> {
        self.named(database)?;

        graph::inspect(&self.mirror().await?)
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.named(&params.database)?;
        if self.guard == Guard::Explained {
            self.check(&params.statement).await?;
        }

        let answer: Answer = self.statement(&params.session, &params.statement).await?;
        let columns: Vec<Column> = answer
            .headings
            .iter()
            .enumerate()
            .map(|(index, heading)| {
                let declared: String = match &heading.declared {
                    Some(declared) => declared.clone(),
                    None => {
                        let classes: Vec<&str> = answer
                            .rows
                            .iter()
                            .filter_map(|row| row.get(index).and_then(storage_class))
                            .collect();
                        if classes.contains(&"REAL") {
                            "REAL".to_string()
                        } else {
                            classes.first().copied().unwrap_or_default().to_string()
                        }
                    }
                };

                Column {
                    editing: None,
                    kind: sqlite::kind(&declared).to_string(),
                    name: heading.name.clone(),
                    r#type: declared,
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
            Some(answer.affected)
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
            return Err("Turso can't analyze statements".into());
        }
        if several(&params.statement) {
            return Err("Only one statement can be explained at a time".into());
        }

        self.named(&params.database)?;
        let requests: Vec<Request> = vec![execute(&explain::sql(&params.statement))];
        let replies: Vec<Result<Reply, Error>> = match &params.session {
            Some(id) => self.in_session(id, requests).await?,
            None => self.once(requests).await?,
        };
        let answer: Answer = first(replies)?;
        let lines: Vec<Line> = answer
            .rows
            .iter()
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
        if self.guard != Guard::Writable {
            return Err(READ_ONLY.into());
        }

        self.named(&params.database)?;
        let target: Target = Target::new(&self.mirror().await?, &params)?;
        let most: usize = MAX_PARAMETERS / target.positions.len();
        let mut batches: Batches<'_> = Batches::new(&params.rows, most);
        let mut queries: Vec<Statement> = Vec::new();
        let mut ranges: Vec<Range<usize>> = Vec::new();
        while let Some(range) = batches.take()? {
            let write: Write = target.insert(&params, range.clone());
            queries.push(Statement::new(
                &write.sql,
                sqlite::arguments(&write, &target.columns),
            ));
            ranges.push(range.clone());
            batches.settle(range, Ok(()));
        }

        let outcome: Result<Vec<Answer>, Failed> = match self.transact(queries).await {
            Ok(outcome) => outcome,
            Err(err) => return Err(Partial::unknown(err.to_string())),
        };
        if let Err(failed) = outcome {
            return Err(match failed.statement.and_then(|index| ranges.get(index)) {
                Some(range) if range.len() == 1 => {
                    format!("Row {}: {}", range.start + 1, failed.message).into()
                }
                _ => failed.message.into(),
            });
        }
        log::info!("Imported {} rows", params.rows.len());

        Ok(Imported::all(params.rows.len()))
    }

    pub async fn end_session(&self, id: &str) {
        let stream: Option<Arc<Mutex<Stream>>> = self.sessions.lock().await.remove(id);
        let stream: Arc<Mutex<Stream>> = match stream {
            Some(stream) => stream,
            None => return,
        };

        let mut stream = stream.lock().await;
        if stream.baton.is_none() {
            return;
        }
        if let Err(err) = self.api.pipeline(&mut stream, &[Request::Close]).await {
            log::debug!("Could not close a session's stream: {}", err);
        }
    }

    pub async fn reconnect(&self, session: Option<&str>) {
        let session: &str = match session {
            Some(session) => session,
            None => return,
        };
        self.sessions.lock().await.remove(session);
        log::info!("Session {} will start on a new stream", session);
    }

    async fn statement(&self, session: &Option<String>, sql: &str) -> Result<Answer, Error> {
        let guarded: bool = self.guard == Guard::QueryOnly;
        let mut requests: Vec<Request> = Vec::new();
        if guarded {
            requests.push(execute(QUERY_ONLY_ON));
        }
        requests.push(execute(sql));
        if guarded {
            requests.push(execute(QUERY_ONLY_OFF));
        }

        let mut replies: Vec<Result<Reply, Error>> = match session {
            Some(id) => self.in_session(id, requests).await?,
            None => self.once(requests).await?,
        };
        if guarded {
            let armed: Result<Reply, Error> = match replies.is_empty() {
                true => Err(NO_RESULT.into()),
                false => replies.remove(0),
            };
            if let Err(err) = armed {
                return Err(format!("Could not make the statement read-only: {}", err).into());
            }
        }

        first(replies).map_err(|err| {
            if guarded && err.to_string().contains(READ_ONLY_FAILURE) {
                return READ_ONLY.into();
            }

            err
        })
    }

    async fn check(&self, statement: &str) -> Result<(), Error> {
        if several(statement) {
            return Err("Read-only connections run one statement at a time".into());
        }
        if keyword(statement) == "EXPLAIN" {
            return Ok(());
        }

        let explained: String = format!("EXPLAIN {}", statement);
        let answers: Vec<Answer> = self
            .run(vec![Statement::new(&explained, Vec::new())])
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

    async fn once(&self, mut requests: Vec<Request>) -> Result<Vec<Result<Reply, Error>>, Error> {
        requests.push(Request::Close);
        let mut stream: Stream = Stream::default();
        let mut replies: Vec<Result<Reply, Error>> =
            self.api.pipeline(&mut stream, &requests).await?;
        replies.pop();

        Ok(replies)
    }

    async fn in_session(
        &self,
        id: &str,
        mut requests: Vec<Request>,
    ) -> Result<Vec<Result<Reply, Error>>, Error> {
        let stream: Arc<Mutex<Stream>> = Arc::clone(
            self.sessions
                .lock()
                .await
                .entry(id.to_string())
                .or_default(),
        );
        let mut stream = stream.lock().await;
        requests.push(Request::Autocommit);

        let outcome: Result<Vec<Result<Reply, Error>>, Error> =
            match self.api.pipeline(&mut stream, &requests).await {
                Err(err) if err.is::<Stale>() => {
                    let ended: bool = stream.in_transaction;
                    *stream = Stream::default();
                    if ended {
                        return Err(ENDED.into());
                    }

                    log::info!("A session's stream expired, opening a new one");
                    self.api.pipeline(&mut stream, &requests).await
                }
                outcome => outcome,
            };
        let mut replies: Vec<Result<Reply, Error>> = match outcome {
            Ok(replies) => replies,
            Err(err) => {
                if reconnect::was_sent(&err) {
                    *stream = Stream::default();
                }

                return Err(err);
            }
        };

        if let Some(Ok(Reply::Autocommit(autocommit))) = replies.pop() {
            stream.in_transaction = !autocommit;
        }

        Ok(replies)
    }

    async fn run(&self, statements: Vec<Statement>) -> Result<Vec<Answer>, Error> {
        let requests: Vec<Request> = statements.into_iter().map(Request::Execute).collect();
        let replies: Vec<Result<Reply, Error>> = self.once(requests).await?;

        replies
            .into_iter()
            .map(|reply| match reply? {
                Reply::Answer(answer) => Ok(answer),
                _ => Err(NO_RESULT.into()),
            })
            .collect()
    }

    async fn transact(
        &self,
        statements: Vec<Statement>,
    ) -> Result<Result<Vec<Answer>, Failed>, Error> {
        let count: usize = statements.len();
        let mut steps: Vec<Step> = vec![Step {
            condition: None,
            statement: Statement::new("BEGIN IMMEDIATE", Vec::new()),
        }];
        for (index, statement) in statements.into_iter().enumerate() {
            steps.push(Step {
                condition: ok(index),
                statement,
            });
        }
        steps.push(Step {
            condition: ok(count),
            statement: Statement::new("COMMIT", Vec::new()),
        });
        steps.push(Step {
            condition: failed(count + 1),
            statement: Statement::new("ROLLBACK", Vec::new()),
        });

        let replies: Vec<Result<Reply, Error>> = self.once(vec![Request::Batch(steps)]).await?;
        let steps: Steps = match replies.into_iter().next() {
            Some(Ok(Reply::Steps(steps))) => steps,
            Some(Err(err)) => return Err(err),
            _ => return Err(NO_RESULT.into()),
        };
        let failure: Option<(usize, &String)> = steps
            .errors
            .iter()
            .enumerate()
            .find_map(|(index, error)| error.as_ref().map(|message| (index, message)));
        if let Some((index, message)) = failure {
            return Ok(Err(Failed {
                message: message.clone(),
                statement: index.checked_sub(1).filter(|statement| *statement < count),
            }));
        }

        let answers: Vec<Answer> = steps
            .answers
            .into_iter()
            .skip(1)
            .take(count)
            .map(|answer| answer.ok_or(NO_RESULT))
            .collect::<Result<Vec<Answer>, &str>>()?;

        Ok(Ok(answers))
    }

    async fn mirror(&self) -> Result<Connection, Error> {
        let answers: Vec<Answer> = self
            .run(vec![Statement::new(SCHEMA_SQL, Vec::new())])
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

    fn named(&self, database: &str) -> Result<(), Error> {
        if database != self.database {
            return Err(format!("No such database: {}", database).into());
        }

        Ok(())
    }
}

pub fn endpoint(url: &str) -> Result<(String, String), Error> {
    let parsed: Url = Url::parse(url).map_err(|err| format!("Invalid URL: {}", err))?;
    let scheme: &str = match parsed.scheme() {
        "libsql" | "https" | "wss" => "https",
        "http" | "ws" => "http",
        scheme => {
            return Err(format!(
                "Turso URLs start with libsql://, https:// or http://, not {}://",
                scheme
            )
            .into());
        }
    };
    let host: &str = match parsed.host_str() {
        Some(host) if !host.is_empty() => host,
        _ => return Err("The URL has no host".into()),
    };
    let port: String = parsed
        .port()
        .map(|port| format!(":{}", port))
        .unwrap_or_default();
    let database: String = host.split('.').next().unwrap_or(host).to_string();
    let path: &str = parsed.path().trim_end_matches('/');

    Ok((format!("{}://{}{}{}", scheme, host, port, path), database))
}

fn execute(sql: &str) -> Request {
    Request::Execute(Statement::new(sql, Vec::new()))
}

fn first(replies: Vec<Result<Reply, Error>>) -> Result<Answer, Error> {
    match replies.into_iter().next() {
        Some(Ok(Reply::Answer(answer))) => Ok(answer),
        Some(Err(err)) => Err(err),
        _ => Err(NO_RESULT.into()),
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

fn guarded(message: &str) -> Error {
    match message
        .strip_prefix(GUARD_PREFIX)
        .and_then(|rest| rest.strip_suffix('\''))
    {
        Some(text) if text.starts_with("Change ") => text.into(),
        _ => message.into(),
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
