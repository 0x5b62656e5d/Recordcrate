pub mod changes;
pub mod clickhouse;
pub mod d1;
pub mod duckdb;
pub mod dynamodb;
pub mod elasticsearch;
pub mod graph;
pub mod import;
pub mod mongodb;
pub mod mssql;
pub mod mysql;
pub mod oracle;
pub mod plan;
pub mod postgres;
pub mod queries;
pub mod reconnect;
pub mod redis;
pub mod results;
pub mod sqlite;
pub mod structure;
pub mod tls;
pub mod turso;

use crate::Error;
use crate::engines::graph::Diagram;
use crate::engines::import::{Imported, Partial};
use crate::engines::plan::Explanation;
use crate::engines::reconnect::{LOST_CHANGE, LOST_SESSION};
use crate::engines::results::CLOSED;
use crate::engines::structure::{Altered, Definition};
use crate::params::{
    Alter, Apply, Browse, Cancel, CloseResult, Connect, EndSession, Execute, Explain, Fetch, Graph,
    Import, Objects, Schemas, Sort, Source, Structure, Tls,
};
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;

pub const KINDS: [&str; 7] = [
    "table",
    "view",
    "materialized_view",
    "function",
    "procedure",
    "sequence",
    "type",
];
pub const MAX_LIMIT: u32 = 100_000;
pub const MAX_PAGE: u32 = 10_000;
pub const READ_ONLY: &str = "This connection is read-only";

type Attempt<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

pub enum Session {
    Clickhouse(clickhouse::Session),
    D1(d1::Session),
    Duckdb(duckdb::Session),
    Dynamodb(dynamodb::Session),
    Elasticsearch(elasticsearch::Session),
    Mongodb(mongodb::Session),
    Mssql(mssql::Session),
    Mysql(mysql::Session),
    Oracle(oracle::Session),
    Postgres(postgres::Session),
    Redis(redis::Session),
    Sqlite(sqlite::Session),
    Turso(turso::Session),
}

