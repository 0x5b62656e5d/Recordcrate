pub mod apply;
pub mod execute;
pub mod explain;
pub mod import;
pub mod literal;
pub mod structure;
pub mod values;

use crate::Error;
use crate::engines::import::Imported;
use crate::engines::plan::Explanation;
use crate::engines::queries::{CANCELLED, Queries};
use crate::engines::reconnect::{self, CHECK_TIMEOUT, Idle};
use crate::engines::results::Results;
use crate::engines::structure::{Altered, Definition};
use crate::engines::{
    Applied, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, TlsMode, Total,
    offset, required, tls_mode,
};
use crate::params::{
    Alter, Apply, Browse, Connect, Execute, Explain, Import, Sort, Source, Structure, Tls,
};
use bson::{Bson, Document, doc};
use futures_util::TryStreamExt;
use mongodb::error::{ErrorKind, WriteFailure};
use mongodb::options::{ClientOptions, Tls as TlsSetting, TlsOptions};
use mongodb::results::{CollectionSpecification, CollectionType};
use mongodb::{Client, Collection, Cursor, Database};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

const APPLICATION_NAME: &str = "Recordcrate";
const COMMENT_PREFIX: &str = "recordcrate:";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_PORT: u16 = 27017;
const EXACT_COUNT_LIMIT: u64 = 1_000_000;
const FALLBACK_DATABASE: &str = "test";
const HIDDEN_DATABASES: [&str; 3] = ["admin", "config", "local"];
const ID: &str = "_id";
const NEW_ID: &str = "ObjectId()";
const PREFER_TLS_TIMEOUT: Duration = Duration::from_secs(2);
const SAMPLE_SIZE: i32 = 100;
const SEPARATE_KEY: &str =
    "MongoDB needs the client certificate and its key in one PEM file; choose it for both";
const SRV_OPTION: &str = "srv";
const TUNNELLED_VERIFY: &str =
    "Certificate checks aren't available through an SSH tunnel for MongoDB; use Require";
pub const TYPES: [&str; 14] = [
    "string",
    "int",
    "long",
    "double",
    "decimal",
    "bool",
    "date",
    "objectId",
    "object",
    "array",
    "binData",
    "null",
    "regex",
    "timestamp",
];

pub struct Session {
    client: Mutex<Client>,
    pub database: String,
    idle: Idle,
    options: Box<ClientOptions>,
    pub queries: Queries<Arc<Notify>>,
    pub read_only: bool,
    pub results: Arc<Results<execute::Tail>>,
    pub transactions: bool,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let mode: TlsMode = tls_mode(&params.tls)?;
        let tunnelled: bool = match &params.tls {
            Some(tls) => tls
                .server_name
                .as_deref()
                .is_some_and(|name| !name.is_empty()),
            None => false,
        };
        if tunnelled && matches!(mode, TlsMode::VerifyCa | TlsMode::VerifyFull) {
            return Err(TUNNELLED_VERIFY.into());
        }

        let address: String = address(&params)?;
        let (client, hello, options): (Client, Document, ClientOptions) = match mode {
            TlsMode::Disable => open(&address, None, CONNECT_TIMEOUT).await?,
            TlsMode::Prefer => {
                let secure: TlsSetting = tls(mode, &params.tls)?;
                match open(&address, Some(secure), PREFER_TLS_TIMEOUT).await {
                    Ok(opened) => opened,
                    Err(err) => {
                        log::info!("TLS failed, connecting without it: {}", err);
                        open(&address, None, CONNECT_TIMEOUT).await?
                    }
                }
            }
            _ => open(&address, Some(tls(mode, &params.tls)?), CONNECT_TIMEOUT).await?,
        };

