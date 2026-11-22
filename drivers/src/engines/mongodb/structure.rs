use super::apply::target;
use super::execute::create_index;
use super::{ID, Session, TYPES, info, is_view, literal, sample, values};
use crate::Error;
use crate::engines::required;
use crate::engines::structure::{
    Altered, Definition, Field, Index, Options, Size, alone, label, named, need,
};
use crate::params::{Alter, Edit, Structure};
use bson::{Bson, Document, doc};
use futures_util::TryStreamExt;
use mongodb::{Collection, Database};

const ID_INDEX: &str = "_id_";
const INDEX_KEYS: [&str; 5] = ["v", "key", "name", "ns", "unique"];
pub const METHODS: [&str; 6] = [
    "ascending",
    "descending",
    "hashed",
    "text",
    "2dsphere",
    "2d",
];
const SECTIONS: [&str; 1] = ["indexes"];

pub struct Step {
    pub change: usize,
    pub edit: Action,
    pub shell: String,
}

pub enum Action {
    Create,
    CreateIndex(Document, Document),
    Drop,
    DropIndex(String),
    Truncate,
}

pub async fn structure(session: &Session, params: &Structure) -> Result<Definition, Error> {
    let object: &str = required(&params.object, "object")?;
    let database: Database = session.client.database(&params.database);
    let info: Document = info(&database, object).await?;
    let view: bool = is_view(&info);
    let collection: Collection<Document> = database.collection(object);
    let documents: Vec<Document> = sample(&collection).await?;
    let raw: Vec<Document> = match view {
        true => Vec::new(),
        false => raw_indexes(&database, object).await?,
    };
    let size: Option<Size> = match view {
        true => None,
        false => size(&collection).await,
    };

    Ok(Definition {
        checks: Vec::new(),
        columns: fields(&documents),
        comment: None,
        ddl: ddl(object, &info, &raw),
        foreign_keys: Vec::new(),
        indexes: raw.iter().map(index).collect(),
        kind: if view { "view" } else { "table" }.to_string(),
        options: Options {
            actions: Vec::new(),
            comments: false,
            index_methods: METHODS.iter().map(|method| method.to_string()).collect(),
            sections: SECTIONS.iter().map(|section| section.to_string()).collect(),
            types: TYPES.iter().map(|name| name.to_string()).collect(),
        },
        primary_key: match view {
            true => Vec::new(),
            false => vec![ID.to_string()],
        },
        referenced_by: Vec::new(),
        size,
        triggers: Vec::new(),
    })
}

pub async fn alter(session: &Session, params: &Alter) -> Result<Altered, Error> {
    let object: &str = required(&params.object, "object")?;
    alone(&params.changes)?;
    let steps: Vec<Step> = params
        .changes
        .iter()
        .enumerate()
        .map(|(index, change)| {
            plan(object, change, index + 1)
                .map_err(|err| format!("Change {}: {}", index + 1, err).into())
        })
        .collect::<Result<Vec<Step>, Error>>()?;
    let statements: Vec<String> = steps.iter().map(|step| step.shell.clone()).collect();
    if params.preview {
        return Ok(Altered { statements });
    }

    let database: Database = session.client.database(&params.database);
    let mut applied: Vec<usize> = Vec::new();
    for step in &steps {
        if let Err(err) = run(&database, object, &step.edit).await {
            let message: String = format!("Change {}: {}", step.change, super::clean(err));
            if applied.is_empty() {
                return Err(message.into());
            }

            return Err(format!(
                "{} ({} already applied)",
                message,
                label(&applied).to_lowercase()
            )
            .into());
        }
        applied.push(step.change);
    }
    log::info!("Altered {} with {} changes", object, steps.len());

    Ok(Altered { statements })
}

fn plan(object: &str, change: &Edit, number: usize) -> Result<Step, Error> {
    let collection: String = target(object);
    let (edit, shell): (Action, String) = match change.op.as_str() {
        "add_index" => {
            let index: &Index = need(&change.index, "index")?;
            let (keys, options): (Document, Document) = spec(index)?;
            let shell: String = format!(
                "{}.createIndex({}, {})",
                collection,
                values::object(&keys),
                values::object(&options)
            );

            (Action::CreateIndex(keys, options), shell)
        }
        "drop_index" => {
            let name: &str = named(&change.name, "name")?;
            let shell: String = format!("{}.dropIndex({})", collection, values::string(name));

            (Action::DropIndex(name.to_string()), shell)
        }
        "create_table" => (
            Action::Create,
            format!("db.createCollection({})", values::string(object)),
        ),
        "drop_table" => (Action::Drop, format!("{}.drop()", collection)),
        "truncate_table" => (Action::Truncate, format!("{}.deleteMany({{}})", collection)),
        "add_column" | "alter_column" | "drop_column" => {
            return Err(
                "MongoDB fields come from the documents, so they can't be changed here".into(),
            );
        }
        op => return Err(format!("MongoDB collections don't support {}", op).into()),
    };

    Ok(Step {
        change: number,
        edit,
        shell,
    })
}

async fn run(database: &Database, object: &str, edit: &Action) -> Result<(), Error> {
    match edit {
        Action::Create => database.create_collection(object).await?,
        Action::CreateIndex(keys, options) => {
            create_index(database, object, keys.clone(), options.clone()).await?;
        }
        Action::Drop => database.collection::<Document>(object).drop().await?,
        Action::DropIndex(name) => {
            database
                .run_command(doc! { "dropIndexes": object, "index": name.as_str() })
                .await?;
        }
        Action::Truncate => {
            database
                .collection::<Document>(object)
                .delete_many(doc! {})
                .await?;
        }
    }

    Ok(())
}

