use super::{Connection, Link, fetch, integer, values};
use crate::Error;
use crate::engines::queries::CANCELLED;
use crate::engines::results::{CLOSED, Rest};
use crate::engines::structure::{Token, tokens};
use crate::engines::{Batch, Column, Outcome, keyword};
use futures_util::StreamExt;
use std::pin::pin;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tiberius::{QueryItem, QueryStream, Row};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const ATTENTION_TIMEOUT: Duration = Duration::from_secs(10);
const COUNTED_COMMANDS: [&str; 5] = ["DELETE", "INSERT", "MERGE", "UPDATE", "WITH"];
const DRAIN_GRACE: Duration = Duration::from_secs(1);
const FORCE_GRACE: Duration = Duration::from_millis(250);
const ENDED_TRANSACTION: &str =
    "The statement ended the read-only transaction, so its changes may have been committed";
const PLAN_COLUMN: &str = "PhysicalOp";
const TRANSACTION_CONTROL: [&str; 2] = ["COMMIT", "ROLLBACK"];
const TRANSACTION_CONTROL_REFUSED: &str =
    "Read-only Microsoft SQL Server connections can't commit or roll back";

type Answer = oneshot::Sender<Result<(Outcome, bool), Error>>;
pub type Answered = oneshot::Receiver<Result<(Outcome, bool), Error>>;

pub struct Request<'a> {
    pub limit: usize,
    /// Keeps every showplan result instead of the statement's last result.
    pub plans: bool,
    pub statement: &'a str,
}

/// Hands a kept result out page by page while its stream holds the connection.
pub struct Pager {
    answer: Option<Answer>,
    asked: mpsc::Receiver<Ask>,
    reply: Option<oneshot::Sender<Result<Batch, Error>>>,
}

pub struct Tail {
    pub asks: mpsc::Sender<Ask>,
    pub task: JoinHandle<()>,
}

pub struct Ask {
    limit: usize,
    reply: oneshot::Sender<Result<Batch, Error>>,
}

enum Ending {
    Cancelled,
    Finished,
    Stopped,
}

pub fn pager() -> (Pager, mpsc::Sender<Ask>, Answered) {
    let (answer, answered) = oneshot::channel();
    let (asks, asked) = mpsc::channel(1);
    let pager: Pager = Pager {
        answer: Some(answer),
        asked,
        reply: None,
    };

    (pager, asks, answered)
}

impl Pager {
    async fn hand(&mut self, columns: &[Column], rows: Vec<Vec<Option<String>>>) -> Option<usize> {
        match (self.answer.take(), self.reply.take()) {
            (Some(answer), _) => {
                let outcome: Outcome = Outcome {
                    affected: None,
                    columns: columns.iter().map(plain).collect(),
                    rows,
                    truncated: true,
                };
                answer.send(Ok((outcome, true))).ok()?;
            }
            (None, Some(reply)) => {
                let _ = reply.send(Ok(Batch { more: true, rows }));
            }
            (None, None) => return None,
        }

        let ask: Ask = self.asked.recv().await?;
        self.reply = Some(ask.reply);

        Some(ask.limit)
    }

    fn serving(&self) -> bool {
        self.answer.is_none()
    }

    pub fn settle(mut self, outcome: Result<Outcome, Error>) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(outcome.map(|outcome| (outcome, false)));

            return;
        }
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(outcome.map(|outcome| Batch {
                more: false,
                rows: outcome.rows,
            }));

            return;
        }
        if let Err(err) = outcome {
            log::warn!("A released result ended with an error: {}", err);
        }
    }
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        let (reply, replied) = oneshot::channel();
        self.asks
            .send(Ask { limit, reply })
            .await
            .map_err(|_| CLOSED)?;

        replied.await.map_err(|_| CLOSED)?
    }

    // Waiting for the task leaves the connection free, or marked broken, before anything reuses it.
    async fn release(self) {
        drop(self.asks);
        if let Err(err) = self.task.await {
            log::warn!("A kept result's task failed: {}", err);
        }
    }
}

