use super::values::{self, Item};
use super::{Session, clean, definitions, keys};
use crate::Error;
use crate::engines::{Applied, quote, required, string_literal};
use crate::params::{Apply, Change};
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::operation::execute_transaction::ExecuteTransactionError;
use aws_sdk_dynamodb::operation::get_item::GetItemOutput;
use aws_sdk_dynamodb::types::{
    AttributeValue, CancellationReason, ParameterizedStatement, TableDescription,
};
use std::collections::HashMap;

const DEFAULTS: &str = "DynamoDB attributes have no defaults";
const KEY_CHANGE: &str = "Key attributes can't be changed; delete the item and insert a new one";
pub const TRANSACTION_LIMIT: usize = 100;

pub struct Planned {
    pub parameters: Vec<AttributeValue>,
    pub preview: String,
    pub statement: String,
}

pub struct Table<'a> {
    pub keys: Vec<String>,
    pub name: &'a str,
    pub types: HashMap<String, String>,
}

impl<'a> Table<'a> {
    pub async fn new(session: &Session, name: &'a str) -> Result<Table<'a>, Error> {
        let description: TableDescription = session.describe(name).await?;

        Ok(Table {
            keys: keys(&description),
            name,
            types: types(&description, &session.sample(name).await?),
        })
    }
}

pub async fn apply(session: &Session, params: &Apply) -> Result<Applied, Error> {
    let object: &str = required(&params.object, "object")?;
    let table: Table<'_> = Table::new(session, object).await?;

    let mut planned: Vec<Planned> = Vec::new();
    for (index, change) in params.changes.iter().enumerate() {
        let plan: Result<Planned, Error> = plan(session, &table, change).await;
        planned.push(plan.map_err(|err| format!("Change {}: {}", index + 1, err))?);
    }
    let statements: Vec<String> = planned.iter().map(|plan| plan.preview.clone()).collect();
    if params.preview {
        return Ok(Applied {
            affected: None,
            statements,
        });
    }

    for (batch, chunk) in planned.chunks(TRANSACTION_LIMIT).enumerate() {
        let first: usize = batch * TRANSACTION_LIMIT;
        if let Err(err) = session
            .client
            .execute_transaction()
            .set_transact_statements(Some(request(chunk)?))
            .send()
            .await
        {
            let message: String = match rejected(&err) {
                Some((index, message)) => format!("Change {}: {}", first + index + 1, message),
                None => clean(err).to_string(),
            };
            if first == 0 {
                return Err(message.into());
            }

            return Err(format!("{} (changes 1–{} already applied)", message, first).into());
        }
    }
    log::info!("Applied {} changes to {}", planned.len(), object);

    Ok(Applied {
        affected: Some(planned.len() as u64),
        statements,
    })
}

pub fn request(planned: &[Planned]) -> Result<Vec<ParameterizedStatement>, Error> {
    let statements: Vec<ParameterizedStatement> = planned
        .iter()
        .map(|plan| {
            ParameterizedStatement::builder()
                .statement(&plan.statement)
                .set_parameters(Some(plan.parameters.clone()).filter(|list| !list.is_empty()))
                .build()
        })
        .collect::<Result<Vec<ParameterizedStatement>, _>>()?;

    Ok(statements)
}

fn types(description: &TableDescription, sampled: &[Item]) -> HashMap<String, String> {
    let mut types: HashMap<String, String> = definitions(description).into_iter().collect();
    for item in sampled {
        for (name, value) in item {
            if !matches!(value, AttributeValue::Null(_)) && !types.contains_key(name) {
                types.insert(name.clone(), values::type_name(value).to_string());
            }
        }
    }

    types
}

async fn plan(session: &Session, table: &Table<'_>, change: &Change) -> Result<Planned, Error> {
    if !change.defaults.is_empty() {
        return Err(DEFAULTS.into());
    }
    let target: String = quote(table.name);

    match change.op.as_str() {
        "insert" => insertion(table, &change.values, |text| {
            AttributeValue::S(text.to_string())
        }),
        "update" => {
            let (key, original): (Vec<(String, AttributeValue)>, Item) =
                find(session, table, change).await?;
            let mut names: Vec<&String> = change.values.keys().collect();
            names.sort();

            let mut parameters: Vec<AttributeValue> = Vec::new();
            let mut clauses: Vec<String> = Vec::new();
            let mut shown: Vec<String> = Vec::new();
            let mut removed: Vec<String> = Vec::new();
            for name in names {
                let text: Option<&str> = change.values[name].as_deref();
                if table.keys.contains(name) {
                    if text != original.get(name).and_then(values::cell).as_deref() {
                        return Err(KEY_CHANGE.into());
                    }

                    continue;
                }
                let text: &str = match text {
                    Some(text) => text,
                    None => {
                        removed.push(format!("REMOVE {}", quote(name)));

                        continue;
                    }
                };
                let current: Option<&str> = original
                    .get(name)
                    .filter(|value| !matches!(value, AttributeValue::Null(_)))
                    .map(values::type_name);
                let value: AttributeValue = parse(
                    text,
                    current.or(table.types.get(name).map(String::as_str)),
                    name,
                )?;
                clauses.push(format!("SET {} = ?", quote(name)));
                shown.push(format!("SET {} = {}", quote(name), values::literal(&value)));
                parameters.push(value);
            }
            clauses.extend(removed.iter().cloned());
            shown.extend(removed);
            if clauses.is_empty() {
                return Err("Nothing to update".into());
            }
            let (condition, preview): (String, String) = condition(&key, &mut parameters);

            Ok(Planned {
                parameters,
                preview: format!("UPDATE {} {} WHERE {}", target, shown.join(" "), preview),
                statement: format!(
                    "UPDATE {} {} WHERE {}",
                    target,
                    clauses.join(" "),
                    condition
                ),
            })
        }
        "delete" => {
            let (key, _): (Vec<(String, AttributeValue)>, Item) =
                find(session, table, change).await?;
            let mut parameters: Vec<AttributeValue> = Vec::new();
            let (condition, preview): (String, String) = condition(&key, &mut parameters);

            Ok(Planned {
                parameters,
                preview: format!("DELETE FROM {} WHERE {}", target, preview),
                statement: format!("DELETE FROM {} WHERE {}", target, condition),
            })
        }
        op => Err(format!("Unknown op: {}", op).into()),
    }
}

pub fn insertion(
    table: &Table<'_>,
    attributes: &HashMap<String, Option<String>>,
    untyped: fn(&str) -> AttributeValue,
) -> Result<Planned, Error> {
    let target: String = quote(table.name);
    let mut present: Vec<(&String, &String)> = attributes
        .iter()
        .filter_map(|(name, value)| Some((name, value.as_ref()?)))
        .collect();
    present.sort_by_key(|(name, _)| {
        let position: Option<usize> = table.keys.iter().position(|key| key == *name);
        (position.is_none(), position, name.to_string())
    });
    if let Some(key) = table
        .keys
        .iter()
        .find(|key| !present.iter().any(|(name, _)| name == key))
    {
        return Err(format!("Missing key attribute {}", key).into());
    }

    let mut parameters: Vec<AttributeValue> = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut shown: Vec<String> = Vec::new();
    for (name, text) in present {
        let value: AttributeValue = match table.types.get(name) {
            Some(r#type) => parse(text, Some(r#type), name)?,
            None => untyped(text),
        };
        fields.push(format!("{}: ?", string_literal(name)));
        shown.push(format!(
            "{}: {}",
            string_literal(name),
            values::literal(&value)
        ));
        parameters.push(value);
    }

    Ok(Planned {
        parameters,
        preview: format!("INSERT INTO {} VALUE {{{}}}", target, shown.join(", ")),
        statement: format!("INSERT INTO {} VALUE {{{}}}", target, fields.join(", ")),
    })
}

fn parse(text: &str, r#type: Option<&str>, name: &str) -> Result<AttributeValue, Error> {
    values::parse(text, r#type).map_err(|err| format!("{}: {}", name, err).into())
}

async fn find(
    session: &Session,
    table: &Table<'_>,
    change: &Change,
) -> Result<(Vec<(String, AttributeValue)>, Item), Error> {
    let matched: &HashMap<String, Option<String>> = match &change.r#match {
        Some(matched) => matched,
        None => return Err("Missing match".into()),
    };
    let mut key: Vec<(String, AttributeValue)> = Vec::new();
    for name in &table.keys {
        let text: &str = match matched.get(name) {
            Some(Some(text)) => text,
            _ => return Err(format!("Missing key attribute {}", name).into()),
        };
        key.push((
            name.clone(),
            parse(text, table.types.get(name).map(String::as_str), name)?,
        ));
    }

    let output: GetItemOutput = session
        .client
        .get_item()
        .table_name(table.name)
        .set_key(Some(key.iter().cloned().collect()))
        .consistent_read(true)
        .send()
        .await
        .map_err(clean)?;
    match output.item {
        Some(item) => Ok((key, item)),
        None => {
            let shown: Vec<String> = key
                .iter()
                .map(|(name, value)| format!("{} = {}", name, values::literal(value)))
                .collect();

            Err(format!("No item has {}", shown.join(" and ")).into())
        }
    }
}

fn condition(
    key: &[(String, AttributeValue)],
    parameters: &mut Vec<AttributeValue>,
) -> (String, String) {
    let mut terms: Vec<String> = Vec::new();
    let mut shown: Vec<String> = Vec::new();
    for (name, value) in key {
        terms.push(format!("{} = ?", quote(name)));
        shown.push(format!("{} = {}", quote(name), values::literal(value)));
        parameters.push(value.clone());
    }

    (terms.join(" AND "), shown.join(" AND "))
}

pub fn reasons<R>(err: &SdkError<ExecuteTransactionError, R>) -> &[CancellationReason] {
    match err.as_service_error() {
        Some(ExecuteTransactionError::TransactionCanceledException(cancelled)) => {
            cancelled.cancellation_reasons()
        }
        _ => &[],
    }
}

pub fn rejected<R>(err: &SdkError<ExecuteTransactionError, R>) -> Option<(usize, String)> {
    let (index, reason): (usize, &CancellationReason) = reasons(err)
        .iter()
        .enumerate()
        .find(|(_, reason)| reason.code().is_some_and(|code| code != "None"))?;
    let message: &str = match reason.code() {
        Some("ConditionalCheckFailed") => "The item no longer exists",
        _ => reason.message().or(reason.code()).unwrap_or_default(),
    };

    Some((index, message.to_string()))
}
