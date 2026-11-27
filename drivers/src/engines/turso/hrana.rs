use crate::Error;
use crate::engines::reconnect::{self, Build, KEEPALIVE_IDLE, Pool};
use crate::engines::{TlsMode, tls, transport};
use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::{DecodePaddingMode, Engine};
use reqwest::header::CONTENT_TYPE;
use reqwest::{Client, Response, StatusCode};
use rusqlite::types::Value;
use rustls::ClientConfig;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::fmt::{Display, Formatter};
use std::time::Duration;

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PIPELINE_PATH: &str = "v3/pipeline";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const SQLITE_PREFIXES: [&str; 3] = [
    "SQLite error: ",
    "SQL input error: ",
    "SQL string could not be parsed: ",
];

pub struct Api {
    client: Pool,
    token: String,
    url: String,
}

#[derive(Default)]
pub struct Stream {
    pub base_url: Option<String>,
    pub baton: Option<String>,
    pub in_transaction: bool,
}

pub struct Statement {
    pub arguments: Vec<Value>,
    pub sql: String,
}

pub struct Step {
    pub condition: Option<Json>,
    pub statement: Statement,
}

pub enum Request {
    Autocommit,
    Batch(Vec<Step>),
    Close,
    Execute(Statement),
}

pub struct Heading {
    pub declared: Option<String>,
    pub name: String,
}

pub struct Answer {
    pub affected: u64,
    pub headings: Vec<Heading>,
    pub rows: Vec<Vec<Value>>,
}

pub struct Steps {
    pub answers: Vec<Option<Answer>>,
    pub errors: Vec<Option<String>>,
}

pub enum Reply {
    Answer(Answer),
    Autocommit(bool),
    Other,
    Steps(Steps),
}

/// The server dropped a session's stream before running anything, so a fresh one can retry.
#[derive(Debug)]
pub struct Stale(pub String);

