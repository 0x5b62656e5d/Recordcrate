use drivers::handler::{self, State};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use tiberius::{AuthMethod, Client, Config, EncryptionLevel, QueryItem, QueryStream, Row};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const SETUP: [&str; 8] = [
    "CREATE SCHEMA sales",
    "CREATE TABLE dbo.items (id int PRIMARY KEY, name nvarchar(50))",
    "INSERT INTO dbo.items SELECT TOP 25 ROW_NUMBER() OVER (ORDER BY (SELECT NULL)), \
        CONCAT(N'item ', ROW_NUMBER() OVER (ORDER BY (SELECT NULL))) FROM sys.all_objects",
    "CREATE VIEW dbo.items_view AS SELECT * FROM dbo.items",
    "CREATE TABLE dbo.[weird ]]name] ([odd ]]col] int, [select] nvarchar(10)); \
        INSERT INTO dbo.[weird ]]name] VALUES (2, N'two'), (1, N'one')",
    "CREATE TABLE sales.orders (id int IDENTITY(10,5) PRIMARY KEY, item_id int NOT NULL \
        REFERENCES dbo.items (id), note nvarchar(20) CONSTRAINT orders_note_default DEFAULT N'none', \
        placed datetime2(3) DEFAULT SYSUTCDATETIME()); \
        INSERT INTO sales.orders (item_id) VALUES (1), (2)",
    "CREATE TABLE dbo.types (id int, flag bit, data varbinary(10), note nvarchar(max), \
        label varchar(10), fixed char(3), created datetime2, stamp datetime, small smalldatetime, \
        zoned datetimeoffset(3), day date, moment time(0), uid uniqueidentifier, \
        price decimal(10,2), cash money, big bigint, tiny tinyint, ratio float, half real, \
        doc xml, variant sql_variant, node hierarchyid)",
    "INSERT INTO dbo.types VALUES (1, 1, 0xDEADBEEF, NULL, 'hi', 'abc', '2026-11-10 10:00:12', \
        '2026-11-10 10:00:12.997', '2026-11-10 10:00', '2026-11-10 23:30:12.5 -05:00', '2026-11-10', \
        '10:00:12', 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11', 12.50, 1234.5678, 9007199254740993, 255, \
        1.5, 0.25, '<a>1</a>', CAST(42 AS int), '/1/2/'), \
        (2, 0, 0x, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, \
        NULL, NULL, NULL, NULL, NULL)",
];

type Connection = Client<Compat<TcpStream>>;

struct Server {
    database: String,
    host: String,
    password: String,
    port: u16,
    user: String,
}

fn variable(name: &str) -> Option<String> {
    let value: String = std::env::var(name).ok()?;

    Some(
        value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string(),
    )
}

fn server() -> Option<Server> {
    dotenv::dotenv().ok();
    let host: String = match variable("MSSQL_HOST") {
        Some(host) => host,
        None => {
            println!("skipping: MSSQL_HOST is not set");

            return None;
        }
    };
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1" && host != "[::1]",
        "refusing to test against a local server"
    );

    Some(Server {
        database: variable("MSSQL_DATABASE").unwrap_or_else(|| "master".to_string()),
        host,
        password: variable("MSSQL_PASSWORD").expect("MSSQL_PASSWORD is not set"),
        port: variable("MSSQL_PORT")
            .map(|port| port.parse::<u16>().expect("MSSQL_PORT is not a port"))
            .unwrap_or(1433),
        user: variable("MSSQL_USER").expect("MSSQL_USER is not set"),
    })
}

fn connect_params(server: &Server, database: &str, mode: &str) -> Value {
    json!({
        "engine": "mssql",
        "host": server.host,
        "port": server.port,
        "user": server.user,
        "password": server.password,
        "database": database,
        "path": null,
        "tls": { "mode": mode, "ca_file": null, "cert_file": null, "key_file": null },
    })
}

fn random() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

async fn admin(server: &Server, database: &str) -> Connection {
    let mut config: Config = Config::new();
    config.host(&server.host);
    config.port(server.port);
    config.database(database);
    config.authentication(AuthMethod::sql_server(&server.user, &server.password));
    config.encryption(EncryptionLevel::Required);
    config.trust_cert();
    let tcp: TcpStream = TcpStream::connect(config.get_addr())
        .await
        .expect("admin tcp");
    tcp.set_nodelay(true).expect("nodelay");

    Client::connect(config, tcp.compat_write())
        .await
        .expect("admin connect")
}

async fn batch(client: &mut Connection, sql: &str) -> Result<Vec<Row>, tiberius::error::Error> {
    let mut stream: QueryStream<'_> = client.simple_query(sql).await?;
    let mut rows: Vec<Row> = Vec::new();
    while let Some(item) = stream.next().await {
        if let QueryItem::Row(row) = item? {
            rows.push(row);
        }
    }

    Ok(rows)
}

async fn run(server: &Server, database: &str, batches: &[&str]) {
    let mut client: Connection = admin(server, database).await;
    for sql in batches {
        batch(&mut client, sql)
            .await
            .unwrap_or_else(|err| panic!("setup failed: {}: {}", sql, err));
    }
}

async fn call(state: &State, method: &str, params: Value) -> Result<Value, String> {
    match handler::handle(Arc::clone(state), method.to_string(), Some(params)).await {
        Some(Ok(value)) => Ok(value),
        Some(Err(err)) => Err(err.to_string()),
        None => panic!("unknown method {}", method),
    }
}

async fn connected(server: &Server, database: &str) -> State {
    let state: State = State::default();
    call(
        &state,
        "connect",
        connect_params(server, database, "require"),
    )
    .await
    .expect("connect");

    state
}