#[derive(Clone, Copy)]
pub enum Effect<'a> {
    Read,
    Session(&'a str),
    Statement(&'a str),
    Write,
}

#[derive(Clone, Copy, PartialEq)]
pub enum TlsMode {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

#[derive(Serialize)]
pub struct Connected {
    pub database: String,
    pub import_limit: Option<u64>,
    pub server: String,
}

#[derive(Serialize)]
pub struct Named {
    pub name: String,
}

#[derive(Serialize)]
pub struct Object {
    pub kind: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Serialize)]
pub struct Script {
    pub ddl: String,
}

#[derive(Serialize)]
pub struct Column {
    #[serde(flatten)]
    pub editing: Option<Editing>,
    pub kind: String,
    pub name: String,
    pub r#type: String,
}

#[derive(Serialize)]
pub struct Editing {
    pub default: Option<String>,
    pub nullable: bool,
    pub references: Option<Reference>,
    pub values: Option<Vec<String>>,
}

#[derive(Serialize)]
pub struct Reference {
    pub column: String,
    pub schema: Option<String>,
    pub table: String,
}

#[derive(Serialize)]
pub struct Total {
    pub count: i64,
    pub exact: bool,
}

#[derive(Serialize)]
pub struct Page {
    pub columns: Vec<Column>,
    pub next_page: Option<String>,
    pub primary_key: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub total: Option<Total>,
}

#[derive(Serialize)]
pub struct Applied {
    pub affected: Option<u64>,
    pub statements: Vec<String>,
}

#[derive(Serialize)]
pub struct Outcome {
    pub affected: Option<u64>,
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Option<String>>>,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct Executed {
    pub more: bool,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Serialize)]
pub struct Batch {
    pub more: bool,
    pub rows: Vec<Vec<Option<String>>>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        match params.engine.as_str() {
            "clickhouse" => {
                let (session, connected) = clickhouse::Session::connect(params).await?;

                Ok((Session::Clickhouse(session), connected))
            }
            "d1" => {
                let (session, connected) = d1::Session::connect(params).await?;

                Ok((Session::D1(session), connected))
            }
            "duckdb" => {
                let (session, connected) = duckdb::Session::connect(params).await?;

                Ok((Session::Duckdb(session), connected))
            }
            "dynamodb" => {
                let (session, connected) = dynamodb::Session::connect(params).await?;

                Ok((Session::Dynamodb(session), connected))
            }
            "elasticsearch" | "opensearch" => {
                let (session, connected) = elasticsearch::Session::connect(params).await?;

                Ok((Session::Elasticsearch(session), connected))
            }
            "mongodb" => {
                let (session, connected) = mongodb::Session::connect(params)
                    .await
                    .map_err(mongodb::clean)?;

                Ok((Session::Mongodb(session), connected))
            }
            "mssql" => {
                let (session, connected) = mssql::Session::connect(params).await?;

                Ok((Session::Mssql(session), connected))
            }
            "mysql" | "mariadb" | "tidb" => {
                let (session, connected) = mysql::Session::connect(params).await?;

                Ok((Session::Mysql(session), connected))
            }
            "oracle" => {
                let (session, connected) = oracle::Session::connect(params).await?;

                Ok((Session::Oracle(session), connected))
            }
            "postgres" | "cockroachdb" | "yugabytedb" => {
                let (session, connected) = postgres::Session::connect(params).await?;

                Ok((Session::Postgres(session), connected))
            }
            "redis" => {
                let (session, connected) = redis::Session::connect(params)
                    .await
                    .map_err(redis::clean)?;

                Ok((Session::Redis(session), connected))
            }
            "sqlite" => {
                let (session, connected) = sqlite::Session::connect(params).await?;

                Ok((Session::Sqlite(session), connected))
            }
            "turso" => {
                let (session, connected) = turso::Session::connect(params).await?;

                Ok((Session::Turso(session), connected))
            }
            engine => Err(format!("Unknown engine: {}", engine).into()),
        }
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        self.guarded(None, Effect::Read, move || {
            Box::pin(async move {
                match self {
                    Session::Clickhouse(session) => session.databases().await,
                    Session::D1(session) => session.databases().await,
                    Session::Duckdb(session) => session.databases().await,
                    Session::Dynamodb(session) => Ok(session.databases()),
                    Session::Elasticsearch(session) => Ok(session.databases()),
                    Session::Mongodb(session) => session.databases().await.map_err(mongodb::clean),
                    Session::Mssql(session) => session.databases().await,
                    Session::Mysql(session) => session.databases().await,
                    Session::Oracle(session) => Ok(session.databases()),
                    Session::Postgres(session) => session.databases().await,
                    Session::Redis(session) => session.databases().await.map_err(redis::clean),
                    Session::Sqlite(session) => Ok(session.databases()),
                    Session::Turso(session) => Ok(session.databases()),
                }
            })
        })
        .await
    }

    pub async fn schemas(&self, params: Schemas) -> Result<Vec<Named>, Error> {
        let request: &Schemas = &params;
        self.guarded(Some(&params.database), Effect::Read, move || {
            Box::pin(async move {
                let params: Schemas = request.clone();

                match self {
                    Session::Clickhouse(_) => Err("ClickHouse has no schemas".into()),
                    Session::D1(_) => Err("Cloudflare D1 has no schemas".into()),
                    Session::Duckdb(session) => session.schemas(&params.database).await,
                    Session::Dynamodb(_) => Err("DynamoDB has no schemas".into()),
                    Session::Elasticsearch(_) => Err("Elasticsearch has no schemas".into()),
                    Session::Mongodb(_) => Err("MongoDB has no schemas".into()),
                    Session::Mssql(session) => session.schemas(&params.database).await,
                    Session::Mysql(_) => Err("MySQL has no schemas".into()),
                    Session::Oracle(session) => session.schemas().await,
                    Session::Postgres(session) => session.schemas(&params.database).await,
                    Session::Redis(_) => Err("Redis has no schemas".into()),
                    Session::Sqlite(_) => Err("SQLite has no schemas".into()),
                    Session::Turso(_) => Err("Turso has no schemas".into()),
                }
            })
        })
        .await
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let request: &Objects = &params;
        let mut objects: Vec<Object> = self
            .guarded(Some(&params.database), Effect::Read, move || {
                Box::pin(async move {
                    let params: Objects = request.clone();

                    match self {
                        Session::Clickhouse(session) => session.objects(params).await,
                        Session::D1(session) => session.objects(&params.database).await,
                        Session::Duckdb(session) => session.objects(params).await,
                        Session::Dynamodb(session) => session.objects().await,
                        Session::Elasticsearch(session) => session.objects().await,
                        Session::Mongodb(session) => session
                            .objects(&params.database)
                            .await
                            .map_err(mongodb::clean),
                        Session::Mssql(session) => session.objects(params).await,
                        Session::Mysql(session) => session.objects(params).await,
                        Session::Oracle(session) => session.objects(params).await,
                        Session::Postgres(session) => session.objects(params).await,
                        Session::Redis(_) => Ok(Vec::new()),
                        Session::Sqlite(session) => session.objects().await,
                        Session::Turso(session) => session.objects(&params.database).await,
                    }
                })
            })
            .await?;
        objects.sort_by_key(|object| rank(&object.kind));

        Ok(objects)
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        if params.limit == 0 || params.limit > MAX_PAGE {
            return Err(format!("limit must be between 1 and {}", MAX_PAGE).into());
        }

        let request: &Browse = &params;
        self.guarded(Some(&params.database), Effect::Read, move || {
            Box::pin(async move {
                let params: Browse = request.clone();

                match self {
                    Session::Clickhouse(session) => session.browse(params).await,
                    Session::D1(session) => session.browse(params).await,
                    Session::Duckdb(session) => session.browse(params).await,
                    Session::Dynamodb(session) => session.browse(params).await,
                    Session::Elasticsearch(session) => session.browse(params).await,
                    Session::Mongodb(session) => {
                        session.browse(params).await.map_err(mongodb::clean)
                    }
                    Session::Mssql(session) => session.browse(params).await,
                    Session::Mysql(session) => session.browse(params).await,
                    Session::Oracle(session) => session.browse(params).await,
                    Session::Postgres(session) => session.browse(params).await,
                    Session::Redis(session) => session.browse(params).await.map_err(redis::clean),
                    Session::Sqlite(session) => session.browse(params).await,
                    Session::Turso(session) => session.browse(params).await,
                }
            })
        })
        .await
    }

    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        let effect: Effect<'_> = if params.preview {
            Effect::Read
        } else {
            Effect::Write
        };

        let request: &Apply = &params;
        self.guarded(Some(&params.database), effect, move || {
            Box::pin(async move {
                let params: Apply = request.clone();

                match self {
                    Session::Clickhouse(_) => Err("ClickHouse row editing isn't supported".into()),
                    Session::D1(session) => session.apply(params).await,
                    Session::Duckdb(session) => session.apply(params).await,
                    Session::Dynamodb(session) => session.apply(params).await,
                    Session::Elasticsearch(session) => session.apply(params).await,
                    Session::Mongodb(session) => {
                        session.apply(params).await.map_err(mongodb::clean)
                    }
                    Session::Mssql(session) => session.apply(params).await,
                    Session::Mysql(session) => session.apply(params).await,
                    Session::Oracle(session) => session.apply(params).await,
                    Session::Postgres(session) => session.apply(params).await,
                    Session::Redis(_) => Err("Redis key editing isn't supported yet".into()),
                    Session::Sqlite(session) => session.apply(params).await,
                    Session::Turso(session) => session.apply(params).await,
                }
            })
        })
        .await
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        let request: &Structure = &params;
        self.guarded(Some(&params.database), Effect::Read, move || {
            Box::pin(async move {
                let params: Structure = request.clone();

                match self {
                    Session::Clickhouse(session) => session.structure(params).await,
                    Session::D1(session) => session.structure(params).await,
                    Session::Duckdb(session) => session.structure(params).await,
                    Session::Dynamodb(session) => session.structure(params).await,
                    Session::Elasticsearch(session) => session.structure(params).await,
                    Session::Mongodb(session) => {
                        session.structure(params).await.map_err(mongodb::clean)
                    }
                    Session::Mssql(session) => session.structure(params).await,
                    Session::Mysql(session) => session.structure(params).await,
                    Session::Oracle(session) => session.structure(params).await,
                    Session::Postgres(session) => session.structure(params).await,
                    Session::Redis(_) => Err("Redis keys have no table structure".into()),
                    Session::Sqlite(session) => session.structure(params).await,
                    Session::Turso(session) => session.structure(params).await,
                }
            })
        })
        .await
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        let effect: Effect<'_> = if params.preview {
            Effect::Read
        } else {
            Effect::Write
        };

        let request: &Alter = &params;
        self.guarded(Some(&params.database), effect, move || {
            Box::pin(async move {
                let params: Alter = request.clone();

                match self {
                    Session::Clickhouse(session) => session.alter(params).await,
                    Session::D1(session) => session.alter(params).await,
                    Session::Duckdb(session) => session.alter(params).await,
                    Session::Dynamodb(session) => session.alter(params).await,
                    Session::Elasticsearch(session) => session.alter(params).await,
                    Session::Mongodb(session) => {
                        session.alter(params).await.map_err(mongodb::clean)
                    }
                    Session::Mssql(session) => session.alter(params).await,
                    Session::Mysql(session) => session.alter(params).await,
                    Session::Oracle(session) => session.alter(params).await,
                    Session::Postgres(session) => session.alter(params).await,
                    Session::Redis(_) => Err("Redis keys have no table structure".into()),
                    Session::Sqlite(session) => session.alter(params).await,
                    Session::Turso(session) => session.alter(params).await,
                }
            })
        })
        .await
    }

    pub async fn definition(&self, params: Source) -> Result<Script, Error> {
        if !KINDS.contains(&params.kind.as_str()) {
            return Err(format!("Unknown kind: {}", params.kind).into());
        }
        if params.kind == "table" {
            let structure: Structure = Structure {
                database: params.database,
                object: Some(params.object),
                schema: params.schema,
            };
            let ddl: String = self.structure(structure).await?.ddl;

            return Ok(Script { ddl });
        }

        let params: &Source = &params;
        let ddl: String = self
            .guarded(Some(&params.database), Effect::Read, move || {
                Box::pin(async move {
                    match self {
                        Session::Clickhouse(session) => session.definition(params).await,
                        Session::D1(session) => session.definition(params).await,
                        Session::Duckdb(session) => session.definition(params).await,
                        Session::Dynamodb(_) => Err(unrenderable("Amazon DynamoDB", &params.kind)),
                        Session::Elasticsearch(session) => session.definition(params).await,
                        Session::Mongodb(session) => {
                            session.definition(params).await.map_err(mongodb::clean)
                        }
                        Session::Mssql(session) => session.definition(params).await,
                        Session::Mysql(session) => session.definition(params).await,
                        Session::Oracle(session) => session.definition(params).await,
                        Session::Postgres(session) => session.definition(params).await,
                        Session::Redis(_) => Err(unrenderable("Redis", &params.kind)),
                        Session::Sqlite(session) => session.definition(params).await,
                        Session::Turso(session) => session.definition(params).await,
                    }
                })
            })
            .await?;

        Ok(Script { ddl })
    }

    pub async fn graph(&self, params: Graph) -> Result<Diagram, Error> {
        let request: &Graph = &params;
        self.guarded(Some(&params.database), Effect::Read, move || {
            Box::pin(async move {
                let params: Graph = request.clone();

                match self {
                    Session::Clickhouse(_) => Err("ClickHouse has no relationship graph".into()),
                    Session::D1(session) => session.graph(&params.database).await,
                    Session::Duckdb(session) => session.graph(params).await,
                    Session::Dynamodb(_) => Err("DynamoDB has no relationship graph".into()),
                    Session::Elasticsearch(_) => {
                        Err("Elasticsearch has no relationship graph".into())
                    }
                    Session::Mongodb(_) => Err("MongoDB has no relationship graph".into()),
                    Session::Mssql(session) => session.graph(params).await,
                    Session::Mysql(session) => session.graph(params).await,
                    Session::Oracle(session) => session.graph(params).await,
                    Session::Postgres(session) => session.graph(params).await,
                    Session::Redis(_) => Err("Redis has no relationship graph".into()),
                    Session::Sqlite(session) => session.graph().await,
                    Session::Turso(session) => session.graph(&params.database).await,
                }
            })
        })
        .await
    }

    pub async fn execute(&self, params: Execute) -> Result<Executed, Error> {
        if params.limit == 0 || params.limit > MAX_LIMIT {
            return Err(format!("limit must be between 1 and {}", MAX_LIMIT).into());
        }
        self.release_session(params.session.as_deref()).await;
        let effect: Effect<'_> = match self.session(&params.session) {
            Some(session) => Effect::Session(session),
            None => Effect::Statement(&params.statement),
        };

        let request: &Execute = &params;
        let outcome: Outcome = self
            .guarded(Some(&params.database), effect, move || {
                Box::pin(async move {
                    let params: Execute = request.clone();

                    match self {
                        Session::Clickhouse(session) => session.execute(params).await,
                        Session::D1(session) => session.execute(params).await,
                        Session::Duckdb(session) => session.execute(params).await,
                        Session::Dynamodb(session) => session.execute(params).await,
                        Session::Elasticsearch(session) => session.execute(params).await,
                        Session::Mongodb(session) => session.execute(params).await,
                        Session::Mssql(session) => session.execute(params).await,
                        Session::Mysql(session) => session.execute(params).await,
                        Session::Oracle(session) => session.execute(params).await,
                        Session::Postgres(session) => session.execute(params).await,
                        Session::Redis(session) => {
                            session.execute(params).await.map_err(redis::clean)
                        }
                        Session::Sqlite(session) => session.execute(params).await,
                        Session::Turso(session) => session.execute(params).await,
                    }
                })
            })
            .await?;

        Ok(Executed {
            more: self.holds(&params.query_id),
            outcome,
        })
    }

    // A kept result is server-side state, so a lost connection closes it instead of retrying.
    pub async fn fetch(&self, params: Fetch) -> Result<Batch, Error> {
        if params.limit == 0 || params.limit > MAX_LIMIT {
            return Err(format!("limit must be between 1 and {}", MAX_LIMIT).into());
        }

        let id: &str = &params.query_id;
        let limit: usize = params.limit as usize;
        let keeper: Option<String> = self.keeper(id);
        let batch: Result<Batch, Error> = match self {
            Session::Clickhouse(session) => session.results.fetch(id, limit).await,
            Session::Duckdb(session) => session.results.fetch(id, limit).await,
            Session::Dynamodb(session) => session.results.fetch(id, limit).await,
            Session::Elasticsearch(session) => session.results.fetch(id, limit).await,
            Session::Mongodb(session) => session.results.fetch(id, limit).await,
            Session::Mssql(session) => session.results.fetch(id, limit).await,
            Session::Mysql(session) => session.results.fetch(id, limit).await,
            Session::Oracle(session) => session.results.fetch(id, limit).await,
            Session::Postgres(session) => session.results.fetch(id, limit).await,
            Session::Sqlite(session) => session.results.fetch(id, limit).await,
            Session::D1(_) | Session::Redis(_) | Session::Turso(_) => Err(CLOSED.into()),
        };
        let err: Error = match batch {
            Err(err) if reconnect::is_lost(&err) => err,
            batch => return batch,
        };
        log::info!(
            "The connection to the server was lost during a fetch: {}",
            err
        );

        let dropped: bool = match keeper {
            Some(keeper) => self.drop_links(&keeper).await,
            None => false,
        };
        if dropped {
            return Err(LOST_SESSION.into());
        }

        Err(CLOSED.into())
    }

    pub async fn close_result(&self, params: CloseResult) {
        let id: &str = &params.query_id;
        match self {
            Session::Clickhouse(session) => session.results.release(id).await,
            Session::Duckdb(session) => session.results.release(id).await,
            Session::Dynamodb(session) => session.results.release(id).await,
            Session::Elasticsearch(session) => session.results.release(id).await,
            Session::Mongodb(session) => session.results.release(id).await,
            Session::Mssql(session) => {
                session.results.release(id).await;
                session.forget_broken().await;
            }
            Session::Mysql(session) => session.results.release(id).await,
            Session::Oracle(session) => session.results.release(id).await,
            Session::Postgres(session) => session.results.release(id).await,
            Session::Sqlite(session) => session.results.release(id).await,
            Session::D1(_) | Session::Redis(_) | Session::Turso(_) => {}
        }
    }

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        if !matches!(self, Session::Mongodb(_)) {
            plan::check(&params.statement)?;
        }
        self.release_session(params.session.as_deref()).await;
        let effect: Effect<'_> = match (self.session(&params.session), params.analyze) {
            (Some(session), _) => Effect::Session(session),
            (None, true) => Effect::Statement(&params.statement),
            (None, false) => Effect::Read,
        };

        let request: &Explain = &params;
        self.guarded(Some(&params.database), effect, move || {
            Box::pin(async move {
                let params: Explain = request.clone();

                match self {
                    Session::Clickhouse(session) => session.explain(params).await,
                    Session::D1(session) => session.explain(params).await,
                    Session::Duckdb(session) => session.explain(params).await,
                    Session::Dynamodb(_) => Err("DynamoDB can't explain statements".into()),
                    Session::Elasticsearch(_) => Err("Elasticsearch can't explain requests".into()),
                    Session::Mongodb(session) => session.explain(params).await,
                    Session::Mssql(session) => session.explain(params).await,
                    Session::Mysql(session) => session.explain(params).await,
                    Session::Oracle(session) => session.explain(params).await,
                    Session::Postgres(session) => session.explain(params).await,
                    Session::Redis(_) => Err("Redis can't explain commands".into()),
                    Session::Sqlite(session) => session.explain(params).await,
                    Session::Turso(session) => session.explain(params).await,
                }
            })
        })
        .await
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        import::check(&params)?;
        let shares: bool = matches!(
            self,
            Session::Duckdb(_)
                | Session::Mssql(_)
                | Session::Mysql(_)
                | Session::Oracle(_)
                | Session::Postgres(_)
                | Session::Sqlite(_)
        );
        if params.transaction.is_some() && !shares {
            return Err("This database can't keep a transaction open between imports".into());
        }

        let request: &Import = &params;
        let outcome: Result<Imported, Error> = self
            .guarded(Some(&params.database), Effect::Write, move || {
                Box::pin(async move {
                    let params: Import = request.clone();

                    match self {
                        Session::Clickhouse(session) => session.import(params).await,
                        Session::D1(session) => session.import(params).await,
                        Session::Duckdb(session) => session.import(params).await,
                        Session::Dynamodb(session) => session.import(params).await,
                        Session::Elasticsearch(session) => session.import(params).await,
                        Session::Mongodb(session) => {
                            session.import(params).await.map_err(mongodb::clean)
                        }
                        Session::Mssql(session) => session.import(params).await,
                        Session::Mysql(session) => session.import(params).await,
                        Session::Oracle(session) => session.import(params).await,
                        Session::Postgres(session) => session.import(params).await,
                        Session::Redis(_) => Err("Redis can't import rows".into()),
                        Session::Sqlite(session) => session.import(params).await,
                        Session::Turso(session) => session.import(params).await,
                    }
                })
            })
            .await;

        outcome.or_else(|err| {
            let partial: Box<Partial> = err.downcast::<Partial>()?;

            Ok(Imported {
                error: Some(partial.message),
                inserted: partial.inserted,
            })
        })
    }

    pub async fn cancel(&self, params: Cancel) -> Result<(), Error> {
        let outcome: Result<(), Error> = match self {
            Session::Clickhouse(session) => session.cancel(&params.query_id).await,
            Session::D1(_) => Err("Cloudflare D1 can't cancel queries".into()),
            Session::Duckdb(session) => {
                session.cancel(&params.query_id);

                Ok(())
            }
            Session::Dynamodb(session) => session.cancel(&params.query_id).await,
            Session::Elasticsearch(session) => session.cancel(&params.query_id).await,
            Session::Mongodb(session) => session.cancel(&params.query_id).await,
            Session::Mssql(session) => session.cancel(&params.query_id).await,
            Session::Mysql(session) => session.cancel(&params.query_id).await,
            Session::Oracle(session) => session.cancel(&params.query_id).await,
            Session::Postgres(session) => session.cancel(&params.query_id).await,
            Session::Redis(_) => Err("Redis can't cancel commands".into()),
            Session::Sqlite(session) => {
                session.cancel(&params.query_id);

                Ok(())
            }
            Session::Turso(_) => Err("Turso can't cancel queries".into()),
        };
        self.close_result(CloseResult {
            query_id: params.query_id,
        })
        .await;

        outcome
    }

    pub async fn end_session(&self, params: EndSession) {
        self.release_session(Some(&params.session)).await;
        match self {
            Session::Mysql(session) => session.end_session(&params.session).await,
            Session::Oracle(session) => {
                session.end_session(&params.session).await;
            }
            Session::Postgres(session) => session.end_session(&params.session).await,
            Session::Clickhouse(session) => session.end_session(&params.session).await,
            Session::Duckdb(session) => session.end_session(&params.session).await,
            Session::Mssql(session) => session.end_session(&params.session).await,
            Session::Turso(session) => session.end_session(&params.session).await,
            Session::D1(_)
            | Session::Dynamodb(_)
            | Session::Elasticsearch(_)
            | Session::Mongodb(_)
            | Session::Redis(_)
            | Session::Sqlite(_) => {}
        }
    }

    async fn release_session(&self, name: Option<&str>) {
        match self {
            Session::Clickhouse(session) => session.results.release_session(name).await,
            Session::Duckdb(session) => session.results.release_session(name).await,
            Session::Dynamodb(session) => session.results.release_session(name).await,
            Session::Elasticsearch(session) => session.results.release_session(name).await,
            Session::Mongodb(session) => session.results.release_session(name).await,
            Session::Mssql(session) => {
                session.results.release_session(name).await;
                session.forget_broken().await;
            }
            Session::Mysql(session) => session.results.release_session(name).await,
            Session::Oracle(session) => session.results.release_session(name).await,
            Session::Postgres(session) => session.results.release_session(name).await,
            Session::Sqlite(session) => session.results.release_session(name).await,
            Session::D1(_) | Session::Redis(_) | Session::Turso(_) => {}
        }
    }

    fn holds(&self, id: &str) -> bool {
        match self {
            Session::Clickhouse(session) => session.results.holds(id),
            Session::Duckdb(session) => session.results.holds(id),
            Session::Dynamodb(session) => session.results.holds(id),
            Session::Elasticsearch(session) => session.results.holds(id),
            Session::Mongodb(session) => session.results.holds(id),
            Session::Mssql(session) => session.results.holds(id),
            Session::Mysql(session) => session.results.holds(id),
            Session::Oracle(session) => session.results.holds(id),
            Session::Postgres(session) => session.results.holds(id),
            Session::Sqlite(session) => session.results.holds(id),
            Session::D1(_) | Session::Redis(_) | Session::Turso(_) => false,
        }
    }

    async fn drop_links(&self, session: &str) -> bool {
        match self {
            Session::Mssql(engine) => engine.end_session(session).await,
            Session::Mysql(engine) => engine.end_session(session).await,
            Session::Oracle(engine) => {
                engine.end_session(session).await;
            }
            Session::Postgres(engine) => engine.end_session(session).await,
            Session::Clickhouse(_)
            | Session::D1(_)
            | Session::Duckdb(_)
            | Session::Dynamodb(_)
            | Session::Elasticsearch(_)
            | Session::Mongodb(_)
            | Session::Redis(_)
            | Session::Sqlite(_)
            | Session::Turso(_) => return false,
        }

        true
    }

    fn keeper(&self, id: &str) -> Option<String> {
        match self {
            Session::Clickhouse(session) => session.results.session(id),
            Session::Duckdb(session) => session.results.session(id),
            Session::Dynamodb(session) => session.results.session(id),
            Session::Elasticsearch(session) => session.results.session(id),
            Session::Mongodb(session) => session.results.session(id),
            Session::Mssql(session) => session.results.session(id),
            Session::Mysql(session) => session.results.session(id),
            Session::Oracle(session) => session.results.session(id),
            Session::Postgres(session) => session.results.session(id),
            Session::Sqlite(session) => session.results.session(id),
            Session::D1(_) | Session::Redis(_) | Session::Turso(_) => None,
        }
    }

    async fn guarded<'a, T>(
        &self,
        database: Option<&str>,
        effect: Effect<'_>,
        run: impl Fn() -> Attempt<'a, T>,
    ) -> Result<T, Error> {
        let err: Error = match run().await {
            Err(err) if reconnect::is_lost(&err) => err,
            outcome => return outcome,
        };
        log::info!("The connection to the server was lost: {}", err);

        if let Effect::Session(session) = effect {
            if !reconnect::was_sent(&err) {
                log::info!("Retrying once, since the request never reached the server");

                return run().await.map_err(reconnect::plain);
            }

            return match self.reconnect(database, Some(session)).await {
                Ok(()) => Err(LOST_SESSION.into()),
                Err(failed) => Err(format!(
                    "The connection to the server was lost and couldn't be reopened: {}",
                    failed
                )
                .into()),
            };
        }

        let reconnected: Result<(), Error> = self.reconnect(database, None).await;
        let safe: bool = match effect {
            Effect::Read => true,
            Effect::Statement(statement) => self.reads(statement).await,
            Effect::Session(_) | Effect::Write => !reconnect::was_sent(&err),
        };
        match (safe, reconnected) {
            (true, Ok(())) => {
                log::info!("Retrying once on the new connection");

                run().await.map_err(reconnect::plain)
            }
            (true, Err(failed)) => Err(failed),
            (false, Ok(())) => Err(LOST_CHANGE.into()),
            (false, Err(failed)) => Err(format!(
                "The connection to the server was lost and couldn't be reopened ({}); the change may or may not have been saved.",
                failed
            )
            .into()),
        }
    }

    async fn reconnect(&self, database: Option<&str>, session: Option<&str>) -> Result<(), Error> {
        match self {
            Session::Clickhouse(engine) => {
                engine.reconnect(session).await;

                Ok(())
            }
            Session::Mssql(engine) => engine.reconnect(database, session).await,
            Session::Mysql(engine) => engine.reconnect(database, session).await,
            Session::Oracle(engine) => engine.reconnect(session).await,
            Session::Postgres(engine) => engine.reconnect(database, session).await,
            Session::Redis(engine) => {
                engine.reconnect(database).await;

                Ok(())
            }
            Session::Turso(engine) => {
                engine.reconnect(session).await;

                Ok(())
            }
            Session::D1(_)
            | Session::Duckdb(_)
            | Session::Dynamodb(_)
            | Session::Elasticsearch(_)
            | Session::Mongodb(_)
            | Session::Sqlite(_) => Ok(()),
        }
    }

    async fn reads(&self, statement: &str) -> bool {
        match self {
            Session::Elasticsearch(_) => elasticsearch::reads(statement),
            Session::Mongodb(_) => mongodb::reads(statement),
            Session::Redis(engine) => engine.reads(statement).await,
            Session::Clickhouse(_)
            | Session::D1(_)
            | Session::Duckdb(_)
            | Session::Dynamodb(_)
            | Session::Mssql(_)
            | Session::Mysql(_)
            | Session::Oracle(_)
            | Session::Postgres(_)
            | Session::Sqlite(_)
            | Session::Turso(_) => reconnect::reads_only(statement),
        }
    }

    fn session<'a>(&self, session: &'a Option<String>) -> Option<&'a str> {
        match self {
            Session::Clickhouse(_)
            | Session::Duckdb(_)
            | Session::Mssql(_)
            | Session::Mysql(_)
            | Session::Oracle(_)
            | Session::Postgres(_)
            | Session::Turso(_) => session.as_deref(),
            Session::D1(_)
            | Session::Dynamodb(_)
            | Session::Elasticsearch(_)
            | Session::Mongodb(_)
            | Session::Redis(_)
            | Session::Sqlite(_) => None,
        }
    }
}

