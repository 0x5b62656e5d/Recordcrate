pub mod apply;
pub mod import;
pub mod structure;
pub mod values;

use crate::Error;
use crate::engines::dynamodb::values::Item;
use crate::engines::import::Imported;
use crate::engines::queries::{CANCELLED, Queries};
use crate::engines::reconnect;
use crate::engines::results::{Rest, Results};
use crate::engines::structure::{Altered, Definition, Kind, Token, tokens};
use crate::engines::{
    Applied, Batch, Column, Connected, Editing, Named, Object, Outcome, Page, READ_ONLY, Total,
    keyword, quote, required, where_clause,
};
use crate::params::{Alter, Apply, Browse, Connect, Execute, Import, Structure};
use aws_config::timeout::TimeoutConfig;
use aws_config::{BehaviorVersion, ConfigLoader, SdkConfig};
use aws_sdk_dynamodb::config::retry::RetryConfig;
use aws_sdk_dynamodb::config::{Credentials, Region};
use aws_sdk_dynamodb::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_dynamodb::operation::describe_table::DescribeTableOutput;
use aws_sdk_dynamodb::operation::execute_statement::ExecuteStatementOutput;
use aws_sdk_dynamodb::operation::execute_statement::builders::ExecuteStatementFluentBuilder;
use aws_sdk_dynamodb::operation::list_tables::ListTablesOutput;
use aws_sdk_dynamodb::operation::scan::ScanOutput;
use aws_sdk_dynamodb::types::{KeySchemaElement, KeyType, TableDescription};
use aws_sdk_dynamodb::{Client, Config};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

pub const ACCESS_KEY_ID: &str = "access_key_id";
const BOTH_KEYS: &str = "Give both the access key ID and the secret access key";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_REGION: &str = "us-east-1";
pub const ENDPOINT: &str = "endpoint";
pub const PROFILE: &str = "profile";
const PROVIDER: &str = "Recordcrate";
pub const REGION: &str = "region";
const SAMPLE_SIZE: i32 = 100;
pub const SECRET_ACCESS_KEY: &str = "secret_access_key";
const SERVER: &str = "Amazon DynamoDB";
pub const TYPES: [&str; 3] = ["S", "N", "B"];
const UNSORTED: &str = "DynamoDB can't sort items";

pub struct Session {
    pub client: Client,
    pub queries: Queries<Arc<Notify>>,
    pub read_only: bool,
    pub region: String,
    pub results: Arc<Results<Tail>>,
}

pub struct Tail {
    client: Client,
    names: Vec<String>,
    statement: String,
    token: Option<String>,
    waiting: Vec<Item>,
}

impl Session {
    pub async fn connect(params: Connect) -> Result<(Session, Connected), Error> {
        let fields: HashMap<String, String> = params.fields.unwrap_or_default();
        let field = |id: &str| -> Option<String> {
            fields
                .get(id)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };

        let mut loader: ConfigLoader = aws_config::defaults(BehaviorVersion::latest())
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(CONNECT_TIMEOUT)
                    .build(),
            );
        if let Some(region) = field(REGION) {
            loader = loader.region(Region::new(region));
        }
        if let Some(profile) = field(PROFILE) {
            loader = loader.profile_name(profile);
        }
        match (field(ACCESS_KEY_ID), field(SECRET_ACCESS_KEY)) {
            (Some(id), Some(secret)) => {
                loader =
                    loader.credentials_provider(Credentials::new(id, secret, None, None, PROVIDER));
            }
            (None, None) => {}
            _ => return Err(BOTH_KEYS.into()),
        }
        if let Some(endpoint) = field(ENDPOINT) {
            loader = loader.endpoint_url(endpoint);
        }
        let mut config: SdkConfig = loader.load().await;
        if config.region().is_none() {
            config = config
                .into_builder()
                .region(Region::new(DEFAULT_REGION))
                .build();
        }
        let region: String = config
            .region()
            .map(|region| region.to_string())
            .unwrap_or_else(|| DEFAULT_REGION.to_string());

        let client: Client = Client::new(&config);
        client
            .list_tables()
            .limit(1)
            .send()
            .await
            .map_err(|err| match err {
                SdkError::DispatchFailure(_) | SdkError::TimeoutError(_) => {
                    let host: String = field(ENDPOINT)
                        .unwrap_or_else(|| format!("dynamodb.{}.amazonaws.com", region));
                    format!("Can't reach {}", host).into()
                }
                err => clean(err),
            })?;
        log::info!("Connected to {} in {}", SERVER, region);

        let session: Session = Session {
            client,
            queries: Queries::default(),
            read_only: params.read_only,
            region: region.clone(),
            results: Arc::default(),
        };