        let build: Document = client
            .database("admin")
            .run_command(doc! { "buildInfo": 1 })
            .await?;
        let server: String = format!("MongoDB {}", build.get_str("version").unwrap_or("unknown"));
        let transactions: bool =
            hello.contains_key("setName") || hello.get_str("msg").ok() == Some("isdbgrid");
        let import_limit: Option<u64> = match transactions {
            true => None,
            false => Some(0),
        };
        let database: String = match params.database.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => name.to_string(),
            None => first_database(&client).await,
        };
        log::info!("Connected to {} on {}", database, server);

        let session: Session = Session {
            client: Mutex::new(client),
            database: database.clone(),
            idle: Idle::default(),
            options: Box::new(options),
            queries: Queries::default(),
            read_only: params.read_only,
            results: Arc::default(),
            transactions,
        };

        Ok((
            session,
            Connected {
                database,
                import_limit,
                server,
            },
        ))
    }

    fn current(&self) -> Client {
        self.client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    // The driver's own monitor takes over 20 seconds to notice a connection that died silently, e.g. while the Mac slept.
    pub async fn client(&self) -> Client {
        let stale: bool = self.idle.is_stale();
        self.idle.touch();
        let client: Client = self.current();
        if !stale || answers(&client).await {
            return client;
        }

        match Client::with_options(*self.options.clone()) {
            Ok(fresh) => {
                log::info!("Opening new connections after an idle connection failed its check");
                *self.client.lock().unwrap_or_else(PoisonError::into_inner) = fresh.clone();

                fresh
            }
            Err(err) => {
                log::warn!("Could not open new connections: {}", err);

                client
            }
        }
    }

    pub async fn databases(&self) -> Result<Vec<Named>, Error> {
        let mut names: Vec<String> = match self
            .client()
            .await
            .list_database_names()
            .authorized_databases(true)
            .await
        {
            Ok(names) => names,
            Err(err) => {
                log::info!("Could not list databases: {}", err);
                Vec::new()
            }
        };
        names.retain(|name| !HIDDEN_DATABASES.contains(&name.as_str()) || *name == self.database);
        if !names.contains(&self.database) {
            names.push(self.database.clone());
        }
        names.sort();

        Ok(names.into_iter().map(|name| Named { name }).collect())
    }

    pub async fn objects(&self, database: &str) -> Result<Vec<Object>, Error> {
        let mut cursor: Cursor<CollectionSpecification> = self
            .client()
            .await
            .database(database)
            .list_collections()
            .authorized_collections(true)
            .await?;
        let mut objects: Vec<Object> = Vec::new();
        while let Some(collection) = cursor.try_next().await? {
            if collection.name.starts_with("system.") {
                continue;
            }
            let kind: &str = match collection.collection_type {
                CollectionType::View => "view",
                _ => "table",
            };
            objects.push(Object {
                kind: kind.to_string(),
                name: collection.name,
                signature: None,
            });
        }
        objects.sort_by(|left, right| left.name.cmp(&right.name));

        Ok(objects)
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let object: &str = required(&params.object, "object")?;
        let database: Database = self.client().await.database(&params.database);
        let view: bool = is_view(&info(&database, object).await?);
        let filter: Document = filter(&params.filter)?;
        let offset: i64 = offset(&params.page)?;
        let limit: usize = params.limit as usize;

        let collection: Collection<Document> = database.collection(object);
        let mut documents: Vec<Document> = collection
            .find(filter.clone())
            .sort(sort(&params.sort))
            .skip(offset as u64)
            .limit(i64::from(params.limit) + 1)
            .await?
            .try_collect()
            .await?;
        let next_page: Option<String> = match documents.len() > limit {
            true => Some((offset + i64::from(params.limit)).to_string()),
            false => None,
        };
        documents.truncate(limit);
        let (columns, rows): (Vec<Column>, Vec<Vec<Option<String>>>) = flatten(&documents, !view);

        let total: Option<Total> = match (view, filter.is_empty()) {
            (true, _) => None,
            (false, true) => Some(Total {
                count: collection.estimated_document_count().await? as i64,
                exact: true,
            }),
            (false, false) => {
                let count: u64 = collection
                    .count_documents(filter)
                    .limit(EXACT_COUNT_LIMIT + 1)
                    .await?;
                match count > EXACT_COUNT_LIMIT {
                    true => None,
                    false => Some(Total {
                        count: count as i64,
                        exact: true,
                    }),
                }
            }
        };

        Ok(Page {
            columns,
            next_page,
            primary_key: match view {
                true => Vec::new(),
                false => vec![ID.to_string()],
            },
            rows,
            total,
        })
    }
}

