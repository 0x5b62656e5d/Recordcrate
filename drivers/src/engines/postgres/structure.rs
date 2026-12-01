use super::{Flavor, db_error, primary_key};
use crate::Error;
use crate::engines::structure::{
    self, Check, Definition, Field, ForeignKey, Index, Reference, Size, Target, Token, Trigger,
};
use crate::engines::{quote, string_literal};
use tokio_postgres::{Client, Row};

pub const BUILT_IN_TYPES: [&str; 26] = [
    "bigint",
    "bigserial",
    "boolean",
    "bytea",
    "character varying",
    "character",
    "cidr",
    "date",
    "double precision",
    "inet",
    "integer",
    "interval",
    "json",
    "jsonb",
    "money",
    "numeric",
    "real",
    "serial",
    "smallint",
    "text",
    "time with time zone",
    "time without time zone",
    "timestamp with time zone",
    "timestamp without time zone",
    "uuid",
    "xml",
];
const TRIGGER_BEFORE: i32 = 2;
const TRIGGER_DELETE: i32 = 8;
const TRIGGER_INSERT: i32 = 4;
const TRIGGER_INSTEAD: i32 = 64;
const TRIGGER_TRUNCATE: i32 = 32;
const TRIGGER_UPDATE: i32 = 16;

const RELATION_SQL: &str = "SELECT c.relkind::text, obj_description(c.oid, 'pg_class'), \
    pg_table_size(c.oid), pg_indexes_size(c.oid), pg_total_relation_size(c.oid), \
    CASE WHEN c.relkind IN ('v', 'm') THEN pg_get_viewdef(c.oid, true) END \
    FROM pg_class c WHERE c.oid = $1";

const FIELDS_SQL: &str = "SELECT a.attname, format_type(a.atttypid, a.atttypmod), \
    NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid), col_description(a.attrelid, a.attnum), \
    a.attidentity::text, a.attgenerated::text \
    FROM pg_attribute a \
    LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
    WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped AND NOT $hidden \
    ORDER BY a.attnum";

const SERIALS_SQL: &str = "SELECT a.attname FROM pg_attribute a \
    JOIN pg_depend d ON d.refobjid = a.attrelid AND d.refobjsubid = a.attnum AND d.deptype = 'a' \
    JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S' \
    WHERE a.attrelid = $1 ORDER BY a.attnum";

const INDEXES_SQL: &str = "SELECT ic.relname, i.indisunique, i.indisprimary, \
    CASE am.amname WHEN 'prefix' THEN 'btree' WHEN 'inverted' THEN 'gin' ELSE am.amname::text END, \
    pg_get_expr(i.indpred, i.indrelid, true), \
    ARRAY(SELECT CASE WHEN i.indkey[k.n - 1] = 0 \
            THEN pg_get_indexdef(i.indexrelid, k.n, true) ELSE a.attname::text END \
        FROM generate_series(1, i.indnkeyatts::int) k(n) \
        LEFT JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[k.n - 1] \
        ORDER BY k.n), \
    pg_get_indexdef(i.indexrelid), con.conname \
    FROM pg_index i \
    JOIN pg_class ic ON ic.oid = i.indexrelid \
    JOIN pg_am am ON am.oid = ic.relam \
    LEFT JOIN pg_constraint con ON con.conindid = i.indexrelid AND con.conrelid = i.indrelid \
        AND con.contype IN ('p', 'u', 'x') \
    WHERE i.indrelid = $1 AND NOT EXISTS (SELECT 1 FROM pg_attribute a \
        WHERE a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) AND $hidden) \
    ORDER BY i.indisprimary DESC, ic.relname";

const FOREIGN_KEYS_SQL: &str = "SELECT c.conname, \
    ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k(attnum, n) \
        JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum ORDER BY k.n), \
    rn.nspname, rc.relname, \
    ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY k(attnum, n) \
        JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum ORDER BY k.n), \
    c.confupdtype::text, c.confdeltype::text \
    FROM pg_constraint c \
    JOIN pg_class rc ON rc.oid = c.confrelid \
    JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
    WHERE c.conrelid = $1 AND c.contype = 'f' \
    ORDER BY c.conname";

