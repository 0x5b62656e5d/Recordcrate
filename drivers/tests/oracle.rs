use drivers::handler::{self, State};
use reqwest::Url;
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CANCEL_LIMIT: Duration = Duration::from_secs(6);
const SESSION: &str = "oracle-tab";

const CLEANUP_SQL: &str = "BEGIN \
    FOR o IN (SELECT object_name, object_type FROM user_objects \
        WHERE object_name LIKE :1 || '%' \
        AND object_type IN ('VIEW', 'MATERIALIZED VIEW', 'TABLE', 'SEQUENCE', 'FUNCTION', \
            'PROCEDURE', 'PACKAGE', 'TYPE') \
        ORDER BY DECODE(object_type, 'MATERIALIZED VIEW', 0, 'VIEW', 1, 'TABLE', 2, 3)) LOOP \
        BEGIN \
            EXECUTE IMMEDIATE 'DROP ' || o.object_type || ' \"' || o.object_name || '\"' || \
                CASE o.object_type WHEN 'TABLE' THEN ' CASCADE CONSTRAINTS PURGE' \
                WHEN 'TYPE' THEN ' FORCE' END; \
        EXCEPTION WHEN OTHERS THEN NULL; \
        END; \
    END LOOP; \
    END;";

#[derive(Clone)]
struct Server {
    host: String,
    password: String,
    port: u16,
    service: String,
    user: String,
}

impl Server {
    fn scrub(&self, text: &str) -> String {
        let mut text: String = text.to_string();
        for hidden in [&self.password, &self.host] {
            if !hidden.is_empty() {
                text = text.replace(hidden.as_str(), "<hidden>");
            }
        }

        text
    }

    fn connect_params(&self, read_only: bool) -> Value {
        json!({
            "engine": "oracle",
            "host": self.host,
            "port": self.port,
            "user": self.user,
            "password": self.password,
            "database": self.service,
            "tls": { "mode": "disable", "ca_file": null, "cert_file": null, "key_file": null },
            "read_only": read_only,
        })
    }

    fn admin(&self) -> oracledb::Connection {
        let config: oracledb::Config = oracledb::Config::default()
            .set_credentials(&self.user, &self.password)
            .set_connect_string(&format!("{}:{}/{}", self.host, self.port, self.service))
            .unwrap_or_else(|err| panic!("admin config: {}", self.scrub(&err.to_string())));

        oracledb::connect(config)
            .unwrap_or_else(|err| panic!("admin connect: {}", self.scrub(&err.to_string())))
    }

    fn run(&self, statements: &[String]) {
        let connection: oracledb::Connection = self.admin();
        for sql in statements {
            connection
                .execute(sql, &[])
                .unwrap_or_else(|err| panic!("setup failed: {}: {}", sql, err));
        }
        connection.commit().expect("setup commit");
    }

    fn count(&self, sql: &str) -> i64 {
        let connection: oracledb::Connection = self.admin();
        let row: oracledb::Row = connection
            .query_row(sql, &[])
            .unwrap_or_else(|err| panic!("count failed: {}: {}", sql, err));

        row.get::<i64>(0).expect("count value")
    }
}

fn variable(name: &str) -> Option<String> {
    dotenv::dotenv().ok();

    std::env::var(name)
        .ok()
        .map(|value| {
            value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string()
        })
        .filter(|value| !value.is_empty())
}

