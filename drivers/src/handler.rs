use crate::Error;
use crate::engines::{
    Session, clickhouse, d1, duckdb, dynamodb, elasticsearch, mongodb, mssql, mysql, oracle,
    postgres, redis, sqlite, turso,
};
use crate::params::{
    self, Alter, Apply, Browse, Cancel, CloseResult, Connect, EndSession, Execute, Explain, Fetch,
    Graph, Import, Objects, Schemas, Source, Structure,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

const PROTOCOL_VERSION: u32 = 11;
const ELASTICSEARCH_FEATURES: [&str; 11] = [
    "browse",
    "sort",
    "execute",
    "fetch",
    "cancel",
    "apply",
    "structure",
    "alter",
    "copy_table",
    "definition",
    "import",
];

pub type State = Arc<Mutex<Option<Arc<Session>>>>;

pub async fn handle(
    state: State,
    method: String,
    params: Option<Value>,
) -> Option<Result<Value, Error>> {
    let result: Result<Value, Error> = match method.as_str() {
        "ping" => Ok(ping()),
        "describe" => Ok(describe()),
        "connect" => connect(&state, params).await,
        "databases" => databases(&state).await,
        "schemas" => schemas(&state, params).await,
        "objects" => objects(&state, params).await,
        "browse" => browse(&state, params).await,
        "apply" => apply(&state, params).await,
        "structure" => structure(&state, params).await,
        "alter" => alter(&state, params).await,
        "definition" => definition(&state, params).await,
        "graph" => graph(&state, params).await,
        "execute" => execute(&state, params).await,
        "fetch" => fetch(&state, params).await,
        "close_result" => close_result(&state, params).await,
        "explain" => explain(&state, params).await,
        "import" => import(&state, params).await,
        "cancel" => cancel(&state, params).await,
        "end_session" => end_session(&state, params).await,
        _ => return None,
    };

    Some(result)
}

fn ping() -> Value {
    json!({
        "name": "recordcrate-drivers",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
    })
}

fn describe() -> Value {
    json!({
        "engines": [
            {
                "id": "postgres",
                "name": "PostgreSQL",
                "category": "relational",
                "connection": "network",
                "default_port": postgres::DEFAULT_PORT,
                "tls": true,
                "schemas": true,
                "types": postgres::structure::BUILT_IN_TYPES,
                "dialect": "postgres",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                    "script_transaction",
                ],
            },
            {
                "id": "cockroachdb",
                "name": "CockroachDB",
                "category": "relational",
                "connection": "network",
                "default_port": postgres::COCKROACH_PORT,
                "tls": true,
                "schemas": true,
                "types": postgres::structure::BUILT_IN_TYPES,
                "dialect": "postgres",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                ],
            },
            {
                "id": "yugabytedb",
                "name": "YugabyteDB",
                "category": "relational",
                "connection": "network",
                "default_port": postgres::YUGABYTE_PORT,
                "tls": true,
                "schemas": true,
                "types": postgres::structure::BUILT_IN_TYPES,
                "dialect": "postgres",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                    "script_transaction",
                ],
            },
            {
                "id": "mysql",
                "name": "MySQL",
                "category": "relational",
                "connection": "network",
                "default_port": mysql::DEFAULT_PORT,
                "tls": true,
                "schemas": false,
                "types": mysql::structure::TYPES,
                "dialect": "mysql",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                ],
            },
            {
                "id": "mariadb",
                "name": "MariaDB",
                "category": "relational",
                "connection": "network",
                "default_port": mysql::DEFAULT_PORT,
                "tls": true,
                "schemas": false,
                "types": mysql::structure::TYPES,
                "dialect": "mysql",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                ],
            },
            {
                "id": "tidb",
                "name": "TiDB",
                "category": "relational",
                "connection": "network",
                "default_port": mysql::TIDB_PORT,
                "tls": true,
                "schemas": false,
                "types": mysql::structure::TYPES,
                "dialect": "mysql",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                ],
            },
            {
                "id": "sqlite",
                "name": "SQLite",
                "category": "relational",
                "connection": "file",
                "default_port": null,
                "tls": false,
                "schemas": false,
                "types": sqlite::structure::TYPES,
                "dialect": "sqlite",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "graph",
                    "explain",
                    "import",
                    "import_transaction",
                    "script_transaction",
                ],
            },
            {
                "id": "duckdb",
                "name": "DuckDB",
                "category": "analytical",
                "connection": "file",
                "default_port": null,
                "tls": false,
                "schemas": true,
                "types": duckdb::structure::TYPES,
                "dialect": "postgres",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                    "script_transaction",
                ],
            },
            {
                "id": "d1",
                "name": "Cloudflare D1",
                "category": "relational",
                "connection": "fields",
                "fields": [
                    {
                        "id": d1::ACCOUNT_ID,
                        "label": "Account ID",
                        "kind": "text",
                        "placeholder": "32-character ID from the dashboard",
                        "required": true,
                        "default": null,
                    },
                    {
                        "id": d1::API_TOKEN,
                        "label": "API Token",
                        "kind": "secret",
                        "placeholder": "Token with D1 Read or Edit permission",
                        "required": true,
                        "default": null,
                    },
                    {
                        "id": "database",
                        "label": "Database",
                        "kind": "text",
                        "placeholder": "The first database when empty",
                        "required": false,
                        "default": null,
                    },
                ],
                "default_port": null,
                "tls": false,
                "schemas": false,
                "types": sqlite::structure::TYPES,
                "dialect": "sqlite",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "graph",
                    "explain",
                    "import",
                ],
            },
            {
                "id": "turso",
                "name": "Turso",
                "category": "relational",
                "connection": "fields",
                "fields": [
                    {
                        "id": turso::URL,
                        "label": "URL",
                        "kind": "text",
                        "placeholder": "libsql://<db>-<org>.turso.io",
                        "required": true,
                        "default": null,
                    },
                    {
                        "id": turso::AUTH_TOKEN,
                        "label": "Auth Token",
                        "kind": "secret",
                        "placeholder": "Database token from turso db tokens create",
                        "required": true,
                        "default": null,
                    },
                ],
                "default_port": null,
                "tls": false,
                "schemas": false,
                "types": sqlite::structure::TYPES,
                "dialect": "sqlite",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "graph",
                    "explain",
                    "import",
                ],
            },
            {
                "id": "redis",
                "name": "Redis",
                "category": "key_value",
                "connection": "network",
                "default_port": redis::DEFAULT_PORT,
                "tls": true,
                "schemas": false,
                "types": [],
                "dialect": "redis",
                "features": ["browse", "execute", "keys"],
            },
            {
                "id": "clickhouse",
                "name": "ClickHouse",
                "category": "analytical",
                "connection": "network",
                "default_port": clickhouse::DEFAULT_PORT,
                "tls": true,
                "schemas": false,
                "types": clickhouse::TYPES,
                "dialect": "clickhouse",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "explain",
                    "import",
                ],
            },
            {
                "id": "mssql",
                "name": "Microsoft SQL Server",
                "category": "relational",
                "connection": "network",
                "default_port": mssql::DEFAULT_PORT,
                "tls": true,
                "schemas": true,
                "types": mssql::TYPES,
                "dialect": "tsql",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                    "script_transaction",
                ],
            },
            {
                "id": "oracle",
                "name": "Oracle Database",
                "category": "relational",
                "connection": "network",
                "default_port": oracle::DEFAULT_PORT,
                "tls": true,
                "schemas": true,
                "types": oracle::TYPES,
                "dialect": "oracle",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "sessions",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "comments",
                    "graph",
                    "explain",
                    "analyze",
                    "import",
                    "import_transaction",
                ],
            },
            {
                "id": "mongodb",
                "name": "MongoDB",
                "category": "document",
                "connection": "network",
                "default_port": mongodb::DEFAULT_PORT,
                "tls": true,
                "schemas": false,
                "types": mongodb::TYPES,
                "dialect": "mongo",
                "features": [
                    "browse",
                    "sort",
                    "execute",
                    "fetch",
                    "cancel",
                    "apply",
                    "structure",
                    "alter",
                    "rename_table",
                    "copy_table",
                    "definition",
                    "explain",
                    "analyze",
                    "import",
                ],
            },
            {
                "id": "elasticsearch",
                "name": "Elasticsearch",
                "category": "document",
                "connection": "network",
                "default_port": elasticsearch::DEFAULT_PORT,
                "tls": true,
                "schemas": false,
                "types": elasticsearch::ELASTICSEARCH_TYPES,
                "dialect": "console",
                "features": ELASTICSEARCH_FEATURES,
            },
            {
                "id": "opensearch",
                "name": "OpenSearch",
                "category": "document",
                "connection": "network",
                "default_port": elasticsearch::DEFAULT_PORT,
                "tls": true,
                "schemas": false,
                "types": elasticsearch::OPENSEARCH_TYPES,
                "dialect": "console",
                "features": ELASTICSEARCH_FEATURES,
            },
            {
                "id": "dynamodb",
                "name": "Amazon DynamoDB",
                "category": "key_value",
                "connection": "fields",
                "fields": [
                    {
                        "id": dynamodb::REGION,
                        "label": "Region",
                        "kind": "text",
                        "placeholder": "The profile's region when empty",
                        "required": false,
                        "default": dynamodb::DEFAULT_REGION,
                    },
                    {
                        "id": dynamodb::ENDPOINT,
                        "label": "Endpoint",
                        "kind": "text",
                        "placeholder": "AWS when empty, or a DynamoDB Local URL",
                        "required": false,
                        "default": null,
                    },
                    {
                        "id": dynamodb::PROFILE,
                        "label": "Profile",
                        "kind": "text",
                        "placeholder": "Default chain when empty; keys below win",
                        "required": false,
                        "default": null,
                    },
                    {
                        "id": dynamodb::ACCESS_KEY_ID,
                        "label": "Access Key ID",
                        "kind": "text",
                        "placeholder": "Overrides the profile when set",
                        "required": false,
                        "default": null,
                    },
                    {
                        "id": dynamodb::SECRET_ACCESS_KEY,
                        "label": "Secret Access Key",
                        "kind": "secret",
                        "placeholder": "Needed with the access key ID",
                        "required": false,
                        "default": null,
                    },
                ],
                "default_port": null,
                "tls": false,
                "schemas": false,
                "types": dynamodb::TYPES,
                "dialect": "partiql",
                "features": [
                    "browse",
                    "execute",
                    "fetch",
                    "cancel",
                    "apply",
                    "structure",
                    "alter",
                    "import",
                ],
            },
        ]
    })
}

