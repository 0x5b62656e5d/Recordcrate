use super::{Session, TYPES, Table, cell, object_kind, quote};
use crate::Error;
use crate::engines::structure::{Definition, Field, Index, Options, Size};

const SECTIONS: [&str; 2] = ["columns", "indexes"];
pub const INDEX_METHODS: [&str; 5] = ["minmax", "set", "bloom_filter", "ngrambf_v1", "tokenbf_v1"];
pub const PRIMARY: &str = "primary";

const INDEXES_SQL: &str = "SELECT name, expr, type FROM system.data_skipping_indices \
    WHERE database = {database:String} AND table = {table:String} ORDER BY name";

const SIZE_SQL: &str = "SELECT sum(data_compressed_bytes), \
    sum(primary_key_size + secondary_indices_compressed_bytes), sum(bytes_on_disk) \
    FROM system.parts WHERE database = {database:String} AND table = {table:String} AND active";

pub async fn inspect(session: &Session, database: &str, object: &str) -> Result<Definition, Error> {
    let scope: [(&str, &str); 2] = [("database", database), ("table", object)];
    let table: Table = session.table(database, object).await?;
    let view: bool = object_kind(&table.engine) == "view";
    let columns: Vec<Field> = session.fields(database, object).await?;
    let primary_key: Vec<String> = if view { Vec::new() } else { table.primary_key };

    let mut indexes: Vec<Index> = Vec::new();
    if !primary_key.is_empty() {
        indexes.push(Index {
            columns: primary_key.clone(),
            condition: None,
            method: None,
            name: PRIMARY.to_string(),
            primary: true,
            unique: false,
        });
    }
    for row in session.rows(database, INDEXES_SQL, &scope).await? {
        indexes.push(Index {
            columns: vec![cell(&row, 1)],
            condition: None,
            method: Some(cell(&row, 2)),
            name: cell(&row, 0),
            primary: false,
            unique: false,
        });
    }

    let created: Vec<Vec<Option<String>>> = session
        .rows(
            database,
            &format!("SHOW CREATE TABLE {}.{}", quote(database), quote(object)),
            &[],
        )
        .await?;
    let ddl: String = format!(
        "{};",
        created.first().map(|row| cell(row, 0)).unwrap_or_default()
    );

    let size: Option<Size> = if !view && table.engine.contains("MergeTree") {
        let sizes: Vec<Vec<Option<String>>> = session.rows(database, SIZE_SQL, &scope).await?;
        let number = |index: usize| -> i64 {
            sizes
                .first()
                .and_then(|row| cell(row, index).parse::<i64>().ok())
                .unwrap_or_default()
        };

        Some(Size {
            data: number(0),
            indexes: number(1),
            total: number(2),
        })
    } else {
        None
    };

    Ok(Definition {
        checks: Vec::new(),
        columns,
        comment: table.comment,
        ddl,
        foreign_keys: Vec::new(),
        indexes,
        kind: object_kind(&table.engine).to_string(),
        options: Options {
            actions: Vec::new(),
            comments: true,
            index_methods: INDEX_METHODS
                .iter()
                .map(|method| method.to_string())
                .collect(),
            sections: SECTIONS.iter().map(|section| section.to_string()).collect(),
            types: TYPES.iter().map(|name| name.to_string()).collect(),
        },
        primary_key,
        referenced_by: Vec::new(),
        size,
        triggers: Vec::new(),
    })
}