pub fn guard(statement: &str, read_only: bool) -> Result<(), Error> {
    if !read_only {
        return Ok(());
    }

    let tokens: Vec<Token> = tokens(statement);
    let controls: bool = tokens.iter().any(|token| {
        TRANSACTION_CONTROL
            .iter()
            .any(|word| token.is(statement, word))
    });
    if controls {
        return Err(TRANSACTION_CONTROL_REFUSED.into());
    }

    Ok(())
}

pub async fn run(
    link: &Link,
    client: &mut Connection,
    request: &Request<'_>,
    notify: &Notify,
    read_only: bool,
    pager: Option<&mut Pager>,
) -> Result<Outcome, Error> {
    if !read_only {
        let in_block: bool = transactions(client).await? > 0;

        return outcome(link, client, request, notify, in_block, pager).await;
    }

    execute(client, "BEGIN TRANSACTION").await?;
    let result: Result<Outcome, Error> = outcome(link, client, request, notify, false, pager).await;
    if link.broken.load(Ordering::SeqCst) {
        return result;
    }
    let open: i64 = transactions(client).await?;
    execute(client, "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION").await?;

    match (result, open) {
        (Ok(_), 0) => Err(ENDED_TRANSACTION.into()),
        (Err(err), 0) => Err(format!("{}. {}", err, ENDED_TRANSACTION).into()),
        (result, _) => result,
    }
}

pub async fn transactions(client: &mut Connection) -> Result<i64, Error> {
    let rows: Vec<Row> = fetch(client, "SELECT @@TRANCOUNT", &[]).await?;

    Ok(rows
        .first()
        .and_then(|row| integer(row, 0))
        .unwrap_or_default())
}

pub async fn outcome(
    link: &Link,
    client: &mut Connection,
    request: &Request<'_>,
    notify: &Notify,
    in_block: bool,
    mut pager: Option<&mut Pager>,
) -> Result<Outcome, Error> {
    let counted: bool = COUNTED_COMMANDS.contains(&keyword(request.statement).as_str());
    let multiline: bool = request.statement.trim().contains('\n');
    let mut limit: usize = request.limit;
    let mut columns: Option<Vec<Column>> = None;
    let mut rows: Vec<Vec<Option<String>>> = Vec::new();
    let mut truncated: bool = false;
    let mut wanted: bool = true;

    let mut cancelled: bool = false;
    let mut stop_at: Option<Instant> = None;
    let ending: Ending = {
        let started: Option<Result<QueryStream<'_>, tiberius::error::Error>> = {
            let starting = client.simple_query(request.statement);
            let mut starting = pin!(starting);
            loop {
                tokio::select! {
                    started = &mut starting => break Some(started),
                    _ = notify.notified(), if !cancelled => {
                        cancelled = true;
                        stop_at = Some(Instant::now());
                    }
                    _ = sleep(stop_at.map(|at| at + FORCE_GRACE)) => break None,
                }
            }
        };
        match started {
            None => Ending::Cancelled,
            Some(Err(err)) => return Err(statement_error(err, multiline)),
            Some(Ok(_)) if cancelled => Ending::Cancelled,
            Some(Ok(mut stream)) => loop {
                let item: Option<Option<Result<QueryItem, tiberius::error::Error>>> = {
                    let next = stream.next();
                    let mut next = pin!(next);
                    loop {
                        tokio::select! {
                            item = &mut next => break Some(item),
                            _ = notify.notified(), if !cancelled => {
                                cancelled = true;
                                stop_at = Some(Instant::now());
                            }
                            _ = sleep(stop_at.map(|at| at + FORCE_GRACE)) => break None,
                        }
                    }
                };
                let item: QueryItem = match item {
                    None => break ending(cancelled),
                    Some(None) => break Ending::Finished,
                    Some(Some(Err(err))) => return Err(statement_error(err, multiline)),
                    Some(Some(Ok(item))) => item,
                };
                if stop_at.is_some_and(|at| Instant::now() >= at) {
                    break ending(cancelled);
                }
                if truncated {
                    continue;
                }
                match item {
                    QueryItem::Metadata(_)
                        if pager.as_ref().is_some_and(|pager| pager.serving()) =>
                    {
                        truncated = true;
                        if !in_block {
                            stop_at = Some(Instant::now() + DRAIN_GRACE);
                        }
                    }
                    QueryItem::Metadata(metadata) => {
                        let found: Vec<Column> = described(metadata.columns());
                        if request.plans {
                            wanted = found.iter().any(|column| column.name == PLAN_COLUMN);
                        } else {
                            rows.clear();
                        }
                        if wanted {
                            columns = Some(found);
                        }
                    }
                    QueryItem::Row(_) if !wanted => {}
                    QueryItem::Row(row) => {
                        if rows.len() < limit {
                            rows.push(cells(&row));

                            continue;
                        }
                        if let Some(pager) = pager.as_deref_mut() {
                            let page: Vec<Vec<Option<String>>> = std::mem::take(&mut rows);
                            let shown: &[Column] = columns.as_deref().unwrap_or_default();
                            if let Some(requested) = pager.hand(shown, page).await {
                                limit = requested;
                                rows.push(cells(&row));

                                continue;
                            }
                        }

                        truncated = true;
                        if !in_block {
                            stop_at = Some(Instant::now() + DRAIN_GRACE);
                        }
                    }
                }
            },
        }
    };

    match ending {
        Ending::Cancelled => {
            attention(link, client).await;

            return Err(CANCELLED.into());
        }
        Ending::Stopped => attention(link, client).await,
        Ending::Finished => {}
    }

    let affected: Option<u64> = match (&columns, counted, truncated) {
        (None, true, false) => fetch(client, "SELECT @@ROWCOUNT", &[])
            .await?
            .first()
            .and_then(|row| integer(row, 0))
            .map(|count| count as u64),
        _ => None,
    };

    Ok(Outcome {
        affected,
        columns: columns.unwrap_or_default(),
        rows,
        truncated,
    })
}