async fn create_database(server: &Server, name: &str) {
    let mut client: Connection = admin(server, "master").await;
    batch(&mut client, &format!("CREATE DATABASE [{}]", name))
        .await
        .expect("create scratch database");
}

async fn drop_database(server: &Server, name: &str) {
    let mut client: Connection = admin(server, "master").await;
    let sql: String = format!(
        "IF DB_ID(N'{name}') IS NOT NULL BEGIN \
            ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
            DROP DATABASE [{name}]; END"
    );
    batch(&mut client, &sql)
        .await
        .expect("drop scratch database");
}

async fn with_scratch<F, Fut>(server: Server, batches: &[&str], body: F)
where
    F: FnOnce(Arc<Server>, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let name: String = format!("recordcrate_test_{}", random());
    create_database(&server, &name).await;
    let server: Arc<Server> = Arc::new(server);
    let setup = {
        let server: Arc<Server> = Arc::clone(&server);
        let name: String = name.clone();
        let batches: Vec<String> = batches.iter().map(|sql| sql.to_string()).collect();
        tokio::spawn(async move {
            let batches: Vec<&str> = batches.iter().map(String::as_str).collect();
            run(&server, &name, &batches).await;
        })
        .await
    };
    let outcome = match setup {
        Ok(()) => tokio::spawn(body(Arc::clone(&server), name.clone())).await,
        Err(err) => Err(err),
    };

    drop_database(&server, &name).await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

fn browse(database: &str, schema: &str, object: &str, extra: Value) -> Value {
    let mut params: Value = json!({
        "database": database,
        "schema": schema,
        "object": object,
        "sort": [],
        "filter": null,
        "limit": 50,
        "page": null,
    });
    for (key, value) in extra.as_object().expect("object") {
        params[key] = value.clone();
    }

    params
}

fn described(page: &Value, name: &str) -> Value {
    page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .find(|column| column["name"] == name)
        .expect("column exists")
        .clone()
}

fn column(page: &Value, row: usize, name: &str) -> Value {
    let index: usize = page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .position(|column| column["name"] == name)
        .expect("column exists");

    page["rows"][row][index].clone()
}

#[tokio::test]
async fn catalog_and_browse() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &SETUP, |server, db| async move {
        let state: State = State::default();
        let result: Value = call(&state, "connect", connect_params(&server, &db, "require"))
            .await
            .expect("connect");
        assert!(
            result["server"]
                .as_str()
                .unwrap()
                .starts_with("SQL Server 1"),
            "{}",
            result["server"]
        );
        println!("server: {}", result["server"]);
        assert_eq!(result["database"], db.as_str());

        let databases: Value = call(&state, "databases", json!({})).await.unwrap();
        let databases: &Vec<Value> = databases.as_array().unwrap();
        assert!(databases.contains(&json!({ "name": db })));
        assert!(databases.contains(&json!({ "name": "master" })));
        for system in ["tempdb", "model", "msdb"] {
            assert!(!databases.contains(&json!({ "name": system })));
        }

        let schemas: Value = call(&state, "schemas", json!({ "database": db }))
            .await
            .unwrap();
        assert_eq!(schemas, json!([{ "name": "dbo" }, { "name": "sales" }]));

        let objects: Value = call(
            &state,
            "objects",
            json!({ "database": db, "schema": "dbo" }),
        )
        .await
        .unwrap();
        assert_eq!(
            objects,
            json!([
                { "name": "items", "kind": "table" },
                { "name": "items_view", "kind": "view" },
                { "name": "types", "kind": "table" },
                { "name": "weird ]name", "kind": "table" },
            ])
        );

        let ascending: Value =
            json!({ "sort": [{ "column": "id", "descending": false }], "limit": 10 });
        let first: Value = call(
            &state,
            "browse",
            browse(&db, "dbo", "items", ascending.clone()),
        )
        .await
        .unwrap();
        assert_eq!(first["rows"].as_array().unwrap().len(), 10);
        assert_eq!(first["rows"][0], json!(["1", "item 1"]));
        assert_eq!(first["next_page"], "10");
        assert_eq!(first["total"], json!({ "count": 25, "exact": true }));
        assert_eq!(
            first["columns"][0],
            json!({
                "name": "id",
                "type": "int",
                "kind": "integer",
                "nullable": false,
                "default": null,
                "values": null,
                "references": null,
            })
        );
        assert_eq!(first["columns"][1]["type"], "nvarchar(50)");
        assert_eq!(first["primary_key"], json!(["id"]));

        let mut extra: Value = ascending.clone();
        extra["page"] = json!("20");
        let last: Value = call(&state, "browse", browse(&db, "dbo", "items", extra))
            .await
            .unwrap();
        assert_eq!(last["rows"].as_array().unwrap().len(), 5);
        assert_eq!(last["rows"][4][0], "25");
        assert_eq!(last["next_page"], Value::Null);

        let unsorted: Value = call(&state, "browse", browse(&db, "dbo", "items", json!({})))
            .await
            .unwrap();
        assert_eq!(unsorted["rows"][0][0], "1");
        assert_eq!(unsorted["rows"][24][0], "25");

        let descending: Value = call(
            &state,
            "browse",
            browse(
                &db,
                "dbo",
                "items",
                json!({ "sort": [{ "column": "id", "descending": true }] }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(descending["rows"][0][0], "25");

        let err: String = call(
            &state,
            "browse",
            browse(
                &db,
                "dbo",
                "items",
                json!({ "sort": [{ "column": "id; DROP TABLE items", "descending": false }] }),
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Unknown sort column: id; DROP TABLE items");

        let err: String = call(&state, "browse", browse(&db, "dbo", "missing", json!({})))
            .await
            .unwrap_err();
        assert_eq!(err, "No such table: dbo.missing");

        let err: String = call(
            &state,
            "browse",
            browse(&db, "dbo", "items", json!({ "page": "x" })),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Invalid page: x");

        let view: Value = call(
            &state,
            "browse",
            browse(&db, "dbo", "items_view", json!({ "limit": 5 })),
        )
        .await
        .unwrap();
        assert_eq!(view["rows"].as_array().unwrap().len(), 5);
        assert_eq!(view["total"], Value::Null);
        assert_eq!(view["primary_key"], json!([]));

        let weird: Value = call(
            &state,
            "browse",
            browse(&db, "dbo", "weird ]name", json!({})),
        )
        .await
        .unwrap();
        assert_eq!(weird["rows"].as_array().unwrap().len(), 2);
        let sorted: Value = call(
            &state,
            "browse",
            browse(
                &db,
                "dbo",
                "weird ]name",
                json!({ "sort": [{ "column": "odd ]col", "descending": false }] }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(sorted["rows"], json!([["1", "one"], ["2", "two"]]));
        assert_eq!(sorted["columns"][1]["name"], "select");

        let types: Value = call(
            &state,
            "browse",
            browse(
                &db,
                "dbo",
                "types",
                json!({ "sort": [{ "column": "id", "descending": false }] }),
            ),
        )
        .await
        .unwrap();
        let expected: [(&str, &str, &str, Value, Value); 21] = [
            ("flag", "bit", "boolean", json!("true"), json!("false")),
            (
                "data",
                "varbinary(10)",
                "bytes",
                json!("\\xdeadbeef"),
                json!("\\x"),
            ),
            ("note", "nvarchar(max)", "text", Value::Null, Value::Null),
            ("label", "varchar(10)", "text", json!("hi"), Value::Null),
            ("fixed", "char(3)", "text", json!("abc"), Value::Null),
            (
                "created",
                "datetime2(7)",
                "timestamp",
                json!("2026-11-10 10:00:12.0000000"),
                Value::Null,
            ),
            (
                "stamp",
                "datetime",
                "timestamp",
                json!("2026-11-10 10:00:12.997"),
                Value::Null,
            ),
            (
                "small",
                "smalldatetime",
                "timestamp",
                json!("2026-11-10 10:00:00"),
                Value::Null,
            ),
            (
                "zoned",
                "datetimeoffset(3)",
                "timestamp",
                json!("2026-11-10 23:30:12.500 -05:00"),
                Value::Null,
            ),
            ("day", "date", "date", json!("2026-11-10"), Value::Null),
            ("moment", "time(0)", "time", json!("10:00:12"), Value::Null),
            (
                "uid",
                "uniqueidentifier",
                "uuid",
                json!("A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11"),
                Value::Null,
            ),
            (
                "price",
                "decimal(10,2)",
                "decimal",
                json!("12.50"),
                Value::Null,
            ),
            ("cash", "money", "decimal", json!("1234.5678"), Value::Null),
            (
                "big",
                "bigint",
                "integer",
                json!("9007199254740993"),
                Value::Null,
            ),
            ("tiny", "tinyint", "integer", json!("255"), Value::Null),
            ("ratio", "float", "float", json!("1.5"), Value::Null),
            ("half", "real", "float", json!("0.25"), Value::Null),
            ("doc", "xml", "text", json!("<a>1</a>"), Value::Null),
            ("variant", "sql_variant", "other", json!("42"), Value::Null),
            ("node", "hierarchyid", "other", json!("/1/2/"), Value::Null),
        ];
        for (name, r#type, kind, first, second) in expected {
            let described: Value = described(&types, name);
            assert_eq!(described["type"], r#type, "type of {}", name);
            assert_eq!(described["kind"], kind, "kind of {}", name);
            assert_eq!(column(&types, 0, name), first, "row 1 {}", name);
            assert_eq!(column(&types, 1, name), second, "row 2 {}", name);
        }
        assert_eq!(types["primary_key"], json!([]));
        assert_eq!(types["total"], json!({ "count": 2, "exact": true }));
    })
    .await;
}

#[tokio::test]
async fn switches_database() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let batches: [&str; 1] =
        ["CREATE TABLE notes (body nvarchar(20)); INSERT INTO notes VALUES (N'elsewhere')"];
    with_scratch(server, &batches, |server, db| async move {
        let state: State = connected(&server, &server.database).await;
        let objects: Value = call(
            &state,
            "objects",
            json!({ "database": db, "schema": "dbo" }),
        )
        .await
        .unwrap();
        assert_eq!(objects, json!([{ "name": "notes", "kind": "table" }]));

        let page: Value = call(&state, "browse", browse(&db, "dbo", "notes", json!({})))
            .await
            .unwrap();
        assert_eq!(page["rows"], json!([["elsewhere"]]));

        let home: Value = call(
            &state,
            "objects",
            json!({ "database": server.database, "schema": "dbo" }),
        )
        .await
        .unwrap();
        assert!(
            !home
                .as_array()
                .unwrap()
                .contains(&json!({ "name": "notes", "kind": "table" }))
        );
    })
    .await;
}

#[tokio::test]
async fn browse_metadata() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &SETUP, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let orders: Value = call(&state, "browse", browse(&db, "sales", "orders", json!({})))
            .await
            .unwrap();
        assert_eq!(orders["primary_key"], json!(["id"]));
        assert_eq!(orders["rows"][0][0], "10");
        assert_eq!(orders["rows"][1][0], "15");
        assert_eq!(
            described(&orders, "id"),
            json!({
                "name": "id",
                "type": "int",
                "kind": "integer",
                "nullable": false,
                "default": "IDENTITY(10,5)",
                "values": null,
                "references": null,
            })
        );
        assert_eq!(
            described(&orders, "item_id")["references"],
            json!({ "schema": "dbo", "table": "items", "column": "id" })
        );
        assert_eq!(described(&orders, "note")["default"], "N'none'");
        assert_eq!(described(&orders, "note")["nullable"], true);
        assert_eq!(described(&orders, "placed")["default"], "sysutcdatetime()");
        assert_eq!(described(&orders, "placed")["type"], "datetime2(3)");
    })
    .await;
}

#[tokio::test]
async fn browse_filters() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &SETUP, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let filtered = |filter: &str| {
            browse(
                &db,
                "dbo",
                "items",
                json!({ "filter": filter, "sort": [{ "column": "id", "descending": false }] }),
            )
        };

        let page: Value = call(&state, "browse", filtered("id > 20 AND name LIKE N'item%'"))
            .await
            .unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 5);
        assert_eq!(page["rows"][0][0], "21");
        assert_eq!(page["total"], json!({ "count": 5, "exact": true }));

        let commented: Value = call(&state, "browse", filtered("id <= 3 -- the first few"))
            .await
            .unwrap();
        assert_eq!(commented["total"], json!({ "count": 3, "exact": true }));

        let quoted: Value = call(
            &state,
            "browse",
            filtered("name <> N'semi;colon' AND [name] <> N'GO' /* ; */ AND (id < 3)"),
        )
        .await
        .unwrap();
        assert_eq!(quoted["total"], json!({ "count": 2, "exact": true }));

        let err: String = call(&state, "browse", filtered("nope > 1"))
            .await
            .unwrap_err();
        assert_eq!(err, "Invalid column name 'nope'. (error 207)");

        for filter in [
            "1=1; DROP TABLE items",
            "1=1;DROP TABLE dbo.items",
            "1=1\nGO\nDROP TABLE items",
        ] {
            let err: String = call(&state, "browse", filtered(filter)).await.unwrap_err();
            assert_eq!(
                err, "Filters can't contain more than one statement",
                "{}",
                filter
            );
        }
        for filter in [
            "1=1) DELETE FROM dbo.items WHERE (1=1",
            "1=1) SELECT TOP 0 * FROM dbo.items WHERE (1=1",
        ] {
            let err: String = call(&state, "browse", filtered(filter)).await.unwrap_err();
            assert_eq!(
                err, "Filters can't close parentheses they didn't open",
                "{}",
                filter
            );
        }

        let survived: Value = call(&state, "browse", browse(&db, "dbo", "items", json!({})))
            .await
            .unwrap();
        assert_eq!(survived["total"], json!({ "count": 25, "exact": true }));
    })
    .await;
}

#[tokio::test]
async fn tls_modes() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let state: State = State::default();
    for mode in ["disable", "prefer", "require"] {
        let result: Value = call(
            &state,
            "connect",
            connect_params(&server, &server.database, mode),
        )
        .await
        .unwrap_or_else(|err| panic!("{} failed: {}", mode, err));
        assert!(result["server"].as_str().unwrap().starts_with("SQL Server"));
        let encrypted: Value = call(
            &state,
            "execute",
            json!({
                "database": server.database,
                "session": null,
                "query_id": random(),
                "statement": "SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID",
                "limit": 1,
            }),
        )
        .await
        .unwrap();
        let expected: &str = if mode == "disable" { "FALSE" } else { "TRUE" };
        assert_eq!(encrypted["rows"][0][0], expected, "{}", mode);
        println!("{}: connected, encrypt_option {}", mode, expected);
    }

    for mode in ["verify-ca", "verify-full"] {
        let verified: Result<Value, String> = call(
            &state,
            "connect",
            connect_params(&server, &server.database, mode),
        )
        .await;
        println!(
            "{}: {:?}",
            mode,
            verified.as_ref().map(|result| result["server"].clone())
        );
        if let Err(err) = verified {
            assert!(err.contains("certificate"), "{}", err);
            assert!(!err.contains("To connect anyway"), "{}", err);
        }
    }
}

