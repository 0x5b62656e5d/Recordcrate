pub mod apply;
pub mod browse;
pub mod console;
pub mod mapping;
pub mod responses;
pub mod structure;

use crate::Error;
use crate::engines::elasticsearch::console::Request;
use crate::engines::elasticsearch::responses::Shaped;
use crate::engines::import::Imported;
use crate::engines::queries::{CANCELLED, Queries};
use crate::engines::reconnect::{self, Build, KEEPALIVE_IDLE, Pool};
use crate::engines::results::{Rest, Results};
use crate::engines::structure::{Altered, Definition};
use crate::engines::{
    Applied, Batch, Connected, Named, Object, Outcome, Page, READ_ONLY, TlsMode, required, tls,
    tls_mode, transport,
};
use crate::params::{Alter, Apply, Browse, Connect, Execute, Import, Source, Structure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, ClientBuilder, Method, RequestBuilder, Response, StatusCode, Url};
use rustls::ClientConfig;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_PORT: u16 = 9200;
const JSON: &str = "application/json";
const NDJSON: &str = "application/x-ndjson";
const OPAQUE_ID: &str = "X-Opaque-Id";
pub const ELASTICSEARCH_TYPES: [&str; 22] = [
    "keyword",
    "text",
    "match_only_text",
    "wildcard",
    "long",
    "integer",
    "short",
    "byte",
    "double",
    "float",
    "half_float",
    "scaled_float",
    "unsigned_long",
    "boolean",
    "date",
    "date_nanos",
    "ip",
    "binary",
    "object",
    "nested",
    "flattened",
    "geo_point",
];
pub const OPENSEARCH_TYPES: [&str; 22] = [
    "keyword",
    "text",
    "match_only_text",
    "wildcard",
    "long",
    "integer",
    "short",
    "byte",
    "double",
    "float",
    "half_float",
    "scaled_float",
    "unsigned_long",
    "boolean",
    "date",
    "date_nanos",
    "ip",
    "binary",
    "object",
    "nested",
    "flat_object",
    "geo_point",
];

#[derive(Clone, Copy, PartialEq)]
pub enum Flavor {
    Elasticsearch,
    Opensearch,
}

#[derive(Clone)]
pub struct Http {
    authorization: Option<String>,
    client: Client,
    endpoint: Url,
}

pub struct Reply {
    pub body: Vec<u8>,
    pub status: StatusCode,
}

pub struct Session {
    pub authorization: Option<String>,
    pub client: Pool,
    pub cluster: String,
    pub endpoint: Url,
    pub flavor: Flavor,
    pub queries: Queries<Arc<Notify>>,
    pub read_only: bool,
    pub results: Arc<Results<Tail>>,
}

pub struct Tail {
    cursor: Option<Cursor>,
    http: Http,
    rows: VecDeque<Vec<Option<String>>>,
}

pub struct Cursor {
    id: String,
    path: String,
}

