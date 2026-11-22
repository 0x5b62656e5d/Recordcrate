use super::{db_error, expression, flag, number, primary_key, quote, string, text};
use crate::Error;
use crate::engines::structure::{
    Check, Definition, Field, ForeignKey, Index, Options, Reference, SECTIONS, Size, Target,
    Trigger,
};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row};

pub const ACTIONS: [&str; 4] = ["no action", "restrict", "cascade", "set null"];
pub const INDEX_METHODS: [&str; 4] = ["btree", "hash", "fulltext", "spatial"];
pub const TYPES: [&str; 28] = [
    "bigint",
    "binary(16)",
    "bit(1)",
    "blob",
    "boolean",
    "char(36)",
    "date",
    "datetime",
    "decimal(10,2)",
    "double",
    "float",
    "int",
    "json",
    "longblob",
    "longtext",
    "mediumblob",
    "mediumint",
    "mediumtext",
    "smallint",
    "text",
    "time",
    "timestamp",
    "tinyblob",
    "tinyint",
    "tinytext",
    "varbinary(255)",
    "varchar(255)",
    "year",
];

const TABLE_SQL: &str = "SELECT TABLE_TYPE, TABLE_COMMENT, DATA_LENGTH, INDEX_LENGTH \
    FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
    AND TABLE_TYPE IN ('BASE TABLE', 'VIEW', 'SYSTEM VERSIONED')";

const FIELDS_SQL: &str = "SELECT COLUMN_NAME, COLUMN_TYPE, DATA_TYPE, IS_NULLABLE = 'YES', \
    COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT, GENERATION_EXPRESSION \
    FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
    ORDER BY ORDINAL_POSITION";

const INDEXES_SQL: &str = "SELECT INDEX_NAME, NON_UNIQUE = 0, COLUMN_NAME, INDEX_TYPE \
    FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
    ORDER BY INDEX_NAME = 'PRIMARY' DESC, INDEX_NAME, SEQ_IN_INDEX";

const FOREIGN_KEYS_SQL: &str = "SELECT k.CONSTRAINT_NAME, k.COLUMN_NAME, \
    k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, \
    r.UPDATE_RULE, r.DELETE_RULE \
    FROM information_schema.KEY_COLUMN_USAGE k \
    JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
        ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
        AND r.TABLE_NAME = k.TABLE_NAME \
    WHERE k.TABLE_SCHEMA = ? AND k.TABLE_NAME = ? AND k.REFERENCED_TABLE_NAME IS NOT NULL \
    ORDER BY k.CONSTRAINT_NAME, k.ORDINAL_POSITION";

const REFERENCED_BY_SQL: &str = "SELECT k.CONSTRAINT_NAME, k.TABLE_NAME, k.COLUMN_NAME, \
    k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE \
    FROM information_schema.KEY_COLUMN_USAGE k \
    JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
        ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
        AND r.TABLE_NAME = k.TABLE_NAME \
    WHERE k.TABLE_SCHEMA = ? AND k.REFERENCED_TABLE_SCHEMA = ? AND k.REFERENCED_TABLE_NAME = ? \
    AND k.TABLE_NAME <> ? \
    ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION";

const MYSQL_CHECKS_SQL: &str = "SELECT c.CONSTRAINT_NAME, c.CHECK_CLAUSE \
    FROM information_schema.TABLE_CONSTRAINTS t \
    JOIN information_schema.CHECK_CONSTRAINTS c \
        ON c.CONSTRAINT_SCHEMA = t.CONSTRAINT_SCHEMA AND c.CONSTRAINT_NAME = t.CONSTRAINT_NAME \
    WHERE t.TABLE_SCHEMA = ? AND t.TABLE_NAME = ? AND t.CONSTRAINT_TYPE = 'CHECK' \
    ORDER BY c.CONSTRAINT_NAME";

const MARIADB_CHECKS_SQL: &str = "SELECT CONSTRAINT_NAME, CHECK_CLAUSE, LEVEL = 'Column' \
    FROM information_schema.CHECK_CONSTRAINTS \
    WHERE CONSTRAINT_SCHEMA = ? AND TABLE_NAME = ? ORDER BY CONSTRAINT_NAME";

