use super::structure::listed;
use super::{Connection, Info, fetch, full_type, infos, integer, primary_key, quote, text};
use crate::Error;
use crate::engines::structure::replacing;
use crate::engines::unrenderable;
use crate::params::Source;
use tiberius::Row;

const MODULE_SQL: &str = "SELECT m.definition FROM sys.sql_modules m \
    JOIN sys.objects o ON o.object_id = m.object_id \
    WHERE o.schema_id = SCHEMA_ID(@P1) AND o.name = @P2 AND o.type IN ";

const SEQUENCE_SQL: &str = "SELECT TYPE_NAME(s.system_type_id), \
    CAST(s.start_value AS nvarchar(64)), CAST(s.increment AS nvarchar(64)), \
    CAST(s.minimum_value AS nvarchar(64)), CAST(s.maximum_value AS nvarchar(64)), \
    s.is_cycling, s.is_cached, s.cache_size, CAST(s.precision AS int), CAST(s.scale AS int) \
    FROM sys.sequences s WHERE s.schema_id = SCHEMA_ID(@P1) AND s.name = @P2";

const TYPE_SQL: &str = "SELECT t.is_table_type, t.is_assembly_type, b.name, \
    CAST(t.max_length AS int), CAST(t.precision AS int), CAST(t.scale AS int), t.is_nullable, \
    tt.type_table_object_id \
    FROM sys.types t \
    LEFT JOIN sys.types b ON b.user_type_id = t.system_type_id \
    LEFT JOIN sys.table_types tt ON tt.user_type_id = t.user_type_id \
    WHERE t.schema_id = SCHEMA_ID(@P1) AND t.name = @P2 AND t.is_user_defined = 1";

pub async fn render(
    client: &mut Connection,
    schema: &str,
    params: &Source,
) -> Result<String, Error> {
    let name: String = format!("{}.{}", quote(schema), quote(&params.object));
    let missing: String = format!(
        "No such {}: {}.{}",
        params.kind.replace('_', " "),
        schema,
        params.object
    );
    let types: &str = match params.kind.as_str() {
        "view" => "('V')",
        "function" => "('FN', 'IF', 'TF')",
        "procedure" => "('P')",
        "sequence" => return sequence(client, schema, params, &name, missing).await,
        "type" => return user_type(client, schema, params, &name, missing).await,
        kind => return Err(unrenderable("Microsoft SQL Server", kind)),
    };

    let rows: Vec<Row> = fetch(
        client,
        &format!("{}{}", MODULE_SQL, types),
        &[&schema, &params.object.as_str()],
    )
    .await?;
    let row: &Row = rows.first().ok_or(missing)?;
    let body: String = text(row, 0).ok_or_else(|| {
        format!(
            "{} is encrypted, so its definition can't be shown",
            params.object
        )
    })?;

    Ok(replacing(body.trim(), "OR ALTER"))
}

async fn sequence(
    client: &mut Connection,
    schema: &str,
    params: &Source,
    name: &str,
    missing: String,
) -> Result<String, Error> {
    let rows: Vec<Row> = fetch(client, SEQUENCE_SQL, &[&schema, &params.object.as_str()]).await?;
    let row: &Row = rows.first().ok_or(missing)?;
    let r#type: String = full_type(
        &text(row, 0).unwrap_or_default(),
        0,
        integer(row, 8).unwrap_or_default(),
        integer(row, 9).unwrap_or_default(),
    );
    let value = |index: usize| -> String { text(row, index).unwrap_or_default() };
    let cycle: &str = if integer(row, 5) == Some(1) {
        "CYCLE"
    } else {
        "NO CYCLE"
    };
    let cache: String = match (integer(row, 6) == Some(1), integer(row, 7)) {
        (false, _) => " NO CACHE".to_string(),
        (true, Some(size)) => format!(" CACHE {}", size),
        (true, None) => String::new(),
    };

    Ok(format!(
        "CREATE SEQUENCE {} AS {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {} {}{}",
        name,
        r#type,
        value(1),
        value(2),
        value(3),
        value(4),
        cycle,
        cache
    ))
}

async fn user_type(
    client: &mut Connection,
    schema: &str,
    params: &Source,
    name: &str,
    missing: String,
) -> Result<String, Error> {
    let rows: Vec<Row> = fetch(client, TYPE_SQL, &[&schema, &params.object.as_str()]).await?;
    let row: &Row = rows.first().ok_or(missing)?;
    if integer(row, 1) == Some(1) {
        return Err("CLR types can't be shown".into());
    }
    if integer(row, 0) != Some(1) {
        let base: String = full_type(
            &text(row, 2).unwrap_or_default(),
            integer(row, 3).unwrap_or_default(),
            integer(row, 4).unwrap_or_default(),
            integer(row, 5).unwrap_or_default(),
        );
        let nullable: &str = if integer(row, 6) == Some(1) {
            "NULL"
        } else {
            "NOT NULL"
        };

        return Ok(format!("CREATE TYPE {} FROM {} {}", name, base, nullable));
    }

    let id: i32 = integer(row, 7).unwrap_or_default() as i32;
    let mut lines: Vec<String> = infos(client, id).await?.iter().map(line).collect();
    let keys: Vec<String> = primary_key(client, id).await?;
    if !keys.is_empty() {
        lines.push(format!("    PRIMARY KEY ({})", listed(&keys)));
    }

    Ok(format!(
        "CREATE TYPE {} AS TABLE (\n{}\n)",
        name,
        lines.join(",\n")
    ))
}

fn line(info: &Info) -> String {
    let column: String = quote(&info.name);
    if let Some(computed) = &info.computed {
        return format!("    {} AS {}", column, computed);
    }

    let mut line: String = format!("    {} {}", column, info.r#type);
    if let Some(identity) = &info.identity {
        line.push_str(&format!(" {}", identity));
    }
    line.push_str(if info.nullable { " NULL" } else { " NOT NULL" });
    if let Some(default) = &info.default {
        line.push_str(&format!(" DEFAULT ({})", default));
    }

    line
}