impl Http {
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<(Vec<u8>, bool)>,
        opaque: Option<&str>,
    ) -> Result<Reply, Error> {
        let url: Url = self
            .endpoint
            .join(path)
            .map_err(|err| format!("Invalid path {}: {}", path, err))?;
        let mut request: RequestBuilder = self.client.request(method, url).header(ACCEPT, JSON);
        if let Some(authorization) = &self.authorization {
            request = request.header(AUTHORIZATION, authorization);
        }
        if let Some(opaque) = opaque {
            request = request.header(OPAQUE_ID, opaque);
        }
        if let Some((bytes, ndjson)) = body {
            let kind: &str = if ndjson { NDJSON } else { JSON };
            request = request.header(CONTENT_TYPE, kind).body(bytes);
        }

        let response: Response = request.send().await.map_err(reconnect::sending)?;
        let status: StatusCode = response.status();
        let body: Vec<u8> = response
            .bytes()
            .await
            .map_err(|err| reconnect::lost(transport(err)))?
            .to_vec();

        Ok(Reply { body, status })
    }

    pub async fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Error> {
        let payload: Option<(Vec<u8>, bool)> = match body {
            Some(body) => Some((serde_json::to_vec(body)?, false)),
            None => None,
        };
        let reply: Reply = self.send(method, path, payload, None).await?;
        if !reply.status.is_success() {
            return Err(responses::failure(reply.status, &reply.body));
        }

        serde_json::from_slice(&reply.body)
            .map_err(|err| format!("Unreadable answer from the server: {}", err).into())
    }

    pub async fn bulk(&self, path: &str, lines: String) -> Result<Value, Error> {
        let reply: Reply = self
            .send(Method::POST, path, Some((lines.into_bytes(), true)), None)
            .await?;
        if !reply.status.is_success() {
            return Err(responses::failure(reply.status, &reply.body));
        }

        Ok(serde_json::from_slice(&reply.body)?)
    }
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode: TlsMode = tls_mode(&params.tls)?;
        if mode != TlsMode::Prefer {
            return open(&params, mode).await;
        }

        match open(&params, mode).await {
            Err(err) if reconnect::is_lost(&err) => {
                log::info!("TLS failed, connecting without it: {}", err);

                open(&params, TlsMode::Disable).await
            }
            opened => opened,
        }
    }

    pub fn http(&self) -> Http {
        Http {
            authorization: self.authorization.clone(),
            client: self.client.current(),
            endpoint: self.endpoint.clone(),
        }
    }

    pub fn databases(&self) -> Vec<Named> {
        vec![Named {
            name: self.cluster.clone(),
        }]
    }

    pub async fn objects(&self) -> Result<Vec<Object>, Error> {
        let http: Http = self.http();
        let indices: Value = http
            .json(
                Method::GET,
                "/_cat/indices?format=json&h=index&expand_wildcards=open",
                None,
            )
            .await?;
        let aliases: Value = http
            .json(Method::GET, "/_cat/aliases?format=json&h=alias", None)
            .await?;
        let streams: Value = match http.json(Method::GET, "/_data_stream", None).await {
            Ok(streams) => streams["data_streams"].clone(),
            Err(err) if reconnect::is_lost(&err) => return Err(err),
            Err(err) => {
                log::info!("Could not list data streams: {}", err);

                Value::Null
            }
        };

        let mut tables: Vec<String> = names(&indices, "index");
        let mut views: Vec<String> = names(&aliases, "alias");
        views.extend(names(&streams, "name"));
        tables.sort();
        tables.dedup();
        views.sort();
        views.dedup();

        Ok(tables
            .into_iter()
            .map(|name| ("table", name))
            .chain(views.into_iter().map(|name| ("view", name)))
            .map(|(kind, name)| Object {
                kind: kind.to_string(),
                name,
                signature: None,
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        browse::browse(self, &params).await
    }

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        apply::apply(self, &params).await
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        if self.read_only {
            return Err(READ_ONLY.into());
        }

        apply::import(self, &params).await
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let object: &str = required(&params.object, "object")?;

        structure::structure(self, object).await
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        structure::definition(self, params).await
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        structure::alter(self, &params).await
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.queries.register(&params.query_id)?;
        let request: Request = match console::parse(&params.statement) {
            Ok(request) => request,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        if self.read_only && !console::reads(&request) {
            return self.queries.finish(&params.query_id, Err(READ_ONLY.into()));
        }
        let notify: Arc<Notify> = Arc::new(Notify::new());
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&notify)) {
            return self.queries.finish(&params.query_id, Err(err));
        }

        let outcome: Result<(Outcome, Option<Tail>), Error> = tokio::select! {
            outcome = self.run(&params, request) => outcome,
            _ = notify.notified() => {
                self.stop(&params.query_id).await;

                Err(CANCELLED.into())
            }
        };
        let outcome: Result<Outcome, Error> = outcome.map(|(outcome, tail)| {
            if let Some(tail) = tail {
                self.results
                    .keep(&params.query_id, params.session.as_deref(), tail);
            }

            outcome
        });

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        if self
            .queries
            .cancel(query_id, |notify| notify.notify_one())
            .is_some()
        {
            log::info!("Cancelling query {}", query_id);
        }

        Ok(())
    }

    async fn run(
        &self,
        params: &Execute,
        request: Request,
    ) -> Result<(Outcome, Option<Tail>), Error> {
        let http: Http = self.http();
        let head: bool = request.method == Method::HEAD;
        let body: Option<(Vec<u8>, bool)> =
            request.body.map(|payload| (payload.bytes, payload.ndjson));
        let reply: Reply = http
            .send(request.method, &request.path, body, Some(&params.query_id))
            .await?;
        let shaped: Shaped = responses::shape(head, reply.status, &reply.body)?;
        let limit: usize = params.limit as usize;
        let mut tail: Tail = Tail {
            cursor: shaped.cursor.map(|id| Cursor {
                id,
                path: cursor_path(&request.path),
            }),
            http,
            rows: shaped.rows.into(),
        };
        tail.fill(limit + 1).await?;

        let rows: Vec<Vec<Option<String>>> = tail.take(limit);
        let truncated: bool = tail.more();
        let outcome: Outcome = Outcome {
            affected: shaped.affected,
            columns: shaped.columns,
            rows,
            truncated,
        };
        if truncated && params.keep {
            return Ok((outcome, Some(tail)));
        }

        tail.close().await;

        Ok((outcome, None))
    }

    async fn stop(&self, query_id: &str) {
        let http: Http = self.http();
        let tasks: Value = match http.json(Method::GET, "/_tasks?detailed=false", None).await {
            Ok(tasks) => tasks,
            Err(err) => {
                log::warn!("Could not look up the cancelled request's tasks: {}", err);

                return;
            }
        };

        for (node, task) in running(&tasks, query_id) {
            let path: String = format!("/_tasks/{}:{}/_cancel", node, task);
            match http.json(Method::POST, &path, None).await {
                Ok(_) => log::info!("Cancelled task {}:{}", node, task),
                Err(err) => log::warn!("Could not cancel task {}:{}: {}", node, task, err),
            }
        }
    }
}

