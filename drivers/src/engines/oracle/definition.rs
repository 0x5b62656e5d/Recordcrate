use super::structure::{metadata, transform};
use super::{Cells, rows, text};
use crate::Error;
use crate::engines::{quote, unrenderable};
use crate::params::Source;
use oracledb::Connection;

const EXISTS_SQL: &str = "SELECT object_type FROM all_objects \
    WHERE owner = :1 AND object_name = :2 AND object_type IN \
    ('VIEW', 'MATERIALIZED VIEW', 'FUNCTION', 'PROCEDURE', 'PACKAGE', 'SEQUENCE', 'TYPE') \
    ORDER BY object_type";

const VIEW_SQL: &str = "SELECT text FROM all_views WHERE owner = :1 AND view_name = :2";

const MVIEW_SQL: &str = "SELECT query FROM all_mviews WHERE owner = :1 AND mview_name = :2";

const SOURCE_SQL: &str = "SELECT type, text FROM all_source \
    WHERE owner = :1 AND name = :2 AND type IN (:3, :3 || ' BODY') ORDER BY type, line";

const SEQUENCE_SQL: &str = "SELECT increment_by, min_value, max_value, last_number, cycle_flag, \
    order_flag, cache_size FROM all_sequences WHERE sequence_owner = :1 AND sequence_name = :2";

pub fn render(connection: &Connection, schema: &str, params: &Source) -> Result<String, Error> {
    let wanted: &[&str] = match params.kind.as_str() {
        "view" => &["VIEW"],
        "materialized_view" => &["MATERIALIZED VIEW"],
        "function" => &["FUNCTION"],
        "procedure" => &["PROCEDURE", "PACKAGE"],
        "sequence" => &["SEQUENCE"],
        "type" => &["TYPE"],
        kind => return Err(unrenderable("Oracle Database", kind)),
    };
    let found: Vec<Cells> = rows(connection, EXISTS_SQL, &[&schema, &params.object])?;
    let packaged: bool = params.signature.as_deref() == Some("package");
    let object_type: String = found
        .iter()
        .map(|row| text(row, 0))
        .find(|object_type| {
            wanted.contains(&object_type.as_str()) && (object_type == "PACKAGE") == packaged
        })
        .ok_or_else(|| {
            format!(
                "No such {}: {}.{}",
                params.kind.replace('_', " "),
                schema,
                params.object
            )
        })?;

    let terminated: bool = object_type == "PACKAGE" || object_type == "TYPE";
    let described: Result<String, Error> = transform(connection, terminated).and_then(|()| {
        metadata(
            connection,
            &object_type.replace(' ', "_"),
            &params.object,
            schema,
        )
    });
    let ddl: String = match described {
        Ok(ddl) => ddl,
        Err(err) => {
            log::debug!(
                "Reading the definition from the data dictionary, since DBMS_METADATA failed: {}",
                err
            );
            dictionary(connection, schema, &params.object, &object_type)?
        }
    };

    Ok(if terminated {
        ddl.trim_end().trim_end_matches('/').trim_end().to_string()
    } else {
        ddl
    })
}

// DBMS_METADATA needs XML DB, which slim images such as Oracle Database Free lite leave out.
fn dictionary(
    connection: &Connection,
    schema: &str,
    object: &str,
    object_type: &str,
) -> Result<String, Error> {
    let name: String = format!("{}.{}", quote(schema), quote(object));
    let first = |sql: &str| -> Result<String, Error> {
        Ok(rows(connection, sql, &[&schema, &object])?
            .first()
            .map(|row| text(row, 0))
            .unwrap_or_default()
            .trim()
            .to_string())
    };

    match object_type {
        "VIEW" => Ok(format!(
            "CREATE OR REPLACE VIEW {} AS\n{}",
            name,
            first(VIEW_SQL)?
        )),
        "MATERIALIZED VIEW" => Ok(format!(
            "CREATE MATERIALIZED VIEW {} AS\n{}",
            name,
            first(MVIEW_SQL)?
        )),
        "SEQUENCE" => {
            let found: Vec<Cells> = rows(connection, SEQUENCE_SQL, &[&schema, &object])?;
            let row: &Cells = found.first().ok_or("The sequence disappeared")?;
            let cache: String = match text(row, 6).as_str() {
                "0" => "NOCACHE".to_string(),
                size => format!("CACHE {}", size),
            };

            Ok(format!(
                "CREATE SEQUENCE {} INCREMENT BY {} MINVALUE {} MAXVALUE {} START WITH {} {} {}{}",
                name,
                text(row, 0),
                text(row, 1),
                text(row, 2),
                text(row, 3),
                cache,
                if text(row, 4) == "Y" {
                    "CYCLE"
                } else {
                    "NOCYCLE"
                },
                if text(row, 5) == "Y" { " ORDER" } else { "" }
            ))
        }
        _ => {
            let kind: String = object_type.to_string();
            let lines: Vec<Cells> = rows(connection, SOURCE_SQL, &[&schema, &object, &kind])?;
            let mut units: Vec<(String, String)> = Vec::new();
            for line in &lines {
                let unit: String = text(line, 0);
                match units.last_mut() {
                    Some((last, body)) if *last == unit => body.push_str(&text(line, 1)),
                    _ => units.push((unit, text(line, 1))),
                }
            }

            Ok(units
                .iter()
                .map(|(_, body)| format!("CREATE OR REPLACE {}", body.trim_end()))
                .collect::<Vec<String>>()
                .join("\n/\n"))
        }
    }
}
