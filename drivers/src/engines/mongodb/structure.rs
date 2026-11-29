use super::apply::target;
use super::execute::create_index;
use super::{ID, Session, TYPES, info, is_view, literal, sample, values};
use crate::Error;
use crate::engines::reconnect;
use crate::engines::structure::{
    Altered, Definition, Field, Index, Options, Size, alone, label, named, need,
};
use crate::engines::{required, unrenderable};
use crate::params::{Alter, Edit, Source, Structure};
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
    Copy(String),
    Create,
    CreateIndex(String, Document, Document),
    CreateLike(String, Document),
    Drop,
    DropIndex(String),
    Rename(String),
    Truncate,
}

struct Original {
    indexes: Vec<Document>,
    options: Document,
}

pub async fn definition(session: &Session, params: &Source) -> Result<String, Error> {
    if params.kind != "view" {
        return Err(unrenderable("MongoDB", &params.kind));
    }
    let database: Database = session.client().await.database(&params.database);
    let info: Document = info(&database, &params.object).await?;
    if !is_view(&info) {
        return Err(format!("No such view: {}", params.object).into());
    }
    let options: Document = info.get_document("options").cloned().unwrap_or_default();
    let mut command: Document = doc! { "collMod": params.object.as_str() };
    command.extend(options);

    Ok(format!("db.runCommand({})", values::object(&command)))
}

pub async fn structure(session: &Session, params: &Structure) -> Result<Definition, Error> {
    let object: &str = required(&params.object, "object")?;
    let database: Database = session.client().await.database(&params.database);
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
    let database: Database = session.client().await.database(&params.database);
    let copying: bool = params
        .changes
        .iter()
        .any(|change| change.op == "copy_table");
    let original: Option<Original> = match copying {
        true => {
            let info: Document = info(&database, object).await?;
            if is_view(&info) {
                return Err("Views can't be copied".into());
            }

            Some(Original {
                indexes: raw_indexes(&database, object).await?,
                options: info.get_document("options").cloned().unwrap_or_default(),
            })
        }
        false => None,
    };
    let mut steps: Vec<Step> = Vec::new();
    for (index, change) in params.changes.iter().enumerate() {
        let planned: Vec<Step> = plan(object, change, index + 1, original.as_ref())
            .map_err(|err| -> Error { format!("Change {}: {}", index + 1, err).into() })?;
        steps.extend(planned);
    }
    let statements: Vec<String> = steps.iter().map(|step| step.shell.clone()).collect();
    if params.preview {
        return Ok(Altered { statements });
    }

    let admin: Database = session.client().await.database("admin");
    let mut applied: Vec<usize> = Vec::new();
    for step in &steps {
        if let Err(err) = run(&database, &admin, object, &step.edit).await {
            let err: Error = super::clean(err);
            if reconnect::is_lost(&err) && applied.is_empty() {
                return Err(err);
            }
            let message: String = format!("Change {}: {}", step.change, err);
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
        if !applied.contains(&step.change) {
            applied.push(step.change);
        }
    }
    log::info!("Altered {} with {} changes", object, steps.len());

    Ok(Altered { statements })
}

fn plan(
    object: &str,
    change: &Edit,
    number: usize,
    original: Option<&Original>,
) -> Result<Vec<Step>, Error> {
    let collection: String = target(object);
    let step = |edit: Action, shell: String| Step {
        change: number,
        edit,
        shell,
    };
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

            (
                Action::CreateIndex(object.to_string(), keys, options),
                shell,
            )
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
        "rename_table" => {
            let name: &str = named(&change.name, "name")?;
            let shell: String =
                format!("{}.renameCollection({})", collection, values::string(name));

            (Action::Rename(name.to_string()), shell)
        }
        "copy_table" => {
            let name: &str = named(&change.name, "name")?;
            let original: &Original = original.ok_or("Nothing to copy")?;
            let shell: String = match original.options.is_empty() {
                true => format!("db.createCollection({})", values::string(name)),
                false => format!(
                    "db.createCollection({}, {})",
                    values::string(name),
                    values::object(&original.options)
                ),
            };
            let mut steps: Vec<Step> = vec![step(
                Action::CreateLike(name.to_string(), original.options.clone()),
                shell,
            )];
            for raw in &original.indexes {
                if raw.get_str("name").ok() == Some(ID_INDEX) {
                    continue;
                }
                let keys: Document = raw.get_document("key").cloned().unwrap_or_default();
                let mut options: Document = raw.clone();
                for key in ["v", "key", "ns"] {
                    options.remove(key);
                }
                let shell: String = format!(
                    "{}.createIndex({}, {})",
                    target(name),
                    values::object(&keys),
                    values::object(&options)
                );
                steps.push(step(
                    Action::CreateIndex(name.to_string(), keys, options),
                    shell,
                ));
            }
            if change.data {
                let shell: String = format!(
                    "{}.aggregate([{{ $out: {} }}])",
                    collection,
                    values::string(name)
                );
                steps.push(step(Action::Copy(name.to_string()), shell));
            }

            return Ok(steps);
        }
        "add_column" | "alter_column" | "drop_column" => {
            return Err(
                "MongoDB fields come from the documents, so they can't be changed here".into(),
            );
        }
        op => return Err(format!("MongoDB collections don't support {}", op).into()),
    };

    Ok(vec![step(edit, shell)])
}

async fn run(
    database: &Database,
    admin: &Database,
    object: &str,
    edit: &Action,
) -> Result<(), Error> {
    match edit {
        Action::Copy(name) => {
            database
                .collection::<Document>(object)
                .aggregate([doc! { "$out": name.as_str() }])
                .await?;
        }
        Action::Create => database.create_collection(object).await?,
        Action::CreateIndex(collection, keys, options) => {
            create_index(database, collection, keys.clone(), options.clone()).await?;
        }
        Action::CreateLike(name, options) => {
            let mut command: Document = doc! { "create": name.as_str() };
            command.extend(options.clone());
            database.run_command(command).await?;
        }
        Action::Drop => database.collection::<Document>(object).drop().await?,
        Action::DropIndex(name) => {
            database
                .run_command(doc! { "dropIndexes": object, "index": name.as_str() })
                .await?;
        }
        Action::Rename(name) => {
            let from: String = format!("{}.{}", database.name(), object);
            let to: String = format!("{}.{}", database.name(), name);
            admin
                .run_command(doc! { "renameCollection": from, "to": to })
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
