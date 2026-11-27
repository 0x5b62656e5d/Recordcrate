use crate::Error;
use crate::engines::structure::{
    self, Check, Definition, Field, ForeignKey, Index, Reference, Size, Target, Token, Trigger,
};
use rusqlite::{Connection, OptionalExtension, Rows, Statement};

pub const TYPES: [&str; 9] = [
    "INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC", "BOOLEAN", "DATE", "DATETIME", "JSON",
];

const OBJECT_SQL: &str =
    "SELECT type, sql FROM sqlite_schema WHERE type IN ('table', 'view') AND name = ?1";

pub const FIELDS_SQL: &str = "SELECT name, type, \"notnull\" OR (pk = 1 AND upper(type) = 'INTEGER' \
        AND (SELECT count(*) FROM pragma_table_info(?1) WHERE pk > 0) = 1 \
        AND coalesce((SELECT NOT wr FROM pragma_table_list(?1) WHERE schema = 'main'), 0)), \
    dflt_value, pk, hidden \
    FROM pragma_table_xinfo(?1) WHERE hidden <> 1 ORDER BY cid";

const INDEXES_SQL: &str = "SELECT l.name, l.\"unique\", l.origin, s.sql \
    FROM pragma_index_list(?1) l \
    LEFT JOIN sqlite_schema s ON s.type = 'index' AND s.name = l.name \
    ORDER BY l.origin = 'pk' DESC, l.name";

pub const INDEX_COLUMNS_SQL: &str =
    "SELECT name FROM pragma_index_xinfo(?1) WHERE key = 1 ORDER BY seqno";

const FOREIGN_KEYS_SQL: &str = "SELECT id, \"table\", \"from\", \"to\", on_update, on_delete \
    FROM pragma_foreign_key_list(?1) ORDER BY id DESC, seq";

const PARENT_KEY_SQL: &str = "SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk";

const TABLES_SQL: &str = r"SELECT name FROM sqlite_schema
    WHERE type = 'table' AND name NOT LIKE 'sqlite\_%' ESCAPE '\' AND name <> ?1 COLLATE NOCASE
    ORDER BY name";

const TRIGGERS_SQL: &str = "SELECT name, sql FROM sqlite_schema \
    WHERE type = 'trigger' AND tbl_name = ?1 ORDER BY name";

const SIZE_SQL: &str = "SELECT \
    (SELECT coalesce(sum(pgsize), 0) FROM dbstat('main', 1) WHERE name = ?1), \
    (SELECT coalesce(sum(pgsize), 0) FROM dbstat('main', 1) \
        WHERE name IN (SELECT name FROM pragma_index_list(?1)))";

pub struct Inspected {
    pub autoincrement: bool,
    pub check_names: Vec<Option<String>>,
    pub definition: Definition,
    pub generated: Vec<String>,
    pub indexes: Vec<Saved>,
    pub options: String,
    pub sql: String,
}

pub struct Saved {
    pub origin: String,
    pub sql: Option<String>,
}