impl Session {
    pub async fn apply(&self, params: Apply) -> Result<Applied, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        apply::apply(self, &params).await
    }

    pub async fn definition(&self, params: &Source) -> Result<String, Error> {
        structure::definition(self, params).await
    }

    pub async fn structure(&self, params: Structure) -> Result<Definition, Error> {
        structure::structure(self, &params).await
    }

    pub async fn alter(&self, params: Alter) -> Result<Altered, Error> {
        if self.read_only && !params.preview {
            return Err(READ_ONLY.into());
        }

        structure::alter(self, &params).await
    }

    pub async fn execute(&self, params: Execute) -> Result<Outcome, Error> {
        self.queries.register(&params.query_id)?;
        let statement: execute::Statement = match execute::parse(&params.statement) {
            Ok(statement) => statement,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        if self.read_only && execute::writes(&statement) {
            return self.queries.finish(&params.query_id, Err(READ_ONLY.into()));
        }
        let notify: Arc<Notify> = Arc::new(Notify::new());
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&notify)) {
            return self.queries.finish(&params.query_id, Err(err));
        }

        let comment: String = format!("{}{}", COMMENT_PREFIX, params.query_id);
        let client: Client = self.client().await;
        let outcome: Result<(Outcome, Option<execute::Tail>), Error> = tokio::select! {
            outcome = execute::run(
                &client,
                &params.database,
                &statement,
                params.limit as usize,
                &comment,
                params.keep,
            ) => outcome.map_err(clean),
            _ = notify.notified() => {
                self.kill(&comment).await;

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

    pub async fn explain(&self, params: Explain) -> Result<Explanation, Error> {
        self.queries.register(&params.query_id)?;
        let statement: execute::Statement = match execute::parse(&params.statement) {
            Ok(statement) => statement,
            Err(err) => return self.queries.finish(&params.query_id, Err(err)),
        };
        if self.read_only && params.analyze && execute::writes(&statement) {
            return self.queries.finish(&params.query_id, Err(READ_ONLY.into()));
        }
        let notify: Arc<Notify> = Arc::new(Notify::new());
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&notify)) {
            return self.queries.finish(&params.query_id, Err(err));
        }

        let comment: String = format!("{}{}", COMMENT_PREFIX, params.query_id);
        let database: Database = self.client().await.database(&params.database);
        let outcome: Result<Explanation, Error> = tokio::select! {
            outcome = explain::explain(&database, &statement, params.analyze, &comment) => {
                outcome.map_err(clean)
            }
            _ = notify.notified() => {
                self.kill(&comment).await;

                Err(CANCELLED.into())
            }
        };

        self.queries.finish(&params.query_id, outcome)
    }

    pub async fn import(&self, params: Import) -> Result<Imported, Error> {
        if self.read_only {
            return Err(READ_ONLY.into());
        }

        import::import(self, &params).await
    }

    pub async fn cancel(&self, query_id: &str) -> Result<(), Error> {
        if self
            .queries
            .cancel(query_id, |notify| notify.notify_one())
            .is_some()
        {
            log::info!("Cancelled query {}", query_id);
        }

        Ok(())
    }

    async fn kill(&self, comment: &str) {
        let admin: Database = self.current().database("admin");
        let found: Result<Document, mongodb::error::Error> = admin
            .run_command(doc! {
                "currentOp": 1,
                "$or": [
                    { "command.comment": comment },
                    { "cursor.originatingCommand.comment": comment },
                ],
            })
            .await;
        let operations: Vec<Bson> = match found {
            Ok(reply) => reply.get_array("inprog").cloned().unwrap_or_default(),
            Err(err) => {
                log::warn!("Could not look up the cancelled operation: {}", err);

                return;
            }
        };

        for operation in operations.iter().filter_map(Bson::as_document) {
            let id: Bson = match operation.get("opid") {
                Some(id) => id.clone(),
                None => continue,
            };
            match admin
                .run_command(doc! { "killOp": 1, "op": id.clone() })
                .await
            {
                Ok(_) => log::info!("Killed operation {}", id),
                Err(err) => log::warn!("Could not kill operation {}: {}", id, err),
            }
        }
    }
}