        Ok((
            session,
            Connected {
                database: region,
                import_limit: Some(apply::TRANSACTION_LIMIT as u64),
                server: SERVER.to_string(),
            },
        ))
    }

    pub fn databases(&self) -> Vec<Named> {
        vec![Named {
            name: self.region.clone(),
        }]
    }

    pub async fn objects(&self) -> Result<Vec<Object>, Error> {
        let mut names: Vec<String> = Vec::new();
        let mut start: Option<String> = None;
        loop {
            let output: ListTablesOutput = self
                .client
                .list_tables()
                .set_exclusive_start_table_name(start)
                .send()
                .await
                .map_err(clean)?;
            names.extend(output.table_names.unwrap_or_default());
            start = output.last_evaluated_table_name;
            if start.is_none() {
                break;
            }
        }
        names.sort();

        Ok(names
            .into_iter()
            .map(|name| Object {
                kind: "table".to_string(),
                name,
                signature: None,
            })
            .collect())
    }

    pub async fn browse(&self, params: Browse) -> Result<Page, Error> {
        let object: &str = required(&params.object, "object")?;
        if params.sort.as_ref().is_some_and(|sort| !sort.is_empty()) {
            return Err(UNSORTED.into());
        }
        let table: TableDescription = self.describe(object).await?;
        let statement: String = format!(
            "SELECT * FROM {}{}",
            quote(object),
            where_clause(&params.filter)
        );

        let output: ExecuteStatementOutput = self
            .client
            .execute_statement()
            .statement(statement)
            .limit(params.limit as i32)
            .set_next_token(params.page.clone())
            .send()
            .await
            .map_err(clean)?;
        let items: Vec<Item> = output.items.unwrap_or_default();
        let keys: Vec<String> = keys(&table);
        let (columns, rows): (Vec<Column>, Vec<Vec<Option<String>>>) =
            flatten(&items, &keys, &definitions(&table), true);
        let filtered: bool = params
            .filter
            .as_deref()
            .is_some_and(|filter| !filter.trim().is_empty());

        Ok(Page {
            columns,
            next_page: output.next_token,
            primary_key: keys,
            rows,
            total: match filtered {
                true => None,
                false => table.item_count.map(|count| Total {
                    count,
                    exact: false,
                }),
            },
        })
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

        import::import(self, &params).await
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
        let notify: Arc<Notify> = Arc::new(Notify::new());
        if let Err(err) = self.queries.start(&params.query_id, Arc::clone(&notify)) {
            return self.queries.finish(&params.query_id, Err(err));
        }

        let outcome: Result<(Outcome, Option<Tail>), Error> = tokio::select! {
            outcome = self.run(&params.statement, params.limit as usize, params.keep) => outcome,
            _ = notify.notified() => Err(CANCELLED.into()),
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
            log::info!("Cancelled query {}", query_id);
        }

        Ok(())
    }

    async fn run(
        &self,
        text: &str,
        limit: usize,
        keep: bool,
    ) -> Result<(Outcome, Option<Tail>), Error> {
        let statements: Vec<&str> = statements(text);
        if self.read_only
            && statements
                .iter()
                .any(|statement| keyword(statement) != "SELECT")
        {
            return Err(READ_ONLY.into());
        }

        let mut outcome: Option<(Outcome, Option<Tail>)> = None;
        for statement in statements {
            outcome = Some(self.statement(statement, limit, keep).await?);
        }

        outcome.ok_or_else(|| "Nothing to run".into())
    }

    async fn statement(
        &self,
        statement: &str,
        limit: usize,
        keep: bool,
    ) -> Result<(Outcome, Option<Tail>), Error> {
        let mut items: Vec<Item> = Vec::new();
        let mut token: Option<String> = None;
        let reads: bool = keyword(statement) == "SELECT";
        loop {
            let request: ExecuteStatementFluentBuilder = self
                .client
                .execute_statement()
                .statement(statement)
                .set_next_token(token);
            let sent: Result<ExecuteStatementOutput, Error> = if reads {
                request.send().await.map_err(clean)
            } else {
                request
                    .customize()
                    .config_override(Config::builder().retry_config(RetryConfig::disabled()))
                    .send()
                    .await
                    .map_err(clean)
            };
            let output: ExecuteStatementOutput = sent?;
            items.extend(output.items.unwrap_or_default());
            token = output.next_token;
            if token.is_none() || items.len() >= limit {
                break;
            }
        }

        let verb: String = keyword(statement);
        if items.is_empty() && verb != "SELECT" {
            let outcome: Outcome = Outcome {
                affected: None,
                columns: vec![Column {
                    editing: None,
                    kind: "text".to_string(),
                    name: "result".to_string(),
                    r#type: "S".to_string(),
                }],
                rows: vec![vec![Some(format!("{} succeeded", verb))]],
                truncated: false,
            };

            return Ok((outcome, None));
        }

        let truncated: bool = items.len() > limit || token.is_some();
        let waiting: Vec<Item> = items.split_off(limit.min(items.len()));
        let (columns, rows): (Vec<Column>, Vec<Vec<Option<String>>>) =
            flatten(&items, &[], &[], false);
        let tail: Option<Tail> = (keep && truncated).then(|| Tail {
            client: self.client.clone(),
            names: columns.iter().map(|column| column.name.clone()).collect(),
            statement: statement.to_string(),
            token,
            waiting,
        });

        Ok((
            Outcome {
                affected: None,
                columns,
                rows,
                truncated,
            },
            tail,
        ))
    }

    pub async fn describe(&self, table: &str) -> Result<TableDescription, Error> {
        let output: DescribeTableOutput = self
            .client
            .describe_table()
            .table_name(table)
            .send()
            .await
            .map_err(clean)?;

        output
            .table
            .ok_or_else(|| format!("No such table: {}", table).into())
    }

    pub async fn sample(&self, table: &str) -> Result<Vec<Item>, Error> {
        let output: ScanOutput = self
            .client
            .scan()
            .table_name(table)
            .limit(SAMPLE_SIZE)
            .send()
            .await
            .map_err(clean)?;

        Ok(output.items.unwrap_or_default())
    }
}

