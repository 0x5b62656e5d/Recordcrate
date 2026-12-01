use super::{Cells, TYPES, db_error, number, rows, text};
use crate::Error;
use crate::engines::structure::{
    self, Check, Definition, Field, ForeignKey, Index, Options, Size, Target, Trigger,
};
use crate::engines::{Reference, quote, string_literal};
use oracledb::Connection;
use std::collections::HashMap;

pub const ACTIONS: [&str; 3] = ["no action", "cascade", "set null"];
pub const INDEX_METHODS: [&str; 2] = ["btree", "bitmap"];
const MISSING_DEPENDENT: &str = "ORA-31608";

const COLUMNS_SQL: &str = "SELECT c.column_name, c.data_type, c.data_type_owner, c.data_length, \
    c.data_precision, c.data_scale, c.char_length, c.char_used, c.nullable, c.data_default, \
    c.virtual_column, c.identity_column, i.generation_type, m.comments \
    FROM all_tab_cols c \
    LEFT JOIN all_tab_identity_cols i ON i.owner = c.owner AND i.table_name = c.table_name \
        AND i.column_name = c.column_name \
    LEFT JOIN all_col_comments m ON m.owner = c.owner AND m.table_name = c.table_name \
        AND m.column_name = c.column_name \
    WHERE c.owner = :1 AND c.table_name = :2 AND c.hidden_column = 'NO' \
    ORDER BY c.column_id";

const PRIMARY_KEY_SQL: &str = "SELECT cc.column_name FROM all_constraints c \
    JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
    WHERE c.owner = :1 AND c.table_name = :2 AND c.constraint_type = 'P' \
    ORDER BY cc.position";

const REFERENCES_SQL: &str = "SELECT cc.column_name, rc.owner, rc.table_name, rcc.column_name \
    FROM all_constraints c \
    JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
    JOIN all_constraints rc ON rc.owner = c.r_owner AND rc.constraint_name = c.r_constraint_name \
    JOIN all_cons_columns rcc ON rcc.owner = rc.owner AND rcc.constraint_name = rc.constraint_name \
        AND rcc.position = cc.position \
    WHERE c.owner = :1 AND c.table_name = :2 AND c.constraint_type = 'R' \
    AND (SELECT COUNT(*) FROM all_cons_columns x \
        WHERE x.owner = c.owner AND x.constraint_name = c.constraint_name) = 1 \
    ORDER BY c.constraint_name";

const KIND_SQL: &str = "SELECT 'table' FROM all_tables t WHERE t.owner = :1 AND t.table_name = :2 \
    AND NOT EXISTS (SELECT 1 FROM all_mviews m WHERE m.owner = t.owner AND m.mview_name = t.table_name) \
    UNION ALL SELECT 'view' FROM all_views WHERE owner = :1 AND view_name = :2 \
    UNION ALL SELECT 'materialized_view' FROM all_mviews WHERE owner = :1 AND mview_name = :2";

const COMMENT_SQL: &str =
    "SELECT comments FROM all_tab_comments WHERE owner = :1 AND table_name = :2";

const CONSTRAINTS_SQL: &str = "SELECT c.constraint_name, c.constraint_type, c.search_condition, \
    c.index_name, c.delete_rule, c.generated, rc.owner, rc.table_name, \
    (SELECT LISTAGG(cc.column_name, ',') WITHIN GROUP (ORDER BY cc.position) FROM all_cons_columns cc \
        WHERE cc.owner = c.owner AND cc.constraint_name = c.constraint_name), \
    (SELECT LISTAGG(rcc.column_name, ',') WITHIN GROUP (ORDER BY rcc.position) FROM all_cons_columns rcc \
        WHERE rcc.owner = rc.owner AND rcc.constraint_name = rc.constraint_name) \
    FROM all_constraints c \
    LEFT JOIN all_constraints rc ON rc.owner = c.r_owner AND rc.constraint_name = c.r_constraint_name \
    WHERE c.owner = :1 AND c.table_name = :2 AND c.constraint_type IN ('P', 'U', 'R', 'C') \
    ORDER BY c.constraint_name";

const INDEXES_SQL: &str = "SELECT i.index_name, i.uniqueness, i.index_type, ic.column_name, \
    ic.descend, e.column_expression \
    FROM all_indexes i \
    JOIN all_ind_columns ic ON ic.index_owner = i.owner AND ic.index_name = i.index_name \
    LEFT JOIN all_ind_expressions e ON e.index_owner = ic.index_owner \
        AND e.index_name = ic.index_name AND e.column_position = ic.column_position \
    WHERE i.table_owner = :1 AND i.table_name = :2 AND i.index_type NOT IN ('LOB', 'IOT - TOP') \
    ORDER BY i.index_name, ic.column_position";