pub fn rank(kind: &str) -> usize {
    KINDS
        .iter()
        .position(|known| *known == kind)
        .unwrap_or(KINDS.len())
}

pub fn unrenderable(engine: &str, kind: &str) -> Error {
    format!("{} has no {} to show", engine, kind.replace('_', " ")).into()
}

pub fn tls_mode(tls: &Option<Tls>) -> Result<TlsMode, Error> {
    let mode: &str = match tls {
        Some(tls) => tls.mode.as_str(),
        None => return Ok(TlsMode::Disable),
    };

    match mode {
        "disable" => Ok(TlsMode::Disable),
        "prefer" => Ok(TlsMode::Prefer),
        "require" => Ok(TlsMode::Require),
        "verify-ca" => Ok(TlsMode::VerifyCa),
        "verify-full" => Ok(TlsMode::VerifyFull),
        mode => Err(format!("Unknown TLS mode: {}", mode).into()),
    }
}

pub fn required<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str, Error> {
    match value.as_deref() {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(format!("Missing {}", name).into()),
    }
}

pub fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

pub fn string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub fn where_clause(filter: &Option<String>) -> String {
    match filter.as_deref().map(str::trim) {
        Some(filter) if !filter.is_empty() => format!(" WHERE ({}\n)", filter),
        _ => String::new(),
    }
}