#[tokio::test]
async fn bad_password() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let mut params: Value = connect_params(&server, &server.database, "require");
    params["password"] = json!("definitely wrong");
    let err: String = call(&State::default(), "connect", params)
        .await
        .unwrap_err();
    assert!(err.starts_with("Login failed for user"), "{}", err);
    assert!(err.contains("(error 18456)"), "{}", err);
}

async fn execute(
    state: &State,
    database: &str,
    session: Option<&str>,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": database,
            "session": session,
            "query_id": random(),
            "statement": statement,
            "limit": limit,
        }),
    )
    .await
}

#[tokio::test]
async fn execute_statements() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &SETUP, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let select: Value = execute(
            &state,
            &db,
            Some("a"),
            "SELECT i.id, i.name, CAST(CASE WHEN i.id > 1 THEN 1 ELSE 0 END AS bit) AS later, \
             t.label, t.price, t.cash, t.created, t.zoned, t.data, t.uid, t.doc \
             FROM dbo.items i JOIN dbo.types t ON t.id = i.id ORDER BY i.id",
            100,
        )
        .await
        .unwrap();
        assert_eq!(
            select["columns"],
            json!([
                { "name": "id", "type": "int", "kind": "integer" },
                { "name": "name", "type": "nvarchar", "kind": "text" },
                { "name": "later", "type": "bit", "kind": "boolean" },
                { "name": "label", "type": "varchar", "kind": "text" },
                { "name": "price", "type": "decimal", "kind": "decimal" },
                { "name": "cash", "type": "money", "kind": "decimal" },
                { "name": "created", "type": "datetime2", "kind": "timestamp" },
                { "name": "zoned", "type": "datetimeoffset", "kind": "timestamp" },
                { "name": "data", "type": "varbinary", "kind": "bytes" },
                { "name": "uid", "type": "uniqueidentifier", "kind": "uuid" },
                { "name": "doc", "type": "xml", "kind": "text" },
            ])
        );
        assert_eq!(
            select["rows"],
            json!([
                [
                    "1",
                    "item 1",
                    "false",
                    "hi",
                    "12.50",
                    "1234.5678",
                    "2026-11-10 10:00:12.0000000",
                    "2026-11-10 23:30:12.500 -05:00",
                    "\\xdeadbeef",
                    "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11",
                    "<a>1</a>"
                ],
                ["2", "item 2", "true", null, null, null, null, null, "\\x", null, null],
            ])
        );
        assert_eq!(select["affected"], Value::Null);
        assert_eq!(select["truncated"], false);

        let shared: Value = execute(&state, &db, None, "SELECT CAST(1 AS bit) AS yes", 10)
            .await
            .unwrap();
        assert_eq!(shared["rows"], json!([["true"]]));

        let created: Value = execute(
            &state,
            &db,
            Some("a"),
            "CREATE TABLE dbo.scratch (id int, note nvarchar(10))",
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            created,
            json!({ "columns": [], "rows": [], "affected": null, "truncated": false })
        );

        let cases: [(&str, Value); 4] = [
            (
                "INSERT INTO dbo.scratch SELECT id, N'n' FROM dbo.items WHERE id <= 5",
                json!(5),
            ),
            ("UPDATE dbo.scratch SET note = N'm' WHERE id > 3", json!(2)),
            ("-- tidy up\nDELETE FROM dbo.scratch WHERE id = 1", json!(1)),
            ("UPDATE dbo.scratch SET id = 0 WHERE 1 = 0", json!(0)),
        ];
        for (statement, affected) in cases {
            let result: Value = execute(&state, &db, Some("a"), statement, 10)
                .await
                .unwrap();
            assert_eq!(result["affected"], affected, "{}", statement);
            assert_eq!(result["columns"], json!([]), "{}", statement);
        }

        let output: Value = execute(
            &state,
            &db,
            Some("a"),
            "DELETE FROM dbo.scratch OUTPUT deleted.id WHERE id = 2",
            10,
        )
        .await
        .unwrap();
        assert_eq!(output["rows"], json!([["2"]]));
        assert_eq!(output["affected"], Value::Null);

        let several: Value = execute(
            &state,
            &db,
            Some("a"),
            "SELECT 1 AS one; UPDATE dbo.scratch SET note = N'x'; SELECT id FROM dbo.scratch ORDER BY id",
            10,
        )
        .await
        .unwrap();
        assert_eq!(several["columns"][0]["name"], "id");
        assert_eq!(several["rows"], json!([["3"], ["4"], ["5"]]));

        let printed: Value = execute(&state, &db, Some("a"), "PRINT 'hello'", 10)
            .await
            .unwrap();
        assert_eq!(printed["columns"], json!([]));
        assert_eq!(printed["affected"], Value::Null);

        let err: String = execute(&state, &db, Some("a"), "SELECT * FORM dbo.items", 10)
            .await
            .unwrap_err();
        assert_eq!(err, "Incorrect syntax near 'FORM'. (error 102)");

        let err: String = execute(
            &state,
            &db,
            Some("a"),
            "SELECT 1 AS fine\nSELECT nope FROM dbo.items",
            10,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Invalid column name 'nope'. (error 207, line 2)");

        let after: Value = execute(&state, &db, Some("a"), "SELECT 2 AS two", 10)
            .await
            .unwrap();
        assert_eq!(after["rows"], json!([["2"]]));
    })
    .await;
}