impl Rest for Tail {
    async fn fetch(&mut self, limit: usize) -> Result<Batch, Error> {
        while self.waiting.len() <= limit && self.token.is_some() {
            let output: ExecuteStatementOutput = self
                .client
                .execute_statement()
                .statement(&self.statement)
                .set_next_token(self.token.take())
                .send()
                .await
                .map_err(clean)?;
            self.waiting.extend(output.items.unwrap_or_default());
            self.token = output.next_token;
        }

        let count: usize = limit.min(self.waiting.len());
        let rows: Vec<Vec<Option<String>>> = self
            .waiting
            .drain(..count)
            .map(|item| {
                self.names
                    .iter()
                    .map(|name| item.get(name).and_then(values::cell))
                    .collect()
            })
            .collect();

        Ok(Batch {
            more: !self.waiting.is_empty() || self.token.is_some(),
            rows,
        })
    }

    async fn release(self) {}
}

pub fn keys(table: &TableDescription) -> Vec<String> {
    ordered(table.key_schema())
}

pub fn ordered(schema: &[KeySchemaElement]) -> Vec<String> {
    let mut schema: Vec<(bool, String)> = schema
        .iter()
        .map(|key| (key.key_type != KeyType::Hash, key.attribute_name.clone()))
        .collect();
    schema.sort();

    schema.into_iter().map(|(_, name)| name).collect()
}

pub fn definitions(table: &TableDescription) -> Vec<(String, String)> {
    table
        .attribute_definitions()
        .iter()
        .map(|definition| {
            (
                definition.attribute_name.clone(),
                definition.attribute_type.as_str().to_string(),
            )
        })
        .collect()
}

pub fn names(items: &[Item], first: &[String]) -> Vec<String> {
    let mut names: Vec<String> = first.to_vec();
    let mut seen: HashSet<String> = first.iter().cloned().collect();
    for item in items {
        let mut keys: Vec<&String> = item.keys().collect();
        keys.sort();
        for key in keys {
            if seen.insert(key.clone()) {
                names.push(key.clone());
            }
        }
    }

    names
}

fn flatten(
    items: &[Item],
    keys: &[String],
    declared: &[(String, String)],
    editing: bool,
) -> (Vec<Column>, Vec<Vec<Option<String>>>) {
    let names: Vec<String> = names(items, keys);
    let columns: Vec<Column> = names
        .iter()
        .map(|name| {
            let mut types: Vec<&str> = values::types(items, name);
            if types.is_empty() {
                types.extend(
                    declared
                        .iter()
                        .filter(|(declared, _)| declared == name)
                        .map(|(_, r#type)| r#type.as_str()),
                );
            }

            Column {
                editing: editing.then(|| Editing {
                    default: None,
                    nullable: !keys.contains(name),
                    references: None,
                    values: None,
                }),
                kind: values::kind(&types).to_string(),
                name: name.clone(),
                r#type: types.join(" | "),
            }
        })
        .collect();
    let rows: Vec<Vec<Option<String>>> = items
        .iter()
        .map(|item| {
            names
                .iter()
                .map(|name| item.get(name).and_then(values::cell))
                .collect()
        })
        .collect();

    (columns, rows)
}

fn statements(text: &str) -> Vec<&str> {
    let found: Vec<Token> = tokens(text);
    let mut statements: Vec<&str> = Vec::new();
    let mut start: usize = 0;
    for token in found
        .iter()
        .filter(|token| token.kind == Kind::Symbol && token.text(text) == ";")
    {
        statements.push(text[start..token.start].trim());
        start = token.end;
    }
    statements.push(text[start..].trim());

    statements
        .into_iter()
        .filter(|statement| !tokens(statement).is_empty())
        .collect()
}

pub fn clean<E, R>(err: SdkError<E, R>) -> Error
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
    R: std::fmt::Debug + Send + Sync + 'static,
{
    if let Some(message) = err.message() {
        return message.to_string().into();
    }
    if let Some(code) = err.code() {
        return code.to_string().into();
    }

    let broken: bool = matches!(
        err,
        SdkError::DispatchFailure(_) | SdkError::ResponseError(_) | SdkError::TimeoutError(_)
    );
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
    if broken {
        return reconnect::lost(message);
    }

    message.into()
}
