use crate::Error;
use crate::engines::reconnect::{self, Build, KEEPALIVE_IDLE, Pool};
use crate::engines::{TlsMode, tls, transport};
use reqwest::header::{CONTENT_TYPE, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use rusqlite::types::Value;
use rustls::ClientConfig;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::fmt::{Display, Formatter};
use std::time::Duration;

const ENDPOINT: &str = "https://api.cloudflare.com/client/v4/accounts";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RETRY_WAIT: u64 = 10;
const PER_PAGE: u32 = 10_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

pub struct Api {
    base: String,
    client: Pool,
    token: String,
}

#[derive(Deserialize)]
pub struct Database {
    pub name: String,
    pub uuid: String,
}

/// An answer from Cloudflare that it didn't run the request.
#[derive(Debug)]
pub struct Refused(pub String);

pub struct Query {
    pub arguments: Vec<Value>,
    pub sql: String,
}

pub struct Answer {
    pub changes: u64,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    errors: Vec<Message>,
    result: Option<Json>,
    success: bool,
}

#[derive(Deserialize)]
struct Message {
    message: String,
}

#[derive(Deserialize)]
struct Raw {
    meta: Meta,
    results: Table,
}

#[derive(Deserialize)]
struct Meta {
    changes: u64,
}

#[derive(Deserialize)]
struct Table {
    columns: Vec<String>,
    rows: Vec<Vec<Json>>,
}

impl Api {
    pub fn new(account: &str, token: &str) -> Result<Api, Error> {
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
            base: format!("{}/{}/d1/database", ENDPOINT, account),
            client: Pool::new(build)?,
            token: token.to_string(),
        })
    }

    pub async fn databases(&self) -> Result<Vec<Database>, Error> {
        let url: String = format!("{}?per_page={}", self.base, PER_PAGE);
        let result: Json = self.send(self.client.current().get(url)).await?;

        Ok(serde_json::from_value(result)?)
    }

    pub async fn batch(&self, uuid: &str, queries: Vec<Query>) -> Result<Vec<Answer>, Error> {
        if queries.is_empty() {
            return Ok(Vec::new());
        }

        let batch: Vec<Json> = queries
            .iter()
            .map(|query| {
                let arguments: Vec<Json> = query.arguments.iter().map(argument).collect();

                json!({ "sql": query.sql, "params": arguments })
            })
            .collect();
        let body: Vec<u8> = serde_json::to_vec(&json!({ "batch": batch }))?;
        let request: RequestBuilder = self
            .client
            .current()
            .post(format!("{}/{}/raw", self.base, uuid))
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        let raws: Vec<Raw> = serde_json::from_value(self.send(request).await?)?;

        Ok(raws
            .into_iter()
            .map(|raw| Answer {
                changes: raw.meta.changes,
                columns: raw.results.columns,
                rows: raw
                    .results
                    .rows
                    .into_iter()
                    .map(|row| row.into_iter().map(value).collect())
                    .collect(),
            })
            .collect())
    }

    async fn send(&self, request: RequestBuilder) -> Result<Json, Error> {
        let request: RequestBuilder = request.bearer_auth(&self.token);
        let retry: Option<RequestBuilder> = request.try_clone();
        let mut response: Response = request.send().await.map_err(reconnect::sending)?;
        if let (StatusCode::TOO_MANY_REQUESTS, Some(retry)) = (response.status(), retry) {
            log::warn!("Cloudflare rate limited a request, retrying once");
            tokio::time::sleep(wait(&response)).await;
            response = retry.send().await.map_err(reconnect::sending)?;
        }

        let status: StatusCode = response.status();
        let body: Vec<u8> = response
            .bytes()
            .await
            .map_err(|err| reconnect::lost(transport(err)))?
            .to_vec();
        let envelope: Envelope = match serde_json::from_slice(&body) {
            Ok(envelope) => envelope,
            Err(_) => return Err(format!("Cloudflare answered HTTP {}", status).into()),
        };
        if !envelope.success || !envelope.errors.is_empty() {
            let messages: Vec<String> = envelope
                .errors
                .iter()
                .map(|error| clean(&error.message))
                .collect();
            if messages.is_empty() {
                return Err(format!("Cloudflare answered HTTP {}", status).into());
            }

            let message: String = messages.join("; ");
            if status.is_client_error() {
                return Err(Refused(message).into());
            }

            return Err(message.into());
        }

        envelope
            .result
            .ok_or_else(|| "Cloudflare sent no result".into())
    }
}

impl Display for Refused {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

impl Query {
    pub fn new(sql: &str, arguments: Vec<Value>) -> Query {
        Query {
            arguments,
            sql: sql.to_string(),
        }
    }
}

fn wait(response: &Response) -> Duration {
    let seconds: u64 = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(1);

    Duration::from_secs(seconds.min(MAX_RETRY_WAIT))
}

fn clean(message: &str) -> String {
    let message: &str = message
        .find(": SQLITE_")
        .map_or(message, |end| &message[..end]);
    let message: &str = match message.rsplit_once(" at offset ") {
        Some((head, offset)) if offset.bytes().all(|byte| byte.is_ascii_digit()) => head,
        _ => message,
    };

    message.to_string()
}

fn argument(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Integer(number) => json!(number),
        Value::Real(number) => json!(number),
        Value::Text(text) => json!(text),
        Value::Blob(bytes) => json!(bytes),
    }
}

fn value(json: Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Integer(i64::from(flag)),
        Json::Number(number) => match number.as_i64() {
            Some(integer) => Value::Integer(integer),
            None => Value::Real(number.as_f64().unwrap_or_default()),
        },
        Json::String(text) => Value::Text(text),
        Json::Array(items) => Value::Blob(
            items
                .iter()
                .map(|item| item.as_u64().unwrap_or_default() as u8)
                .collect(),
        ),
        Json::Object(_) => Value::Text(json.to_string()),
    }
}