#[tokio::test]
async fn execute_truncates() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;
    let big: &str = "SELECT a.object_id AS g, REPLICATE('x', 100) AS pad \
        FROM sys.all_objects a CROSS JOIN sys.all_objects b CROSS JOIN sys.all_objects c";
    for session in [Some("a"), None] {
        let started: std::time::Instant = std::time::Instant::now();
        let result: Value = execute(&state, db, session, big, 10).await.unwrap();
        assert!(
            started.elapsed().as_secs() < 10,
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(result["rows"].as_array().unwrap().len(), 10);
        assert_eq!(result["truncated"], true);

        let next: Value = execute(&state, db, session, "SELECT 1 AS one", 10)
            .await
            .unwrap();
        assert_eq!(next["rows"], json!([["1"]]));
        assert_eq!(next["truncated"], false);
    }

    execute(&state, db, Some("s"), "CREATE TABLE #survivor (id int)", 10)
        .await
        .unwrap();
    let drained: Value = execute(
        &state,
        db,
        Some("s"),
        "SELECT TOP 50000 a.object_id FROM sys.all_objects a CROSS JOIN sys.all_objects b",
        5,
    )
    .await
    .unwrap();
    assert_eq!(drained["truncated"], true);
    let survivor: Value = execute(&state, db, Some("s"), "SELECT COUNT(*) FROM #survivor", 10)
        .await
        .unwrap();
    assert_eq!(survivor["rows"], json!([["0"]]));

    let exact: Value = execute(
        &state,
        db,
        Some("a"),
        "SELECT TOP 3 object_id FROM sys.all_objects",
        3,
    )
    .await
    .unwrap();
    assert_eq!(exact["rows"].as_array().unwrap().len(), 3);
    assert_eq!(exact["truncated"], false);

    execute(&state, db, Some("t"), "BEGIN TRANSACTION", 10)
        .await
        .unwrap();
    execute(&state, db, Some("t"), "CREATE TABLE #kept (id int)", 10)
        .await
        .unwrap();
    let result: Value = execute(
        &state,
        db,
        Some("t"),
        "SELECT TOP 200000 a.object_id AS g FROM sys.all_objects a CROSS JOIN sys.all_objects b",
        5,
    )
    .await
    .unwrap();
    assert_eq!(result["truncated"], true);
    let kept: Value = execute(
        &state,
        db,
        Some("t"),
        "SELECT COUNT(*) AS n, @@TRANCOUNT AS open_transactions FROM #kept",
        10,
    )
    .await
    .unwrap();
    assert_eq!(kept["rows"], json!([["0", "1"]]));
    execute(&state, db, Some("t"), "ROLLBACK", 10)
        .await
        .unwrap();
}