fn address(params: &Connect) -> Result<String, Error> {
    let host: &str = required(&params.host, "host")?;
    let options: HashMap<String, String> = params.options.clone().unwrap_or_default();
    let srv: bool = options.get(SRV_OPTION).is_some_and(|value| value == "true");
    let scheme: &str = if srv { "mongodb+srv" } else { "mongodb" };
    let credentials: String = match (params.user.as_deref(), params.password.as_deref()) {
        (Some(user), Some(password)) if !user.is_empty() => {
            format!("{}:{}@", encode(user), encode(password))
        }
        (Some(user), _) if !user.is_empty() => format!("{}@", encode(user)),
        _ => String::new(),
    };
    let port: String = match params.port {
        Some(port) if !srv && !host.contains(',') => format!(":{}", port),
        _ => String::new(),
    };
    let mut query: Vec<String> = options
        .iter()
        .filter(|(name, _)| {
            let lower: String = name.to_ascii_lowercase();
            lower != SRV_OPTION && lower != "ssl" && !lower.starts_with("tls")
        })
        .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
        .collect();
    query.sort();

    Ok(format!(
        "{}://{}{}{}/?{}",
        scheme,
        credentials,
        host,
        port,
        query.join("&")
    ))
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            byte => format!("%{:02X}", byte),
        })
        .collect()
}

fn tls(mode: TlsMode, tls: &Option<Tls>) -> Result<TlsSetting, Error> {
    let (ca_file, cert_file, key_file): (Option<&str>, Option<&str>, Option<&str>) = match tls {
        Some(tls) => (
            tls.ca_file.as_deref().filter(|path| !path.is_empty()),
            tls.cert_file.as_deref().filter(|path| !path.is_empty()),
            tls.key_file.as_deref().filter(|path| !path.is_empty()),
        ),
        None => (None, None, None),
    };
    if key_file.is_some() && key_file != cert_file {
        return Err(SEPARATE_KEY.into());
    }
    let checked: bool = matches!(mode, TlsMode::VerifyCa | TlsMode::VerifyFull);

    Ok(TlsSetting::Enabled(
        TlsOptions::builder()
            .allow_invalid_certificates(!checked)
            .ca_file_path(ca_file.filter(|_| checked).map(PathBuf::from))
            .cert_key_file_path(cert_file.map(PathBuf::from))
            .build(),
    ))
}

async fn open(
    address: &str,
    tls: Option<TlsSetting>,
    timeout: Duration,
) -> Result<(Client, Document, ClientOptions), Error> {
    let mut options: ClientOptions = ClientOptions::parse(address).await?;
    options.app_name = Some(APPLICATION_NAME.to_string());
    options.connect_timeout = Some(timeout);
    options.server_selection_timeout = Some(timeout);
    options.tls = Some(tls.unwrap_or(TlsSetting::Disabled));
    let client: Client = Client::with_options(options.clone())?;
    let hello: Document = client
        .database("admin")
        .run_command(doc! { "hello": 1 })
        .await?;

    Ok((client, hello, options))
}

async fn answers(client: &Client) -> bool {
    let admin: Database = client.database("admin");
    match tokio::time::timeout(CHECK_TIMEOUT, admin.run_command(doc! { "ping": 1 })).await {
        Ok(Ok(_)) => true,
        Ok(Err(err)) => {
            log::info!("An idle connection failed its check: {}", err);

            false
        }
        Err(_) => {
            log::info!("An idle connection didn't answer its check");

            false
        }
    }
}

async fn first_database(client: &Client) -> String {
    let names: Vec<String> = client
        .list_database_names()
        .authorized_databases(true)
        .await
        .unwrap_or_default();

    names
        .into_iter()
        .find(|name| !HIDDEN_DATABASES.contains(&name.as_str()))
        .unwrap_or_else(|| FALLBACK_DATABASE.to_string())
}