const REFERENCED_BY_SQL: &str = "SELECT c.conname, tn.nspname, tc.relname, \
    ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k(attnum, n) \
        JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum ORDER BY k.n), \
    ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY k(attnum, n) \
        JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum ORDER BY k.n), \
    c.confupdtype::text, c.confdeltype::text \
    FROM pg_constraint c \
    JOIN pg_class tc ON tc.oid = c.conrelid \
    JOIN pg_namespace tn ON tn.oid = tc.relnamespace \
    WHERE c.confrelid = $1 AND c.conrelid <> $1 AND c.contype = 'f' AND c.conparentid = 0 \
    ORDER BY tn.nspname, tc.relname, c.conname";

const CHECKS_SQL: &str = "SELECT conname, pg_get_constraintdef(oid, true) FROM pg_constraint \
    WHERE conrelid = $1 AND contype = 'c' ORDER BY conname";

const TRIGGERS_SQL: &str = "SELECT tgname, tgtype::int4, tgenabled <> 'D', \
    pg_get_triggerdef(oid, true) FROM pg_trigger \
    WHERE tgrelid = $1 AND NOT tgisinternal ORDER BY tgname";

const CONSTRAINTS_SQL: &str = "SELECT conname, pg_get_constraintdef(oid, true) \
    FROM pg_constraint WHERE conrelid = $1 AND contype IN ('p', 'u', 'f', 'c', 'x') \
    AND NOT EXISTS (SELECT 1 FROM pg_attribute a \
        WHERE a.attrelid = conrelid AND a.attnum = ANY(conkey) AND $hidden) \
    ORDER BY CASE contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'c' THEN 2 WHEN 'f' THEN 3 \
        ELSE 4 END, conname";

const TYPES_SQL: &str = "SELECT CASE WHEN n.nspname = 'public' THEN quote_ident(t.typname) \
    ELSE quote_ident(n.nspname) || '.' || quote_ident(t.typname) END \
    FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
    WHERE t.typtype IN ('e', 'd') \
    AND left(n.nspname, 3) <> 'pg_' \
    AND n.nspname NOT IN ('information_schema', 'crdb_internal') \
    ORDER BY 1";

const METHODS_SQL: &str = "SELECT \
    CASE amname WHEN 'prefix' THEN 'btree' WHEN 'inverted' THEN 'gin' ELSE amname::text END \
    FROM pg_am WHERE amtype = 'i' ORDER BY 1";

pub struct Inspected {
    pub constraints: Vec<(String, String)>,
    pub definition: Definition,
    pub generated: Vec<String>,
    pub identities: Vec<String>,
    pub serials: Vec<String>,
}

