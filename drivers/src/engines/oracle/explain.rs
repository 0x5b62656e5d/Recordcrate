use super::relay::token;
use super::{Cells, db_error, number, rows, statement_error, text};
use crate::Error;
use crate::engines::plan::{Explanation, Node, Step, nest};
use oracledb::{Connection, Cursor};

const SAVEPOINT: &str = "RC_EXPLAIN";

const PLAN_SQL: &str = "SELECT id, parent_id, operation, options, object_owner, object_name, \
    object_alias, cost, cardinality, bytes, access_predicates, filter_predicates, partition_start, \
    partition_stop, NULL, NULL \
    FROM plan_table WHERE statement_id = :1 ORDER BY id";

const XPLAN_SQL: &str =
    "SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY('PLAN_TABLE', :1, 'TYPICAL'))";

const PRIVILEGES_SQL: &str = "SELECT 1 FROM v$session, v$sql_plan_statistics_all, v$sql_plan \
    WHERE ROWNUM = 0";

const LAST_SQL: &str = "SELECT prev_sql_id, prev_child_number FROM v$session \
    WHERE sid = SYS_CONTEXT('USERENV', 'SID')";

const STATISTICS_SQL: &str = "SELECT id, parent_id, operation, options, object_owner, object_name, \
    object_alias, cost, cardinality, bytes, access_predicates, filter_predicates, partition_start, \
    partition_stop, last_output_rows, last_elapsed_time \
    FROM v$sql_plan_statistics_all WHERE sql_id = :1 AND child_number = :2 ORDER BY id";

const CURSOR_SQL: &str = "SELECT plan_table_output \
    FROM TABLE(DBMS_XPLAN.DISPLAY_CURSOR(:1, :2, 'ALLSTATS LAST'))";

// EXPLAIN PLAN writes its rows to PLAN_TABLE, so they are rolled back to leave the session as it was.
pub fn plan(connection: &Connection, statement: &str) -> Result<Explanation, Error> {
    let id: String = token();
    connection
        .execute(&format!("SAVEPOINT {}", SAVEPOINT), &[])
        .map_err(db_error)?;
    let explained: Result<Explanation, Error> = read(connection, statement, &id);
    if let Err(err) = connection.execute(&format!("ROLLBACK TO SAVEPOINT {}", SAVEPOINT), &[]) {
        log::debug!("Could not clear the plan table: {}", err);
    }

    explained
}

fn read(connection: &Connection, statement: &str, id: &str) -> Result<Explanation, Error> {
    let sql: String = format!("EXPLAIN PLAN SET STATEMENT_ID = '{}' FOR {}", id, statement);
    connection.execute(&sql, &[]).map_err(statement_error)?;
    let steps: Vec<Cells> = rows(connection, PLAN_SQL, &[&id])?;
    let text: String = lines(rows(connection, XPLAN_SQL, &[&id])?);

    Ok(Explanation {
        nodes: tree(&steps, false),
        text,
    })
}

// A plan with what happened comes from the cursor's own statistics, which only a user who may
// read V$SESSION and V$SQL_PLAN_STATISTICS_ALL can see.
pub fn analyze(
    connection: &Connection,
    statement: &str,
    commit: bool,
) -> Result<Explanation, Error> {
    if let Err(err) = connection.query(PRIVILEGES_SQL, &[]) {
        return Err(format!(
            "Analyzing needs SELECT on V$SESSION, V$SQL_PLAN and V$SQL_PLAN_STATISTICS_ALL, \
             such as through SELECT_CATALOG_ROLE: {}",
            err
        )
        .into());
    }

    connection
        .execute("ALTER SESSION SET STATISTICS_LEVEL = ALL", &[])
        .map_err(db_error)?;
    let ran: Result<(String, i64), Error> = execute(connection, statement, commit);
    if let Err(err) = connection.execute("ALTER SESSION SET STATISTICS_LEVEL = TYPICAL", &[]) {
        log::warn!("Could not restore the statistics level: {}", err);
    }
    let (sql_id, child): (String, i64) = ran?;

    let steps: Vec<Cells> = rows(connection, STATISTICS_SQL, &[&sql_id, &child])?;
    let text: String = lines(rows(connection, CURSOR_SQL, &[&sql_id, &child])?);

    Ok(Explanation {
        nodes: tree(&steps, true),
        text,
    })
}

fn execute(connection: &Connection, statement: &str, commit: bool) -> Result<(String, i64), Error> {
    let mut prepared = connection
        .statement(statement)
        .map_err(db_error)?
        .fetch_array_size(1_000)
        .build()
        .map_err(statement_error)?;
    if prepared.is_query() {
        let cursor: Cursor = prepared.query(&[]).map_err(statement_error)?;
        for row in cursor {
            row.map_err(statement_error)?;
        }
    } else {
        prepared.execute(&[]).map_err(statement_error)?;
    }
    let last: Vec<Cells> = rows(connection, LAST_SQL, &[])?;
    if commit {
        connection.commit().map_err(db_error)?;
    }
    let row: &Cells = last
        .first()
        .ok_or("Could not find the statement that ran")?;

    Ok((text(row, 0), number(row, 1).unwrap_or_default()))
}

fn lines(found: Vec<Cells>) -> String {
    found
        .iter()
        .map(|row| text(row, 0))
        .collect::<Vec<String>>()
        .join("\n")
}

fn tree(found: &[Cells], analyzed: bool) -> Vec<Node> {
    let steps: Vec<Step> = found
        .iter()
        .map(|row| {
            let title: String = [text(row, 2), text(row, 3)]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<String>>()
                .join(" ");
            let mut node: Node = Node::new(&title);
            let object: String = text(row, 5);
            let alias: String = text(row, 6);
            node.target = match (object.is_empty(), alias.is_empty()) {
                (true, _) => None,
                (false, true) => Some(object),
                (false, false) => Some(format!("{} {}", object, alias)),
            };
            node.cost = value(row, 7);
            node.rows = value(row, 8);
            if analyzed {
                node.actual_rows = value(row, 14);
                node.time = value(row, 15).map(|micros| micros / 1_000.0);
            }
            for (index, label) in [
                (10, "Access"),
                (11, "Filter"),
                (9, "Bytes"),
                (12, "Partition start"),
                (13, "Partition stop"),
            ] {
                let fact: String = text(row, index);
                if !fact.is_empty() {
                    node.detail(label, &fact);
                }
            }

            Step {
                id: number(row, 0).unwrap_or_default(),
                node,
                parent: number(row, 1).unwrap_or(-1),
            }
        })
        .collect();

    nest(steps)
}

fn value(row: &Cells, index: usize) -> Option<f64> {
    row.get(index)
        .cloned()
        .flatten()
        .and_then(|value| value.parse::<f64>().ok())
}