pub fn order_by(
    sort: &Option<Vec<Sort>>,
    columns: &[Column],
    table: &str,
    quote: fn(&str) -> String,
) -> Result<String, Error> {
    let sort: &[Sort] = match sort {
        Some(sort) if !sort.is_empty() => sort,
        _ => return Ok(String::new()),
    };

    let mut terms: Vec<String> = Vec::new();
    for item in sort {
        if !columns.iter().any(|column| column.name == item.column) {
            return Err(format!("Unknown sort column: {}", item.column).into());
        }

        let direction: &str = if item.descending { "DESC" } else { "ASC" };
        terms.push(format!("{}.{} {}", table, quote(&item.column), direction));
    }

    Ok(format!(" ORDER BY {}", terms.join(", ")))
}

pub fn offset(page: &Option<String>) -> Result<i64, Error> {
    match page {
        Some(page) => page
            .parse::<i64>()
            .ok()
            .filter(|offset| *offset >= 0)
            .ok_or_else(|| format!("Invalid page: {}", page).into()),
        None => Ok(0),
    }
}

pub fn keyword(statement: &str) -> String {
    let mut rest: &str = statement;
    loop {
        rest = rest.trim_start();
        if let Some(comment) = rest.strip_prefix("--") {
            rest = comment.split_once('\n').map_or("", |(_, tail)| tail);

            continue;
        }
        if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, tail)| tail);

            continue;
        }

        break;
    }

    rest.chars()
        .take_while(|character| character.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase()
}

pub fn hex(bytes: &[u8]) -> String {
    let digits: String = bytes.iter().map(|byte| format!("{:02x}", byte)).collect();

    format!("\\x{}", digits)
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits: &str = text.strip_prefix("\\x")?;
    if !digits.len().is_multiple_of(2) || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }

    (0..digits.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&digits[index..index + 2], 16).ok())
        .collect()
}

pub fn transport(err: reqwest::Error) -> Error {
    let err: reqwest::Error = err.without_url();
    let mut message: String = err.to_string();
    let mut source: Option<&dyn std::error::Error> = std::error::Error::source(&err);
    while let Some(cause) = source {
        let text: String = cause.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }

    message.into()
}
