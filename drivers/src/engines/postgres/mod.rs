pub mod tls;

use crate::Error;
use crate::engines::queries::Queries;
use crate::engines::{
    Column, Connected, Named, Object, Page, Total, offset, order_by, quote, required, tls_mode,
};
use crate::params::{Browse, Connect, Objects};
use std::collections::HashMap;
use std::error::Error as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio_postgres::{CancelToken, Client, Config, Row};
use tokio_postgres_rustls::MakeRustlsConnect;

const APPLICATION_NAME: &str = "Recordcrate";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_PORT: u16 = 5432;
const EXACT_COUNT_THRESHOLD: f32 = 1_000_000.0;

const DATABASES_SQL: &str =
    "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY datname";

const SCHEMAS_SQL: &str = "SELECT nspname FROM pg_namespace \
    WHERE left(nspname, 3) <> 'pg_' AND nspname <> 'information_schema' \
    ORDER BY nspname";

const OBJECTS_SQL: &str = "SELECT c.relname, \
    CASE WHEN c.relkind IN ('v', 'm') THEN 'view' ELSE 'table' END \
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'f', 'v', 'm') AND NOT c.relispartition \
    ORDER BY c.relname";

const RELATION_SQL: &str = "SELECT c.oid, c.relkind = 'v', c.reltuples \
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'p', 'f', 'v', 'm')";

const COLUMNS_SQL: &str = "SELECT a.attname, format_type(a.atttypid, a.atttypmod), \
    coalesce(b.typname, t.typname), coalesce(b.typcategory, t.typcategory)::text \
    FROM pg_attribute a \
    JOIN pg_type t ON t.oid = a.atttypid \
    LEFT JOIN pg_type b ON b.oid = nullif(t.typbasetype, 0) \
    WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped \
    ORDER BY a.attnum";

type Key = (String, Option<String>);

pub struct Session {
    pub config: Config,
    pub connector: MakeRustlsConnect,
    pub database: String,
    pub links: Mutex<HashMap<Key, Arc<Link>>>,
    pub queries: Queries<CancelToken>,
}

pub struct Link {
    pub client: Client,
    pub turn: Mutex<()>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode = tls_mode(&params.tls)?;
        let mut config: Config = Config::new();
        config
            .host(required(&params.host, "host")?)
            .port(params.port.unwrap_or(DEFAULT_PORT))
            .user(required(&params.user, "user")?)
            .ssl_mode(tls::ssl_mode(mode))
            .connect_timeout(CONNECT_TIMEOUT)
            .application_name(APPLICATION_NAME);
        if let Some(password) = params.password.as_deref() {
            config.password(password);
        }
        if let Some(database) = params.database.as_deref().filter(|name| !name.is_empty()) {
            config.dbname(database);
        }

        let connector: MakeRustlsConnect = tls::connector(mode, &params.tls)?;
        let client: Client = open(&config, &connector).await?;
        let row: Row = client
            .query_one(
                "SELECT current_database(), current_setting('server_version')",
                &[],
            )
            .await
            .map_err(db_error)?;
        let database: String = row.get(0);
        let version: String = row.get(1);
        let server: String = match version.split_whitespace().next() {
            Some(number) => format!("PostgreSQL {}", number),
            None => format!("PostgreSQL {}", version),
        };
        log::info!("Connected to {} on {}", database, server);

        let link: Link = Link {
            client,
            turn: Mutex::new(()),
        };
        let links: HashMap<Key, Arc<Link>> =
            HashMap::from([((database.clone(), None), Arc::new(link))]);
        let session: Session = Session {
            config,
            connector,
            database: database.clone(),
            links: Mutex::new(links),
            queries: Queries::default(),
        };

        Ok((session, Connected { database, server }))
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        let link: Arc<Link> = self.link(&self.database, None).await?;
        let rows: Vec<Row> = link
            .client
            .query(DATABASES_SQL, &[])
            .await
            .map_err(db_error)?;

