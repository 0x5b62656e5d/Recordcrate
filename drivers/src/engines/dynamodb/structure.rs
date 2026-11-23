use super::values::{self, Item};
use super::{Session, TYPES, clean, definitions, keys, names, ordered};
use crate::Error;
use crate::engines::required;
use crate::engines::structure::{
    Altered, Definition, Field, Index, Options, Size, alone, list, need,
};
use crate::params::{Alter, Edit, Structure};
use aws_sdk_dynamodb::types::{
    AttributeDefinition, BillingMode, KeySchemaElement, KeyType, Projection, ScalarAttributeType,
    TableDescription, TableStatus,
};
use serde_json::{Map, Value, json};
use std::time::Duration;

const CREATE_POLL: Duration = Duration::from_millis(500);
const CREATE_WAIT: u32 = 60;
const KEY_SHAPE: &str = "A DynamoDB key is a partition key and an optional sort key";
const UNSUPPORTED: &str = "DynamoDB tables can only be created or dropped here";

pub async fn structure(session: &Session, params: &Structure) -> Result<Definition, Error> {
    let object: &str = required(&params.object, "object")?;
    let table: TableDescription = session.describe(object).await?;
    let items: Vec<Item> = session.sample(object).await?;
    let keys: Vec<String> = keys(&table);
    let declared: Vec<(String, String)> = definitions(&table);

    let mut indexed: Vec<String> = declared
        .iter()
        .map(|(name, _)| name.clone())
        .filter(|name| !keys.contains(name))
        .collect();
    indexed.sort();
    let mut first: Vec<String> = keys.clone();
    first.extend(indexed);
    let columns: Vec<Field> = names(&items, &first)
        .into_iter()
        .map(|name| {
            let r#type: String = match declared.iter().find(|(declared, _)| *declared == name) {
                Some((_, r#type)) => r#type.clone(),
                None => values::types(&items, &name).join(" | "),
            };
            let nullable: bool = !keys.contains(&name)
                && (items.is_empty() || items.iter().any(|item| !item.contains_key(&name)));

            Field {
                comment: None,
                default: None,
                name,
                nullable,
                r#type,
            }
        })
        .collect();

    let mut indexes: Vec<Index> = Vec::new();
    let mut bytes: i64 = 0;
    for index in table.global_secondary_indexes() {
        bytes += index.index_size_bytes.unwrap_or(0);
        let status: Option<&str> = index.index_status.as_ref().map(|status| status.as_str());
        indexes.push(described(
            index.index_name.clone().unwrap_or_default(),
            index.key_schema(),
            index.projection.as_ref(),
            "global",
            status,
        ));
    }
    for index in table.local_secondary_indexes() {
        bytes += index.index_size_bytes.unwrap_or(0);
        indexes.push(described(
            index.index_name.clone().unwrap_or_default(),
            index.key_schema(),
            index.projection.as_ref(),
            "local",
            None,
        ));
    }
    let data: i64 = table.table_size_bytes.unwrap_or(0);

    Ok(Definition {
        checks: Vec::new(),
        columns,
        comment: None,
        ddl: pretty(&ddl(object, &table)),
        foreign_keys: Vec::new(),
        indexes,
        kind: "table".to_string(),
        options: Options {
            actions: Vec::new(),
            comments: false,
            index_methods: Vec::new(),
            sections: Vec::new(),
            types: TYPES.iter().map(|name| name.to_string()).collect(),
        },
        primary_key: keys,
        referenced_by: Vec::new(),
        size: Some(Size {
            data,
            indexes: bytes,
            total: data + bytes,
        }),
        triggers: Vec::new(),
    })
}

pub async fn alter(session: &Session, params: &Alter) -> Result<Altered, Error> {
    let object: &str = required(&params.object, "object")?;
    alone(&params.changes)?;
    let change: &Edit = &params.changes[0];

    match change.op.as_str() {
        "create_table" => {
            let (attributes, schema): (Vec<AttributeDefinition>, Vec<KeySchemaElement>) =
                key(change).map_err(|err| format!("Change 1: {}", err))?;
            let mut request: Map<String, Value> = base(object, &attributes, &schema);
            request.insert("BillingMode".to_string(), json!("PAY_PER_REQUEST"));
            let statements: Vec<String> =
                vec![format!("CreateTable {}", pretty(&Value::Object(request)))];
            if params.preview {
                return Ok(Altered { statements });
            }

            session
                .client
                .create_table()
                .table_name(object)
                .set_attribute_definitions(Some(attributes))
                .set_key_schema(Some(schema))
                .billing_mode(BillingMode::PayPerRequest)
                .send()
                .await
                .map_err(|err| format!("Change 1: {}", clean(err)))?;
            for _ in 0..CREATE_WAIT {
                if session.describe(object).await?.table_status == Some(TableStatus::Active) {
                    break;
                }
                tokio::time::sleep(CREATE_POLL).await;
            }
            log::info!("Created table {}", object);

            Ok(Altered { statements })
        }
        "drop_table" => {
            let statements: Vec<String> = vec![format!(
                "DeleteTable {}",
                pretty(&json!({ "TableName": object }))
            )];
            if params.preview {
                return Ok(Altered { statements });
            }

            session
                .client
                .delete_table()
                .table_name(object)
                .send()
                .await
                .map_err(|err| format!("Change 1: {}", clean(err)))?;
            log::info!("Dropped table {}", object);

            Ok(Altered { statements })
        }
        "truncate_table" => Err(
            "DynamoDB can't truncate a table; drop and recreate it, or delete items with PartiQL"
                .into(),
        ),
        _ => Err(format!("Change 1: {}", UNSUPPORTED).into()),
    }
}

fn key(change: &Edit) -> Result<(Vec<AttributeDefinition>, Vec<KeySchemaElement>), Error> {
    let columns: Vec<Field> = list(&change.columns, "columns")?;
    let primary: &Vec<String> = need(&change.primary_key, "primary_key")?;
    if primary.is_empty() || primary.len() > 2 {
        return Err(KEY_SHAPE.into());
    }

    let mut attributes: Vec<AttributeDefinition> = Vec::new();
    let mut schema: Vec<KeySchemaElement> = Vec::new();
    for (position, name) in primary.iter().enumerate() {
        let r#type: String = columns
            .iter()
            .find(|column| column.name == *name)
            .map(|column| column.r#type.trim().to_ascii_uppercase())
            .unwrap_or_default();
        if !TYPES.contains(&r#type.as_str()) {
            return Err(format!("Key attribute {} must be S, N or B", name).into());
        }
        attributes.push(
            AttributeDefinition::builder()
                .attribute_name(name)
                .attribute_type(ScalarAttributeType::from(r#type.as_str()))
                .build()?,
        );
        schema.push(
            KeySchemaElement::builder()
                .attribute_name(name)
                .key_type(match position {
                    0 => KeyType::Hash,
                    _ => KeyType::Range,
                })
                .build()?,
        );
    }

    Ok((attributes, schema))
}

fn described(
    name: String,
    schema: &[KeySchemaElement],
    projection: Option<&Projection>,
    method: &str,
    status: Option<&str>,
) -> Index {
    let mut condition: Vec<String> = vec![format!("projection {}", projected(projection))];
    condition.extend(status.map(|status| format!("status {}", status)));

    Index {
        columns: ordered(schema),
        condition: Some(condition.join(", ")),
        method: Some(method.to_string()),
        name,
        primary: false,
        unique: false,
    }
}

fn projected(projection: Option<&Projection>) -> String {
    let kind: &str = projection
        .and_then(|projection| projection.projection_type.as_ref())
        .map_or("ALL", |kind| kind.as_str());
    let attributes: &[String] =
        projection.map_or(&[], |projection| projection.non_key_attributes());
    match attributes.is_empty() {
        true => kind.to_string(),
        false => format!("{} ({})", kind, attributes.join(", ")),
    }
}

fn base(
    name: &str,
    attributes: &[AttributeDefinition],
    schema: &[KeySchemaElement],
) -> Map<String, Value> {
    let mut request: Map<String, Value> = Map::new();
    request.insert("TableName".to_string(), json!(name));
    request.insert(
        "AttributeDefinitions".to_string(),
        Value::Array(
            attributes
                .iter()
                .map(|attribute| {
                    json!({
                        "AttributeName": attribute.attribute_name,
                        "AttributeType": attribute.attribute_type.as_str(),
                    })
                })
                .collect(),
        ),
    );
    request.insert("KeySchema".to_string(), key_schema(schema));

    request
}

fn key_schema(schema: &[KeySchemaElement]) -> Value {
    Value::Array(
        schema
            .iter()
            .map(|key| {
                json!({
                    "AttributeName": key.attribute_name,
                    "KeyType": key.key_type.as_str(),
                })
            })
            .collect(),
    )
}

fn projection(projection: Option<&Projection>) -> Value {
    let mut value: Map<String, Value> = Map::new();
    value.insert(
        "ProjectionType".to_string(),
        json!(
            projection
                .and_then(|projection| projection.projection_type.as_ref())
                .map_or("ALL", |kind| kind.as_str())
        ),
    );
    let attributes: &[String] =
        projection.map_or(&[], |projection| projection.non_key_attributes());
    if !attributes.is_empty() {
        value.insert("NonKeyAttributes".to_string(), json!(attributes));
    }

    Value::Object(value)
}

fn ddl(name: &str, table: &TableDescription) -> Value {
    let mut request: Map<String, Value> =
        base(name, table.attribute_definitions(), table.key_schema());
    let billing: &str = table
        .billing_mode_summary
        .as_ref()
        .and_then(|summary| summary.billing_mode.as_ref())
        .map_or("PROVISIONED", |mode| mode.as_str());
    request.insert("BillingMode".to_string(), json!(billing));
    let provisioned: bool = billing == "PROVISIONED";
    let throughput = |read: Option<i64>, write: Option<i64>| -> Value {
        json!({
            "ReadCapacityUnits": read.unwrap_or(0),
            "WriteCapacityUnits": write.unwrap_or(0),
        })
    };
    if let Some(capacity) = table
        .provisioned_throughput
        .as_ref()
        .filter(|_| provisioned)
    {
        request.insert(
            "ProvisionedThroughput".to_string(),
            throughput(capacity.read_capacity_units, capacity.write_capacity_units),
        );
    }

    let global: Vec<Value> = table
        .global_secondary_indexes()
        .iter()
        .map(|index| {
            let mut value: Map<String, Value> = Map::new();
            value.insert("IndexName".to_string(), json!(index.index_name));
            value.insert("KeySchema".to_string(), key_schema(index.key_schema()));
            value.insert(
                "Projection".to_string(),
                projection(index.projection.as_ref()),
            );
            if let Some(capacity) = index
                .provisioned_throughput
                .as_ref()
                .filter(|_| provisioned)
            {
                value.insert(
                    "ProvisionedThroughput".to_string(),
                    throughput(capacity.read_capacity_units, capacity.write_capacity_units),
                );
            }

            Value::Object(value)
        })
        .collect();
    if !global.is_empty() {
        request.insert("GlobalSecondaryIndexes".to_string(), Value::Array(global));
    }

    let local: Vec<Value> = table
        .local_secondary_indexes()
        .iter()
        .map(|index| {
            json!({
                "IndexName": index.index_name,
                "KeySchema": key_schema(index.key_schema()),
                "Projection": projection(index.projection.as_ref()),
            })
        })
        .collect();
    if !local.is_empty() {
        request.insert("LocalSecondaryIndexes".to_string(), Value::Array(local));
    }

    Value::Object(request)
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}