pub async fn inspect(
    client: &Client,
    flavor: Flavor,
    oid: u32,
    schema: &str,
    object: &str,
) -> Result<Inspected, Error> {
    let relation: Row = client
        .query_one(RELATION_SQL, &[&oid])
        .await
        .map_err(db_error)?;
    let relkind: String = relation.get(0);
    let comment: Option<String> = relation.get(1);
    let view: Option<String> = relation.get(5);
    let sizes: (Option<i64>, Option<i64>, Option<i64>) =
        (relation.get(2), relation.get(3), relation.get(4));
    let size: Option<Size> = match (relkind.as_str(), sizes) {
        ("v", _) => None,
        (_, (Some(data), Some(indexes), Some(total))) => Some(Size {
            data,
            indexes,
            total,
        }),
        _ => None,
    };

    let rows: Vec<Row> = query(client, &flavor.sql(FIELDS_SQL), oid).await?;
    let mut extras: Vec<String> = Vec::new();
    let mut generated: Vec<String> = Vec::new();
    let mut identities: Vec<String> = Vec::new();
    let mut columns: Vec<Field> = Vec::new();
    for row in &rows {
        let name: String = row.get(0);
        let default: Option<String> = row.get(3);
        let identity: String = row.get(5);
        let generation: String = row.get(6);
        let extra: String = match (identity.as_str(), generation.as_str()) {
            ("a", _) => " GENERATED ALWAYS AS IDENTITY".to_string(),
            ("d", _) => " GENERATED BY DEFAULT AS IDENTITY".to_string(),
            (_, "s") => format!(
                " GENERATED ALWAYS AS ({}) STORED",
                default.clone().unwrap_or_default()
            ),
            (_, "v") => format!(
                " GENERATED ALWAYS AS ({}) VIRTUAL",
                default.clone().unwrap_or_default()
            ),
            _ => String::new(),
        };
        extras.push(extra);
        if !generation.is_empty() {
            generated.push(name.clone());
        }
        if !identity.is_empty() {
            identities.push(name.clone());
        }
        columns.push(Field {
            comment: row.get(4),
            default: if generation.is_empty() { default } else { None },
            name,
            nullable: row.get(2),
            r#type: row.get(1),
        });
    }

    let mut index_sql: Vec<(String, Option<String>)> = Vec::new();
    let mut constraints: Vec<(String, String)> = Vec::new();
    let indexes: Vec<Index> = query(client, &flavor.sql(INDEXES_SQL), oid)
        .await?
        .iter()
        .map(|row| {
            let name: String = row.get(0);
            let constraint: Option<String> = row.get(7);
            if let Some(constraint) = &constraint {
                constraints.push((name.clone(), constraint.clone()));
            }
            index_sql.push((row.get(6), constraint));

            Index {
                columns: row.get(5),
                condition: row.get(4),
                method: row.get(3),
                name,
                primary: row.get(2),
                unique: row.get(1),
            }
        })
        .collect();

    let foreign_keys: Vec<ForeignKey> = query(client, FOREIGN_KEYS_SQL, oid)
        .await?
        .iter()
        .map(|row| ForeignKey {
            columns: row.get(1),
            name: row.get(0),
            on_delete: action(row.get(6)).to_string(),
            on_update: action(row.get(5)).to_string(),
            references: Target {
                columns: row.get(4),
                schema: row.get(2),
                table: row.get(3),
            },
        })
        .collect();

    let referenced_by: Vec<Reference> = query(client, REFERENCED_BY_SQL, oid)
        .await?
        .iter()
        .map(|row| Reference {
            columns: row.get(3),
            name: row.get(0),
            on_delete: action(row.get(6)).to_string(),
            on_update: action(row.get(5)).to_string(),
            references: row.get(4),
            schema: row.get(1),
            table: row.get(2),
        })
        .collect();

    let checks: Vec<Check> = query(client, CHECKS_SQL, oid)
        .await?
        .iter()
        .map(|row| Check {
            expression: unwrap_check(row.get(1)),
            name: row.get(0),
        })
        .collect();

    let triggers: Vec<Trigger> = query(client, TRIGGERS_SQL, oid)
        .await?
        .iter()
        .map(trigger)
        .collect();

    let table: String = format!("{}.{}", quote(schema), quote(object));
    let mut parts: Vec<String> = Vec::new();
    match view {
        Some(body) => {
            let create: &str = if relkind == "m" {
                "CREATE MATERIALIZED VIEW"
            } else {
                "CREATE VIEW"
            };
            parts.push(format!(
                "{} {} AS\n{}",
                create,
                table,
                body.trim_end().trim_end_matches(';')
            ));
        }
        None => {
            let mut lines: Vec<String> = columns
                .iter()
                .zip(&extras)
                .map(|(column, extra)| {
                    let mut line: String = format!("    {} {}", quote(&column.name), column.r#type);
                    if let Some(default) = &column.default {
                        line.push_str(&format!(" DEFAULT {}", default));
                    }
                    line.push_str(extra);
                    if !column.nullable {
                        line.push_str(" NOT NULL");
                    }

                    line
                })
                .collect();
            for row in query(client, &flavor.sql(CONSTRAINTS_SQL), oid).await? {
                let name: String = row.get(0);
                let definition: String = row.get(1);
                lines.push(format!("    CONSTRAINT {} {}", quote(&name), definition));
            }
            parts.push(format!(
                "CREATE TABLE {} (\n{}\n)",
                table,
                lines.join(",\n")
            ));
        }
    }
    for (sql, constraint) in &index_sql {
        if constraint.is_none() {
            parts.push(sql.clone());
        }
    }
    for trigger in &triggers {
        parts.push(trigger.definition.clone());
    }
    if let Some(comment) = &comment {
        let target: &str = match relkind.as_str() {
            "v" => "VIEW",
            "m" => "MATERIALIZED VIEW",
            "f" => "FOREIGN TABLE",
            _ => "TABLE",
        };
        parts.push(format!(
            "COMMENT ON {} {} IS {}",
            target,
            table,
            string_literal(comment)
        ));
    }
    for column in &columns {
        if let Some(comment) = &column.comment {
            parts.push(format!(
                "COMMENT ON COLUMN {}.{} IS {}",
                table,
                quote(&column.name),
                string_literal(comment)
            ));
        }
    }
    let ddl: String = parts
        .iter()
        .map(|part| format!("{};", part))
        .collect::<Vec<String>>()
        .join("\n\n");

    let mut types: Vec<String> = BUILT_IN_TYPES.iter().map(|name| name.to_string()).collect();
    for row in client.query(TYPES_SQL, &[]).await.map_err(db_error)? {
        types.push(row.get(0));
    }
    let index_methods: Vec<String> = methods(client).await?;

    let kind: &str = match relkind.as_str() {
        "v" | "m" => "view",
        _ => "table",
    };

    Ok(Inspected {
        constraints,
        definition: Definition {
            checks,
            columns,
            comment,
            ddl,
            foreign_keys,
            indexes,
            kind: kind.to_string(),
            options: structure::options(types, index_methods, true),
            primary_key: primary_key(client, flavor, oid).await?,
            referenced_by,
            size,
            triggers,
        },
        generated,
        identities,
        serials: match flavor {
            Flavor::Postgres | Flavor::Yugabyte => query(client, SERIALS_SQL, oid)
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect(),
            Flavor::Cockroach => Vec::new(),
        },
    })
}

pub async fn methods(client: &Client) -> Result<Vec<String>, Error> {
    let rows: Vec<Row> = client.query(METHODS_SQL, &[]).await.map_err(db_error)?;

    Ok(rows.iter().map(|row| row.get(0)).collect())
}

async fn query(client: &Client, sql: &str, oid: u32) -> Result<Vec<Row>, Error> {
    client.query(sql, &[&oid]).await.map_err(db_error)
}

pub fn action(code: &str) -> &'static str {
    match code {
        "r" => "restrict",
        "c" => "cascade",
        "n" => "set null",
        "d" => "set default",
        _ => "no action",
    }
}