pub fn inspect(connection: &Connection, object: &str) -> Result<Inspected, Error> {
    let found: Option<(String, Option<String>)> = connection
        .query_row(OBJECT_SQL, [object], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let (kind, sql): (String, String) = match found {
        Some((kind, sql)) => (kind, sql.unwrap_or_default()),
        None => return Err(format!("No such table: {}", object).into()),
    };

    let mut generated: Vec<String> = Vec::new();
    let mut keys: Vec<(i64, String)> = Vec::new();
    let mut columns: Vec<Field> = Vec::new();
    let mut statement: Statement = connection.prepare(FIELDS_SQL)?;
    let mut rows: Rows = statement.query([object])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let not_null: bool = row.get(2)?;
        let position: i64 = row.get(4)?;
        let hidden: i64 = row.get(5)?;
        if hidden > 1 {
            generated.push(name.clone());
        }
        if position > 0 {
            keys.push((position, name.clone()));
        }
        columns.push(Field {
            comment: None,
            default: row.get(3)?,
            name,
            nullable: !not_null,
            r#type: row.get(1)?,
        });
    }
    keys.sort();

    let mut indexes: Vec<Index> = Vec::new();
    let mut saved: Vec<Saved> = Vec::new();
    let mut statement: Statement = connection.prepare(INDEXES_SQL)?;
    let mut rows: Rows = statement.query([object])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let origin: String = row.get(2)?;
        let index_sql: Option<String> = row.get(3)?;
        let (entries, condition): (Vec<String>, Option<String>) = match &index_sql {
            Some(index_sql) => index_parts(index_sql),
            None => (Vec::new(), None),
        };
        let mut names: Statement = connection.prepare(INDEX_COLUMNS_SQL)?;
        let found: Vec<Option<String>> = names
            .query_map([&name], |row| row.get(0))?
            .collect::<Result<Vec<Option<String>>, rusqlite::Error>>()?;
        let index_columns: Vec<String> = found
            .into_iter()
            .enumerate()
            .map(|(position, column)| match column {
                Some(column) => column,
                None => entries.get(position).cloned().unwrap_or_default(),
            })
            .collect();

        indexes.push(Index {
            columns: index_columns,
            condition,
            method: None,
            name,
            primary: origin == "pk",
            unique: row.get(1)?,
        });
        saved.push(Saved {
            origin,
            sql: index_sql,
        });
    }

    let foreign_keys: Vec<ForeignKey> = foreign_keys(connection, object)?;
    let referenced_by: Vec<Reference> = referenced_by(connection, object)?;

    let parsed: Vec<(Option<String>, String)> = if kind == "table" {
        checks(&sql)
    } else {
        Vec::new()
    };
    let checks: Vec<Check> = parsed
        .iter()
        .enumerate()
        .map(|(position, (name, expression))| Check {
            expression: expression.clone(),
            name: name
                .clone()
                .unwrap_or_else(|| format!("check_{}", position + 1)),
        })
        .collect();
    let check_names: Vec<Option<String>> = parsed.into_iter().map(|(name, _)| name).collect();

    let mut triggers: Vec<Trigger> = Vec::new();
    let mut statement: Statement = connection.prepare(TRIGGERS_SQL)?;
    let mut rows: Rows = statement.query([object])?;
    while let Some(row) = rows.next()? {
        let definition: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let (timing, events): (String, Vec<String>) = trigger_head(&definition);
        triggers.push(Trigger {
            definition,
            enabled: true,
            events,
            name: row.get(0)?,
            timing,
        });
    }

    let mut parts: Vec<&str> = vec![sql.as_str()];
    parts.extend(saved.iter().filter_map(|index| index.sql.as_deref()));
    parts.extend(triggers.iter().map(|trigger| trigger.definition.as_str()));
    let ddl: String = parts
        .iter()
        .map(|part| format!("{};", part.trim_end().trim_end_matches(';')))
        .collect::<Vec<String>>()
        .join("\n\n");

    let size: Option<Size> = if kind == "table" {
        size(connection, object)
    } else {
        None
    };
    let tokens: Vec<Token> = structure::tokens(&sql);

    Ok(Inspected {
        autoincrement: tokens.iter().any(|token| token.is(&sql, "AUTOINCREMENT")),
        check_names,
        definition: Definition {
            checks,
            columns,
            comment: None,
            ddl,
            foreign_keys,
            indexes,
            kind,
            options: structure::options(
                TYPES.iter().map(|name| name.to_string()).collect(),
                Vec::new(),
                false,
            ),
            primary_key: keys.into_iter().map(|(_, name)| name).collect(),
            referenced_by,
            size,
            triggers,
        },
        generated,
        indexes: saved,
        options: table_options(&sql),
        sql,
    })
}

pub fn foreign_keys(connection: &Connection, object: &str) -> Result<Vec<ForeignKey>, Error> {
    let mut grouped: Vec<(i64, ForeignKey, bool)> = Vec::new();
    let mut statement: Statement = connection.prepare(FOREIGN_KEYS_SQL)?;
    let mut rows: Rows = statement.query([object])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let from: String = row.get(2)?;
        let to: Option<String> = row.get(3)?;
        let fresh: bool = grouped.last().is_none_or(|(last, _, _)| *last != id);
        if fresh {
            let on_update: String = row.get(4)?;
            let on_delete: String = row.get(5)?;
            grouped.push((
                id,
                ForeignKey {
                    columns: Vec::new(),
                    name: String::new(),
                    on_delete: on_delete.to_lowercase(),
                    on_update: on_update.to_lowercase(),
                    references: Target {
                        columns: Vec::new(),
                        schema: None,
                        table: row.get(1)?,
                    },
                },
                false,
            ));
        }
        if let Some((_, key, implicit)) = grouped.last_mut() {
            key.columns.push(from);
            match to {
                Some(to) => key.references.columns.push(to),
                None => *implicit = true,
            }
        }
    }

    let mut keys: Vec<ForeignKey> = Vec::new();
    for (_, mut key, implicit) in grouped {
        if implicit {
            let mut parent: Statement = connection.prepare(PARENT_KEY_SQL)?;
            key.references.columns = parent
                .query_map([&key.references.table], |row| row.get(0))?
                .collect::<Result<Vec<String>, rusqlite::Error>>()?;
        }
        let base: String = format!("fk_{}_{}", object, key.columns.join("_"));
        let mut name: String = base.clone();
        let mut suffix: usize = 1;
        while keys.iter().any(|other| other.name == name) {
            suffix += 1;
            name = format!("{}_{}", base, suffix);
        }
        key.name = name;
        keys.push(key);
    }

    Ok(keys)
}