pub async fn info(database: &Database, name: &str) -> Result<Document, Error> {
    let reply: Document = database
        .run_command(doc! { "listCollections": 1, "filter": { "name": name } })
        .await?;
    let batch: &Vec<Bson> = reply.get_document("cursor")?.get_array("firstBatch")?;

    match batch.first().and_then(Bson::as_document) {
        Some(info) => Ok(info.clone()),
        None => Err(format!("No such collection: {}", name).into()),
    }
}

pub async fn sample(collection: &Collection<Document>) -> Result<Vec<Document>, Error> {
    let documents: Vec<Document> = collection
        .aggregate([
            doc! { "$sample": { "size": SAMPLE_SIZE } },
            doc! { "$sort": { ID: 1 } },
        ])
        .await?
        .try_collect()
        .await?;

    Ok(documents)
}

pub fn is_view(info: &Document) -> bool {
    info.get_str("type").ok() == Some("view")
}

fn filter(filter: &Option<String>) -> Result<Document, Error> {
    match filter.as_deref().map(str::trim) {
        Some(filter) if !filter.is_empty() => literal::document(filter),
        _ => Ok(Document::new()),
    }
}

fn sort(sort: &Option<Vec<Sort>>) -> Document {
    let mut order: Document = Document::new();
    for item in sort.iter().flatten() {
        order.insert(item.column.clone(), if item.descending { -1 } else { 1 });
    }
    if !order.contains_key(ID) {
        order.insert(ID, 1);
    }

    order
}

pub fn flatten(documents: &[Document], editing: bool) -> (Vec<Column>, Vec<Vec<Option<String>>>) {
    let mut names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if editing || documents.iter().any(|document| document.contains_key(ID)) {
        names.push(ID.to_string());
        seen.insert(ID.to_string());
    }
    for document in documents {
        for key in document.keys() {
            if seen.insert(key.clone()) {
                names.push(key.clone());
            }
        }
    }

    let columns: Vec<Column> = names
        .iter()
        .map(|name| {
            let types: Vec<&str> = values::types(documents, name);

            Column {
                editing: editing.then(|| Editing {
                    default: (name == ID).then(|| NEW_ID.to_string()),
                    nullable: name != ID,
                    references: None,
                    values: None,
                }),
                kind: values::kind(&types).to_string(),
                name: name.clone(),
                r#type: values::described(&types),
            }
        })
        .collect();
    let rows: Vec<Vec<Option<String>>> = documents
        .iter()
        .map(|document| {
            names
                .iter()
                .map(|name| document.get(name).and_then(values::cell))
                .collect()
        })
        .collect();

    (columns, rows)
}

pub fn reads(statement: &str) -> bool {
    match execute::parse(statement) {
        Ok(statement) => !execute::writes(&statement),
        Err(_) => false,
    }
}

pub fn clean(err: Error) -> Error {
    let err: Box<mongodb::error::Error> = match err.downcast::<mongodb::error::Error>() {
        Ok(err) => err,
        Err(err) => return err,
    };

    match err.kind.as_ref() {
        ErrorKind::Io(_) | ErrorKind::ConnectionPoolCleared { .. } => reconnect::lost(err),
        ErrorKind::Command(command) => {
            format!("{} ({})", command.message, command.code_name).into()
        }
        ErrorKind::Write(WriteFailure::WriteError(write)) => write.message.clone().into(),
        ErrorKind::Write(WriteFailure::WriteConcernError(concern)) => {
            concern.message.clone().into()
        }
        ErrorKind::InsertMany(failure) => match &failure.write_errors {
            Some(errors) if !errors.is_empty() => errors[0].message.clone().into(),
            _ => err.to_string().into(),
        },
        ErrorKind::Authentication { message, .. } | ErrorKind::ServerSelection { message, .. } => {
            message.clone().into()
        }
        _ => err.to_string().into(),
    }
}