impl Tail {
    async fn fill(&mut self, wanted: usize) -> Result<(), Error> {
        while self.rows.len() < wanted {
            let cursor: &Cursor = match &self.cursor {
                Some(cursor) => cursor,
                None => break,
            };
            let page: Value = self
                .http
                .json(
                    Method::POST,
                    &cursor.path,
                    Some(&json!({ "cursor": cursor.id })),
                )
                .await?;
            let rows: &[Value] = page["rows"]
                .as_array()
                .or_else(|| page["datarows"].as_array())
                .map(Vec::as_slice)
                .unwrap_or_default();
            let ended: bool = rows.is_empty();
            self.rows.extend(responses::sql_rows(rows));
            self.cursor = match (page["cursor"].as_str(), ended) {
                (Some(id), false) => Some(Cursor {
                    id: id.to_string(),
                    path: cursor.path.clone(),
                }),
                _ => None,
            };
        }

        Ok(())
    }

    fn take(&mut self, limit: usize) -> Vec<Vec<Option<String>>> {
        let count: usize = limit.min(self.rows.len());

        self.rows.drain(..count).collect()
    }

    fn more(&self) -> bool {
        !self.rows.is_empty() || self.cursor.is_some()
    }

    async fn close(&mut self) {
        let cursor: Cursor = match self.cursor.take() {
            Some(cursor) => cursor,
            None => return,
        };
        let path: String = format!("{}/close", cursor.path);
        let body: Value = json!({ "cursor": cursor.id });
        match self.http.json(Method::POST, &path, Some(&body)).await {
            Ok(_) => log::debug!("Closed an SQL cursor"),
            Err(err) => log::warn!("Could not close an SQL cursor: {}", err),
        }
    }
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        self.fill(limit + 1).await?;
        let rows: Vec<Vec<Option<String>>> = self.take(limit);

        Ok(Batch {
            more: self.more(),
            rows,
        })
    }

    async fn release(mut self) {
        self.close().await;
    }
}