        Ok(rows.iter().map(|row| Named { name: row.get(0) }).collect())
    }

    pub async fn schemas(&self, database: &str) -> Result<Vec<Named>, Error> {
        let link: Arc<Link> = self.link(database, None).await?;
        let rows: Vec<Row> = link
            .client
            .query(SCHEMAS_SQL, &[])
            .await
            .map_err(db_error)?;

        Ok(rows.iter().map(|row| Named { name: row.get(0) }).collect())
    }

    pub async fn objects(&self, params: Objects) -> Result<Vec<Object>, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let rows: Vec<Row> = link
            .client
            .query(OBJECTS_SQL, &[&schema])
            .await
            .map_err(db_error)?;

        Ok(rows
            .iter()
            .map(|row| Object {
                kind: row.get(1),
                name: row.get(0),
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let schema: &str = required(&params.schema, "schema")?;
        let object: &str = required(&params.object, "object")?;
        let link: Arc<Link> = self.link(&params.database, None).await?;
        let client: &Client = &link.client;

        let relation: Row = client
            .query_opt(RELATION_SQL, &[&schema, &object])
            .await
            .map_err(db_error)?
            .ok_or_else(|| format!("No such table: {}.{}", schema, object))?;
        let oid: u32 = relation.get(0);
        let is_view: bool = relation.get(1);
        let estimate: f32 = relation.get(2);

        let columns: Vec<Column> = client
            .query(COLUMNS_SQL, &[&oid])
            .await
            .map_err(db_error)?
            .iter()
            .map(|row| Column {
                kind: kind(row.get(2), row.get(3)).to_string(),
                name: row.get(0),
                r#type: row.get(1),
            })
            .collect();

        let table: String = format!("{}.{}", quote(schema), quote(object));
        let select: String = columns
            .iter()
            .map(|column| format!("{}::text", quote(&column.name)))
            .collect::<Vec<String>>()
            .join(", ");
        let sql: String = format!(
            "SELECT {} FROM {}{} LIMIT $1 OFFSET $2",
            select,
            table,
            order_by(&params.sort, &columns, &table)?
        );
        let offset: i64 = offset(&params.page)?;
        let limit: i64 = i64::from(params.limit);

        let mut rows: Vec<Row> = client
            .query(&sql, &[&(limit + 1), &offset])
            .await
            .map_err(db_error)?;
        let next_page: Option<String> = if rows.len() > params.limit as usize {
            Some((offset + limit).to_string())
        } else {
            None
        };
        rows.truncate(params.limit as usize);
        let rows: Vec<Vec<Option<String>>> = rows
            .iter()
            .map(|row| (0..row.len()).map(|index| row.get(index)).collect())
            .collect();

        let total: Option<Total> = match (is_view, estimate < EXACT_COUNT_THRESHOLD) {
            (true, _) => None,
            (false, true) => {
                let count: Row = client
                    .query_one(&format!("SELECT count(*) FROM {}", table), &[])
                    .await
                    .map_err(db_error)?;

                Some(Total {
                    count: count.get(0),
                    exact: true,
                })
            }
            (false, false) => Some(Total {
                count: estimate as i64,
                exact: false,
            }),
        };

        Ok(Page {
            columns,
            next_page,
            rows,
            total,
        })
    }

    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        let token: CancelToken = match self.queries.cancel(query_id, CancelToken::clone) {
            Some(token) => token,
            None => return Ok(()),
        };
        token
            .cancel_query(self.connector.clone())
            .await
            .map_err(db_error)?;
        log::info!("Cancelled query {}", query_id);

        Ok(())
    }

    pub async fn end_session(&self, session: &str) {
        let mut links = self.links.lock().await;
        let before: usize = links.len();
        links.retain(|(_, key), _| key.as_deref() != Some(session));
        log::info!(
            "Ended session {}, closing {} connections",
            session,
            before - links.len()
        );
    }

    async fn link(&self, database: &str, session: Option<&str>) -> Result<Arc<Link>, Error> {
        let key: Key = (database.to_string(), session.map(str::to_string));
        let mut links = self.links.lock().await;
        match links.get(&key) {
            Some(link) if !link.client.is_closed() => return Ok(Arc::clone(link)),
            _ => {}
        }

        let mut config: Config = self.config.clone();
        config.dbname(database);
        let link: Arc<Link> = Arc::new(Link {
            client: open(&config, &self.connector).await?,
            turn: Mutex::new(()),
        });
        links.insert(key, Arc::clone(&link));
        match session {
            Some(session) => log::info!(
                "Opened connection to database {} for session {}",
                database,
                session
            ),
            None => log::info!("Opened connection to database {}", database),
        }

        Ok(link)
    }
}

async fn open(config: &Config, connector: &MakeRustlsConnect) -> Result<Client, Error> {
    let (client, connection) = config.connect(connector.clone()).await.map_err(db_error)?;
    tokio::spawn(async move {
        match connection.await {
            Ok(()) => log::debug!("Postgres connection closed"),
            Err(err) => log::warn!("Postgres connection failed: {}", err),
        }
    });
    client
        .batch_execute("SET bytea_output = 'hex'")
        .await
        .map_err(db_error)?;

    Ok(client)
}

fn kind(name: &str, category: &str) -> &'static str {
    match name {
        "bool" => "boolean",
        "int2" | "int4" | "int8" | "oid" => "integer",
        "float4" | "float8" => "float",
        "numeric" | "money" => "decimal",
        "date" => "date",
        "time" | "timetz" => "time",
        "timestamp" | "timestamptz" => "timestamp",
        "json" | "jsonb" => "json",
        "bytea" => "bytes",
        "uuid" => "uuid",
        _ => match category {
            "E" | "S" => "text",
            _ => "other",
        },
    }
}

fn db_error(err: tokio_postgres::Error) -> Error {
    if let Some(db) = err.as_db_error() {
        return db.message().into();
    }

    match err.source() {
        Some(source) => format!("{}: {}", err, source).into(),
        None => err.to_string().into(),
    }
}