fn unwrap_check(definition: String) -> String {
    let tokens: Vec<Token> = structure::tokens(&definition);
    let wrapped: bool = tokens.len() > 2
        && tokens[0].is(&definition, "CHECK")
        && tokens[1].symbol(&definition, '(');
    if !wrapped {
        return definition;
    }

    let expression: &str = match structure::parenthesized(&definition, &tokens, 1) {
        Some((expression, _)) => expression,
        None => return definition,
    };
    let inner: Vec<Token> = structure::tokens(expression);
    let doubled: bool = inner
        .first()
        .is_some_and(|token| token.symbol(expression, '('))
        && structure::closing(expression, &inner, 0) == Some(inner.len() - 1);
    if !doubled {
        return expression.to_string();
    }

    match structure::parenthesized(expression, &inner, 0) {
        Some((unwrapped, _)) => unwrapped.to_string(),
        None => expression.to_string(),
    }
}

fn trigger(row: &Row) -> Trigger {
    let bits: i32 = row.get(1);
    let timing: &str = if bits & TRIGGER_INSTEAD != 0 {
        "instead of"
    } else if bits & TRIGGER_BEFORE != 0 {
        "before"
    } else {
        "after"
    };
    let events: Vec<String> = [
        (TRIGGER_INSERT, "insert"),
        (TRIGGER_UPDATE, "update"),
        (TRIGGER_DELETE, "delete"),
        (TRIGGER_TRUNCATE, "truncate"),
    ]
    .iter()
    .filter(|(bit, _)| bits & bit != 0)
    .map(|(_, event)| event.to_string())
    .collect();

    Trigger {
        definition: row.get(3),
        enabled: row.get(2),
        events,
        name: row.get(0),
        timing: timing.to_string(),
    }
}