const REFERENCED_BY_SQL: &str = "SELECT c.constraint_name, c.owner, c.table_name, c.delete_rule, \
    (SELECT LISTAGG(cc.column_name, ',') WITHIN GROUP (ORDER BY cc.position) FROM all_cons_columns cc \
        WHERE cc.owner = c.owner AND cc.constraint_name = c.constraint_name), \
    (SELECT LISTAGG(rcc.column_name, ',') WITHIN GROUP (ORDER BY rcc.position) FROM all_cons_columns rcc \
        WHERE rcc.owner = rc.owner AND rcc.constraint_name = rc.constraint_name) \
    FROM all_constraints c \
    JOIN all_constraints rc ON rc.owner = c.r_owner AND rc.constraint_name = c.r_constraint_name \
    WHERE c.constraint_type = 'R' AND rc.owner = :1 AND rc.table_name = :2 \
    AND NOT (c.owner = :1 AND c.table_name = :2) \
    ORDER BY c.owner, c.table_name, c.constraint_name";

const TRIGGERS_SQL: &str = "SELECT trigger_name, trigger_type, triggering_event, status, \
    description, when_clause, trigger_body FROM all_triggers \
    WHERE table_owner = :1 AND table_name = :2 AND base_object_type IN ('TABLE', 'VIEW') \
    ORDER BY trigger_name";

const SIZE_SQL: &str = "SELECT \
    NVL((SELECT SUM(bytes) FROM user_segments WHERE segment_name = :1), 0) \
    + NVL((SELECT SUM(s.bytes) FROM user_segments s JOIN user_lobs l \
        ON s.segment_name IN (l.segment_name, l.index_name) WHERE l.table_name = :1), 0), \
    NVL((SELECT SUM(s.bytes) FROM user_segments s JOIN user_indexes i \
        ON s.segment_name = i.index_name WHERE i.table_name = :1 AND i.index_type <> 'LOB'), 0) \
    FROM dual";

const TRANSFORM_SQL: &str = "BEGIN \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'DEFAULT', TRUE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'PRETTY', TRUE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SQLTERMINATOR', :1); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SEGMENT_ATTRIBUTES', FALSE); \
    END;";

pub struct Column {
    pub comment: Option<String>,
    pub default: Option<String>,
    pub identity: Option<String>,
    pub name: String,
    pub nullable: bool,
    pub r#type: String,
    pub virtual_column: bool,
}

pub struct Inspected {
    pub columns: Vec<Column>,
    pub constraints: HashMap<String, String>,
    pub definition: Definition,
}

pub fn columns(connection: &Connection, schema: &str, object: &str) -> Result<Vec<Column>, Error> {
    let found: Vec<Cells> = rows(connection, COLUMNS_SQL, &[&schema, &object])?;

    Ok(found
        .iter()
        .map(|row| {
            let identity: Option<String> = row
                .get(12)
                .cloned()
                .flatten()
                .map(|generation| format!("GENERATED {} AS IDENTITY", generation));
            let virtual_column: bool = text(row, 10) == "YES";
            let default: Option<String> = match &identity {
                Some(identity) => Some(identity.clone()),
                None => row
                    .get(9)
                    .cloned()
                    .flatten()
                    .map(|default| default.trim().to_string())
                    .filter(|default| !default.is_empty() && !default.eq_ignore_ascii_case("NULL")),
            };

            Column {
                comment: row.get(13).cloned().flatten(),
                default,
                identity,
                name: text(row, 0),
                nullable: text(row, 8) == "Y",
                r#type: full_type(row, schema),
                virtual_column,
            }
        })
        .collect())
}