#[tokio::test]
async fn execute_sessions() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &SETUP, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let count: &str = "SELECT COUNT(*) FROM dbo.items WITH (READPAST) WHERE id = 100";

        execute(&state, &db, Some("a"), "BEGIN TRANSACTION", 10)
            .await
            .unwrap();
        let inserted: Value = execute(
            &state,
            &db,
            Some("a"),
            "INSERT INTO dbo.items VALUES (100, N'pending')",
            10,
        )
        .await
        .unwrap();
        assert_eq!(inserted["affected"], 1);

        let inside: Value = execute(&state, &db, Some("a"), count, 10).await.unwrap();
        assert_eq!(inside["rows"], json!([["1"]]));
        let outside: Value = execute(&state, &db, Some("b"), count, 10).await.unwrap();
        assert_eq!(outside["rows"], json!([["0"]]));
        let shared: Value = execute(&state, &db, None, count, 10).await.unwrap();
        assert_eq!(shared["rows"], json!([["0"]]));

        execute(&state, &db, Some("a"), "CREATE TABLE #temp (id int)", 10)
            .await
            .unwrap();
        let temp: Value = execute(&state, &db, Some("a"), "SELECT COUNT(*) FROM #temp", 10)
            .await
            .unwrap();
        assert_eq!(temp["rows"], json!([["0"]]));

        let ended: Value = call(&state, "end_session", json!({ "session": "a" }))
            .await
            .unwrap();
        assert_eq!(ended, json!({}));

        let after: Value = execute(&state, &db, Some("a"), count, 10).await.unwrap();
        assert_eq!(after["rows"], json!([["0"]]));
        let err: String = execute(&state, &db, Some("a"), "SELECT COUNT(*) FROM #temp", 10)
            .await
            .unwrap_err();
        assert_eq!(err, "Invalid object name '#temp'. (error 208)");
    })
    .await;
}