fn spec(index: &Index) -> Result<(Document, Document), Error> {
    let fallback: &str = index.method.as_deref().unwrap_or(METHODS[0]);
    let mut keys: Document = Document::new();
    for column in &index.columns {
        let (field, method): (&str, &str) = match column.trim().rsplit_once(' ') {
            Some((field, method)) if METHODS.contains(&method) => (field.trim(), method),
            _ => (column.trim(), fallback),
        };
        let value: Bson = match method {
            "ascending" => Bson::Int32(1),
            "descending" => Bson::Int32(-1),
            method => Bson::String(method.to_string()),
        };
        keys.insert(field, value);
    }
    if keys.is_empty() {
        return Err("An index needs at least one key".into());
    }

    let mut options: Document = doc! { "name": index.name.as_str() };
    if index.unique {
        options.insert("unique", true);
    }
    if let Some(condition) = index
        .condition
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        options.extend(literal::document(condition)?);
    }

    Ok((keys, options))
}

async fn raw_indexes(database: &Database, object: &str) -> Result<Vec<Document>, Error> {
    let reply: Document = database.run_command(doc! { "listIndexes": object }).await?;
    let batch: &Vec<Bson> = reply.get_document("cursor")?.get_array("firstBatch")?;

    Ok(batch
        .iter()
        .filter_map(Bson::as_document)
        .cloned()
        .collect())
}

fn index(raw: &Document) -> Index {
    let name: String = raw.get_str("name").unwrap_or_default().to_string();
    let keys: Vec<(String, String)> = raw
        .get_document("key")
        .map(|keys| {
            keys.iter()
                .map(|(field, value)| (field.clone(), method(value)))
                .collect()
        })
        .unwrap_or_default();
    let uniform: Option<&String> = match keys.first() {
        Some((_, first)) if keys.iter().all(|(_, method)| method == first) => Some(first),
        _ => None,
    };
    let columns: Vec<String> = keys
        .iter()
        .map(|(field, method)| match uniform {
            Some(_) => field.clone(),
            None => format!("{} {}", field, method),
        })
        .collect();
    let mut options: Document = raw.clone();
    for key in INDEX_KEYS {
        options.remove(key);
    }
    let primary: bool = name == ID_INDEX;

    Index {
        columns,
        condition: match options.is_empty() {
            true => None,
            false => Some(values::object(&options)),
        },
        method: uniform.cloned(),
        name,
        primary,
        unique: primary || raw.get_bool("unique").unwrap_or(false),
    }
}

fn method(value: &Bson) -> String {
    let method: &str = match value {
        Bson::String(text) => text,
        Bson::Int32(number) if *number < 0 => "descending",
        Bson::Int64(number) if *number < 0 => "descending",
        Bson::Double(number) if *number < 0.0 => "descending",
        _ => "ascending",
    };

    method.to_string()
}

fn fields(documents: &[Document]) -> Vec<Field> {
    let mut names: Vec<String> = vec![ID.to_string()];
    for document in documents {
        for key in document.keys() {
            if !names.contains(key) {
                names.push(key.clone());
            }
        }
    }

    names
        .into_iter()
        .map(|name| {
            let types: Vec<&str> = values::types(documents, &name);
            let nullable: bool = documents.iter().any(|document| {
                matches!(
                    document.get(&name),
                    None | Some(Bson::Null | Bson::Undefined)
                )
            });

            Field {
                comment: None,
                default: None,
                nullable: nullable && name != ID,
                r#type: values::described(&types),
                name,
            }
        })
        .collect()
}

fn ddl(object: &str, info: &Document, indexes: &[Document]) -> String {
    let options: Document = info.get_document("options").cloned().unwrap_or_default();
    if is_view(info) {
        let mut rest: Document = options.clone();
        let source: Bson = rest.remove("viewOn").unwrap_or(Bson::Null);
        let pipeline: Bson = rest.remove("pipeline").unwrap_or(Bson::Array(Vec::new()));
        let mut arguments: Vec<String> = vec![
            values::string(object),
            values::shell(&source),
            values::shell(&pipeline),
        ];
        if !rest.is_empty() {
            arguments.push(values::object(&rest));
        }

        return format!("db.createView({})", arguments.join(", "));
    }

    let mut lines: Vec<String> = vec![match options.is_empty() {
        true => format!("db.createCollection({})", values::string(object)),
        false => format!(
            "db.createCollection({}, {})",
            values::string(object),
            values::object(&options)
        ),
    }];
    for raw in indexes {
        if raw.get_str("name").ok() == Some(ID_INDEX) {
            continue;
        }
        let keys: Document = raw.get_document("key").cloned().unwrap_or_default();
        let mut rest: Document = raw.clone();
        rest.remove("v");
        rest.remove("key");
        lines.push(format!(
            "{}.createIndex({}, {})",
            target(object),
            values::object(&keys),
            values::object(&rest)
        ));
    }

    lines.join("\n")
}

async fn size(collection: &Collection<Document>) -> Option<Size> {
    let stats: Vec<Document> = collection
        .aggregate([doc! { "$collStats": { "storageStats": {} } }])
        .await
        .ok()?
        .try_collect()
        .await
        .ok()?;
    let storage: &Document = stats.first()?.get_document("storageStats").ok()?;
    let number = |name: &str| -> i64 {
        match storage.get(name) {
            Some(Bson::Int32(number)) => i64::from(*number),
            Some(Bson::Int64(number)) => *number,
            Some(Bson::Double(number)) => *number as i64,
            _ => 0,
        }
    };
    let data: i64 = number("storageSize");
    let indexes: i64 = number("totalIndexSize");

    Some(Size {
        data,
        indexes,
        total: data + indexes,
    })
}