fn ending(cancelled: bool) -> Ending {
    if cancelled {
        return Ending::Cancelled;
    }

    Ending::Stopped
}

async fn attention(link: &Link, client: &mut Connection) {
    match tokio::time::timeout(ATTENTION_TIMEOUT, client.cancel_query()).await {
        Ok(Ok(())) => log::debug!("The server acknowledged the cancel request"),
        Ok(Err(err)) => {
            log::warn!("Could not cancel the running request: {}", err);
            link.broken.store(true, Ordering::SeqCst);
        }
        Err(_) => {
            log::warn!("The server didn't acknowledge the cancel request");
            link.broken.store(true, Ordering::SeqCst);
        }
    }
}

async fn sleep(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

pub async fn execute(client: &mut Connection, sql: &str) -> Result<(), Error> {
    let mut stream: QueryStream<'_> = client.simple_query(sql).await?;
    while let Some(item) = stream.next().await {
        item?;
    }

    Ok(())
}

fn described(columns: &[tiberius::Column]) -> Vec<Column> {
    columns
        .iter()
        .map(|column| {
            let name: &str = values::type_name(column.column_type());

            Column {
                editing: None,
                kind: values::kind(name).to_string(),
                name: column.name().to_string(),
                r#type: name.to_string(),
            }
        })
        .collect()
}

fn plain(column: &Column) -> Column {
    Column {
        editing: None,
        kind: column.kind.clone(),
        name: column.name.clone(),
        r#type: column.r#type.clone(),
    }
}

fn cells(row: &Row) -> Vec<Option<String>> {
    row.cells()
        .map(|(column, data)| values::typed(column.column_type(), data))
        .collect()
}

fn statement_error(err: tiberius::error::Error, multiline: bool) -> Error {
    match err {
        tiberius::error::Error::Server(token) if multiline => format!(
            "{} (error {}, line {})",
            token.message(),
            token.code(),
            token.line()
        )
        .into(),
        tiberius::error::Error::Server(token) => {
            format!("{} (error {})", token.message(), token.code()).into()
        }
        err => err.into(),
    }
}