#[tokio::test]
async fn execute_cancel() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let state: State = connected(&server, &server.database).await;
    execute(
        &state,
        &server.database,
        Some("slow"),
        "CREATE TABLE #kept (id int)",
        10,
    )
    .await
    .unwrap();
    for (session, statement) in [
        ("slow", "WAITFOR DELAY '00:00:30'"),
        ("slow", "BEGIN TRANSACTION; WAITFOR DELAY '00:00:30'"),
        (
            "rows",
            "SELECT 1 AS one; WAITFOR DELAY '00:00:30'; SELECT 2 AS two",
        ),
    ] {
        let database: String = server.database.clone();
        let query_id: String = random();
        let running = tokio::spawn({
            let state: State = Arc::clone(&state);
            let query_id: String = query_id.clone();
            async move {
                call(
                    &state,
                    "execute",
                    json!({
                        "database": database,
                        "session": session,
                        "query_id": query_id,
                        "statement": statement,
                        "limit": 10,
                    }),
                )
                .await
            }
        });

        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let started: std::time::Instant = std::time::Instant::now();
        let cancelled: Value = call(&state, "cancel", json!({ "query_id": query_id }))
            .await
            .unwrap();
        assert_eq!(cancelled, json!({}));
        let err: String = running.await.unwrap().unwrap_err();
        assert_eq!(err, "Query cancelled");
        assert!(
            started.elapsed().as_secs() < 3,
            "took {:?}",
            started.elapsed()
        );

        let next: Value = execute(
            &state,
            &server.database,
            Some(session),
            "SELECT 1 AS one",
            10,
        )
        .await
        .unwrap();
        assert_eq!(next["rows"], json!([["1"]]));

        let unknown: Value = call(&state, "cancel", json!({ "query_id": query_id }))
            .await
            .unwrap();
        assert_eq!(unknown, json!({}));
    }

    let reset: Value = execute(
        &state,
        &server.database,
        Some("slow"),
        "SELECT OBJECT_ID(N'tempdb..#kept') AS kept, @@TRANCOUNT AS open_transactions",
        10,
    )
    .await
    .unwrap();
    assert_eq!(reset["rows"], json!([[null, "0"]]));
}