fn full_type(row: &Cells, schema: &str) -> String {
    let base: String = text(row, 1);
    let owner: String = text(row, 2);
    let length: Option<i64> = number(row, 3);
    let precision: Option<i64> = number(row, 4);
    let scale: Option<i64> = number(row, 5);
    let characters: Option<i64> = number(row, 6);
    let semantics: String = text(row, 7);

    match base.as_str() {
        "VARCHAR2" | "CHAR" => match (characters, semantics.as_str()) {
            (Some(characters), "C") => format!("{}({} CHAR)", base, characters),
            (Some(characters), _) => format!("{}({})", base, characters),
            (None, _) => base,
        },
        "NVARCHAR2" | "NCHAR" => match characters {
            Some(characters) => format!("{}({})", base, characters),
            None => base,
        },
        "RAW" | "UROWID" => match length {
            Some(length) => format!("{}({})", base, length),
            None => base,
        },
        "NUMBER" => match (precision, scale) {
            (None, None) => base,
            (None, Some(0)) => "INTEGER".to_string(),
            (None, Some(scale)) => format!("NUMBER(*,{})", scale),
            (Some(precision), Some(0)) | (Some(precision), None) => {
                format!("NUMBER({})", precision)
            }
            (Some(precision), Some(scale)) => format!("NUMBER({},{})", precision, scale),
        },
        "FLOAT" => match precision {
            Some(precision) => format!("FLOAT({})", precision),
            None => base,
        },
        _ if !owner.is_empty() && owner != "SYS" && owner != "PUBLIC" && owner != schema => {
            format!("{}.{}", quote(&owner), quote(&base))
        }
        _ => base,
    }
}

pub fn primary_key(
    connection: &Connection,
    schema: &str,
    object: &str,
) -> Result<Vec<String>, Error> {
    let found: Vec<Cells> = rows(connection, PRIMARY_KEY_SQL, &[&schema, &object])?;

    Ok(found.iter().map(|row| text(row, 0)).collect())
}

pub fn references(
    connection: &Connection,
    schema: &str,
    object: &str,
) -> Result<HashMap<String, Reference>, Error> {
    let found: Vec<Cells> = rows(connection, REFERENCES_SQL, &[&schema, &object])?;
    let mut references: HashMap<String, Reference> = HashMap::new();
    for row in &found {
        references.entry(text(row, 0)).or_insert(Reference {
            column: text(row, 3),
            schema: Some(text(row, 1)),
            table: text(row, 2),
        });
    }

    Ok(references)
}