async fn connect(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let params: Connect = params::parse(params)?;
    let (session, connected) = Session::connect(params).await?;
    *state.lock().await = Some(Arc::new(session));

    Ok(serde_json::to_value(connected)?)
}

async fn databases(state: &State) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;

    Ok(serde_json::to_value(session.databases().await?)?)
}

async fn schemas(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Schemas = params::parse(params)?;

    Ok(serde_json::to_value(session.schemas(params).await?)?)
}

async fn objects(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Objects = params::parse(params)?;

    Ok(serde_json::to_value(session.objects(params).await?)?)
}

async fn browse(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Browse = params::parse(params)?;

    Ok(serde_json::to_value(session.browse(params).await?)?)
}

async fn apply(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Apply = params::parse(params)?;

    Ok(serde_json::to_value(session.apply(params).await?)?)
}

async fn structure(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Structure = params::parse(params)?;

    Ok(serde_json::to_value(session.structure(params).await?)?)
}

async fn alter(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Alter = params::parse(params)?;

    Ok(serde_json::to_value(session.alter(params).await?)?)
}

async fn definition(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Source = params::parse(params)?;

    Ok(serde_json::to_value(session.definition(params).await?)?)
}

async fn graph(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Graph = params::parse(params)?;

    Ok(serde_json::to_value(session.graph(params).await?)?)
}

async fn execute(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Execute = params::parse(params)?;

    Ok(serde_json::to_value(session.execute(params).await?)?)
}

async fn fetch(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Fetch = params::parse(params)?;

    Ok(serde_json::to_value(session.fetch(params).await?)?)
}

async fn close_result(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: CloseResult = params::parse(params)?;
    session.close_result(params).await;

    Ok(json!({}))
}

async fn explain(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Explain = params::parse(params)?;

    Ok(serde_json::to_value(session.explain(params).await?)?)
}

async fn import(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Import = params::parse(params)?;

    Ok(serde_json::to_value(session.import(params).await?)?)
}

async fn cancel(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: Cancel = params::parse(params)?;
    session.cancel(params).await?;

    Ok(json!({}))
}

async fn end_session(state: &State, params: Option<Value>) -> Result<Value, Error> {
    let session: Arc<Session> = current(state).await?;
    let params: EndSession = params::parse(params)?;
    session.end_session(params).await;

    Ok(json!({}))
}

async fn current(state: &State) -> Result<Arc<Session>, Error> {
    state
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Not connected".into())
}