#[tokio::test]
async fn read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &SETUP, |server, db| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &db, "require");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");

        let read: Value = execute(&state, &db, Some("a"), "SELECT COUNT(*) FROM dbo.items", 10)
            .await
            .unwrap();
        assert_eq!(read["rows"], json!([["25"]]));

        let deleted: Value = execute(&state, &db, Some("a"), "DELETE FROM dbo.types", 10)
            .await
            .unwrap();
        assert_eq!(deleted["affected"], 2);
        execute(&state, &db, None, "DROP TABLE dbo.[weird ]]name]", 10)
            .await
            .unwrap();

        for statement in [
            "DELETE FROM dbo.items; COMMIT",
            "commit transaction",
            "ROLLBACK; DELETE FROM dbo.items",
        ] {
            let err: String = execute(&state, &db, Some("a"), statement, 10)
                .await
                .unwrap_err();
            assert_eq!(err, "Read-only SQL Server connections can't commit or roll back");
        }

        let err: String = execute(
            &state,
            &db,
            Some("a"),
            "EXEC (N'COMM' + N'IT'); DELETE FROM dbo.types WHERE id = 1",
            10,
        )
        .await
        .unwrap_err();
        assert!(
            err.ends_with(
                "The statement ended the read-only transaction, so its changes may have been committed"
            ),
            "{}",
            err
        );

        let mut admin: Connection = admin(&server, &db).await;
        let rows: Vec<Row> = batch(
            &mut admin,
            "SELECT (SELECT COUNT(*) FROM dbo.types), OBJECT_ID(N'dbo.[weird ]]name]')",
        )
        .await
        .unwrap();
        let remaining: i32 = rows[0].get(0).unwrap();
        assert_eq!(remaining, 1);
        assert!(rows[0].get::<i32, usize>(1).is_some());
    })
    .await;
}

const EDITS: [&str; 2] = [
    "CREATE TABLE dbo.edits (id int PRIMARY KEY, name nvarchar(20) NOT NULL, note nvarchar(max), \
        flag bit, data varbinary(max), label varchar(3), uid uniqueidentifier, price decimal(10,2), \
        created datetime2 NOT NULL CONSTRAINT edits_created DEFAULT SYSUTCDATETIME(), \
        mood nvarchar(10) CONSTRAINT edits_mood DEFAULT N'calm'); \
        INSERT INTO dbo.edits (id, name, note) VALUES (1, N'one', N'first'), (2, N'two', NULL), \
        (3, N'three', N'x')",
    "CREATE TABLE dbo.logs (msg nvarchar(10), doc xml, n int, ratio float, stamp datetime); \
        INSERT INTO dbo.logs VALUES (N'a', N'<x>1</x>', 1, 0.1, '2026-11-10 10:00:12.997'), \
        (N'dup', NULL, 2, NULL, NULL), (N'dup', NULL, 2, NULL, NULL); \
        CREATE TABLE dbo.counted (id int IDENTITY(1,1) PRIMARY KEY, name nvarchar(10)); \
        CREATE TABLE dbo.audit (id int IDENTITY(1,1), note nvarchar(20))",
];

const AUDIT_TRIGGER: &str = "CREATE TRIGGER dbo.edits_audit ON dbo.edits AFTER UPDATE AS \
    INSERT INTO dbo.audit (note) SELECT N'touched' FROM inserted CROSS JOIN sys.objects";

async fn apply(
    state: &State,
    database: &str,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "apply",
        json!({
            "database": database,
            "schema": "dbo",
            "object": object,
            "preview": preview,
            "changes": changes,
        }),
    )
    .await
}