#[derive(Deserialize)]
struct Envelope {
    base_url: Option<String>,
    baton: Option<String>,
    results: Vec<Outcome>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Outcome {
    #[serde(rename = "ok")]
    Done { response: Answered },
    #[serde(rename = "error")]
    Failed { error: Failure },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Answered {
    Batch {
        result: RawSteps,
    },
    Execute {
        result: Raw,
    },
    GetAutocommit {
        is_autocommit: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Failure {
    message: String,
}

#[derive(Deserialize)]
struct Raw {
    affected_row_count: u64,
    cols: Vec<RawHeading>,
    rows: Vec<Vec<Cell>>,
}

#[derive(Deserialize)]
struct RawHeading {
    decltype: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct RawSteps {
    step_errors: Vec<Option<Failure>>,
    step_results: Vec<Option<Raw>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Cell {
    Blob { base64: String },
    Float { value: f64 },
    Integer { value: String },
    Null,
    Text { value: String },
}

#[derive(Deserialize)]
struct Problem {
    error: Option<String>,
    message: Option<String>,
}

impl Api {
    pub fn new(url: &str, token: &str) -> Result<Api, Error> {
        let secure: ClientConfig = tls::config(TlsMode::VerifyFull, &None)?;
        let build: Build = Box::new(move || {
            Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(REQUEST_TIMEOUT)
                .tcp_keepalive(KEEPALIVE_IDLE)
                .tls_backend_preconfigured(secure.clone())
                .build()
                .map_err(transport)
        });

        Ok(Api {
            client: Pool::new(build)?,
            token: token.to_string(),
            url: url.to_string(),
        })
    }

    pub async fn pipeline(
        &self,
        stream: &mut Stream,
        requests: &[Request],
    ) -> Result<Vec<Result<Reply, Error>>, Error> {
        let requests: Vec<Json> = requests.iter().map(Request::json).collect();
        let body: Vec<u8> = serde_json::to_vec(&json!({
            "baton": stream.baton,
            "requests": requests,
        }))?;
        let base: &str = stream.base_url.as_deref().unwrap_or(&self.url);
        let url: String = format!("{}/{}", base.trim_end_matches('/'), PIPELINE_PATH);
        let baton: Option<String> = stream.baton.take();
        let resumed: bool = baton.is_some();

        let sent: Result<Response, reqwest::Error> = self
            .client
            .current()
            .post(url)
            .bearer_auth(&self.token)
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await;
        let response: Response = match sent {
            Ok(response) => response,
            Err(err) => {
                let err: Error = reconnect::sending(err);
                if !reconnect::was_sent(&err) {
                    stream.baton = baton;
                }

                return Err(err);
            }
        };
        let status: StatusCode = response.status();
        let bytes: Vec<u8> = response
            .bytes()
            .await
            .map_err(|err| reconnect::lost(transport(err)))?
            .to_vec();
        if !status.is_success() {
            let message: String = problem(status, &bytes);
            if resumed && status == StatusCode::BAD_REQUEST {
                return Err(Stale(message).into());
            }

            return Err(message.into());
        }

        let envelope: Envelope = serde_json::from_slice(&bytes)
            .map_err(|err| format!("Turso sent a reply that can't be read: {}", err))?;
        stream.baton = envelope.baton;
        if envelope.base_url.is_some() {
            stream.base_url = envelope.base_url;
        }

        Ok(envelope.results.into_iter().map(reply).collect())
    }
}

impl Request {
    fn json(&self) -> Json {
        match self {
            Request::Autocommit => json!({ "type": "get_autocommit" }),
            Request::Batch(steps) => {
                let steps: Vec<Json> = steps
                    .iter()
                    .map(|step| json!({ "condition": step.condition, "stmt": step.statement.json() }))
                    .collect();

                json!({ "type": "batch", "batch": { "steps": steps } })
            }
            Request::Close => json!({ "type": "close" }),
            Request::Execute(statement) => json!({ "type": "execute", "stmt": statement.json() }),
        }
    }
}

impl Statement {
    pub fn new(sql: &str, arguments: Vec<Value>) -> Statement {
        Statement {
            arguments,
            sql: sql.to_string(),
        }
    }

    fn json(&self) -> Json {
        let arguments: Vec<Json> = self.arguments.iter().map(argument).collect();

        json!({ "sql": self.sql, "args": arguments, "want_rows": true })
    }
}

impl Display for Stale {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Stale {}

pub fn ok(step: usize) -> Option<Json> {
    Some(json!({ "type": "ok", "step": step }))
}

pub fn failed(step: usize) -> Option<Json> {
    Some(json!({ "type": "not", "cond": { "type": "ok", "step": step } }))
}

pub fn clean(message: &str) -> String {
    let message: &str = SQLITE_PREFIXES
        .iter()
        .find_map(|prefix| message.strip_prefix(prefix))
        .unwrap_or(message);
    let message: &str = match message
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" (at offset "))
    {
        Some((head, offset)) if offset.bytes().all(|byte| byte.is_ascii_digit()) => head,
        _ => message,
    };

    message.to_string()
}

fn reply(outcome: Outcome) -> Result<Reply, Error> {
    match outcome {
        Outcome::Done { response } => Ok(match response {
            Answered::Batch { result } => Reply::Steps(Steps {
                answers: result
                    .step_results
                    .into_iter()
                    .map(|raw| raw.map(answer))
                    .collect(),
                errors: result
                    .step_errors
                    .into_iter()
                    .map(|failure| failure.map(|failure| clean(&failure.message)))
                    .collect(),
            }),
            Answered::Execute { result } => Reply::Answer(answer(result)),
            Answered::GetAutocommit { is_autocommit } => Reply::Autocommit(is_autocommit),
            Answered::Other => Reply::Other,
        }),
        Outcome::Failed { error } => Err(clean(&error.message).into()),
    }
}

fn answer(raw: Raw) -> Answer {
    Answer {
        affected: raw.affected_row_count,
        headings: raw
            .cols
            .into_iter()
            .map(|heading| Heading {
                declared: heading.decltype.filter(|declared| !declared.is_empty()),
                name: heading.name.unwrap_or_default(),
            })
            .collect(),
        rows: raw
            .rows
            .into_iter()
            .map(|row| row.into_iter().map(value).collect())
            .collect(),
    }
}

fn problem(status: StatusCode, body: &[u8]) -> String {
    let text: String = match serde_json::from_slice::<Problem>(body) {
        Ok(problem) => problem.message.or(problem.error).unwrap_or_default(),
        Err(_) => String::from_utf8_lossy(body).trim().to_string(),
    };
    if text.is_empty() {
        return format!("Turso answered HTTP {}", status);
    }

    text.replace('`', "")
}

fn argument(value: &Value) -> Json {
    match value {
        Value::Null => json!({ "type": "null" }),
        Value::Integer(number) => json!({ "type": "integer", "value": number.to_string() }),
        Value::Real(number) => json!({ "type": "float", "value": number }),
        Value::Text(text) => json!({ "type": "text", "value": text }),
        Value::Blob(bytes) => json!({ "type": "blob", "base64": STANDARD.encode(bytes) }),
    }
}

fn value(cell: Cell) -> Value {
    match cell {
        Cell::Blob { base64 } => Value::Blob(BASE64.decode(base64).unwrap_or_default()),
        Cell::Float { value } => Value::Real(value),
        Cell::Integer { value } => match value.parse::<i64>() {
            Ok(number) => Value::Integer(number),
            Err(_) => Value::Text(value),
        },
        Cell::Null => Value::Null,
        Cell::Text { value } => Value::Text(value),
    }
}
