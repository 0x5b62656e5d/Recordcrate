use super::{
    Connection, Info, TYPES, fetch, infos, integer, quote, text, unicode_literal,
    unwrap_parentheses,
};
use crate::Error;
use crate::engines::structure::{
    Check, Definition, Field, ForeignKey, Index, Options, Reference, SECTIONS, Size, Target,
    Trigger,
};
use std::collections::HashMap;
use tiberius::Row;

pub const ACTIONS: [&str; 4] = ["no action", "cascade", "set null", "set default"];
pub const INDEX_METHODS: [&str; 2] = ["clustered", "nonclustered"];
const EVENTS: [&str; 3] = ["insert", "update", "delete"];
const PAGE_SIZE: i64 = 8192;
const SEPARATOR: char = '\u{1f}';

const RELATION_SQL: &str = "SELECT o.type, CAST(e.value AS nvarchar(max)), \
    OBJECT_DEFINITION(o.object_id) \
    FROM sys.objects o \
    LEFT JOIN sys.extended_properties e ON e.class = 1 AND e.major_id = o.object_id \
        AND e.minor_id = 0 AND e.name = N'MS_Description' \
    WHERE o.object_id = @P1";

const INDEXES_SQL: &str = "SELECT i.name, i.is_unique, i.is_primary_key, i.is_unique_constraint, \
    i.type_desc, i.filter_definition, \
    (SELECT STRING_AGG(c.name, NCHAR(31)) WITHIN GROUP (ORDER BY k.key_ordinal, k.index_column_id) \
        FROM sys.index_columns k \
        JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id \
        WHERE k.object_id = i.object_id AND k.index_id = i.index_id \
        AND (k.key_ordinal > 0 OR i.type IN (5, 6))) \
    FROM sys.indexes i \
    WHERE i.object_id = @P1 AND i.type > 0 AND i.is_hypothetical = 0 \
    ORDER BY i.is_primary_key DESC, i.name";

const FOREIGN_KEYS_SQL: &str = "SELECT f.name, SCHEMA_NAME(r.schema_id), r.name, \
    f.update_referential_action_desc, f.delete_referential_action_desc, \
    (SELECT STRING_AGG(c.name, NCHAR(31)) WITHIN GROUP (ORDER BY k.constraint_column_id) \
        FROM sys.foreign_key_columns k \
        JOIN sys.columns c ON c.object_id = k.parent_object_id AND c.column_id = k.parent_column_id \
        WHERE k.constraint_object_id = f.object_id), \
    (SELECT STRING_AGG(c.name, NCHAR(31)) WITHIN GROUP (ORDER BY k.constraint_column_id) \
        FROM sys.foreign_key_columns k \
        JOIN sys.columns c ON c.object_id = k.referenced_object_id \
            AND c.column_id = k.referenced_column_id \
        WHERE k.constraint_object_id = f.object_id), \
    SCHEMA_NAME(p.schema_id), p.name \
    FROM sys.foreign_keys f \
    JOIN sys.objects r ON r.object_id = f.referenced_object_id \
    JOIN sys.objects p ON p.object_id = f.parent_object_id";

const CHECKS_SQL: &str = "SELECT name, definition FROM sys.check_constraints \
    WHERE parent_object_id = @P1 ORDER BY name";

const TRIGGERS_SQL: &str = "SELECT t.name, t.is_disabled, t.is_instead_of_trigger, \
    OBJECT_DEFINITION(t.object_id), \
    (SELECT STRING_AGG(e.type_desc, NCHAR(31)) FROM sys.trigger_events e \
        WHERE e.object_id = t.object_id) \
    FROM sys.triggers t WHERE t.parent_id = @P1 ORDER BY t.name";

const SIZE_SQL: &str = "SELECT CAST(SUM(CASE WHEN index_id IN (0, 1) \
        THEN in_row_data_page_count + lob_used_page_count + row_overflow_used_page_count \
        ELSE 0 END) AS bigint), CAST(SUM(used_page_count) AS bigint) \
    FROM sys.dm_db_partition_stats WHERE object_id = @P1";