async fn rows(state: &State, database: &str, object: &str, sort: &str) -> Value {
    call(
        state,
        "browse",
        browse(
            database,
            "dbo",
            object,
            json!({ "sort": [{ "column": sort, "descending": false }] }),
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn apply_changes() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &EDITS, |server, db| async move {
        run(&server, &db, &[AUDIT_TRIGGER]).await;
        let state: State = connected(&server, &db).await;

        let applied: Value = apply(
            &state,
            &db,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "uno", "note": null }, "defaults": [] },
                { "op": "insert", "match": null, "values": { "id": "4", "name": "four" }, "defaults": ["created", "mood"] },
                { "op": "delete", "match": { "id": "3" }, "values": {}, "defaults": [] },
                { "op": "update", "match": { "id": "2", "note": null }, "values": { "note": "was null" }, "defaults": [] },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 4);
        assert_eq!(applied["statements"].as_array().unwrap().len(), 4);

        let page: Value = rows(&state, &db, "edits", "id").await;
        assert_eq!(page["total"]["count"], 3);
        assert_eq!(column(&page, 0, "name"), "uno");
        assert_eq!(column(&page, 0, "note"), Value::Null);
        assert_eq!(column(&page, 1, "note"), "was null");
        assert_eq!(column(&page, 2, "id"), "4");
        assert_eq!(column(&page, 2, "mood"), "calm");
        assert!(column(&page, 2, "created").is_string());

        let applied: Value = apply(
            &state,
            &db,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "data": "\\xdeadbeef", "flag": "true", "uid": "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", "price": "12.5" } },
                { "op": "update", "match": { "id": "2" }, "values": { "data": "\\x", "flag": "false" }, "defaults": ["mood"] },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 2);
        let page: Value = rows(&state, &db, "edits", "id").await;
        assert_eq!(column(&page, 0, "data"), "\\xdeadbeef");
        assert_eq!(column(&page, 0, "flag"), "true");
        assert_eq!(column(&page, 0, "uid"), "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11");
        assert_eq!(column(&page, 0, "price"), "12.50");
        assert_eq!(column(&page, 1, "data"), "\\x");
        assert_eq!(column(&page, 1, "flag"), "false");

        let matched: Value = apply(
            &state,
            &db,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "flag": "1" } },
                { "op": "update", "match": { "uid": "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11", "data": "\\xdeadbeef", "price": "12.50", "id": "1" }, "values": { "flag": "0" } },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(matched["affected"], 2);

        let logs: Value = rows(&state, &db, "logs", "msg").await;
        assert_eq!(logs["rows"][0], json!(["a", "<x>1</x>", "1", "0.1", "2026-11-10 10:00:12.997"]));
        let applied: Value = apply(
            &state,
            &db,
            "logs",
            json!([
                { "op": "update", "match": { "msg": "a", "doc": "<x>1</x>", "n": "1", "ratio": "0.1", "stamp": "2026-11-10 10:00:12.997" }, "values": { "n": "10" } },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(applied["affected"], 1);

        let err: String = apply(
            &state,
            &db,
            "logs",
            json!([
                { "op": "update", "match": { "msg": "a", "doc": "<x>1</x>", "n": "10", "ratio": "0.1", "stamp": "2026-11-10 10:00:12.997" }, "values": { "n": "99" } },
                { "op": "delete", "match": { "msg": "dup", "doc": null, "n": "2", "ratio": null, "stamp": null } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 2 matched 2 rows");
        let page: Value = rows(&state, &db, "logs", "msg").await;
        assert_eq!(page["rows"][0][2], "10");
        assert_eq!(page["total"]["count"], 3);

        let inserted: Value = apply(
            &state,
            &db,
            "counted",
            json!([
                { "op": "insert", "values": { "name": "a" }, "defaults": ["id"] },
                { "op": "insert", "values": {}, "defaults": ["id", "name"] },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(inserted["affected"], 2);
        assert_eq!(
            inserted["statements"],
            json!([
                "INSERT INTO [dbo].[counted] ([name]) VALUES (N'a')",
                "INSERT INTO [dbo].[counted] DEFAULT VALUES",
            ])
        );
        let page: Value = rows(&state, &db, "counted", "id").await;
        assert_eq!(page["rows"], json!([["1", "a"], ["2", null]]));

        let err: String = apply(
            &state,
            &db,
            "edits",
            json!([{ "op": "update", "match": { "id": "99" }, "values": { "name": "x" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1 matched 0 rows");

        let err: String = apply(
            &state,
            &db,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "kept?" } },
                { "op": "update", "match": { "id": "2" }, "values": { "nope": "x" } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 2: Unknown column: nope");

        let err: String = apply(
            &state,
            &db,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "kept?" } },
                { "op": "insert", "values": { "id": "2", "name": "again" } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.starts_with("Change 2: Violation of PRIMARY KEY constraint"),
            "{}",
            err
        );
        assert!(err.ends_with("(error 2627)"), "{}", err);

        let err: String = apply(
            &state,
            &db,
            "edits",
            json!([{ "op": "update", "match": { "id": "1" }, "values": { "label": "toolong" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Change 1: String or binary data would be truncated"), "{}", err);

        let err: String = apply(
            &state,
            &db,
            "edits",
            json!([{ "op": "update", "match": { "id": "1" }, "values": { "flag": "maybe" } }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1: Invalid boolean for flag: maybe");
        let page: Value = rows(&state, &db, "edits", "id").await;
        assert_eq!(column(&page, 0, "name"), "uno");

        let preview: Value = apply(
            &state,
            &db,
            "edits",
            json!([
                { "op": "update", "match": { "id": "1" }, "values": { "name": "it's", "note": null, "flag": "true" } },
                { "op": "insert", "values": { "id": "5", "name": "five", "data": "\\x00ff", "created": "2026-11-10 10:00:00" }, "defaults": ["mood"] },
                { "op": "delete", "match": { "id": "2" } },
            ]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            preview,
            json!({
                "affected": null,
                "statements": [
                    "UPDATE [dbo].[edits] SET [name] = N'it''s', [note] = NULL, [flag] = 1 WHERE [id] = 1",
                    "INSERT INTO [dbo].[edits] ([id], [name], [data], [created]) VALUES (5, N'five', 0x00ff, CAST(N'2026-11-10 10:00:00' AS datetime2(7)))",
                    "DELETE FROM [dbo].[edits] WHERE [id] = 2",
                ],
            })
        );
        let preview: Value = apply(
            &state,
            &db,
            "logs",
            json!([{ "op": "delete", "match": { "msg": "dup", "doc": null, "n": "2", "ratio": null, "stamp": null } }]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            preview["statements"][0],
            "DELETE FROM [dbo].[logs] WHERE [msg] = N'dup' AND CAST([doc] AS nvarchar(max)) IS NULL AND [n] = 2 AND [ratio] IS NULL AND [stamp] IS NULL"
        );
        let page: Value = rows(&state, &db, "edits", "id").await;
        assert_eq!(column(&page, 0, "name"), "uno");
        assert_eq!(page["total"]["count"], 3);
    })
    .await;
}

#[tokio::test]
async fn apply_read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &EDITS, |server, db| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &db, "require");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");

        let changes: Value = json!([{ "op": "delete", "match": { "id": "1" } }]);
        let err: String = apply(&state, &db, "edits", changes.clone(), false)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let preview: Value = apply(&state, &db, "edits", changes, true).await.unwrap();
        assert_eq!(
            preview["statements"],
            json!(["DELETE FROM [dbo].[edits] WHERE [id] = 1"])
        );
        let page: Value = rows(&state, &db, "edits", "id").await;
        assert_eq!(page["total"]["count"], 3);
    })
    .await;
}