async fn open(params: &Connect, mode: TlsMode) -> Result<(Session, Connected), Error> {
    let host: &str = required(&params.host, "host")?;
    let port: u16 = params.port.unwrap_or(DEFAULT_PORT);
    let server_name: Option<String> = match &params.tls {
        Some(tls) if mode != TlsMode::Disable => {
            tls.server_name.clone().filter(|name| !name.is_empty())
        }
        _ => None,
    };
    let secure: Option<ClientConfig> = match mode {
        TlsMode::Disable => None,
        mode => Some(tls::config(mode, &params.tls)?),
    };
    let scheme: &str = if secure.is_some() { "https" } else { "http" };
    let resolved: Option<(String, SocketAddr)> = match server_name {
        Some(name) => Some((name, resolve(host, port).await?)),
        None => None,
    };
    let address: String = match &resolved {
        Some((name, _)) => name.clone(),
        None => host.to_string(),
    };
    let build: Build = Box::new(move || {
        let mut builder: ClientBuilder = Client::builder()
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_keepalive(KEEPALIVE_IDLE);
        if let Some(secure) = &secure {
            builder = builder.tls_backend_preconfigured(secure.clone());
        }
        if let Some((name, address)) = &resolved {
            builder = builder.resolve(name, *address);
        }

        builder.build().map_err(transport)
    });

    let mut session: Session = Session {
        authorization: authorization(params.user.as_deref(), params.password.as_deref()),
        client: Pool::new(build)?,
        cluster: String::new(),
        endpoint: endpoint(scheme, &address, port)?,
        flavor: Flavor::Elasticsearch,
        queries: Queries::default(),
        read_only: params.read_only,
        results: Arc::default(),
    };
    let info: Value = session.http().json(Method::GET, "/", None).await?;
    session.flavor = flavor(&info);
    session.cluster = info["cluster_name"]
        .as_str()
        .unwrap_or("cluster")
        .to_string();
    let server: String = server(&info);
    log::info!("Connected to {} on {}", session.cluster, server);
    let database: String = session.cluster.clone();

    Ok((
        session,
        Connected {
            database,
            import_limit: Some(0),
            server,
        },
    ))
}

pub fn authorization(user: Option<&str>, password: Option<&str>) -> Option<String> {
    let user: &str = user.unwrap_or_default();
    let password: &str = password.unwrap_or_default();
    match (user.is_empty(), password.is_empty()) {
        (false, _) => Some(format!(
            "Basic {}",
            STANDARD.encode(format!("{}:{}", user, password))
        )),
        (true, false) => Some(format!("ApiKey {}", password)),
        (true, true) => None,
    }
}

pub fn flavor(info: &Value) -> Flavor {
    match info["version"]["distribution"].as_str() {
        Some("opensearch") => Flavor::Opensearch,
        _ => Flavor::Elasticsearch,
    }
}

pub fn server(info: &Value) -> String {
    let name: &str = match flavor(info) {
        Flavor::Elasticsearch => "Elasticsearch",
        Flavor::Opensearch => "OpenSearch",
    };

    format!(
        "{} {}",
        name,
        info["version"]["number"].as_str().unwrap_or("unknown")
    )
}

pub fn reads(statement: &str) -> bool {
    match console::parse(statement) {
        Ok(request) => console::reads(&request),
        Err(_) => false,
    }
}

pub fn running(tasks: &Value, query_id: &str) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    for (node, entry) in tasks["nodes"].as_object().into_iter().flatten() {
        for (id, task) in entry["tasks"].as_object().into_iter().flatten() {
            let tagged: bool = task["headers"][OPAQUE_ID] == query_id;
            if tagged && task["cancellable"] == true {
                let number: String = id.rsplit(':').next().unwrap_or(id).to_string();
                found.push((node.clone(), number));
            }
        }
    }

    found
}

pub fn segment(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            byte => format!("%{:02X}", byte),
        })
        .collect()
}

fn cursor_path(path: &str) -> String {
    let base: &str = path.split('?').next().unwrap_or(path);

    base.trim_end_matches('/').to_string()
}

fn names(listed: &Value, key: &str) -> Vec<String> {
    listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item[key].as_str())
        .filter(|name| !name.starts_with('.'))
        .map(str::to_string)
        .collect()
}

fn endpoint(scheme: &str, host: &str, port: u16) -> Result<Url, Error> {
    let host: String = if host.contains(':') && !host.starts_with('[') {
        format!("[{}]", host)
    } else {
        host.to_string()
    };

    Url::parse(&format!("{}://{}:{}/", scheme, host, port))
        .map_err(|err| format!("Invalid host {}: {}", host, err).into())
}

async fn resolve(host: &str, port: u16) -> Result<SocketAddr, Error> {
    let mut addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|err| format!("Could not resolve {}: {}", host, err))?;

    addresses
        .next()
        .ok_or_else(|| format!("Could not resolve {}", host).into())
}