const TYPES_SQL: &str = "SELECT CASE WHEN SCHEMA_NAME(schema_id) = N'dbo' THEN name \
    ELSE SCHEMA_NAME(schema_id) + N'.' + name END \
    FROM sys.types WHERE is_user_defined = 1 AND is_table_type = 0 ORDER BY 1";

pub struct Inspected {
    pub comments: HashMap<String, bool>,
    pub constraints: Vec<String>,
    pub defaults: HashMap<String, String>,
    pub definition: Definition,
    pub primary: Option<String>,
}

pub async fn inspect(
    client: &mut Connection,
    id: i32,
    schema: &str,
    object: &str,
) -> Result<Inspected, Error> {
    let relation: Vec<Row> = fetch(client, RELATION_SQL, &[&id]).await?;
    let relation: &Row = relation
        .first()
        .ok_or_else(|| format!("No such table: {}.{}", schema, object))?;
    let view: bool = text(relation, 0).as_deref().map(str::trim) == Some("V");
    let comment: Option<String> = text(relation, 1);
    let body: Option<String> = text(relation, 2);

    let infos: Vec<Info> = infos(client, id).await?;
    let columns: Vec<Field> = infos
        .iter()
        .map(|info| Field {
            comment: info.comment.clone(),
            default: match &info.identity {
                Some(identity) => Some(identity.clone()),
                None => info.default.clone(),
            },
            name: info.name.clone(),
            nullable: info.nullable,
            r#type: info.r#type.clone(),
        })
        .collect();

    let mut constraints: Vec<String> = Vec::new();
    let mut primary: Option<String> = None;
    let mut index_sql: Vec<String> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let table: String = format!("{}.{}", quote(schema), quote(object));
    let mut indexes: Vec<Index> = Vec::new();
    for row in fetch(client, INDEXES_SQL, &[&id]).await? {
        let name: String = text(&row, 0).unwrap_or_default();
        let unique: bool = integer(&row, 1) == Some(1);
        let is_primary: bool = integer(&row, 2) == Some(1);
        let is_constraint: bool = integer(&row, 3) == Some(1);
        let kind: String = text(&row, 4).unwrap_or_default();
        let condition: Option<String> = text(&row, 5).map(|filter| unwrap_parentheses(&filter));
        let names: Vec<String> = split(text(&row, 6));
        let method: String = match kind.as_str() {
            "CLUSTERED COLUMNSTORE" | "NONCLUSTERED COLUMNSTORE" => "columnstore".to_string(),
            kind => kind.to_lowercase(),
        };
        let listed: String = listed(&names);
        if is_primary || is_constraint {
            constraints.push(name.clone());
            lines.push(format!(
                "    CONSTRAINT {} {} {} ({})",
                quote(&name),
                if is_primary { "PRIMARY KEY" } else { "UNIQUE" },
                kind,
                listed
            ));
        } else {
            let mut sql: String = format!(
                "CREATE {}{} INDEX {} ON {}",
                if unique { "UNIQUE " } else { "" },
                kind,
                quote(&name),
                table
            );
            if !kind.ends_with("COLUMNSTORE") || kind.starts_with("NONCLUSTERED") {
                sql.push_str(&format!(" ({})", listed));
            }
            if let Some(condition) = &condition {
                sql.push_str(&format!(" WHERE {}", condition));
            }
            index_sql.push(format!("{};", sql));
        }
        if is_primary {
            primary = Some(name.clone());
        }
        indexes.push(Index {
            columns: names,
            condition,
            method: Some(method),
            name,
            primary: is_primary,
            unique,
        });
    }

    let keys: Vec<Row> = fetch(
        client,
        &format!(
            "{} WHERE f.parent_object_id = @P1 ORDER BY f.name",
            FOREIGN_KEYS_SQL
        ),
        &[&id],
    )
    .await?;
    let foreign_keys: Vec<ForeignKey> = keys
        .iter()
        .map(|row| ForeignKey {
            columns: split(text(row, 5)),
            name: text(row, 0).unwrap_or_default(),
            on_delete: action(text(row, 4)),
            on_update: action(text(row, 3)),
            references: Target {
                columns: split(text(row, 6)),
                schema: text(row, 1),
                table: text(row, 2).unwrap_or_default(),
            },
        })
        .collect();

    let incoming: Vec<Row> = fetch(
        client,
        &format!(
            "{} WHERE f.referenced_object_id = @P1 AND f.parent_object_id <> @P1 \
             ORDER BY SCHEMA_NAME(p.schema_id), p.name, f.name",
            FOREIGN_KEYS_SQL
        ),
        &[&id],
    )
    .await?;
    let referenced_by: Vec<Reference> = incoming
        .iter()
        .map(|row| Reference {
            columns: split(text(row, 5)),
            name: text(row, 0).unwrap_or_default(),
            on_delete: action(text(row, 4)),
            on_update: action(text(row, 3)),
            references: split(text(row, 6)),
            schema: text(row, 7),
            table: text(row, 8).unwrap_or_default(),
        })
        .collect();

    let checks: Vec<Check> = fetch(client, CHECKS_SQL, &[&id])
        .await?
        .iter()
        .map(|row| Check {
            expression: unwrap_parentheses(&text(row, 1).unwrap_or_default()),
            name: text(row, 0).unwrap_or_default(),
        })
        .collect();

    let triggers: Vec<Trigger> = fetch(client, TRIGGERS_SQL, &[&id])
        .await?
        .iter()
        .map(trigger)
        .collect();

    let size: Option<Size> = if view { None } else { size(client, id).await };

    let mut parts: Vec<String> = Vec::new();
    match (view, &body) {
        (true, Some(body)) => parts.push(body.trim().to_string()),
        _ => {
            let mut definitions: Vec<String> = infos.iter().map(column_line).collect();
            definitions.append(&mut lines);
            for check in &checks {
                definitions.push(format!(
                    "    CONSTRAINT {} CHECK ({})",
                    quote(&check.name),
                    check.expression
                ));
            }
            for key in &foreign_keys {
                definitions.push(format!(
                    "    CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}) ON UPDATE {} ON DELETE {}",
                    quote(&key.name),
                    listed(&key.columns),
                    quote(key.references.schema.as_deref().unwrap_or(schema)),
                    quote(&key.references.table),
                    listed(&key.references.columns),
                    key.on_update.to_uppercase(),
                    key.on_delete.to_uppercase()
                ));
            }
            parts.push(format!(
                "CREATE TABLE {} (\n{}\n);",
                table,
                definitions.join(",\n")
            ));
            parts.append(&mut index_sql);
        }
    }
    for trigger in &triggers {
        parts.push(trigger.definition.trim().to_string());
    }
    let target: &str = if view { "VIEW" } else { "TABLE" };
    if let Some(comment) = &comment {
        parts.push(format!(
            "{};",
            describe(schema, target, object, None, Some(comment), false)
        ));
    }
    for column in &columns {
        if let Some(comment) = &column.comment {
            parts.push(format!(
                "{};",
                describe(
                    schema,
                    target,
                    object,
                    Some(&column.name),
                    Some(comment),
                    false
                )
            ));
        }
    }

    let primary_key: Vec<String> = indexes
        .iter()
        .find(|index| index.primary)
        .map(|index| index.columns.clone())
        .unwrap_or_default();
    let mut types: Vec<String> = TYPES.iter().map(|name| name.to_string()).collect();
    for row in fetch(client, TYPES_SQL, &[]).await? {
        types.extend(text(&row, 0));
    }

    Ok(Inspected {
        comments: columns
            .iter()
            .map(|column| (column.name.clone(), column.comment.is_some()))
            .collect(),
        constraints,
        defaults: infos
            .iter()
            .filter_map(|info| {
                info.default_name
                    .clone()
                    .map(|name| (info.name.clone(), name))
            })
            .collect(),
        definition: Definition {
            checks,
            columns,
            comment,
            ddl: parts.join("\nGO\n\n"),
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
                types,
            },
            primary_key,
            referenced_by,
            size,
            triggers,
        },
        primary,
    })
}

