use super::db_error;
use crate::Error;
use crate::engines::structure::replacing;
use crate::engines::{quote, unrenderable};
use crate::params::Source;
use tokio_postgres::{Client, Row};

const RELATION_SQL: &str = "SELECT pg_get_viewdef(c.oid, true), \
    array_to_string(c.reloptions, ', '), coalesce(c.relispopulated, true) \
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind::text = $3";

const ROUTINES_SQL: &str = "SELECT p.oid, oidvectortypes(p.proargtypes) FROM pg_proc p \
    JOIN pg_namespace n ON n.oid = p.pronamespace \
    WHERE n.nspname = $1 AND p.proname = $2 AND p.prokind::text = $3 ORDER BY 2";

const FUNCTION_SQL: &str = "SELECT pg_get_functiondef($1)";

const SEQUENCE_SQL: &str = "SELECT format_type(s.seqtypid, NULL), s.seqincrement, s.seqmin, \
    s.seqmax, s.seqstart, s.seqcache, s.seqcycle \
    FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid \
    JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE n.nspname = $1 AND c.relname = $2";

const TYPE_SQL: &str = "SELECT t.oid, t.typtype::text, t.typrelid, \
    CASE WHEN t.typtype = 'd' THEN format_type(t.typbasetype, t.typtypmod) END, \
    t.typnotnull, t.typdefault \
    FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
    WHERE n.nspname = $1 AND t.typname = $2";

const LABELS_SQL: &str = "SELECT string_agg(quote_literal(enumlabel), ', ' ORDER BY enumsortorder) \
    FROM pg_enum WHERE enumtypid = $1";

const DOMAIN_CHECKS_SQL: &str = "SELECT conname, pg_get_constraintdef(oid, true) \
    FROM pg_constraint WHERE contypid = $1 AND contype = 'c' ORDER BY conname";

const ATTRIBUTES_SQL: &str = "SELECT attname, format_type(atttypid, atttypmod) \
    FROM pg_attribute WHERE attrelid = $1 AND attnum > 0 AND NOT attisdropped ORDER BY attnum";

pub async fn render(client: &Client, schema: &str, params: &Source) -> Result<String, Error> {
    let name: String = format!("{}.{}", quote(schema), quote(&params.object));
    let missing = || -> Error {
        format!(
            "No such {}: {}.{}",
            params.kind.replace('_', " "),
            schema,
            params.object
        )
        .into()
    };

    match params.kind.as_str() {
        "view" | "materialized_view" => {
            let relkind: &str = if params.kind == "view" { "v" } else { "m" };
            let row: Row = client
                .query_opt(RELATION_SQL, &[&schema, &params.object, &relkind])
                .await
                .map_err(db_error)?
                .ok_or_else(missing)?;
            let body: String = row.get::<_, Option<String>>(0).unwrap_or_default();
            let body: &str = body.trim().trim_end_matches(';').trim_end();
            let options: Option<String> = row.get(1);
            let with: String = match options.filter(|options| !options.is_empty()) {
                Some(options) => format!(" WITH ({})", options),
                None => String::new(),
            };
            if relkind == "v" {
                return Ok(format!(
                    "CREATE OR REPLACE VIEW {}{} AS\n{}",
                    name, with, body
                ));
            }

            let populated: bool = row.get(2);
            let data: &str = if populated { "" } else { "\nWITH NO DATA" };

            Ok(format!(
                "CREATE MATERIALIZED VIEW {}{} AS\n{}{}",
                name, with, body, data
            ))
        }
        "function" | "procedure" => {
            let prokind: &str = if params.kind == "function" { "f" } else { "p" };
            let rows: Vec<Row> = client
                .query(ROUTINES_SQL, &[&schema, &params.object, &prokind])
                .await
                .map_err(db_error)?;
            let found: &Row = match (rows.len(), params.signature.as_deref()) {
                (0, _) => return Err(missing()),
                (_, Some(signature)) => rows
                    .iter()
                    .find(|row| row.get::<_, String>(1) == signature)
                    .ok_or_else(|| {
                        format!("No {} {}({})", params.kind, params.object, signature)
                    })?,
                (1, None) => &rows[0],
                (_, None) => {
                    return Err(format!(
                        "Several {}s are named {}, so a signature is needed",
                        params.kind, params.object
                    )
                    .into());
                }
            };
            let oid: u32 = found.get(0);
            let ddl: String = client
                .query_one(FUNCTION_SQL, &[&oid])
                .await
                .map_err(db_error)?
                .get(0);

            Ok(replacing(ddl.trim_end(), "OR REPLACE"))
        }
        "sequence" => {
            let row: Row = client
                .query_opt(SEQUENCE_SQL, &[&schema, &params.object])
                .await
                .map_err(db_error)?
                .ok_or_else(missing)?;
            let r#type: String = row.get(0);
            let increment: i64 = row.get(1);
            let minimum: i64 = row.get(2);
            let maximum: i64 = row.get(3);
            let start: i64 = row.get(4);
            let cache: i64 = row.get(5);
            let cycle: bool = row.get(6);

            Ok(format!(
                "CREATE SEQUENCE {} AS {} INCREMENT BY {} MINVALUE {} MAXVALUE {} START WITH {} CACHE {}{}",
                name,
                r#type,
                increment,
                minimum,
                maximum,
                start,
                cache,
                if cycle { " CYCLE" } else { "" }
            ))
        }
        "type" => {
            let row: Row = client
                .query_opt(TYPE_SQL, &[&schema, &params.object])
                .await
                .map_err(db_error)?
                .ok_or_else(missing)?;
            let oid: u32 = row.get(0);
            let typtype: String = row.get(1);
            match typtype.as_str() {
                "e" => {
                    let labels: Option<String> = client
                        .query_one(LABELS_SQL, &[&oid])
                        .await
                        .map_err(db_error)?
                        .get(0);

                    Ok(format!(
                        "CREATE TYPE {} AS ENUM ({})",
                        name,
                        labels.unwrap_or_default()
                    ))
                }
                "d" => {
                    let base: String = row.get(3);
                    let not_null: bool = row.get(4);
                    let default: Option<String> = row.get(5);
                    let mut ddl: String = format!("CREATE DOMAIN {} AS {}", name, base);
                    if let Some(default) = default {
                        ddl.push_str(&format!(" DEFAULT {}", default));
                    }
                    if not_null {
                        ddl.push_str(" NOT NULL");
                    }
                    let checks: Vec<Row> = client
                        .query(DOMAIN_CHECKS_SQL, &[&oid])
                        .await
                        .map_err(db_error)?;
                    for check in &checks {
                        let constraint: String = check.get(0);
                        let expression: String = check.get(1);
                        ddl.push_str(&format!(
                            " CONSTRAINT {} {}",
                            quote(&constraint),
                            expression
                        ));
                    }

                    Ok(ddl)
                }
                "c" => {
                    let relation: u32 = row.get(2);
                    let attributes: Vec<String> = client
                        .query(ATTRIBUTES_SQL, &[&relation])
                        .await
                        .map_err(db_error)?
                        .iter()
                        .map(|attribute| {
                            let attribute_name: String = attribute.get(0);
                            let attribute_type: String = attribute.get(1);
                            format!("    {} {}", quote(&attribute_name), attribute_type)
                        })
                        .collect();

                    Ok(format!(
                        "CREATE TYPE {} AS (\n{}\n)",
                        name,
                        attributes.join(",\n")
                    ))
                }
                _ => Err("Only enum, domain and composite types can be shown".into()),
            }
        }
        kind => Err(unrenderable("PostgreSQL", kind)),
    }
}