const TRIGGERS_SQL: &str = "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION \
    FROM information_schema.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ? \
    ORDER BY ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORDER";

pub struct Inspected {
    pub attributes: Vec<Attributes>,
    pub definition: Definition,
}

#[derive(Clone, Default)]
pub struct Attributes {
    pub check: Option<String>,
    pub generated: Option<String>,
    pub increments: bool,
    pub invisible: bool,
    pub on_update: Option<String>,
}

pub struct Flavor {
    pub checks: bool,
    pub mariadb: bool,
}

pub async fn inspect(
    conn: &mut Conn,
    server: &Flavor,
    database: &str,
    object: &str,
) -> Result<Inspected, Error> {
    let scope: (&str, &str) = (database, object);
    let table: Row = conn
        .exec_first(TABLE_SQL, scope)
        .await
        .map_err(db_error)?
        .ok_or_else(|| format!("No such table: {}.{}", database, object))?;
    let view: bool = string(&table, 0) == "VIEW";
    let data: i64 = number(&table, 2).unwrap_or_default();
    let indexes: i64 = number(&table, 3).unwrap_or_default();
    let (comment, size): (Option<String>, Option<Size>) = if view {
        (None, None)
    } else {
        (
            text(&table, 1).filter(|comment| !comment.is_empty()),
            Some(Size {
                data,
                indexes,
                total: data + indexes,
            }),
        )
    };

    let mut checks: Vec<Check> = Vec::new();
    let mut column_checks: Vec<(String, String)> = Vec::new();
    if server.checks && !view {
        let sql: &str = if server.mariadb {
            MARIADB_CHECKS_SQL
        } else {
            MYSQL_CHECKS_SQL
        };
        let rows: Vec<Row> = conn.exec(sql, scope).await.map_err(db_error)?;
        for row in &rows {
            if server.mariadb && flag(row, 2) {
                column_checks.push((string(row, 0), string(row, 1)));

                continue;
            }
            checks.push(Check {
                expression: string(row, 1),
                name: string(row, 0),
            });
        }
    }

    let rows: Vec<Row> = conn.exec(FIELDS_SQL, scope).await.map_err(db_error)?;
    let mut columns: Vec<Field> = Vec::new();
    let mut attributes: Vec<Attributes> = Vec::new();
    for row in &rows {
        let name: String = string(row, 0);
        let data_type: String = string(row, 2).to_ascii_lowercase();
        let extra: String = string(row, 5);
        let lower: String = extra.to_ascii_lowercase();
        let generation: String = string(row, 7);
        let storage: &str = if lower.contains("stored") || lower.contains("persistent") {
            "STORED"
        } else {
            "VIRTUAL"
        };
        let generated: Option<String> = if generation.is_empty() {
            None
        } else {
            Some(format!("GENERATED ALWAYS AS ({}) {}", generation, storage))
        };
        let on_update: Option<String> = lower
            .find("on update ")
            .map(|start| extra[start + "on update ".len()..].trim().to_string());

        attributes.push(Attributes {
            check: column_checks
                .iter()
                .find(|(column, _)| *column == name)
                .map(|(_, clause)| clause.clone()),
            increments: lower.contains("auto_increment"),
            invisible: lower.contains("invisible"),
            on_update,
            generated: generated.clone(),
        });
        columns.push(Field {
            comment: text(row, 6).filter(|comment| !comment.is_empty()),
            default: match generated {
                Some(_) => None,
                None => expression(server.mariadb, text(row, 4), &extra, &data_type),
            },
            name,
            nullable: flag(row, 3),
            r#type: string(row, 1),
        });
    }

    let mut indexes: Vec<Index> = Vec::new();
    for row in conn
        .exec::<Row, _, _>(INDEXES_SQL, scope)
        .await
        .map_err(db_error)?
    {
        let name: String = string(&row, 0);
        let column: Option<String> = text(&row, 2);
        match indexes.last_mut() {
            Some(index) if index.name == name => index.columns.extend(column),
            _ => indexes.push(Index {
                columns: column.into_iter().collect(),
                condition: None,
                method: Some(string(&row, 3).to_ascii_lowercase()),
                primary: name == "PRIMARY",
                name,
                unique: flag(&row, 1),
            }),
        }
    }

    let mut foreign_keys: Vec<ForeignKey> = Vec::new();
    for row in conn
        .exec::<Row, _, _>(FOREIGN_KEYS_SQL, scope)
        .await
        .map_err(db_error)?
    {
        let name: String = string(&row, 0);
        match foreign_keys.last_mut() {
            Some(key) if key.name == name => {
                key.columns.push(string(&row, 1));
                key.references.columns.push(string(&row, 4));
            }
            _ => {
                let schema: String = string(&row, 2);
                foreign_keys.push(ForeignKey {
                    columns: vec![string(&row, 1)],
                    name,
                    on_delete: string(&row, 6).to_lowercase(),
                    on_update: string(&row, 5).to_lowercase(),
                    references: Target {
                        columns: vec![string(&row, 4)],
                        schema: if schema == database {
                            None
                        } else {
                            Some(schema)
                        },
                        table: string(&row, 3),
                    },
                });
            }
        }
    }

    let mut referenced_by: Vec<Reference> = Vec::new();
    for row in conn
        .exec::<Row, _, _>(REFERENCED_BY_SQL, (database, database, object, object))
        .await
        .map_err(db_error)?
    {
        let name: String = string(&row, 0);
        let table: String = string(&row, 1);
        match referenced_by.last_mut() {
            Some(key) if key.name == name && key.table == table => {
                key.columns.push(string(&row, 2));
                key.references.push(string(&row, 3));
            }
            _ => referenced_by.push(Reference {
                columns: vec![string(&row, 2)],
                name,
                on_delete: string(&row, 5).to_lowercase(),
                on_update: string(&row, 4).to_lowercase(),
                references: vec![string(&row, 3)],
                schema: None,
                table,
            }),
        }
    }

    let mut triggers: Vec<Trigger> = Vec::new();
    for row in conn
        .exec::<Row, _, _>(TRIGGERS_SQL, scope)
        .await
        .map_err(db_error)?
    {
        let name: String = string(&row, 0);
        let shown: Option<Row> = conn
            .query_first(format!(
                "SHOW CREATE TRIGGER {}.{}",
                quote(database),
                quote(&name)
            ))
            .await
            .map_err(db_error)?;
        triggers.push(Trigger {
            definition: shown.and_then(|shown| text(&shown, 2)).unwrap_or_default(),
            enabled: true,
            events: vec![string(&row, 2).to_lowercase()],
            name,
            timing: string(&row, 1).to_lowercase(),
        });
    }

    let show: &str = if view {
        "SHOW CREATE VIEW"
    } else {
        "SHOW CREATE TABLE"
    };
    let created: Option<Row> = conn
        .query_first(format!("{} {}.{}", show, quote(database), quote(object)))
        .await
        .map_err(db_error)?;
    let mut parts: Vec<String> = vec![
        created
            .and_then(|created| text(&created, 1))
            .unwrap_or_default(),
    ];
    parts.extend(triggers.iter().map(|trigger| trigger.definition.clone()));
    let ddl: String = parts
        .iter()
        .map(|part| format!("{};", part))
        .collect::<Vec<String>>()
        .join("\n\n");

    Ok(Inspected {
        attributes,
        definition: Definition {
            checks,
            columns,
            comment,
            ddl,
            foreign_keys,
            indexes,
            kind: if view { "view" } else { "table" }.to_string(),
            options: Options {
                actions: ACTIONS.iter().map(|action| action.to_string()).collect(),
                comments: true,
                index_methods: INDEX_METHODS
                    .iter()
                    .map(|method| method.to_string())
                    .collect(),
                sections: SECTIONS.iter().map(|section| section.to_string()).collect(),
                types: TYPES.iter().map(|name| name.to_string()).collect(),
            },
            primary_key: if view {
                Vec::new()
            } else {
                primary_key(conn, database, object).await?
            },
            referenced_by,
            size,
            triggers,
        },
    })
}