pub fn inspect(
    connection: &Connection,
    user: &str,
    schema: &str,
    object: &str,
) -> Result<Inspected, Error> {
    let kinds: Vec<Cells> = rows(connection, KIND_SQL, &[&schema, &object])?;
    let kind: String = match kinds.first() {
        Some(row) => text(row, 0),
        None => return Err(format!("No such table: {}.{}", schema, object).into()),
    };
    let fields: Vec<Column> = columns(connection, schema, object)?;
    let comment: Option<String> = rows(connection, COMMENT_SQL, &[&schema, &object])?
        .first()
        .and_then(|row| row.first().cloned().flatten());

    let mut primary_key: Vec<String> = Vec::new();
    let mut foreign_keys: Vec<ForeignKey> = Vec::new();
    let mut checks: Vec<Check> = Vec::new();
    let mut constraints: HashMap<String, String> = HashMap::new();
    let mut primary_index: Option<String> = None;
    let mut unique_constraints: Vec<(String, Vec<String>)> = Vec::new();
    for row in rows(connection, CONSTRAINTS_SQL, &[&schema, &object])? {
        let name: String = text(&row, 0);
        let columns: Vec<String> = split(&text(&row, 8));
        match text(&row, 1).as_str() {
            "P" => {
                primary_key = columns;
                primary_index = row.get(3).cloned().flatten();
                if let Some(index) = &primary_index {
                    constraints.insert(index.clone(), name);
                }
            }
            "U" => {
                if let Some(index) = row.get(3).cloned().flatten() {
                    constraints.insert(index, name.clone());
                }
                unique_constraints.push((name, columns));
            }
            "R" => foreign_keys.push(ForeignKey {
                columns,
                name,
                on_delete: text(&row, 4).to_lowercase(),
                on_update: "no action".to_string(),
                references: Target {
                    columns: split(&text(&row, 9)),
                    schema: Some(text(&row, 6)),
                    table: text(&row, 7),
                },
            }),
            _ => {
                let expression: String = text(&row, 2).trim().to_string();
                if !is_not_null(&expression) {
                    checks.push(Check { expression, name });
                }
            }
        }
    }

    let mut indexes: Vec<Index> = Vec::new();
    for row in rows(connection, INDEXES_SQL, &[&schema, &object])? {
        let name: String = text(&row, 0);
        let column: String = match row.get(5).cloned().flatten() {
            Some(expression) if text(&row, 4) == "DESC" => {
                format!("{} DESC", unquoted(expression.trim()))
            }
            Some(expression) => expression.trim().to_string(),
            None => text(&row, 3),
        };
        match indexes.last_mut() {
            Some(index) if index.name == name => index.columns.push(column),
            _ => indexes.push(Index {
                columns: vec![column],
                condition: None,
                method: Some(
                    if text(&row, 2).contains("BITMAP") {
                        "bitmap"
                    } else {
                        "btree"
                    }
                    .to_string(),
                ),
                primary: primary_index.as_deref() == Some(name.as_str()),
                name,
                unique: text(&row, 1) == "UNIQUE",
            }),
        }
    }

    let referenced_by: Vec<structure::Reference> =
        rows(connection, REFERENCED_BY_SQL, &[&schema, &object])?
            .iter()
            .map(|row| structure::Reference {
                columns: split(&text(row, 4)),
                name: text(row, 0),
                on_delete: text(row, 3).to_lowercase(),
                on_update: "no action".to_string(),
                references: split(&text(row, 5)),
                schema: Some(text(row, 1)),
                table: text(row, 2),
            })
            .collect();

    let triggers: Vec<Trigger> = rows(connection, TRIGGERS_SQL, &[&schema, &object])?
        .iter()
        .map(|row| {
            let kind: String = text(row, 1).to_lowercase();
            let timing: String = ["instead of", "before", "after", "compound"]
                .iter()
                .find(|timing| kind.starts_with(*timing))
                .map_or(kind.clone(), |timing| timing.to_string());
            let when: String = match row.get(5).cloned().flatten() {
                Some(when) => format!("WHEN ({})\n", when.trim()),
                None => String::new(),
            };

            Trigger {
                definition: format!(
                    "CREATE OR REPLACE TRIGGER {}\n{}{}",
                    text(row, 4).trim(),
                    when,
                    text(row, 6).trim_end()
                ),
                enabled: text(row, 3) == "ENABLED",
                events: text(row, 2)
                    .split(" OR ")
                    .map(|event| event.trim().to_lowercase())
                    .collect(),
                name: text(row, 0),
                timing,
            }
        })
        .collect();

    let size: Option<Size> = if schema == user && kind != "view" {
        rows(connection, SIZE_SQL, &[&object])?.first().map(|row| {
            let data: i64 = number(row, 0).unwrap_or_default();
            let indexes: i64 = number(row, 1).unwrap_or_default();

            Size {
                data,
                indexes,
                total: data + indexes,
            }
        })
    } else {
        None
    };

    let mut definition: Definition = Definition {
        checks,
        columns: fields
            .iter()
            .map(|column| Field {
                comment: column.comment.clone(),
                default: column.default.clone(),
                name: column.name.clone(),
                nullable: column.nullable,
                r#type: column.r#type.clone(),
            })
            .collect(),
        comment,
        ddl: String::new(),
        foreign_keys,
        indexes,
        kind: if kind == "table" { "table" } else { "view" }.to_string(),
        options: options(),
        primary_key,
        referenced_by,
        size,
        triggers,
    };
    if kind != "table" {
        definition.indexes.clear();
        definition.primary_key.clear();
        definition.checks.clear();
        definition.foreign_keys.clear();
    }
    definition.ddl = match script(connection, schema, object, &kind, &definition, &constraints) {
        Ok(ddl) => ddl,
        Err(err) => {
            log::debug!(
                "Building the DDL myself, since DBMS_METADATA failed: {}",
                err
            );
            sketch(schema, object, &definition, &unique_constraints)
        }
    };

    Ok(Inspected {
        columns: fields,
        constraints,
        definition,
    })
}

pub fn options() -> Options {
    let mut options: Options = structure::options(
        TYPES.iter().map(|name| name.to_string()).collect(),
        INDEX_METHODS.iter().map(|name| name.to_string()).collect(),
        true,
    );
    options.actions = ACTIONS.iter().map(|action| action.to_string()).collect();

    options
}

pub fn transform(connection: &Connection, terminated: bool) -> Result<(), Error> {
    connection
        .execute(TRANSFORM_SQL, &[&terminated])
        .map_err(db_error)?;

    Ok(())
}

pub fn metadata(
    connection: &Connection,
    kind: &str,
    name: &str,
    schema: &str,
) -> Result<String, Error> {
    let found: Vec<Cells> = rows(
        connection,
        "SELECT DBMS_METADATA.GET_DDL(:1, :2, :3) FROM dual",
        &[&kind, &name, &schema],
    )?;

    Ok(found
        .first()
        .map(|row| text(row, 0))
        .unwrap_or_default()
        .trim()
        .to_string())
}