fn referenced_by(connection: &Connection, object: &str) -> Result<Vec<Reference>, Error> {
    let mut statement: Statement = connection.prepare(TABLES_SQL)?;
    let tables: Vec<String> = statement
        .query_map([object], |row| row.get(0))?
        .collect::<Result<Vec<String>, rusqlite::Error>>()?;

    let mut found: Vec<Reference> = Vec::new();
    for table in tables {
        for key in foreign_keys(connection, &table)? {
            if !key.references.table.eq_ignore_ascii_case(object) {
                continue;
            }
            found.push(Reference {
                columns: key.columns,
                name: key.name,
                on_delete: key.on_delete,
                on_update: key.on_update,
                references: key.references.columns,
                schema: None,
                table: table.clone(),
            });
        }
    }

    Ok(found)
}

fn size(connection: &Connection, object: &str) -> Option<Size> {
    let sizes: Result<(i64, i64), rusqlite::Error> =
        connection.query_row(SIZE_SQL, [object], |row| Ok((row.get(0)?, row.get(1)?)));
    match sizes {
        Ok((data, indexes)) => Some(Size {
            data,
            indexes,
            total: data + indexes,
        }),
        Err(err) => {
            log::debug!("Could not read table size: {}", err);

            None
        }
    }
}

pub fn checks(sql: &str) -> Vec<(Option<String>, String)> {
    let tokens: Vec<Token> = structure::tokens(sql);
    let mut found: Vec<(Option<String>, String)> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let opens: bool = tokens
            .get(index + 1)
            .is_some_and(|next| next.symbol(sql, '('));
        if !token.is(sql, "CHECK") || !opens {
            continue;
        }
        let expression: &str = match structure::parenthesized(sql, &tokens, index + 1) {
            Some((expression, _)) => expression,
            None => continue,
        };
        let name: Option<String> = match index.checked_sub(2) {
            Some(before) if tokens[before].is(sql, "CONSTRAINT") => {
                tokens[index - 1].identifier(sql)
            }
            _ => None,
        };
        found.push((name, expression.to_string()));
    }

    found
}

pub fn index_parts(sql: &str) -> (Vec<String>, Option<String>) {
    let tokens: Vec<Token> = structure::tokens(sql);
    let on: Option<usize> = tokens.iter().position(|token| token.is(sql, "ON"));
    let open: Option<usize> =
        on.and_then(|on| (on..tokens.len()).find(|index| tokens[*index].symbol(sql, '(')));
    let (body, close): (&str, usize) =
        match open.and_then(|open| structure::parenthesized(sql, &tokens, open)) {
            Some(found) => found,
            None => return (Vec::new(), None),
        };
    let entries: Vec<String> = structure::split(body)
        .into_iter()
        .map(str::to_string)
        .collect();
    let condition: Option<String> = match tokens.get(close + 1) {
        Some(token) if token.is(sql, "WHERE") => Some(
            sql[token.end..]
                .trim()
                .trim_end_matches(';')
                .trim()
                .to_string(),
        ),
        _ => None,
    };

    (entries, condition)
}

pub fn trigger_head(sql: &str) -> (String, Vec<String>) {
    let tokens: Vec<Token> = structure::tokens(sql);
    let start: usize = match name_position(sql, &tokens, "TRIGGER") {
        Some(position) => position + 1,
        None => return ("before".to_string(), Vec::new()),
    };
    let mut timing: &str = "before";
    let mut events: Vec<String> = Vec::new();
    for token in &tokens[start.min(tokens.len())..] {
        if token.is(sql, "ON") {
            break;
        }
        for (word, value) in [
            ("BEFORE", "before"),
            ("AFTER", "after"),
            ("INSTEAD", "instead of"),
        ] {
            if token.is(sql, word) {
                timing = value;
            }
        }
        for event in ["insert", "update", "delete"] {
            if token.is(sql, event) {
                events.push(event.to_string());
            }
        }
    }

    (timing.to_string(), events)
}

pub fn name_position(sql: &str, tokens: &[Token], keyword: &str) -> Option<usize> {
    let mut position: usize = tokens.iter().position(|token| token.is(sql, keyword))? + 1;
    let guarded: bool = tokens.len() > position + 2
        && tokens[position].is(sql, "IF")
        && tokens[position + 1].is(sql, "NOT")
        && tokens[position + 2].is(sql, "EXISTS");
    if guarded {
        position += 3;
    }
    let qualified: bool = tokens
        .get(position + 1)
        .is_some_and(|token| token.symbol(sql, '.'));
    if qualified {
        position += 2;
    }

    (position < tokens.len()).then_some(position)
}

fn table_options(sql: &str) -> String {
    let tokens: Vec<Token> = structure::tokens(sql);
    let open: Option<usize> = tokens.iter().position(|token| token.symbol(sql, '('));
    match open.and_then(|open| structure::closing(sql, &tokens, open)) {
        Some(close) => sql[tokens[close].end..]
            .trim()
            .trim_end_matches(';')
            .trim()
            .to_string(),
        None => String::new(),
    }
}