pub fn describe(
    schema: &str,
    target: &str,
    object: &str,
    column: Option<&str>,
    comment: Option<&str>,
    exists: bool,
) -> String {
    let procedure: &str = match (comment, exists) {
        (None, _) => "sp_dropextendedproperty",
        (Some(_), true) => "sp_updateextendedproperty",
        (Some(_), false) => "sp_addextendedproperty",
    };
    let value: String = match comment {
        Some(comment) => format!(", @value = {}", unicode_literal(comment)),
        None => String::new(),
    };
    let column: String = match column {
        Some(column) => format!(
            ", @level2type = N'COLUMN', @level2name = {}",
            unicode_literal(column)
        ),
        None => String::new(),
    };

    format!(
        "EXEC sys.{} @name = N'MS_Description'{}, @level0type = N'SCHEMA', @level0name = {}, \
         @level1type = N'{}', @level1name = {}{}",
        procedure,
        value,
        unicode_literal(schema),
        target,
        unicode_literal(object),
        column
    )
}

pub fn listed(names: &[String]) -> String {
    names
        .iter()
        .map(|name| quote(name))
        .collect::<Vec<String>>()
        .join(", ")
}

fn column_line(info: &Info) -> String {
    let name: String = quote(&info.name);
    if let Some(computed) = &info.computed {
        return format!("    {} AS {}", name, computed);
    }

    let mut line: String = format!("    {} {}", name, info.r#type);
    if let Some(identity) = &info.identity {
        line.push_str(&format!(" {}", identity));
    }
    line.push_str(if info.nullable { " NULL" } else { " NOT NULL" });
    if let Some(default) = &info.default {
        match &info.default_name {
            Some(constraint) => line.push_str(&format!(
                " CONSTRAINT {} DEFAULT ({})",
                quote(constraint),
                default
            )),
            None => line.push_str(&format!(" DEFAULT ({})", default)),
        }
    }

    line
}

async fn size(client: &mut Connection, id: i32) -> Option<Size> {
    let rows: Vec<Row> = match fetch(client, SIZE_SQL, &[&id]).await {
        Ok(rows) => rows,
        Err(err) => {
            log::debug!("Could not read the table size: {}", err);

            return None;
        }
    };
    let row: &Row = rows.first()?;
    let data: i64 = integer(row, 0)? * PAGE_SIZE;
    let used: i64 = integer(row, 1)? * PAGE_SIZE;

    Some(Size {
        data,
        indexes: used - data,
        total: used,
    })
}

fn trigger(row: &Row) -> Trigger {
    let events: Vec<String> = split(text(row, 4))
        .iter()
        .map(|event| event.to_lowercase())
        .collect();

    Trigger {
        definition: text(row, 3).unwrap_or_default(),
        enabled: integer(row, 1) != Some(1),
        events: EVENTS
            .iter()
            .filter(|event| events.iter().any(|found| found == *event))
            .map(|event| event.to_string())
            .collect(),
        name: text(row, 0).unwrap_or_default(),
        timing: if integer(row, 2) == Some(1) {
            "instead of"
        } else {
            "after"
        }
        .to_string(),
    }
}

fn action(description: Option<String>) -> String {
    description
        .unwrap_or_default()
        .replace('_', " ")
        .to_lowercase()
}

fn split(joined: Option<String>) -> Vec<String> {
    match joined {
        Some(joined) if !joined.is_empty() => joined.split(SEPARATOR).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}