fn script(
    connection: &Connection,
    schema: &str,
    object: &str,
    kind: &str,
    definition: &Definition,
    constraints: &HashMap<String, String>,
) -> Result<String, Error> {
    transform(connection, true)?;
    let metadata_kind: &str = match kind {
        "table" => "TABLE",
        "view" => "VIEW",
        _ => "MATERIALIZED_VIEW",
    };
    let mut parts: Vec<String> = vec![metadata(connection, metadata_kind, object, schema)?];
    if kind == "table" {
        for index in &definition.indexes {
            if !constraints.contains_key(&index.name) {
                parts.push(metadata(connection, "INDEX", &index.name, schema)?);
            }
        }
    }
    let comments: Result<Vec<Cells>, Error> = rows(
        connection,
        "SELECT DBMS_METADATA.GET_DEPENDENT_DDL('COMMENT', :1, :2) FROM dual",
        &[&object, &schema],
    );
    match comments {
        Ok(found) => {
            if let Some(row) = found.first() {
                parts.push(text(row, 0).trim().to_string());
            }
        }
        Err(err) if err.to_string().starts_with(MISSING_DEPENDENT) => {}
        Err(err) => return Err(err),
    }
    for trigger in &definition.triggers {
        parts.push(metadata(connection, "TRIGGER", &trigger.name, schema)?);
    }

    Ok(parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<String>>()
        .join("\n\n"))
}

fn sketch(
    schema: &str,
    object: &str,
    definition: &Definition,
    unique_constraints: &[(String, Vec<String>)],
) -> String {
    let table: String = format!("{}.{}", quote(schema), quote(object));
    let mut lines: Vec<String> = definition
        .columns
        .iter()
        .map(|column| {
            let mut line: String = format!("    {} {}", quote(&column.name), column.r#type);
            if let Some(default) = &column.default {
                if default.starts_with("GENERATED ") {
                    line.push_str(&format!(" {}", default));
                } else {
                    line.push_str(&format!(" DEFAULT {}", default));
                }
            }
            if !column.nullable {
                line.push_str(" NOT NULL");
            }

            line
        })
        .collect();
    if !definition.primary_key.is_empty() {
        lines.push(format!(
            "    PRIMARY KEY ({})",
            structure::columns(&definition.primary_key)
        ));
    }
    for (name, columns) in unique_constraints {
        lines.push(format!(
            "    CONSTRAINT {} UNIQUE ({})",
            quote(name),
            structure::columns(columns)
        ));
    }
    for check in &definition.checks {
        lines.push(format!(
            "    CONSTRAINT {} CHECK ({})",
            quote(&check.name),
            check.expression
        ));
    }
    for key in &definition.foreign_keys {
        let mut line: String = format!(
            "    CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({})",
            quote(&key.name),
            structure::columns(&key.columns),
            quote(key.references.schema.as_deref().unwrap_or(schema)),
            quote(&key.references.table),
            structure::columns(&key.references.columns)
        );
        if key.on_delete != "no action" {
            line.push_str(&format!(" ON DELETE {}", key.on_delete.to_uppercase()));
        }
        lines.push(line);
    }

    let known: Vec<String> = definition
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    let mut parts: Vec<String> = vec![format!(
        "CREATE TABLE {} (\n{}\n);",
        table,
        lines.join(",\n")
    )];
    for index in definition
        .indexes
        .iter()
        .filter(|index| !index.primary && !index.unique)
    {
        parts.push(format!(
            "CREATE {}INDEX {}.{} ON {} ({});",
            if index.method.as_deref() == Some("bitmap") {
                "BITMAP "
            } else {
                ""
            },
            quote(schema),
            quote(&index.name),
            table,
            super::alter::expressions(&index.columns, &known)
        ));
    }
    if let Some(comment) = &definition.comment {
        parts.push(format!(
            "COMMENT ON TABLE {} IS {};",
            table,
            string_literal(comment)
        ));
    }
    for column in &definition.columns {
        if let Some(comment) = &column.comment {
            parts.push(format!(
                "COMMENT ON COLUMN {}.{} IS {};",
                table,
                quote(&column.name),
                string_literal(comment)
            ));
        }
    }
    for trigger in &definition.triggers {
        parts.push(format!("{}\n/", trigger.definition));
    }

    parts.join("\n\n")
}

pub fn split(list: &str) -> Vec<String> {
    list.split(',')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

fn is_not_null(expression: &str) -> bool {
    match expression.strip_suffix(" IS NOT NULL") {
        Some(column) => {
            column.starts_with('"')
                && column.ends_with('"')
                && !column[1..column.len() - 1].contains('"')
        }
        None => false,
    }
}

fn unquoted(expression: &str) -> String {
    match expression
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        Some(inner) if !inner.contains('"') => inner.to_string(),
        _ => expression.to_string(),
    }
}