fn decoded(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut index: usize = 0;
    while index < bytes.len() {
        let pair: Option<u8> = text
            .get(index + 1..index + 3)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (bytes[index], pair) {
            (b'%', Some(byte)) => {
                out.push(byte);
                index += 3;
            }
            (byte, _) => {
                out.push(byte);
                index += 1;
            }
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn parse(name: &str) -> Option<Server> {
    let url: Url = match variable(name).and_then(|url| Url::parse(&url).ok()) {
        Some(url) => url,
        None => {
            println!("skipping: {} is not set", name);

            return None;
        }
    };
    let host: String = url.host_str().unwrap_or_default().to_string();
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1" && host != "[::1]",
        "refusing to test against a local server"
    );

    Some(Server {
        host,
        password: decoded(url.password().unwrap_or_default()),
        port: url.port().unwrap_or(1521),
        service: url.path().trim_start_matches('/').to_string(),
        user: decoded(url.username()),
    })
}

fn server() -> Option<Server> {
    parse("ORACLE_URL")
}

fn random() -> String {
    format!("{:08X}", RandomState::new().build_hasher().finish() as u32)
}

async fn call(state: &State, method: &str, params: Value) -> Result<Value, String> {
    match Box::pin(handler::handle(
        Arc::clone(state),
        method.to_string(),
        Some(params),
    ))
    .await
    {
        Some(Ok(value)) => Ok(value),
        Some(Err(err)) => Err(err.to_string()),
        None => panic!("unknown method {}", method),
    }
}

struct Scratch {
    database: String,
    prefix: String,
    schema: String,
    server: Server,
    state: State,
}

impl Scratch {
    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        call(&self.state, method, params)
            .await
            .map_err(|err| self.server.scrub(&err))
    }

    fn name(&self, suffix: &str) -> String {
        format!("{}_{}", self.prefix, suffix)
    }

    async fn execute(&self, statement: &str, session: Option<&str>) -> Result<Value, String> {
        self.call(
            "execute",
            json!({
                "database": self.database,
                "session": session,
                "query_id": format!("q{}", random()),
                "statement": statement,
                "limit": 100,
            }),
        )
        .await
    }

    async fn browse(&self, object: &str, extra: Value) -> Value {
        let mut params: Value = json!({
            "database": self.database,
            "schema": self.schema,
            "object": object,
            "sort": [],
            "filter": null,
            "limit": 50,
            "page": null,
        });
        for (key, value) in extra.as_object().expect("object") {
            params[key] = value.clone();
        }

        self.call("browse", params)
            .await
            .unwrap_or_else(|err| panic!("browse failed: {}", err))
    }

    async fn apply(&self, object: &str, preview: bool, changes: Value) -> Result<Value, String> {
        self.call(
            "apply",
            json!({
                "database": self.database,
                "schema": self.schema,
                "object": object,
                "preview": preview,
                "changes": changes,
            }),
        )
        .await
    }

    async fn alter(&self, object: &str, preview: bool, changes: Value) -> Result<Value, String> {
        self.call(
            "alter",
            json!({
                "database": self.database,
                "schema": self.schema,
                "object": object,
                "preview": preview,
                "changes": changes,
            }),
        )
        .await
    }

    async fn structure(&self, object: &str) -> Value {
        self.call(
            "structure",
            json!({ "database": self.database, "schema": self.schema, "object": object }),
        )
        .await
        .unwrap_or_else(|err| panic!("structure failed: {}", err))
    }

    async fn import(
        &self,
        object: &str,
        columns: Value,
        rows: Value,
        extra: Value,
    ) -> Result<Value, String> {
        let mut params: Value = json!({
            "database": self.database,
            "schema": self.schema,
            "object": object,
            "columns": columns,
            "rows": rows,
            "transaction": null,
            "finish": null,
        });
        for (key, value) in extra.as_object().expect("object") {
            params[key] = value.clone();
        }

        self.call("import", params).await
    }
}

async fn connected(server: &Server, read_only: bool) -> (State, Value) {
    let state: State = State::default();
    let connected: Value = call(&state, "connect", server.connect_params(read_only))
        .await
        .unwrap_or_else(|err| panic!("connect failed: {}", server.scrub(&err)));

    (state, connected)
}

async fn with_scratch<F, Fut>(setup: &[&str], body: F)
where
    F: FnOnce(Arc<Scratch>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let prefix: String = format!("RCT_{}", random());
    let statements: Vec<String> = setup.iter().map(|sql| sql.replace("$P", &prefix)).collect();
    let prepared = {
        let server: Server = server.clone();
        tokio::task::spawn_blocking(move || server.run(&statements)).await
    };
    let outcome = match prepared {
        Ok(()) => {
            let (state, connected) = connected(&server, false).await;
            let scratch: Arc<Scratch> = Arc::new(Scratch {
                database: connected["database"]
                    .as_str()
                    .expect("database")
                    .to_string(),
                prefix: prefix.clone(),
                schema: server.user.to_uppercase(),
                server: server.clone(),
                state,
            });

            tokio::spawn(body(scratch)).await
        }
        Err(err) => Err(err),
    };

    let cleaning: String = prefix.clone();
    let cleaned = tokio::task::spawn_blocking(move || {
        let connection: oracledb::Connection = server.admin();
        connection
            .execute(CLEANUP_SQL, &[&cleaning])
            .map(|_| ())
            .map_err(|err| err.to_string())
    })
    .await;
    if let Ok(Err(err)) = cleaned {
        eprintln!("cleanup failed: {}", err);
    }
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

fn column(page: &Value, name: &str) -> Value {
    page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .find(|column| column["name"] == name)
        .unwrap_or_else(|| panic!("no column {}", name))
        .clone()
}

fn cell(page: &Value, row: usize, name: &str) -> Value {
    let index: usize = page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .position(|column| column["name"] == name)
        .unwrap_or_else(|| panic!("no column {}", name));

    page["rows"][row][index].clone()
}

fn names(objects: &Value, kind: &str) -> Vec<String> {
    objects
        .as_array()
        .expect("objects")
        .iter()
        .filter(|object| object["kind"] == kind)
        .map(|object| object["name"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog() {
    with_scratch(
        &[
            "CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY, label VARCHAR2(20))",
            "CREATE VIEW $P_ITEMS_VIEW AS SELECT * FROM $P_ITEMS",
            "CREATE MATERIALIZED VIEW $P_TOTALS AS SELECT COUNT(*) n FROM $P_ITEMS",
            "CREATE SEQUENCE $P_SEQ START WITH 7",
            "CREATE FUNCTION $P_ADD (a NUMBER, b IN OUT VARCHAR2) RETURN NUMBER IS BEGIN RETURN a; END;",
            "CREATE PROCEDURE $P_NOTHING IS BEGIN NULL; END;",
            "CREATE PACKAGE $P_PKG AS FUNCTION two RETURN NUMBER; END;",
            "CREATE PACKAGE BODY $P_PKG AS FUNCTION two RETURN NUMBER IS BEGIN RETURN 2; END; END;",
            "CREATE TYPE $P_POINT AS OBJECT (x NUMBER, y NUMBER)",
            "CREATE TABLE $P_IDENT (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY)",
        ],
        |scratch| async move {
            let databases: Value = scratch.call("databases", json!({})).await.expect("databases");
            assert_eq!(databases, json!([{ "name": scratch.database }]));

            let schemas: Value = scratch
                .call("schemas", json!({ "database": scratch.database }))
                .await
                .expect("schemas");
            assert_eq!(schemas[0]["name"], scratch.schema);
            let listed: Vec<&str> = schemas
                .as_array()
                .expect("schemas")
                .iter()
                .filter_map(|schema| schema["name"].as_str())
                .collect();
            assert!(!listed.contains(&"SYS") && !listed.contains(&"SYSTEM"));

            let objects: Value = scratch
                .call(
                    "objects",
                    json!({ "database": scratch.database, "schema": scratch.schema }),
                )
                .await
                .expect("objects");
            let ours = |kind: &str| -> Vec<String> {
                names(&objects, kind)
                    .into_iter()
                    .filter(|name| name.starts_with(&scratch.prefix))
                    .collect()
            };
            assert_eq!(ours("table"), vec![scratch.name("IDENT"), scratch.name("ITEMS")]);
            assert_eq!(ours("view"), vec![scratch.name("ITEMS_VIEW")]);
            assert_eq!(ours("materialized_view"), vec![scratch.name("TOTALS")]);
            assert_eq!(ours("sequence"), vec![scratch.name("SEQ")]);
            assert_eq!(ours("type"), vec![scratch.name("POINT")]);
            assert_eq!(ours("function"), vec![scratch.name("ADD")]);
            assert_eq!(
                ours("procedure"),
                vec![scratch.name("NOTHING"), scratch.name("PKG")]
            );
            let signature = |name: String| -> Value {
                objects
                    .as_array()
                    .expect("objects")
                    .iter()
                    .find(|object| object["name"] == name)
                    .expect("object")["signature"]
                    .clone()
            };
            assert_eq!(signature(scratch.name("ADD")), "NUMBER, IN OUT VARCHAR2");
            assert_eq!(signature(scratch.name("NOTHING")), "");
            assert_eq!(signature(scratch.name("PKG")), "package");

            let definition = |name: String, kind: &str, signature: Value| {
                let scratch: Arc<Scratch> = Arc::clone(&scratch);
                let kind: String = kind.to_string();
                async move {
                    scratch
                        .call(
                            "definition",
                            json!({
                                "database": scratch.database,
                                "schema": scratch.schema,
                                "object": name,
                                "kind": kind,
                                "signature": signature,
                            }),
                        )
                        .await
                        .expect("definition")["ddl"]
                        .as_str()
                        .expect("ddl")
                        .to_string()
                }
            };
            let view: String = definition(scratch.name("ITEMS_VIEW"), "view", Value::Null).await;
            assert!(view.starts_with("CREATE OR REPLACE"), "{}", view);
            let function: String =
                definition(scratch.name("ADD"), "function", json!("NUMBER, IN OUT VARCHAR2")).await;
            assert!(function.contains("RETURN a;"), "{}", function);
            let package: String = definition(scratch.name("PKG"), "procedure", json!("package")).await;
            assert!(package.contains("PACKAGE BODY"), "{}", package);
            assert!(!package.trim_end().ends_with('/'), "{}", package);
            let sequence: String = definition(scratch.name("SEQ"), "sequence", Value::Null).await;
            assert!(sequence.starts_with("CREATE SEQUENCE"), "{}", sequence);
            let point: String = definition(scratch.name("POINT"), "type", Value::Null).await;
            assert!(point.contains("OBJECT"), "{}", point);
            let mview: String =
                definition(scratch.name("TOTALS"), "materialized_view", Value::Null).await;
            assert!(mview.contains("MATERIALIZED VIEW"), "{}", mview);
            let missing: Result<Value, String> = scratch
                .call(
                    "definition",
                    json!({
                        "database": scratch.database,
                        "schema": scratch.schema,
                        "object": scratch.name("NOPE"),
                        "kind": "view",
                        "signature": null,
                    }),
                )
                .await;
            assert_eq!(
                missing.unwrap_err(),
                format!("No such view: {}.{}", scratch.schema, scratch.name("NOPE"))
            );
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browse_renders_types() {
    with_scratch(
        &[
            "CREATE TABLE $P_TYPES (id NUMBER(10) PRIMARY KEY, n NUMBER(12,3), big NUMBER, \
                f BINARY_FLOAT, d BINARY_DOUBLE, day DATE, ts TIMESTAMP(6), tz TIMESTAMP(3) WITH TIME ZONE, \
                ids INTERVAL DAY(2) TO SECOND(3), iym INTERVAL YEAR(2) TO MONTH, r RAW(8), b BLOB, \
                c CLOB, nc NVARCHAR2(10), flag BOOLEAN, doc JSON, v VECTOR(3, FLOAT32), fixed CHAR(3))",
            "INSERT INTO $P_TYPES VALUES (1, 1234.5, 123456789012345678901234567890.123, 1.5, 0.1, \
                DATE '2026-11-10', TIMESTAMP '2026-11-10 10:00:12.123456', \
                TIMESTAMP '2026-11-10 10:00:12.5 Europe/Paris', INTERVAL '2 03:04:05.5' DAY TO SECOND, \
                INTERVAL '2-3' YEAR TO MONTH, HEXTORAW('DEADBEEF'), HEXTORAW('0102'), 'long text', \
                N'ünï', TRUE, JSON('{\"b\":1,\"a\":[1,2.5]}'), TO_VECTOR('[1,2,3.5]'), 'ab')",
            "INSERT INTO $P_TYPES (id) VALUES (2)",
        ],
        |scratch| async move {
            let table: String = scratch.name("TYPES");
            let page: Value = scratch
                .browse(&table, json!({ "sort": [{ "column": "ID", "descending": false }] }))
                .await;
            assert_eq!(page["primary_key"], json!(["ID"]));
            assert_eq!(page["total"], json!({ "count": 2, "exact": true }));
            let expected: [(&str, &str, &str, Value); 18] = [
                ("ID", "NUMBER(10)", "integer", json!("1")),
                ("N", "NUMBER(12,3)", "decimal", json!("1234.5")),
                ("BIG", "NUMBER", "decimal", json!("123456789012345678901234567890.123")),
                ("F", "BINARY_FLOAT", "float", json!("1.5")),
                ("D", "BINARY_DOUBLE", "float", json!("0.1")),
                ("DAY", "DATE", "date", json!("2026-11-10 00:00:00")),
                ("TS", "TIMESTAMP(6)", "timestamp", json!("2026-11-10 10:00:12.123456")),
                ("TZ", "TIMESTAMP(3) WITH TIME ZONE", "timestamp", json!("2026-11-10 10:00:12.500 EUROPE/PARIS")),
                ("IDS", "INTERVAL DAY(2) TO SECOND(3)", "other", json!("+02 03:04:05.500")),
                ("IYM", "INTERVAL YEAR(2) TO MONTH", "other", json!("+02-03")),
                ("R", "RAW(8)", "bytes", json!("\\xdeadbeef")),
                ("B", "BLOB", "bytes", json!("\\x0102")),
                ("C", "CLOB", "text", json!("long text")),
                ("NC", "NVARCHAR2(10)", "text", json!("ünï")),
                ("FLAG", "BOOLEAN", "boolean", json!("true")),
                ("DOC", "JSON", "json", json!("{\"b\":1,\"a\":[1,2.5]}")),
                ("V", "VECTOR", "other", json!("[1,2,3.5]")),
                ("FIXED", "CHAR(3)", "text", json!("ab ")),
            ];
            for (name, r#type, kind, value) in expected {
                let described: Value = column(&page, name);
                assert_eq!(described["type"], r#type, "{}", name);
                assert_eq!(described["kind"], kind, "{}", name);
                assert_eq!(cell(&page, 0, name), value, "{}", name);
                if name != "ID" {
                    assert_eq!(cell(&page, 1, name), Value::Null, "{}", name);
                }
            }

            let executed: Value = scratch
                .execute(
                    &format!("SELECT tz, b, c, doc, day, ids FROM {} WHERE id = 1", table),
                    None,
                )
                .await
                .expect("execute");
            assert_eq!(executed["columns"][0]["type"], "TIMESTAMP(3) WITH TIME ZONE");
            assert_eq!(executed["rows"][0][0], "2026-11-10 09:00:12.500 +00:00");
            assert_eq!(executed["columns"][1]["type"], "BLOB");
            assert_eq!(executed["rows"][0][1], "\\x0102");
            assert_eq!(executed["columns"][2]["type"], "CLOB");
            assert_eq!(executed["rows"][0][2], "long text");
            assert_eq!(executed["rows"][0][3], "{\"a\":[1,2.5],\"b\":1}");
            assert_eq!(executed["rows"][0][4], "2026-11-10 00:00:00");
            assert_eq!(executed["rows"][0][5], "+02 03:04:05.500");
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browse_pages_sorts_and_filters() {
    with_scratch(
        &[
            "CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY, label VARCHAR2(20) DEFAULT 'none' NOT NULL, \
                parent NUMBER(10) REFERENCES $P_ITEMS (id))",
            "INSERT INTO $P_ITEMS (id, label) SELECT LEVEL, 'item ' || LEVEL FROM dual CONNECT BY LEVEL <= 25",
            "CREATE TABLE \"$P_odd name\" (\"select\" NUMBER, \"Mixed\" VARCHAR2(5))",
            "INSERT INTO \"$P_odd name\" VALUES (1, 'x')",
        ],
        |scratch| async move {
            let table: String = scratch.name("ITEMS");
            let first: Value = scratch
                .browse(
                    &table,
                    json!({ "limit": 10, "sort": [{ "column": "ID", "descending": true }] }),
                )
                .await;
            assert_eq!(first["rows"].as_array().expect("rows").len(), 10);
            assert_eq!(cell(&first, 0, "ID"), "25");
            assert_eq!(first["next_page"], "10");
            assert_eq!(first["total"], json!({ "count": 25, "exact": true }));
            let label: Value = column(&first, "LABEL");
            assert_eq!(label["nullable"], false);
            assert_eq!(label["default"], "'none'");
            assert_eq!(
                column(&first, "PARENT")["references"],
                json!({ "schema": scratch.schema, "table": table, "column": "ID" })
            );

            let last: Value = scratch
                .browse(
                    &table,
                    json!({ "limit": 10, "page": "20", "sort": [{ "column": "ID", "descending": true }] }),
                )
                .await;
            assert_eq!(last["rows"].as_array().expect("rows").len(), 5);
            assert_eq!(last["next_page"], Value::Null);

            let filtered: Value = scratch
                .browse(&table, json!({ "filter": "\"ID\" < 3 OR label = 'item 9'" }))
                .await;
            assert_eq!(filtered["rows"].as_array().expect("rows").len(), 3);
            assert_eq!(filtered["total"]["count"], 3);

            let unknown: Result<Value, String> = scratch
                .call(
                    "browse",
                    json!({
                        "database": scratch.database,
                        "schema": scratch.schema,
                        "object": table,
                        "sort": [{ "column": "nope", "descending": false }],
                        "filter": null,
                        "limit": 10,
                        "page": null,
                    }),
                )
                .await;
            assert_eq!(unknown.unwrap_err(), "Unknown sort column: nope");

            let odd: Value = scratch
                .browse(
                    &scratch.name("odd name"),
                    json!({ "sort": [{ "column": "select", "descending": false }] }),
                )
                .await;
            assert_eq!(cell(&odd, 0, "Mixed"), "x");
            assert_eq!(odd["primary_key"], json!(["ROWID", "ORA_ROWSCN"]));
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_by_primary_key() {
    with_scratch(
        &[
            "CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY, label VARCHAR2(20) DEFAULT 'none', \
                flag BOOLEAN, data RAW(4), day DATE)",
            "INSERT INTO $P_ITEMS (id, label) VALUES (1, 'one')",
            "INSERT INTO $P_ITEMS (id, label) VALUES (2, 'two')",
        ],
        |scratch| async move {
            let table: String = scratch.name("ITEMS");
            let changes: Value = json!([
                { "op": "update", "match": { "ID": "1" }, "values": { "LABEL": "uno", "FLAG": "true", "DATA": "\\xcafe", "DAY": "2026-01-02 03:04:05" }, "defaults": [] },
                { "op": "insert", "match": null, "values": { "ID": "3", "FLAG": null }, "defaults": ["LABEL"] },
                { "op": "delete", "match": { "ID": "2" }, "values": {}, "defaults": [] },
            ]);
            let preview: Value = scratch.apply(&table, true, changes.clone()).await.expect("preview");
            assert_eq!(preview["affected"], Value::Null);
            let statements: Vec<&str> = preview["statements"]
                .as_array()
                .expect("statements")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            let name: String = format!("\"{}\".\"{}\"", scratch.schema, table);
            assert_eq!(
                statements,
                vec![
                    format!("UPDATE {} SET \"LABEL\" = 'uno', \"FLAG\" = TRUE, \"DATA\" = HEXTORAW('CAFE'), \"DAY\" = '2026-01-02 03:04:05' WHERE \"ID\" = '1'", name),
                    format!("INSERT INTO {} (\"ID\", \"LABEL\", \"FLAG\") VALUES ('3', DEFAULT, NULL)", name),
                    format!("DELETE FROM {} WHERE \"ID\" = '2'", name),
                ]
            );

            let applied: Value = scratch.apply(&table, false, changes).await.expect("apply");
            assert_eq!(applied["affected"], 3);
            let page: Value = scratch
                .browse(&table, json!({ "sort": [{ "column": "ID", "descending": false }] }))
                .await;
            assert_eq!(page["rows"].as_array().expect("rows").len(), 2);
            assert_eq!(cell(&page, 0, "LABEL"), "uno");
            assert_eq!(cell(&page, 0, "FLAG"), "true");
            assert_eq!(cell(&page, 0, "DATA"), "\\xcafe");
            assert_eq!(cell(&page, 0, "DAY"), "2026-01-02 03:04:05");
            assert_eq!(cell(&page, 1, "LABEL"), "none");

            let missing: Result<Value, String> = scratch
                .apply(
                    &table,
                    false,
                    json!([
                        { "op": "update", "match": { "ID": "1" }, "values": { "LABEL": "changed" }, "defaults": [] },
                        { "op": "delete", "match": { "ID": "99" }, "values": {}, "defaults": [] },
                    ]),
                )
                .await;
            assert_eq!(missing.unwrap_err(), "Change 2 matched 0 rows");
            let page: Value = scratch
                .browse(&table, json!({ "sort": [{ "column": "ID", "descending": false }] }))
                .await;
            assert_eq!(cell(&page, 0, "LABEL"), "uno");

            let failing: Result<Value, String> = scratch
                .apply(
                    &table,
                    false,
                    json!([{ "op": "insert", "match": null, "values": { "ID": "1" }, "defaults": [] }]),
                )
                .await;
            let err: String = failing.unwrap_err();
            assert!(err.starts_with("Change 1: ORA-00001"), "{}", err);
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_by_rowid() {
    with_scratch(
        &[
            "CREATE TABLE $P_LOOSE (label VARCHAR2(20), note CLOB)",
            "INSERT INTO $P_LOOSE VALUES ('a', 'x')",
            "INSERT INTO $P_LOOSE VALUES ('a', 'x')",
        ],
        |scratch| async move {
            let table: String = scratch.name("LOOSE");
            let page: Value = scratch.browse(&table, json!({})).await;
            assert_eq!(page["primary_key"], json!(["ROWID", "ORA_ROWSCN"]));
            let rowid: Value = cell(&page, 0, "ROWID");
            let scn: Value = cell(&page, 0, "ORA_ROWSCN");
            assert!(rowid.as_str().is_some_and(|rowid| rowid.len() == 18), "{}", rowid);

            let renamed: Value = scratch
                .apply(
                    &table,
                    false,
                    json!([{ "op": "update", "match": { "ROWID": rowid, "ORA_ROWSCN": scn }, "values": { "LABEL": "b", "NOTE": "y" }, "defaults": [] }]),
                )
                .await
                .expect("apply by rowid");
            assert_eq!(renamed["affected"], 1);
            let labels: i64 = scratch.server.count(&format!(
                "SELECT COUNT(*) FROM {} WHERE label = 'b'",
                table
            ));
            assert_eq!(labels, 1);

            let stale: Result<Value, String> = scratch
                .apply(
                    &table,
                    false,
                    json!([{ "op": "delete", "match": { "ROWID": rowid, "ORA_ROWSCN": scn }, "values": {}, "defaults": [] }]),
                )
                .await;
            assert!(
                stale.as_ref().unwrap_err().starts_with("Change 1 matched no row"),
                "{:?}",
                stale
            );

            let pseudo: Result<Value, String> = scratch
                .apply(
                    &table,
                    false,
                    json!([{ "op": "update", "match": { "ROWID": rowid, "ORA_ROWSCN": scn }, "values": { "ROWID": "x" }, "defaults": [] }]),
                )
                .await;
            assert_eq!(pseudo.unwrap_err(), "ROWID can't be changed");

            let inserted: Value = scratch
                .apply(
                    &table,
                    false,
                    json!([{ "op": "insert", "match": null, "values": { "LABEL": "c" }, "defaults": ["ROWID", "ORA_ROWSCN"] }]),
                )
                .await
                .expect("insert");
            assert_eq!(inserted["affected"], 1);
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn execute_and_fetch() {
    with_scratch(
        &["CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY)"],
        |scratch| async move {
            let table: String = scratch.name("ITEMS");
            let truncated: Value = scratch
                .call(
                    "execute",
                    json!({
                        "database": scratch.database,
                        "session": null,
                        "query_id": "plain",
                        "statement": "SELECT LEVEL AS n FROM dual CONNECT BY LEVEL <= 30;",
                        "limit": 10,
                    }),
                )
                .await
                .expect("truncated");
            assert_eq!(truncated["rows"].as_array().expect("rows").len(), 10);
            assert_eq!(truncated["truncated"], true);
            assert_eq!(truncated["more"], false);
            assert_eq!(truncated["columns"][0], json!({ "name": "N", "type": "NUMBER", "kind": "decimal" }));

            let kept: Value = scratch
                .call(
                    "execute",
                    json!({
                        "database": scratch.database,
                        "session": SESSION,
                        "query_id": "kept",
                        "statement": "SELECT LEVEL AS n FROM dual CONNECT BY LEVEL <= 2500",
                        "limit": 1000,
                        "keep": true,
                    }),
                )
                .await
                .expect("kept");
            assert_eq!(kept["more"], true);
            let second: Value = scratch
                .call("fetch", json!({ "query_id": "kept", "limit": 1000 }))
                .await
                .expect("fetch");
            assert_eq!(second["rows"][0][0], "1001");
            assert_eq!(second["more"], true);
            let third: Value = scratch
                .call("fetch", json!({ "query_id": "kept", "limit": 1000 }))
                .await
                .expect("fetch");
            assert_eq!(third["rows"].as_array().expect("rows").len(), 500);
            assert_eq!(third["more"], false);
            let closed: Result<Value, String> = scratch
                .call("fetch", json!({ "query_id": "kept", "limit": 10 }))
                .await;
            assert_eq!(closed.unwrap_err(), "This result is closed. Run the statement again.");

            let inserted: Value = scratch
                .execute(&format!("INSERT INTO {} VALUES (1);", table), None)
                .await
                .expect("insert");
            assert_eq!(inserted["affected"], 1);
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 1);

            scratch
                .execute(&format!("INSERT INTO {} VALUES (2)", table), Some(SESSION))
                .await
                .expect("autocommitted insert");
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 2);

            scratch
                .execute("SET TRANSACTION NAME 'tab'", Some(SESSION))
                .await
                .expect("set transaction");
            scratch
                .execute(&format!("INSERT INTO {} VALUES (3)", table), Some(SESSION))
                .await
                .expect("held insert");
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 2);
            let inside: Value = scratch
                .execute(&format!("SELECT COUNT(*) FROM {}", table), Some(SESSION))
                .await
                .expect("count inside");
            assert_eq!(inside["rows"][0][0], "3");
            scratch.execute("ROLLBACK", Some(SESSION)).await.expect("rollback");
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 2);

            let block: Value = scratch
                .execute(
                    &format!("BEGIN\n  INSERT INTO {} VALUES (4);\n  INSERT INTO {} VALUES (5);\nEND;\n/", table, table),
                    Some(SESSION),
                )
                .await
                .expect("block");
            assert_eq!(block["columns"], json!([]));
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 4);

            let broken: Result<Value, String> = scratch
                .execute(
                    &format!("CREATE OR REPLACE PROCEDURE {} IS BEGIN nope; END;", scratch.name("BROKEN")),
                    Some(SESSION),
                )
                .await;
            let err: String = broken.unwrap_err();
            assert!(err.contains("compilation errors") && err.contains("PLS-"), "{}", err);

            let missing: Result<Value, String> = scratch.execute("SELECT * FROM rct_nowhere", None).await;
            assert!(missing.unwrap_err().starts_with("ORA-00942"));

            scratch
                .execute("SET TRANSACTION NAME 'left open'", Some(SESSION))
                .await
                .expect("set transaction");
            scratch
                .execute(&format!("INSERT INTO {} VALUES (6)", table), Some(SESSION))
                .await
                .expect("open insert");
            scratch
                .call("end_session", json!({ "session": SESSION }))
                .await
                .expect("end session");
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 4);
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel() {
    with_scratch(
        &[
            "CREATE TABLE $P_LOCKED (id NUMBER(10) PRIMARY KEY)",
            "INSERT INTO $P_LOCKED VALUES (1)",
        ],
        |scratch| async move {
            let spin: &str = "SELECT COUNT(*) FROM (SELECT 1 FROM dual CONNECT BY LEVEL <= 30000) a, \
                (SELECT 1 FROM dual CONNECT BY LEVEL <= 30000) b";
            let running = {
                let scratch: Arc<Scratch> = Arc::clone(&scratch);
                tokio::spawn(async move {
                    scratch
                        .call(
                            "execute",
                            json!({
                                "database": scratch.database,
                                "session": SESSION,
                                "query_id": "spin",
                                "statement": spin,
                                "limit": 10,
                            }),
                        )
                        .await
                })
            };
            tokio::time::sleep(Duration::from_secs(1)).await;
            let started: Instant = Instant::now();
            scratch
                .call("cancel", json!({ "query_id": "spin" }))
                .await
                .expect("cancel");
            let outcome: Result<Value, String> = running.await.expect("task");
            assert_eq!(outcome.unwrap_err(), "Query cancelled");
            assert!(started.elapsed() < CANCEL_LIMIT);
            let after: Value = scratch
                .execute("SELECT 42 FROM dual", Some(SESSION))
                .await
                .expect("session after cancel");
            assert_eq!(after["rows"][0][0], "42");

            let table: String = scratch.name("LOCKED");
            let holder: Server = scratch.server.clone();
            let locking: String = table.clone();
            let (release, locked) = std::sync::mpsc::channel::<()>();
            let (ready, waiting) = std::sync::mpsc::channel::<()>();
            let holding = tokio::task::spawn_blocking(move || {
                let connection: oracledb::Connection = holder.admin();
                connection
                    .execute(&format!("UPDATE {} SET id = 1 WHERE id = 1", locking), &[])
                    .expect("lock row");
                ready.send(()).expect("ready");
                locked.recv().ok();
                connection.rollback().expect("release lock");
            });
            waiting.recv().expect("lock held");

            let blocked = {
                let scratch: Arc<Scratch> = Arc::clone(&scratch);
                let table: String = table.clone();
                tokio::spawn(async move {
                    scratch
                        .call(
                            "execute",
                            json!({
                                "database": scratch.database,
                                "session": SESSION,
                                "query_id": "blocked",
                                "statement": format!("UPDATE {} SET id = 1 WHERE id = 1", table),
                                "limit": 10,
                            }),
                        )
                        .await
                })
            };
            tokio::time::sleep(Duration::from_secs(1)).await;
            let started: Instant = Instant::now();
            scratch
                .call("cancel", json!({ "query_id": "blocked" }))
                .await
                .expect("cancel blocked");
            let outcome: Result<Value, String> = blocked.await.expect("task");
            assert_eq!(outcome.unwrap_err(), "Query cancelled");
            assert!(started.elapsed() < CANCEL_LIMIT);
            release.send(()).ok();
            holding.await.expect("holder");

            let after: Value = scratch
                .execute("SELECT 7 FROM dual", Some(SESSION))
                .await
                .expect("session after abandoned call");
            assert_eq!(after["rows"][0][0], "7");
            let finished: Result<Value, String> =
                scratch.call("cancel", json!({ "query_id": "blocked" })).await;
            assert!(finished.is_ok());
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn structure() {
    with_scratch(
        &[
            "CREATE TABLE $P_PARENT (id NUMBER(10) CONSTRAINT $P_PARENT_PK PRIMARY KEY, code VARCHAR2(10 CHAR) \
                CONSTRAINT $P_CODE_UQ UNIQUE)",
            "CREATE TABLE $P_CHILD (id NUMBER(10) PRIMARY KEY, parent_id NUMBER(10) NOT NULL \
                CONSTRAINT $P_CHILD_FK REFERENCES $P_PARENT (id) ON DELETE CASCADE, \
                size_kb NUMBER DEFAULT 0 CONSTRAINT $P_SIZE_CK CHECK (size_kb >= 0), \
                twice NUMBER GENERATED ALWAYS AS (size_kb * 2) VIRTUAL)",
            "CREATE INDEX $P_CHILD_PARENT ON $P_CHILD (parent_id, size_kb DESC)",
            "COMMENT ON TABLE $P_CHILD IS 'Children'",
            "COMMENT ON COLUMN $P_CHILD.size_kb IS 'In kilobytes'",
            "CREATE TRIGGER $P_TOUCH BEFORE INSERT OR UPDATE ON $P_CHILD FOR EACH ROW BEGIN :new.size_kb := NVL(:new.size_kb, 0); END;",
        ],
        |scratch| async move {
            let child: String = scratch.name("CHILD");
            let structure: Value = scratch.structure(&child).await;
            assert_eq!(structure["kind"], "table");
            assert_eq!(structure["comment"], "Children");
            assert_eq!(structure["primary_key"], json!(["ID"]));
            let columns: Vec<Value> = structure["columns"].as_array().expect("columns").clone();
            assert_eq!(columns[1], json!({ "name": "PARENT_ID", "type": "NUMBER(10)", "nullable": false, "default": null, "comment": null }));
            assert_eq!(columns[2]["default"], "0");
            assert_eq!(columns[2]["comment"], "In kilobytes");
            assert_eq!(columns[3]["default"], "\"SIZE_KB\"*2");
            assert_eq!(
                structure["foreign_keys"],
                json!([{
                    "name": scratch.name("CHILD_FK"),
                    "columns": ["PARENT_ID"],
                    "references": { "schema": scratch.schema, "table": scratch.name("PARENT"), "columns": ["ID"] },
                    "on_update": "no action",
                    "on_delete": "cascade",
                }])
            );
            assert_eq!(structure["checks"], json!([{ "name": scratch.name("SIZE_CK"), "expression": "size_kb >= 0" }]));
            let index: Value = structure["indexes"]
                .as_array()
                .expect("indexes")
                .iter()
                .find(|index| index["name"] == scratch.name("CHILD_PARENT"))
                .expect("index")
                .clone();
            assert_eq!(index["columns"], json!(["PARENT_ID", "SIZE_KB DESC"]));
            assert_eq!(index["method"], "btree");
            let triggers: &Value = &structure["triggers"][0];
            assert_eq!(triggers["timing"], "before");
            assert_eq!(triggers["events"], json!(["insert", "update"]));
            assert!(triggers["definition"].as_str().expect("definition").contains("NVL"));
            let ddl: &str = structure["ddl"].as_str().expect("ddl");
            assert!(ddl.contains("CREATE TABLE"), "{}", ddl);
            assert!(ddl.contains(&scratch.name("CHILD_PARENT")), "{}", ddl);
            assert!(ddl.contains("COMMENT ON"), "{}", ddl);
            assert!(structure["size"]["total"].as_i64().is_some());
            assert_eq!(structure["options"]["actions"], json!(["no action", "cascade", "set null"]));

            let parent: Value = scratch.structure(&scratch.name("PARENT")).await;
            assert_eq!(parent["columns"][1]["type"], "VARCHAR2(10 CHAR)");
            assert_eq!(parent["referenced_by"][0]["table"], child);
            let unique: Value = parent["indexes"]
                .as_array()
                .expect("indexes")
                .iter()
                .find(|index| index["unique"] == true && index["primary"] == false)
                .expect("unique index")
                .clone();
            assert_eq!(unique["columns"], json!(["CODE"]));

            let graph: Value = scratch
                .call("graph", json!({ "database": scratch.database, "schema": scratch.schema }))
                .await
                .expect("graph");
            let edge: Value = graph["edges"]
                .as_array()
                .expect("edges")
                .iter()
                .find(|edge| edge["name"] == scratch.name("CHILD_FK"))
                .expect("edge")
                .clone();
            assert_eq!(edge["to"]["table"], scratch.name("PARENT"));
            assert_eq!(edge["nullable"], false);
            assert_eq!(edge["unique"], false);
            assert_eq!(edge["on_delete"], "cascade");
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn alter() {
    with_scratch(
        &[
            "CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY, label VARCHAR2(20), size_kb NUMBER DEFAULT 1)",
            "INSERT INTO $P_ITEMS VALUES (1, 'one', 5)",
            "CREATE INDEX $P_ITEMS_LABEL ON $P_ITEMS (label)",
            "CREATE TABLE $P_OWNERS (id NUMBER(10) PRIMARY KEY)",
        ],
        |scratch| async move {
            let table: String = scratch.name("ITEMS");
            let changes: Value = json!([
                { "op": "add_column", "column": { "name": "OWNER", "type": "NUMBER(10)", "nullable": true, "default": null, "comment": "Who" } },
                { "op": "alter_column", "name": "LABEL", "rename": "TITLE", "type": "VARCHAR2(40)", "nullable": false, "default": "'untitled'", "comment": null },
                { "op": "add_index", "index": { "name": scratch.name("ITEMS_OWNER"), "columns": ["OWNER"], "unique": false, "method": "bitmap", "condition": null } },
                { "op": "add_foreign_key", "foreign_key": { "name": scratch.name("ITEMS_OWNER_FK"), "columns": ["OWNER"], "references": { "schema": null, "table": scratch.name("OWNERS"), "columns": ["ID"] }, "on_update": "no action", "on_delete": "set null" } },
                { "op": "add_check", "check": { "name": scratch.name("ITEMS_SIZE"), "expression": "size_kb > 0" } },
                { "op": "set_comment", "comment": "Things" },
            ]);
            let preview: Value = scratch.alter(&table, true, changes.clone()).await.expect("preview");
            let name: String = format!("\"{}\".\"{}\"", scratch.schema, table);
            assert_eq!(
                preview["statements"][2],
                format!("ALTER TABLE {} RENAME COLUMN \"LABEL\" TO \"TITLE\"", name)
            );
            assert_eq!(
                preview["statements"][3],
                format!("ALTER TABLE {} MODIFY (\"TITLE\" VARCHAR2(40) DEFAULT 'untitled' NOT NULL)", name)
            );
            scratch.alter(&table, false, changes).await.expect("alter");
            let structure: Value = scratch.structure(&table).await;
            assert_eq!(structure["comment"], "Things");
            assert_eq!(structure["columns"][1]["name"], "TITLE");
            assert_eq!(structure["columns"][1]["nullable"], false);
            assert_eq!(structure["columns"][3]["comment"], "Who");
            assert_eq!(structure["foreign_keys"][0]["on_delete"], "set null");
            assert!(structure["indexes"]
                .as_array()
                .expect("indexes")
                .iter()
                .any(|index| index["method"] == "bitmap"));

            let partial: Result<Value, String> = scratch
                .alter(
                    &table,
                    false,
                    json!([
                        { "op": "drop_index", "name": scratch.name("ITEMS_LABEL") },
                        { "op": "add_check", "check": { "name": scratch.name("ITEMS_BAD"), "expression": "size_kb > 100" } },
                    ]),
                )
                .await;
            let err: String = partial.unwrap_err();
            assert!(err.starts_with("Change 2: ORA-02293"), "{}", err);
            assert!(err.ends_with("(change 1 already applied)"), "{}", err);

            let refused: Result<Value, String> = scratch
                .alter(
                    &table,
                    true,
                    json!([{ "op": "add_foreign_key", "foreign_key": { "name": "X", "columns": ["OWNER"], "references": { "schema": null, "table": scratch.name("OWNERS"), "columns": ["ID"] }, "on_update": "cascade", "on_delete": "no action" } }]),
                )
                .await;
            assert_eq!(refused.unwrap_err(), "Change 1: Oracle has no ON UPDATE actions");

            let copy: String = scratch.name("COPY");
            scratch
                .alter(&table, false, json!([{ "op": "copy_table", "name": copy, "data": true }]))
                .await
                .expect("copy");
            let copied: Value = scratch.structure(&copy).await;
            assert_eq!(copied["primary_key"], json!(["ID"]));
            assert_eq!(copied["columns"][1]["default"], "'untitled'");
            assert!(copied["checks"].as_array().expect("checks").len() == 1);
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", copy)), 1);

            let moved: String = scratch.name("MOVED");
            scratch
                .alter(&copy, false, json!([{ "op": "rename_table", "name": moved }]))
                .await
                .expect("rename");
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", moved)), 1);

            let created: String = scratch.name("FRESH");
            scratch
                .alter(
                    &created,
                    false,
                    json!([{ "op": "create_table", "columns": [
                        { "name": "ID", "type": "NUMBER", "nullable": false, "default": "GENERATED BY DEFAULT AS IDENTITY", "comment": null },
                        { "name": "NOTE", "type": "VARCHAR2(10)", "nullable": true, "default": null, "comment": "A note" },
                    ], "primary_key": ["ID"] }]),
                )
                .await
                .expect("create");
            let fresh: Value = scratch.structure(&created).await;
            assert_eq!(fresh["columns"][0]["default"], "GENERATED BY DEFAULT AS IDENTITY");
            scratch
                .alter(&created, false, json!([{ "op": "drop_table" }]))
                .await
                .expect("drop");
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn explain() {
    with_scratch(
        &["CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY, label VARCHAR2(20))"],
        |scratch| async move {
            let table: String = scratch.name("ITEMS");
            let plan: Value = scratch
                .call(
                    "explain",
                    json!({
                        "database": scratch.database,
                        "session": null,
                        "query_id": "plan",
                        "statement": format!("SELECT * FROM {} WHERE id = 1", table),
                        "analyze": false,
                    }),
                )
                .await
                .expect("explain");
            assert_eq!(plan["nodes"][0]["title"], "SELECT STATEMENT");
            let child: &Value = &plan["nodes"][0]["children"][0];
            assert_eq!(child["title"], "TABLE ACCESS BY INDEX ROWID");
            assert!(
                plan["text"]
                    .as_str()
                    .expect("text")
                    .contains("Plan hash value")
            );

            let analyzed: Result<Value, String> = scratch
                .call(
                    "explain",
                    json!({
                        "database": scratch.database,
                        "session": null,
                        "query_id": "analyze",
                        "statement": format!("SELECT * FROM {}", table),
                        "analyze": true,
                    }),
                )
                .await;
            assert!(
                analyzed
                    .unwrap_err()
                    .starts_with("Analyzing needs SELECT on V$SESSION")
            );

            let system: Server = match parse("ORACLE_SYSTEM_URL") {
                Some(system) => system,
                None => return,
            };
            let state: State = State::default();
            let connected: Value = match call(&state, "connect", system.connect_params(false)).await
            {
                Ok(connected) => connected,
                Err(err) if err.starts_with("ORA-01017") => {
                    println!("skipping analyze as SYSTEM: its login was refused");

                    return;
                }
                Err(err) => panic!("SYSTEM connect failed: {}", system.scrub(&err)),
            };
            let analyzed: Value = call(
                &state,
                "explain",
                json!({
                    "database": connected["database"],
                    "session": null,
                    "query_id": "analyze",
                    "statement": format!("SELECT COUNT(*) FROM {}.{}", scratch.schema, table),
                    "analyze": true,
                }),
            )
            .await
            .unwrap_or_else(|err| panic!("analyze failed: {}", system.scrub(&err)));
            assert_eq!(analyzed["nodes"][0]["title"], "SELECT STATEMENT");
            assert!(
                analyzed["nodes"][0]["actual_rows"].as_f64().is_some(),
                "{}",
                analyzed
            );
            assert!(analyzed["text"].as_str().expect("text").contains("A-Rows"));
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn import() {
    with_scratch(
        &["CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY, label VARCHAR2(5), data RAW(4), flag BOOLEAN)"],
        |scratch| async move {
            let table: String = scratch.name("ITEMS");
            let columns: Value = json!(["ID", "LABEL", "DATA", "FLAG"]);
            let imported: Value = scratch
                .import(
                    &table,
                    columns.clone(),
                    json!([["1", "a", "\\x01", "true"], ["2", null, null, null]]),
                    json!({}),
                )
                .await
                .expect("import");
            assert_eq!(imported, json!({ "inserted": 2 }));

            let failed: Result<Value, String> = scratch
                .import(
                    &table,
                    columns.clone(),
                    json!([["3", "b", null, null], ["4", "too long", null, null], ["5", "c", null, null]]),
                    json!({}),
                )
                .await;
            let err: String = failed.unwrap_err();
            assert!(err.starts_with("Row 2: ORA-12899"), "{}", err);
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 2);

            let first: Value = scratch
                .import(&table, columns.clone(), json!([["10", "x", null, null]]), json!({ "transaction": "t1" }))
                .await
                .expect("first");
            assert_eq!(first["inserted"], 1);
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 2);
            scratch
                .import(&table, columns.clone(), json!([["11", "y", null, null]]), json!({ "transaction": "t1", "finish": "commit" }))
                .await
                .expect("commit");
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 4);

            scratch
                .import(&table, columns.clone(), json!([["20", "z", null, null]]), json!({ "transaction": "t2" }))
                .await
                .expect("second");
            scratch
                .import(&table, json!([]), json!([]), json!({ "transaction": "t2", "finish": "rollback" }))
                .await
                .expect("rollback");
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 4);
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only() {
    with_scratch(
        &[
            "CREATE TABLE $P_ITEMS (id NUMBER(10) PRIMARY KEY)",
            "INSERT INTO $P_ITEMS VALUES (1)",
        ],
        |scratch| async move {
            let table: String = scratch.name("ITEMS");
            let (state, connected) = connected(&scratch.server, true).await;
            let run = |statement: String, session: Option<&'static str>| {
                let state: State = Arc::clone(&state);
                let database: Value = connected["database"].clone();
                async move {
                    call(
                        &state,
                        "execute",
                        json!({
                            "database": database,
                            "session": session,
                            "query_id": format!("q{}", random()),
                            "statement": statement,
                            "limit": 10,
                        }),
                    )
                    .await
                }
            };
            let read: Value = run(format!("SELECT COUNT(*) FROM {}", table), None)
                .await
                .expect("read");
            assert_eq!(read["rows"][0][0], "1");
            let write: String = run(format!("INSERT INTO {} VALUES (2)", table), Some(SESSION))
                .await
                .unwrap_err();
            assert!(write.starts_with("ORA-28193"), "{}", write);
            let ddl: String = run(format!("DROP TABLE {}", table), None).await.unwrap_err();
            assert!(ddl.starts_with("ORA-28193"), "{}", ddl);
            let unlock: String = run("ALTER SESSION SET READ_ONLY = FALSE".to_string(), None)
                .await
                .unwrap_err();
            assert_eq!(unlock, "This connection is read-only");
            let sneaky: Result<Value, String> = run(
                "BEGIN EXECUTE IMMEDIATE 'ALTER SESSION SET READ' || '_ONLY = FALSE'; END;".to_string(),
                Some(SESSION),
            )
            .await;
            assert!(sneaky.is_ok(), "{:?}", sneaky);
            let after: String = run(format!("INSERT INTO {} VALUES (3)", table), Some(SESSION))
                .await
                .unwrap_err();
            assert!(after.starts_with("ORA-28193"), "{}", after);
            let applied: Result<Value, String> = call(
                &state,
                "apply",
                json!({
                    "database": connected["database"],
                    "schema": scratch.schema,
                    "object": table,
                    "preview": false,
                    "changes": [{ "op": "delete", "match": { "ID": "1" }, "values": {}, "defaults": [] }],
                }),
            )
            .await;
            assert_eq!(applied.unwrap_err(), "This connection is read-only");
            assert_eq!(scratch.server.count(&format!("SELECT COUNT(*) FROM {}", table)), 1);
        },
    )
    .await;
}
