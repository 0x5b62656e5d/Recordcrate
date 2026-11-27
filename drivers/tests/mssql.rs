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
                .starts_with("Microsoft SQL Server 1"),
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
                { "name": "types", "kind": "table" },
                { "name": "weird ]name", "kind": "table" },
                { "name": "items_view", "kind": "view" },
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
        assert!(
            result["server"]
                .as_str()
                .unwrap()
                .starts_with("Microsoft SQL Server")
        );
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
            json!({ "columns": [], "rows": [], "affected": null, "truncated": false, "more": false })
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
            assert_eq!(err, "Read-only Microsoft SQL Server connections can't commit or roll back");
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

const SHAPES: [&str; 6] = [
    "CREATE SCHEMA shop",
    "CREATE TABLE shop.parents (pa int NOT NULL, pb nvarchar(10) NOT NULL, \
        CONSTRAINT parents_pk PRIMARY KEY (pa, pb)); \
        INSERT INTO shop.parents VALUES (1, N'x'), (2, N'y'); \
        CREATE TABLE shop.shapes (a int NOT NULL, b nvarchar(20) NOT NULL, \
        label nvarchar(40) NOT NULL CONSTRAINT shapes_label_default DEFAULT N'none', \
        size decimal(10, 2), pa int, pb nvarchar(10), serial int IDENTITY(5, 2) NOT NULL, \
        doubled AS (a * 2), \
        CONSTRAINT shapes_pk PRIMARY KEY CLUSTERED (a, b), \
        CONSTRAINT shapes_size_check CHECK (size >= 0), \
        CONSTRAINT shapes_parent_fk FOREIGN KEY (pa, pb) REFERENCES shop.parents (pa, pb) \
            ON UPDATE NO ACTION ON DELETE CASCADE, \
        CONSTRAINT shapes_b_unique UNIQUE (b)); \
        INSERT INTO shop.shapes (a, b, label, size, pa, pb) VALUES \
        (1, N'one', N'first', 1.5, 1, N'x'), (2, N'two', N'second', NULL, 2, N'y'); \
        CREATE UNIQUE NONCLUSTERED INDEX shapes_label_idx ON shop.shapes (label) WHERE size > 0; \
        CREATE INDEX shapes_pair_idx ON shop.shapes (pb, pa)",
    "CREATE TRIGGER shop.shapes_touch ON shop.shapes AFTER INSERT, UPDATE AS SET NOCOUNT ON",
    "CREATE VIEW shop.shapes_view AS SELECT a, label FROM shop.shapes",
    "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'All the shapes', \
        @level0type = N'SCHEMA', @level0name = N'shop', @level1type = N'TABLE', @level1name = N'shapes'; \
        EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'What it''s called', \
        @level0type = N'SCHEMA', @level0name = N'shop', @level1type = N'TABLE', @level1name = N'shapes', \
        @level2type = N'COLUMN', @level2name = N'label'; \
        EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Labels', \
        @level0type = N'SCHEMA', @level0name = N'shop', @level1type = N'VIEW', @level1name = N'shapes_view'",
    "CREATE TABLE shop.notes (body nvarchar(max))",
];

async fn structure(state: &State, database: &str, schema: &str, object: &str) -> Value {
    call(
        state,
        "structure",
        json!({ "database": database, "schema": schema, "object": object }),
    )
    .await
    .unwrap()
}

fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .expect("list")
        .iter()
        .map(|item| item["name"].as_str().expect("name").to_string())
        .collect()
}

#[tokio::test]
async fn structure_of_table_and_view() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &SHAPES, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let shape: Value = structure(&state, &db, "shop", "shapes").await;
        assert_eq!(shape["kind"], "table");
        assert_eq!(shape["comment"], "All the shapes");
        assert_eq!(
            shape["columns"],
            json!([
                { "name": "a", "type": "int", "nullable": false, "default": null, "comment": null },
                { "name": "b", "type": "nvarchar(20)", "nullable": false, "default": null, "comment": null },
                { "name": "label", "type": "nvarchar(40)", "nullable": false, "default": "N'none'", "comment": "What it's called" },
                { "name": "size", "type": "decimal(10,2)", "nullable": true, "default": null, "comment": null },
                { "name": "pa", "type": "int", "nullable": true, "default": null, "comment": null },
                { "name": "pb", "type": "nvarchar(10)", "nullable": true, "default": null, "comment": null },
                { "name": "serial", "type": "int", "nullable": false, "default": "IDENTITY(5,2)", "comment": null },
                { "name": "doubled", "type": "int", "nullable": true, "default": null, "comment": null },
            ])
        );
        assert_eq!(shape["primary_key"], json!(["a", "b"]));
        assert_eq!(
            shape["indexes"],
            json!([
                { "name": "shapes_pk", "columns": ["a", "b"], "unique": true, "primary": true, "method": "clustered", "condition": null },
                { "name": "shapes_b_unique", "columns": ["b"], "unique": true, "primary": false, "method": "nonclustered", "condition": null },
                { "name": "shapes_label_idx", "columns": ["label"], "unique": true, "primary": false, "method": "nonclustered", "condition": "[size]>(0)" },
                { "name": "shapes_pair_idx", "columns": ["pb", "pa"], "unique": false, "primary": false, "method": "nonclustered", "condition": null },
            ])
        );
        assert_eq!(
            shape["foreign_keys"],
            json!([{
                "name": "shapes_parent_fk",
                "columns": ["pa", "pb"],
                "references": { "schema": "shop", "table": "parents", "columns": ["pa", "pb"] },
                "on_update": "no action",
                "on_delete": "cascade",
            }])
        );
        assert_eq!(
            shape["checks"],
            json!([{ "name": "shapes_size_check", "expression": "[size]>=(0)" }])
        );
        let trigger: &Value = &shape["triggers"][0];
        assert_eq!(shape["triggers"].as_array().unwrap().len(), 1);
        assert_eq!(trigger["name"], "shapes_touch");
        assert_eq!(trigger["timing"], "after");
        assert_eq!(trigger["events"], json!(["insert", "update"]));
        assert_eq!(trigger["enabled"], true);
        assert!(trigger["definition"].as_str().unwrap().starts_with("CREATE TRIGGER shop.shapes_touch"));

        let ddl: &str = shape["ddl"].as_str().unwrap();
        println!("{}", ddl);
        for part in [
            "CREATE TABLE [shop].[shapes] (",
            "[label] nvarchar(40) NOT NULL CONSTRAINT [shapes_label_default] DEFAULT (N'none')",
            "[serial] int IDENTITY(5,2) NOT NULL",
            "[doubled] AS ([a]*(2))",
            "CONSTRAINT [shapes_pk] PRIMARY KEY CLUSTERED ([a], [b])",
            "CONSTRAINT [shapes_b_unique] UNIQUE NONCLUSTERED ([b])",
            "CONSTRAINT [shapes_size_check] CHECK ([size]>=(0))",
            "CONSTRAINT [shapes_parent_fk] FOREIGN KEY ([pa], [pb]) REFERENCES [shop].[parents] ([pa], [pb]) ON UPDATE NO ACTION ON DELETE CASCADE",
            "CREATE UNIQUE NONCLUSTERED INDEX [shapes_label_idx] ON [shop].[shapes] ([label]) WHERE [size]>(0);",
            "CREATE NONCLUSTERED INDEX [shapes_pair_idx] ON [shop].[shapes] ([pb], [pa]);",
            "\nGO\n",
            "CREATE TRIGGER shop.shapes_touch",
            "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'What it''s called', @level0type = N'SCHEMA', @level0name = N'shop', @level1type = N'TABLE', @level1name = N'shapes', @level2type = N'COLUMN', @level2name = N'label';",
        ] {
            assert!(ddl.contains(part), "missing {:?} in {}", part, ddl);
        }

        let size: &Value = &shape["size"];
        assert!(size["data"].as_i64().unwrap() > 0, "{}", size);
        assert!(size["indexes"].as_i64().unwrap() > 0, "{}", size);
        assert_eq!(
            size["total"].as_i64().unwrap(),
            size["data"].as_i64().unwrap() + size["indexes"].as_i64().unwrap()
        );

        let options: &Value = &shape["options"];
        assert_eq!(options["comments"], true);
        assert_eq!(
            options["sections"],
            json!([
                "columns",
                "primary_key",
                "indexes",
                "foreign_keys",
                "checks",
                "triggers"
            ])
        );
        assert_eq!(
            options["actions"],
            json!(["no action", "cascade", "set null", "set default"])
        );
        assert_eq!(options["index_methods"], json!(["clustered", "nonclustered"]));
        let types: &Vec<Value> = options["types"].as_array().unwrap();
        for name in ["int", "nvarchar(255)", "datetime2", "uniqueidentifier"] {
            assert!(types.contains(&json!(name)), "{:?}", types);
        }

        let parents: Value = structure(&state, &db, "shop", "parents").await;
        assert_eq!(
            parents["referenced_by"],
            json!([{
                "name": "shapes_parent_fk",
                "schema": "shop",
                "table": "shapes",
                "columns": ["pa", "pb"],
                "references": ["pa", "pb"],
                "on_update": "no action",
                "on_delete": "cascade",
            }])
        );

        let view: Value = structure(&state, &db, "shop", "shapes_view").await;
        assert_eq!(view["kind"], "view");
        assert_eq!(view["comment"], "Labels");
        assert_eq!(names(&view["columns"]), ["a", "label"]);
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(view["indexes"], json!([]));
        assert_eq!(view["size"], Value::Null);
        assert!(view["ddl"].as_str().unwrap().starts_with("CREATE VIEW shop.shapes_view"));

        let notes: Value = structure(&state, &db, "shop", "notes").await;
        assert_eq!(notes["primary_key"], json!([]));
        assert_eq!(notes["indexes"], json!([]));
        assert_eq!(notes["columns"][0]["type"], "nvarchar(max)");

        let err: String = call(
            &state,
            "structure",
            json!({ "database": db, "schema": "shop", "object": "missing" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "No such table: shop.missing");
    })
    .await;
}

const GADGETS: [&str; 2] = [
    "CREATE TABLE dbo.owners (id int PRIMARY KEY, code nvarchar(10) CONSTRAINT owners_code_key UNIQUE); \
        INSERT INTO dbo.owners VALUES (1, N'a'), (2, N'b'); \
        CREATE TABLE dbo.gadgets (id int NOT NULL CONSTRAINT gadgets_pk PRIMARY KEY, \
        name nvarchar(20) NOT NULL, amount int CONSTRAINT gadgets_amount_default DEFAULT 10, \
        note nvarchar(max) CONSTRAINT gadgets_note_default DEFAULT N'n', owner int, \
        counter int IDENTITY(1,1)); \
        INSERT INTO dbo.gadgets (id, name, amount, owner) VALUES (1, N'one', 10, 1), \
        (2, N'two', 20, 2); \
        CREATE INDEX gadgets_name_idx ON dbo.gadgets (name)",
    "CREATE TRIGGER dbo.gadget_touch ON dbo.gadgets AFTER UPDATE AS SET NOCOUNT ON",
];

async fn alter(
    state: &State,
    database: &str,
    object: &str,
    changes: Value,
    preview: bool,
) -> Result<Value, String> {
    call(
        state,
        "alter",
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

#[tokio::test]
async fn alter_every_op() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &GADGETS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let table: &str = "[dbo].[gadgets]";
        let comment = |column: Option<&str>, procedure: &str, value: Option<&str>| {
            let value: String = value
                .map(|value| format!(", @value = N'{}'", value))
                .unwrap_or_default();
            let column: String = column
                .map(|column| format!(", @level2type = N'COLUMN', @level2name = N'{}'", column))
                .unwrap_or_default();
            format!(
                "EXEC sys.{procedure} @name = N'MS_Description'{value}, @level0type = N'SCHEMA', \
                 @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'gadgets'{column}"
            )
        };

        let altered: Value = alter(
            &state,
            &db,
            "gadgets",
            json!([
                { "op": "add_column", "column": { "name": "size", "type": "bigint", "nullable": true, "default": "0", "comment": "Bytes" } },
                { "op": "alter_column", "name": "amount", "rename": "price", "type": "bigint", "nullable": false, "default": "1", "comment": "Cost" },
                { "op": "drop_column", "name": "note" },
                { "op": "set_primary_key", "columns": ["id", "name"] },
                { "op": "add_index", "index": { "name": "gadgets_price_idx", "columns": ["price"], "unique": true, "method": "nonclustered", "condition": "[price] > 0" } },
                { "op": "drop_index", "name": "gadgets_name_idx" },
                { "op": "add_foreign_key", "foreign_key": { "name": "gadgets_owner_fk", "columns": ["owner"], "references": { "schema": null, "table": "owners", "columns": ["id"] }, "on_update": "no action", "on_delete": "cascade" } },
                { "op": "add_check", "check": { "name": "price_positive", "expression": "price >= 0" } },
                { "op": "drop_trigger", "name": "gadget_touch" },
                { "op": "set_comment", "comment": "Gadgets" },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([
                format!("ALTER TABLE {table} ADD [size] bigint NULL CONSTRAINT [DF_gadgets_size] DEFAULT 0 WITH VALUES"),
                comment(Some("size"), "sp_addextendedproperty", Some("Bytes")),
                format!("EXEC sp_rename N'{table}.[amount]', N'price', N'COLUMN'"),
                format!("ALTER TABLE {table} DROP CONSTRAINT [gadgets_amount_default]"),
                format!("ALTER TABLE {table} ALTER COLUMN [price] bigint NOT NULL"),
                format!("ALTER TABLE {table} ADD CONSTRAINT [gadgets_amount_default] DEFAULT 1 FOR [price]"),
                comment(Some("price"), "sp_addextendedproperty", Some("Cost")),
                format!("ALTER TABLE {table} DROP CONSTRAINT [gadgets_note_default]"),
                format!("ALTER TABLE {table} DROP COLUMN [note]"),
                format!("ALTER TABLE {table} DROP CONSTRAINT [gadgets_pk]"),
                format!("ALTER TABLE {table} ADD CONSTRAINT [gadgets_pk] PRIMARY KEY ([id], [name])"),
                format!("CREATE UNIQUE NONCLUSTERED INDEX [gadgets_price_idx] ON {table} ([price]) WHERE [price] > 0"),
                format!("DROP INDEX [gadgets_name_idx] ON {table}"),
                format!("ALTER TABLE {table} ADD CONSTRAINT [gadgets_owner_fk] FOREIGN KEY ([owner]) REFERENCES [dbo].[owners] ([id]) ON UPDATE NO ACTION ON DELETE CASCADE"),
                format!("ALTER TABLE {table} ADD CONSTRAINT [price_positive] CHECK (price >= 0)"),
                "DROP TRIGGER [dbo].[gadget_touch]".to_string(),
                comment(None, "sp_addextendedproperty", Some("Gadgets")),
            ])
        );

        let shape: Value = structure(&state, &db, "dbo", "gadgets").await;
        assert_eq!(names(&shape["columns"]), ["id", "name", "price", "owner", "counter", "size"]);
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": "bigint", "nullable": false, "default": "1", "comment": "Cost" })
        );
        assert_eq!(shape["columns"][5]["comment"], "Bytes");
        assert_eq!(shape["columns"][5]["default"], "0");
        assert_eq!(shape["primary_key"], json!(["id", "name"]));
        assert_eq!(names(&shape["indexes"]), ["gadgets_pk", "gadgets_price_idx"]);
        assert_eq!(shape["indexes"][1]["condition"], "[price]>(0)");
        assert_eq!(shape["foreign_keys"][0]["on_delete"], "cascade");
        assert_eq!(
            shape["checks"],
            json!([{ "name": "price_positive", "expression": "[price]>=(0)" }])
        );
        assert_eq!(shape["triggers"], json!([]));
        assert_eq!(shape["comment"], "Gadgets");
        let page: Value = rows(&state, &db, "gadgets", "id").await;
        assert_eq!(column(&page, 0, "price"), "10");
        assert_eq!(column(&page, 1, "size"), "0");

        let altered: Value = alter(
            &state,
            &db,
            "gadgets",
            json!([
                { "op": "drop_index", "name": "gadgets_price_idx" },
                { "op": "drop_check", "name": "price_positive" },
                { "op": "alter_column", "name": "price", "rename": null, "type": "int", "nullable": null, "default": null, "comment": "Price" },
                { "op": "alter_column", "name": "price", "rename": null, "type": null, "nullable": true, "default": "", "comment": "" },
                { "op": "drop_foreign_key", "name": "gadgets_owner_fk" },
                { "op": "set_primary_key", "columns": [] },
                { "op": "set_comment", "comment": "" },
            ]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!([
                format!("DROP INDEX [gadgets_price_idx] ON {table}"),
                format!("ALTER TABLE {table} DROP CONSTRAINT [price_positive]"),
                format!("ALTER TABLE {table} DROP CONSTRAINT [gadgets_amount_default]"),
                format!("ALTER TABLE {table} ALTER COLUMN [price] int NOT NULL"),
                format!("ALTER TABLE {table} ADD CONSTRAINT [gadgets_amount_default] DEFAULT 1 FOR [price]"),
                comment(Some("price"), "sp_updateextendedproperty", Some("Price")),
                format!("ALTER TABLE {table} DROP CONSTRAINT [gadgets_amount_default]"),
                format!("ALTER TABLE {table} ALTER COLUMN [price] int NULL"),
                comment(Some("price"), "sp_dropextendedproperty", None),
                format!("ALTER TABLE {table} DROP CONSTRAINT [gadgets_owner_fk]"),
                format!("ALTER TABLE {table} DROP CONSTRAINT [gadgets_pk]"),
                comment(None, "sp_dropextendedproperty", None),
            ])
        );
        let shape: Value = structure(&state, &db, "dbo", "gadgets").await;
        assert_eq!(
            shape["columns"][2],
            json!({ "name": "price", "type": "int", "nullable": true, "default": null, "comment": null })
        );
        assert_eq!(shape["primary_key"], json!([]));
        assert_eq!(shape["foreign_keys"], json!([]));
        assert_eq!(shape["checks"], json!([]));
        assert_eq!(shape["comment"], Value::Null);

        let err: String = alter(
            &state,
            &db,
            "gadgets",
            json!([{ "op": "alter_column", "name": "counter", "rename": null, "type": null, "nullable": null, "default": "", "comment": null }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1: Microsoft SQL Server can't add or remove IDENTITY on an existing column");
        let renamed: Value = alter(
            &state,
            &db,
            "gadgets",
            json!([{ "op": "alter_column", "name": "counter", "rename": "ticket", "type": null, "nullable": null, "default": "IDENTITY(1,1)", "comment": null }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            renamed["statements"],
            json!([format!("EXEC sp_rename N'{table}.[counter]', N'ticket', N'COLUMN'")])
        );

        let altered: Value = alter(
            &state,
            &db,
            "owners",
            json!([{ "op": "drop_index", "name": "owners_code_key" }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!(["ALTER TABLE [dbo].[owners] DROP CONSTRAINT [owners_code_key]"])
        );
        let owners: Value = structure(&state, &db, "dbo", "owners").await;
        assert_eq!(owners["indexes"].as_array().unwrap().len(), 1);
        assert_eq!(owners["indexes"][0]["primary"], true);
    })
    .await;
}

#[tokio::test]
async fn alter_rolls_back() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &GADGETS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let err: String = alter(
            &state,
            &db,
            "gadgets",
            json!([
                { "op": "add_column", "column": { "name": "extra", "type": "nvarchar(10)", "nullable": true, "default": null, "comment": null } },
                { "op": "alter_column", "name": "owner", "rename": "holder", "type": null, "nullable": null, "default": null, "comment": null },
                { "op": "add_column", "column": { "name": "required", "type": "int", "nullable": false, "default": null, "comment": null } },
            ]),
            false,
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Change 3: "), "{}", err);
        assert!(err.contains("(error 4901)"), "{}", err);
        let shape: Value = structure(&state, &db, "dbo", "gadgets").await;
        assert_eq!(
            names(&shape["columns"]),
            ["id", "name", "amount", "note", "owner", "counter"]
        );

        let err: String = alter(
            &state,
            &db,
            "gadgets",
            json!([{ "op": "alter_column", "name": "missing", "rename": null, "type": null, "nullable": true, "default": null, "comment": null }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Change 1: No such column: missing");

        for (change, message) in [
            (
                json!({ "op": "add_column", "column": { "name": "x", "type": "int; DROP TABLE gadgets", "nullable": true, "default": null, "comment": null } }),
                "Change 1: Invalid type: int; DROP TABLE gadgets",
            ),
            (
                json!({ "op": "add_foreign_key", "foreign_key": { "name": "fk", "columns": ["owner"], "references": { "schema": null, "table": "owners", "columns": ["id"] }, "on_update": "restrict", "on_delete": "cascade" } }),
                "Change 1: Invalid action: restrict",
            ),
            (
                json!({ "op": "add_index", "index": { "name": "ix", "columns": ["name"], "unique": false, "method": "hash", "condition": null } }),
                "Change 1: Unknown index method: hash",
            ),
        ] {
            let err: String = alter(&state, &db, "gadgets", json!([change]), false)
                .await
                .unwrap_err();
            assert_eq!(err, message);
        }
    })
    .await;
}

#[tokio::test]
async fn alter_whole_tables() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &GADGETS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let created: Value = alter(
            &state,
            &db,
            "fresh",
            json!([{
                "op": "create_table",
                "columns": [
                    { "name": "id", "type": "int", "nullable": false, "default": "IDENTITY(1,1)", "comment": null },
                    { "name": "label", "type": "nvarchar(20)", "nullable": true, "default": "N'x'", "comment": "Name" },
                ],
                "primary_key": ["id"],
            }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            created["statements"],
            json!([
                "CREATE TABLE [dbo].[fresh] (\n    [id] int IDENTITY(1,1) NOT NULL,\n    [label] nvarchar(20) NULL CONSTRAINT [DF_fresh_label] DEFAULT N'x',\n    CONSTRAINT [PK_fresh] PRIMARY KEY ([id])\n)",
                "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Name', @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'fresh', @level2type = N'COLUMN', @level2name = N'label'",
            ])
        );
        let shape: Value = structure(&state, &db, "dbo", "fresh").await;
        assert_eq!(shape["columns"][0]["default"], "IDENTITY(1,1)");
        assert_eq!(shape["columns"][1]["comment"], "Name");
        assert_eq!(shape["primary_key"], json!(["id"]));

        let err: String = alter(
            &state,
            &db,
            "fresh",
            json!([{ "op": "truncate_table" }, { "op": "drop_table" }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "truncate_table must be the only change");

        let truncated: Value = alter(&state, &db, "gadgets", json!([{ "op": "truncate_table" }]), false)
            .await
            .unwrap();
        assert_eq!(truncated["statements"], json!(["TRUNCATE TABLE [dbo].[gadgets]"]));
        let page: Value = rows(&state, &db, "gadgets", "id").await;
        assert_eq!(page["rows"], json!([]));

        let dropped: Value = alter(&state, &db, "fresh", json!([{ "op": "drop_table" }]), false)
            .await
            .unwrap();
        assert_eq!(dropped["statements"], json!(["DROP TABLE [dbo].[fresh]"]));
        let objects: Value = call(&state, "objects", json!({ "database": db, "schema": "dbo" }))
            .await
            .unwrap();
        assert!(!objects.as_array().unwrap().contains(&json!({ "name": "fresh", "kind": "table" })));
    })
    .await;
}

#[tokio::test]
async fn alter_keyless_primary_key() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let batches: [&str; 1] = ["CREATE TABLE dbo.loose (id int NOT NULL, note nvarchar(10))"];
    with_scratch(server, &batches, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let altered: Value = alter(
            &state,
            &db,
            "loose",
            json!([{ "op": "set_primary_key", "columns": ["id"] }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            altered["statements"],
            json!(["ALTER TABLE [dbo].[loose] ADD CONSTRAINT [PK_loose] PRIMARY KEY ([id])"])
        );
        let shape: Value = structure(&state, &db, "dbo", "loose").await;
        assert_eq!(shape["primary_key"], json!(["id"]));
        assert_eq!(shape["indexes"][0]["name"], "PK_loose");
        assert_eq!(shape["indexes"][0]["method"], "clustered");
    })
    .await;
}

#[tokio::test]
async fn alter_read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &GADGETS, |server, db| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &db, "require");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");
        let changes: Value = json!([{ "op": "drop_column", "name": "owner" }]);
        let err: String = alter(&state, &db, "gadgets", changes.clone(), false)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let preview: Value = alter(&state, &db, "gadgets", changes, true).await.unwrap();
        assert_eq!(
            preview["statements"],
            json!(["ALTER TABLE [dbo].[gadgets] DROP COLUMN [owner]"])
        );
        let shape: Value = structure(&state, &db, "dbo", "gadgets").await;
        assert!(names(&shape["columns"]).contains(&"owner".to_string()));
    })
    .await;
}

const GRAPH: [&str; 4] = [
    "CREATE SCHEMA far",
    "CREATE SCHEMA app",
    "CREATE TABLE far.regions (code nvarchar(5) PRIMARY KEY, name nvarchar(20) NOT NULL); \
        CREATE TABLE app.accounts (id bigint PRIMARY KEY, email nvarchar(100) NOT NULL, \
            region nvarchar(5) REFERENCES far.regions (code) ON DELETE SET NULL); \
        CREATE TABLE app.profiles (account_id bigint PRIMARY KEY \
            CONSTRAINT profiles_account_fk REFERENCES app.accounts (id) ON DELETE CASCADE, bio nvarchar(max)); \
        CREATE TABLE app.passports (id int IDENTITY PRIMARY KEY, account_id bigint NOT NULL \
            CONSTRAINT passports_account_fk REFERENCES app.accounts (id), \
            CONSTRAINT passports_account_unique UNIQUE (account_id)); \
        CREATE TABLE app.employees (id int PRIMARY KEY, manager_id int \
            CONSTRAINT employees_manager_fk REFERENCES app.employees (id)); \
        CREATE TABLE app.products (sku nvarchar(10) NOT NULL, version int NOT NULL, \
            title nvarchar(40), PRIMARY KEY (sku, version)); \
        CREATE TABLE app.order_items (order_id int NOT NULL, sku nvarchar(10) NOT NULL, \
            version int NOT NULL, PRIMARY KEY (order_id, sku, version), \
            CONSTRAINT order_items_product_fk FOREIGN KEY (sku, version) \
            REFERENCES app.products (sku, version))",
    "CREATE VIEW app.account_counts AS SELECT region, COUNT_BIG(*) AS total FROM app.accounts GROUP BY region",
];

async fn graph(state: &State, database: &str, schema: Option<&str>) -> Value {
    call(
        state,
        "graph",
        json!({ "database": database, "schema": schema }),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn graph_of_schema() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &GRAPH, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let scoped: Value = graph(&state, &db, Some("app")).await;
        assert_eq!(
            scoped["tables"],
            json!([
                { "schema": "app", "name": "account_counts", "kind": "view", "columns": [
                    { "name": "region", "type": "nvarchar(5)", "primary_key": false, "nullable": true },
                    { "name": "total", "type": "bigint", "primary_key": false, "nullable": true },
                ] },
                { "schema": "app", "name": "accounts", "kind": "table", "columns": [
                    { "name": "id", "type": "bigint", "primary_key": true, "nullable": false },
                    { "name": "email", "type": "nvarchar(100)", "primary_key": false, "nullable": false },
                    { "name": "region", "type": "nvarchar(5)", "primary_key": false, "nullable": true },
                ] },
                { "schema": "app", "name": "employees", "kind": "table", "columns": [
                    { "name": "id", "type": "int", "primary_key": true, "nullable": false },
                    { "name": "manager_id", "type": "int", "primary_key": false, "nullable": true },
                ] },
                { "schema": "app", "name": "order_items", "kind": "table", "columns": [
                    { "name": "order_id", "type": "int", "primary_key": true, "nullable": false },
                    { "name": "sku", "type": "nvarchar(10)", "primary_key": true, "nullable": false },
                    { "name": "version", "type": "int", "primary_key": true, "nullable": false },
                ] },
                { "schema": "app", "name": "passports", "kind": "table", "columns": [
                    { "name": "id", "type": "int", "primary_key": true, "nullable": false },
                    { "name": "account_id", "type": "bigint", "primary_key": false, "nullable": false },
                ] },
                { "schema": "app", "name": "products", "kind": "table", "columns": [
                    { "name": "sku", "type": "nvarchar(10)", "primary_key": true, "nullable": false },
                    { "name": "version", "type": "int", "primary_key": true, "nullable": false },
                    { "name": "title", "type": "nvarchar(40)", "primary_key": false, "nullable": true },
                ] },
                { "schema": "app", "name": "profiles", "kind": "table", "columns": [
                    { "name": "account_id", "type": "bigint", "primary_key": true, "nullable": false },
                    { "name": "bio", "type": "nvarchar(max)", "primary_key": false, "nullable": true },
                ] },
                { "schema": "far", "name": "regions", "kind": "table", "columns": [] },
            ])
        );

        let edges: &Vec<Value> = scoped["edges"].as_array().unwrap();
        let named: Vec<&str> = edges.iter().map(|edge| edge["name"].as_str().unwrap()).collect();
        assert_eq!(named.len(), 5, "{:?}", named);
        let edge = |name: &str| -> Value {
            edges
                .iter()
                .find(|edge| edge["name"] == name)
                .unwrap_or_else(|| panic!("no edge {}", name))
                .clone()
        };
        assert_eq!(
            edge("profiles_account_fk"),
            json!({
                "name": "profiles_account_fk",
                "from": { "schema": "app", "table": "profiles", "columns": ["account_id"] },
                "to": { "schema": "app", "table": "accounts", "columns": ["id"] },
                "nullable": false,
                "unique": true,
                "on_delete": "cascade",
            })
        );
        assert_eq!(edge("passports_account_fk")["unique"], true);
        assert_eq!(edge("employees_manager_fk")["nullable"], true);
        assert_eq!(
            edge("order_items_product_fk")["from"]["columns"],
            json!(["sku", "version"])
        );
        let regional: &Value = edges
            .iter()
            .find(|edge| edge["to"]["table"] == "regions")
            .unwrap();
        assert_eq!(regional["on_delete"], "set null");
        assert_eq!(regional["nullable"], true);
        assert_eq!(regional["to"]["schema"], "far");

        let everything: Value = graph(&state, &db, None).await;
        let names: Vec<String> = everything["tables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|table| format!("{}.{}", table["schema"].as_str().unwrap(), table["name"].as_str().unwrap()))
            .collect();
        assert!(names.contains(&"far.regions".to_string()));
        assert!(names.iter().all(|name| !name.starts_with("sys.")));
        let regions: &Value = everything["tables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|table| table["name"] == "regions")
            .unwrap();
        assert_eq!(regions["columns"].as_array().unwrap().len(), 2);

        let far: Value = graph(&state, &db, Some("far")).await;
        assert_eq!(far["edges"], json!([]));
        assert_eq!(far["tables"].as_array().unwrap().len(), 1);
    })
    .await;
}

const PLANS: [&str; 1] = [
    "CREATE TABLE dbo.authors (id int PRIMARY KEY, name nvarchar(50)); \
     CREATE TABLE dbo.books (id int IDENTITY(1,1) CONSTRAINT books_pk PRIMARY KEY, author_id int, price int); \
     INSERT INTO dbo.authors VALUES (0, N'zero'), (1, N'one'), (2, N'two'), (3, N'three'); \
     INSERT INTO dbo.books (author_id, price) SELECT n % 4, n % 7 FROM \
        (SELECT TOP 500 ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS n FROM sys.all_columns) t",
];

async fn explain(
    state: &State,
    database: &str,
    session: Option<&str>,
    statement: &str,
    analyze: bool,
) -> Result<Value, String> {
    call(
        state,
        "explain",
        json!({
            "database": database,
            "session": session,
            "query_id": random(),
            "statement": statement,
            "analyze": analyze,
        }),
    )
    .await
}

fn flattened(nodes: &Value) -> Vec<Value> {
    nodes
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|node| {
            let mut found: Vec<Value> = vec![node.clone()];
            found.extend(flattened(&node["children"]));

            found
        })
        .collect()
}

#[tokio::test]
async fn explain_statements() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &PLANS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let count: &str = "SELECT COUNT(*) FROM dbo.books";
        let join: &str = "SELECT b.id, a.name FROM dbo.books AS b JOIN dbo.authors a \
             ON a.id = b.author_id WHERE b.price = 3 ORDER BY a.name";

        let plan: Value = explain(&state, &db, Some("a"), join, false).await.unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        assert!(nodes.iter().all(|node| node["actual_rows"].is_null()));
        assert_eq!(plan["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(plan["nodes"][0]["title"], "SELECT");
        assert!(plan["nodes"][0]["cost"].as_f64() > Some(0.0));
        let scan: &Value = nodes
            .iter()
            .find(|node| node["target"] == "books b using books_pk")
            .unwrap();
        assert_eq!(scan["title"], "Clustered Index Scan");

        let plan: Value = explain(&state, &db, Some("a"), join, true).await.unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        assert!(nodes.iter().any(|node| node["actual_rows"] == 72.0));

        let select: Value = execute(&state, &db, Some("a"), count, 10).await.unwrap();
        assert_eq!(select["rows"], json!([["500"]]));
        for (write, roots) in [
            ("DELETE FROM dbo.books WHERE id = 1", 1),
            (
                "UPDATE dbo.books SET price = price + 1 WHERE author_id = 1",
                1,
            ),
            (
                "INSERT INTO dbo.books (author_id) SELECT author_id FROM dbo.books",
                1,
            ),
            ("SELECT 1; DELETE FROM dbo.books; SELECT 2", 3),
        ] {
            let plan: Value = explain(&state, &db, Some("a"), write, false).await.unwrap();
            assert_eq!(plan["nodes"].as_array().unwrap().len(), roots, "{}", write);
        }
        let select: Value = execute(&state, &db, None, count, 10).await.unwrap();
        assert_eq!(select["rows"], json!([["500"]]));
        explain(
            &state,
            &db,
            Some("a"),
            "DELETE FROM dbo.books WHERE id = 1",
            true,
        )
        .await
        .unwrap();
        let select: Value = execute(&state, &db, None, count, 10).await.unwrap();
        assert_eq!(select["rows"], json!([["499"]]));

        for analyze in [false, true] {
            let err: String = explain(&state, &db, Some("a"), "SELECT * FROM dbo.nope", analyze)
                .await
                .unwrap_err();
            assert_eq!(err, "Invalid object name 'dbo.nope'. (error 208)");
            let division: Result<Value, String> =
                explain(&state, &db, Some("a"), "SELECT 1 / 0", analyze).await;
            assert_eq!(division.is_err(), analyze);
            let after: Value = execute(&state, &db, Some("a"), count, 10).await.unwrap();
            assert_eq!(after["rows"], json!([["499"]]));
        }
        let large: Value = explain(
            &state,
            &db,
            Some("a"),
            "SELECT a.id FROM dbo.books a CROSS JOIN dbo.books b",
            true,
        )
        .await
        .unwrap();
        assert_eq!(large["nodes"][0]["actual_rows"], 249_001.0);
        execute(&state, &db, Some("a"), "CREATE TABLE #kept (id int)", 1)
            .await
            .unwrap();
        explain(&state, &db, Some("a"), "SELECT * FROM #kept", false)
            .await
            .unwrap();
    })
    .await;
}

#[tokio::test]
async fn explain_read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &PLANS, |server, db| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &db, "require");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");

        explain(&state, &db, Some("a"), "DELETE FROM dbo.books", false)
            .await
            .unwrap();
        let plan: Value = explain(&state, &db, Some("a"), "DELETE FROM dbo.books", true)
            .await
            .unwrap();
        assert_eq!(plan["nodes"][0]["actual_rows"], 500.0);
        let err: String = explain(
            &state,
            &db,
            Some("a"),
            "DELETE FROM dbo.books; COMMIT",
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            "Read-only Microsoft SQL Server connections can't commit or roll back"
        );

        let left: Value = execute(&state, &db, Some("a"), "SELECT COUNT(*) FROM dbo.books", 10)
            .await
            .unwrap();
        assert_eq!(left["rows"], json!([["500"]]));
    })
    .await;
}

#[tokio::test]
async fn explain_cancel() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &PLANS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let running = tokio::spawn({
            let state: State = Arc::clone(&state);
            let db: String = db.clone();
            async move {
                call(
                    &state,
                    "explain",
                    json!({
                        "database": db,
                        "session": "slow",
                        "query_id": "planner",
                        "statement": "WAITFOR DELAY '00:00:30'; SELECT * FROM dbo.books",
                        "analyze": true,
                    }),
                )
                .await
            }
        });

        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let started: std::time::Instant = std::time::Instant::now();
        call(&state, "cancel", json!({ "query_id": "planner" }))
            .await
            .unwrap();
        let err: String = running.await.unwrap().unwrap_err();
        assert_eq!(err, "Query cancelled");
        assert!(started.elapsed().as_secs() < 5);
        let after: Value = execute(&state, &db, Some("slow"), "SELECT 1", 10)
            .await
            .unwrap();
        assert_eq!(after["rows"], json!([["1"]]));
    })
    .await;
}

const LOADS: [&str; 1] = [
    "CREATE TABLE dbo.loads (id int PRIMARY KEY, name nvarchar(20) NOT NULL, note nvarchar(max), \
        flag bit, data varbinary(max), price decimal(10,2), cash money, stamp datetime2, \
        uid uniqueidentifier, ratio float, doc xml, label nvarchar(10) DEFAULT N'none'); \
     CREATE TABLE dbo.many (id int PRIMARY KEY, a nvarchar(50), b nvarchar(max), \
        c decimal(10,2), d datetime2); \
     CREATE TABLE dbo.other (id int PRIMARY KEY)",
];

async fn import(
    state: &State,
    database: &str,
    object: &str,
    columns: Value,
    rows: Value,
    extra: Value,
) -> Result<Value, String> {
    let mut params: Value = json!({
        "database": database,
        "schema": "dbo",
        "object": object,
        "columns": columns,
        "rows": rows,
    });
    for (key, value) in extra.as_object().expect("object") {
        params[key] = value.clone();
    }

    call(state, "import", params).await
}

fn numbered(range: std::ops::RangeInclusive<usize>) -> Value {
    range
        .map(|id| json!([id.to_string(), format!("row {}", id)]))
        .collect()
}

#[tokio::test]
async fn import_rows() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &LOADS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let imported: Value = import(
            &state,
            &db,
            "loads",
            json!([
                "name", "id", "note", "flag", "data", "price", "cash", "stamp", "uid", "ratio",
                "doc"
            ]),
            json!([
                [
                    "it's",
                    "1",
                    null,
                    "true",
                    "\\xdeadbeef",
                    "12.5",
                    "3.5",
                    "2026-11-10 10:00:12",
                    "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11",
                    "0.5",
                    "<a>1</a>"
                ],
                [
                    "two",
                    "2",
                    "x".repeat(9000),
                    null,
                    null,
                    null,
                    null,
                    null,
                    null,
                    null,
                    null
                ],
            ]),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(imported, json!({ "inserted": 2 }));
        let page: Value = rows(&state, &db, "loads", "id").await;
        assert_eq!(column(&page, 0, "name"), "it's");
        assert_eq!(column(&page, 0, "note"), Value::Null);
        assert_eq!(column(&page, 0, "flag"), "true");
        assert_eq!(column(&page, 0, "data"), "\\xdeadbeef");
        assert_eq!(column(&page, 0, "price"), "12.50");
        assert_eq!(column(&page, 0, "doc"), "<a>1</a>");
        assert_eq!(column(&page, 0, "label"), "none");
        assert_eq!(column(&page, 1, "price"), Value::Null);

        let failures: [(Value, Value, &str); 7] = [
            (json!([]), json!([[]]), "Pick at least one column to import"),
            (
                json!(["id", "nope"]),
                json!([["3", "x"]]),
                "Unknown column: nope",
            ),
            (
                json!(["id", "id"]),
                json!([["3", "3"]]),
                "id is listed twice",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], ["4"]]),
                "Row 2 has 1 values for 2 columns",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], ["4", "y"], ["2", "z"], ["5", "w"]]),
                "Row 3: Violation of PRIMARY KEY constraint",
            ),
            (
                json!(["id", "name"]),
                json!([["3", "x"], ["4", null]]),
                "Row 2: Cannot insert the value NULL into column 'name'",
            ),
            (
                json!(["id", "name", "flag"]),
                json!([["3", "x", "true"], ["4", "y", "maybe"]]),
                "Row 2: Invalid boolean for flag: maybe",
            ),
        ];
        for (columns, rows, expected) in failures {
            let err: String = import(&state, &db, "loads", columns, rows, json!({}))
                .await
                .unwrap_err();
            assert!(err.starts_with(expected), "{}", err);
        }
        let mut bad: Value = numbered(10..=3000);
        bad[2036] = json!(["many", "row"]);
        bad[2900] = json!(["x", "row"]);
        let err: String = import(&state, &db, "loads", json!(["id", "name"]), bad, json!({}))
            .await
            .unwrap_err();
        assert!(err.starts_with("Row 2037: "), "{}", err);
        let page: Value = rows(&state, &db, "loads", "id").await;
        assert_eq!(page["total"]["count"], 2);

        let many: Value = (1..=5000)
            .map(|id| {
                json!([
                    id.to_string(),
                    format!("name {}", id),
                    if id % 3 == 0 {
                        None
                    } else {
                        Some("a longer note about this row")
                    },
                    format!("{}.25", id),
                    "2026-11-10 10:00:12",
                ])
            })
            .collect();
        let started: std::time::Instant = std::time::Instant::now();
        let imported: Value = import(
            &state,
            &db,
            "many",
            json!(["id", "a", "b", "c", "d"]),
            many,
            json!({}),
        )
        .await
        .unwrap();
        println!("mssql imported 5000 rows in {:?}", started.elapsed());
        assert_eq!(imported, json!({ "inserted": 5000 }));
        let narrow: Value = (10_001..=12_500)
            .map(|id| json!([id.to_string()]))
            .collect();
        import(&state, &db, "many", json!(["id"]), narrow, json!({}))
            .await
            .unwrap();
        let page: Value = rows(&state, &db, "many", "id").await;
        assert_eq!(page["total"]["count"], 7500);

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &db, "require");
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        for transaction in [Value::Null, json!("t")] {
            let err: String = import(
                &read_only,
                &db,
                "loads",
                json!(["id"]),
                json!([["9"]]),
                json!({ "transaction": transaction }),
            )
            .await
            .unwrap_err();
            assert_eq!(err, "This connection is read-only");
        }
    })
    .await;
}

#[tokio::test]
async fn import_transactions() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &LOADS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let count =
            async || -> Value { rows(&state, &db, "loads", "id").await["total"]["count"].clone() };
        let load = async |rows: Value, transaction: &str, finish: Value| -> Result<Value, String> {
            let extra: Value = json!({ "transaction": transaction, "finish": finish });

            import(&state, &db, "loads", json!(["id", "name"]), rows, extra).await
        };

        let first: Value = load(numbered(1..=500), "t", Value::Null).await.unwrap();
        assert_eq!(first, json!({ "inserted": 500 }));
        load(numbered(501..=1000), "t", Value::Null).await.unwrap();
        execute(&state, &db, None, "INSERT INTO dbo.other VALUES (1)", 1)
            .await
            .unwrap();
        let other: Value = rows(&state, &db, "other", "id").await;
        assert_eq!(other["rows"], json!([["1"]]));
        let last: Value = load(numbered(1001..=1010), "t", json!("commit"))
            .await
            .unwrap();
        assert_eq!(last, json!({ "inserted": 10 }));
        assert_eq!(count().await, 1010);

        load(numbered(2001..=2010), "t", Value::Null).await.unwrap();
        let discarded: Value = load(json!([]), "t", json!("rollback")).await.unwrap();
        assert_eq!(discarded, json!({ "inserted": 0 }));
        load(json!([]), "unknown", json!("rollback")).await.unwrap();
        assert_eq!(count().await, 1010);

        for (clash, expected) in [
            (
                json!([["2011", "new"], ["2005", "clash"]]),
                "Row 2: Violation of PRIMARY KEY",
            ),
            (
                json!([["2011", "new"], ["2012x", "bad"]]),
                "Row 2: Conversion failed",
            ),
        ] {
            load(numbered(2001..=2010), "t", Value::Null).await.unwrap();
            let err: String = load(clash, "t", Value::Null).await.unwrap_err();
            assert!(err.starts_with(expected), "{}", err);
            assert_eq!(count().await, 1010);
        }
        let nothing: Value = load(json!([]), "t", json!("commit")).await.unwrap();
        assert_eq!(nothing, json!({ "inserted": 0 }));

        load(numbered(2001..=2010), "a", Value::Null).await.unwrap();
        load(numbered(2011..=2020), "b", Value::Null).await.unwrap();
        load(json!([]), "b", json!("rollback")).await.unwrap();
        load(json!([]), "a", json!("commit")).await.unwrap();
        assert_eq!(count().await, 1020);

        load(numbered(3001..=3010), "lost", Value::Null)
            .await
            .unwrap();
        call(&state, "connect", connect_params(&server, &db, "require"))
            .await
            .unwrap();
        assert_eq!(count().await, 1020);
    })
    .await;
}

const SOURCE: &str = "CREATE TABLE dbo.src (id int IDENTITY(1,1) PRIMARY KEY, \
    name nvarchar(20) NOT NULL DEFAULT N'x', n int NOT NULL DEFAULT 1, twice AS (n * 2), \
    CONSTRAINT src_name_check CHECK (name <> N'')); \
    CREATE INDEX src_name ON dbo.src (name); \
    INSERT INTO dbo.src (name, n) VALUES (N'a', 1), (N'b', 2)";

const OBJECTS: [&str; 8] = [
    SOURCE,
    "CREATE VIEW dbo.src_view AS SELECT id, name FROM dbo.src WHERE id > 0",
    "CREATE FUNCTION dbo.plus(@a int, @b decimal(10,2)) RETURNS int AS BEGIN RETURN @a + @b END",
    "CREATE FUNCTION dbo.listing(@n int) RETURNS TABLE AS RETURN SELECT id FROM dbo.src WHERE id > @n",
    "CREATE PROCEDURE dbo.touch @n int, @m int OUTPUT AS SET @m = @n",
    "CREATE SEQUENCE dbo.counter AS bigint START WITH 5 INCREMENT BY 2",
    "CREATE TYPE dbo.code FROM nvarchar(10) NOT NULL",
    "CREATE TYPE dbo.pairs AS TABLE (x int NOT NULL PRIMARY KEY, y nvarchar(5) NULL)",
];

async fn definition(
    state: &State,
    database: &str,
    object: &str,
    kind: &str,
) -> Result<String, String> {
    let result: Value = call(
        state,
        "definition",
        json!({ "database": database, "schema": "dbo", "object": object, "kind": kind, "signature": null }),
    )
    .await?;

    Ok(result["ddl"].as_str().expect("ddl").to_string())
}

#[tokio::test]
async fn objects_and_definitions() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &OBJECTS, |server, db| async move {
        let state: State = connected(&server, &db).await;
        let objects: Value = call(&state, "objects", json!({ "database": db, "schema": "dbo" }))
            .await
            .unwrap();
        assert_eq!(
            objects,
            json!([
                { "name": "src", "kind": "table" },
                { "name": "src_view", "kind": "view" },
                { "name": "listing", "kind": "function", "signature": "int" },
                { "name": "plus", "kind": "function", "signature": "int, decimal(10,2)" },
                { "name": "touch", "kind": "procedure", "signature": "int, int OUTPUT" },
                { "name": "counter", "kind": "sequence" },
                { "name": "code", "kind": "type" },
                { "name": "pairs", "kind": "type" },
            ])
        );

        for (object, kind, noun) in [
            ("src_view", "view", "VIEW"),
            ("plus", "function", "FUNCTION"),
            ("listing", "function", "FUNCTION"),
            ("touch", "procedure", "PROCEDURE"),
        ] {
            let ddl: String = definition(&state, &db, object, kind).await.unwrap();
            assert!(ddl.starts_with(&format!("CREATE OR ALTER {noun} dbo.{object}")), "{ddl}");
            execute(&state, &db, None, &ddl, 10).await.unwrap();
            assert_eq!(definition(&state, &db, object, kind).await.unwrap(), ddl);
        }

        let expected: [(&str, &str, String); 3] = [
            (
                "counter",
                "sequence",
                "CREATE SEQUENCE [dbo].[counter] AS bigint START WITH 5 INCREMENT BY 2 \
                 MINVALUE -9223372036854775808 MAXVALUE 9223372036854775807 NO CYCLE"
                    .to_string(),
            ),
            ("code", "type", "CREATE TYPE [dbo].[code] FROM nvarchar(10) NOT NULL".to_string()),
            (
                "pairs",
                "type",
                "CREATE TYPE [dbo].[pairs] AS TABLE (\n    [x] int NOT NULL,\n    [y] nvarchar(5) NULL,\n    PRIMARY KEY ([x])\n)"
                    .to_string(),
            ),
        ];
        for (object, kind, ddl) in expected {
            assert_eq!(definition(&state, &db, object, kind).await.unwrap(), ddl);
            let noun: &str = if kind == "type" { "TYPE" } else { "SEQUENCE" };
            execute(&state, &db, None, &format!("DROP {noun} dbo.{object}"), 10)
                .await
                .unwrap();
            execute(&state, &db, None, &ddl, 10).await.unwrap();
            assert_eq!(definition(&state, &db, object, kind).await.unwrap(), ddl);
        }

        let table: String = definition(&state, &db, "src", "table").await.unwrap();
        assert!(table.starts_with("CREATE TABLE [dbo].[src]"), "{table}");
        let err: String = definition(&state, &db, "src", "materialized_view").await.unwrap_err();
        assert_eq!(err, "Microsoft SQL Server has no materialized view to show");
        let err: String = definition(&state, &db, "nothing", "procedure").await.unwrap_err();
        assert_eq!(err, "No such procedure: dbo.nothing");
    })
    .await;
}

#[tokio::test]
async fn alter_rename_and_copy() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, &[SOURCE], |server, db| async move {
        let state: State = connected(&server, &db).await;
        let rename: Value = json!([{ "op": "rename_table", "name": "moved" }]);

        let preview: Value = alter(&state, &db, "src", rename.clone(), true)
            .await
            .unwrap();
        assert_eq!(
            preview["statements"],
            json!(["EXEC sp_rename N'[dbo].[src]', N'moved'"])
        );
        structure(&state, &db, "dbo", "src").await;
        alter(&state, &db, "src", rename, false).await.unwrap();
        let original: Value = structure(&state, &db, "dbo", "moved").await;

        let empty: Value = alter(
            &state,
            &db,
            "moved",
            json!([{ "op": "copy_table", "name": "empty", "data": false }]),
            false,
        )
        .await
        .unwrap();
        let statements: &Vec<Value> = empty["statements"].as_array().unwrap();
        assert_eq!(
            statements[0],
            "SELECT * INTO [dbo].[empty] FROM [dbo].[moved] WHERE 1 = 0"
        );
        assert_eq!(
            statements[1],
            "ALTER TABLE [dbo].[empty] ADD PRIMARY KEY CLUSTERED ([id])"
        );
        assert!(statements.contains(&json!(
            "CREATE NONCLUSTERED INDEX [src_name] ON [dbo].[empty] ([name])"
        )));
        assert!(statements.contains(&json!(
            "ALTER TABLE [dbo].[empty] ADD DEFAULT (N'x') FOR [name]"
        )));
        let copy: Value = structure(&state, &db, "dbo", "empty").await;
        assert_eq!(names(&copy["columns"]), names(&original["columns"]));
        assert_eq!(copy["primary_key"], json!(["id"]));
        assert_eq!(copy["indexes"].as_array().unwrap().len(), 2);
        assert_eq!(copy["checks"].as_array().unwrap().len(), 1);
        assert_eq!(copy["columns"][0]["default"], "IDENTITY(1,1)");
        assert_eq!(copy["columns"][1]["default"], "N'x'");
        assert_eq!(rows(&state, &db, "empty", "id").await["rows"], json!([]));

        let full: Value = alter(
            &state,
            &db,
            "moved",
            json!([{ "op": "copy_table", "name": "full", "data": true }]),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            full["statements"][0],
            "SELECT * INTO [dbo].[full] FROM [dbo].[moved]"
        );
        assert_eq!(
            rows(&state, &db, "full", "id").await["rows"],
            json!([["1", "a", "1", "2"], ["2", "b", "2", "4"]])
        );
        execute(
            &state,
            &db,
            None,
            "INSERT INTO dbo.[full] (name, n) VALUES (N'c', 3)",
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            rows(&state, &db, "full", "id").await["rows"][2],
            json!(["3", "c", "3", null])
        );

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &db, "require");
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        let copy: Value = json!([{ "op": "copy_table", "name": "other", "data": true }]);
        let err: String = alter(&read_only, &db, "moved", copy.clone(), false)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
        let preview: Value = alter(&read_only, &db, "moved", copy, true).await.unwrap();
        assert_eq!(
            preview["statements"][0],
            "SELECT * INTO [dbo].[other] FROM [dbo].[moved]"
        );
        let err: String = alter(
            &read_only,
            &db,
            "moved",
            json!([{ "op": "rename_table", "name": "x" }]),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "This connection is read-only");
    })
    .await;
}

const CLOSED: &str = "This result is closed. Run the statement again.";

fn series(last: u32) -> String {
    format!(
        "SELECT n, CONCAT('row ', n) AS label FROM (SELECT TOP ({last}) \
         ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS n \
         FROM sys.all_objects a CROSS JOIN sys.all_objects b) s ORDER BY n"
    )
}

async fn kept(
    state: &State,
    database: &str,
    session: Option<&str>,
    query_id: &str,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": database,
            "session": session,
            "query_id": query_id,
            "statement": statement,
            "limit": limit,
            "keep": true,
        }),
    )
    .await
}

async fn fetch(state: &State, query_id: &str, limit: u32) -> Result<Value, String> {
    call(
        state,
        "fetch",
        json!({ "query_id": query_id, "limit": limit }),
    )
    .await
}

fn numbers(result: &Value) -> Vec<u32> {
    result["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row[0].as_str().expect("number").parse().expect("integer"))
        .collect()
}

async fn selects(state: &State, database: &str, session: &str, number: &str) {
    let result: Value = execute(
        state,
        database,
        Some(session),
        &format!("SELECT {}", number),
        10,
    )
    .await
    .unwrap();
    assert_eq!(result["rows"], json!([[number]]));
}

#[tokio::test]
async fn fetch_pages() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;

    let first: Value = kept(&state, db, Some("k"), "pages", &series(2500), 1000)
        .await
        .unwrap();
    assert_eq!(first["more"], true);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["columns"][0]["name"], "n");
    assert_eq!(numbers(&first), (1..=1000).collect::<Vec<u32>>());
    let second: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(second["more"], true);
    assert_eq!(numbers(&second), (1001..=2000).collect::<Vec<u32>>());
    let last: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(last["more"], false);
    assert_eq!(numbers(&last), (2001..=2500).collect::<Vec<u32>>());
    assert_eq!(last["rows"][499], json!(["2500", "row 2500"]));
    assert_eq!(fetch(&state, "pages", 1000).await.unwrap_err(), CLOSED);
    selects(&state, db, "k", "1").await;

    let exact: Value = kept(&state, db, Some("k"), "exact", &series(1000), 1000)
        .await
        .unwrap();
    assert_eq!(exact["more"], false);
    assert_eq!(exact["truncated"], false);
    assert_eq!(fetch(&state, "exact", 10).await.unwrap_err(), CLOSED);

    let unkept: Value = execute(&state, db, Some("k"), &series(2500), 1000)
        .await
        .unwrap();
    assert_eq!(unkept["more"], false);
    assert_eq!(unkept["truncated"], true);
    let shared: Value = kept(&state, db, None, "shared", &series(2500), 1000)
        .await
        .unwrap();
    assert_eq!(shared["more"], false);

    let small: Value = kept(&state, db, Some("k"), "small", &series(2500), 7)
        .await
        .unwrap();
    assert_eq!(small["more"], true);
    let page: Value = fetch(&state, "small", 3).await.unwrap();
    assert_eq!(numbers(&page), vec![8, 9, 10]);
    let rest: Value = fetch(&state, "small", 100_000).await.unwrap();
    assert_eq!(rest["more"], false);
    assert_eq!(numbers(&rest), (11..=2500).collect::<Vec<u32>>());

    let limited: Value = execute(&state, db, Some("k"), &series(100_001), 100_000)
        .await
        .unwrap();
    assert_eq!(limited["rows"].as_array().unwrap().len(), 100_000);
    assert_eq!(limited["rows"][99_999], json!(["100000", "row 100000"]));
    assert_eq!(limited["truncated"], true);
    let err: String = execute(&state, db, Some("k"), "SELECT 1", 100_001)
        .await
        .unwrap_err();
    assert_eq!(err, "limit must be between 1 and 100000");
}

#[tokio::test]
async fn fetch_releases() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;
    let rows: String = series(200_000);

    kept(&state, db, Some("k"), "closing", &rows, 10)
        .await
        .unwrap();
    let closed: Value = call(&state, "close_result", json!({ "query_id": "closing" }))
        .await
        .unwrap();
    assert_eq!(closed, json!({}));
    assert_eq!(fetch(&state, "closing", 10).await.unwrap_err(), CLOSED);
    let unknown: Value = call(&state, "close_result", json!({ "query_id": "nothing" }))
        .await
        .unwrap();
    assert_eq!(unknown, json!({}));
    selects(&state, db, "k", "1").await;

    kept(&state, db, Some("k"), "replaced", &rows, 10)
        .await
        .unwrap();
    kept(&state, db, Some("o"), "other", &rows, 10)
        .await
        .unwrap();
    selects(&state, db, "k", "2").await;
    assert_eq!(fetch(&state, "replaced", 10).await.unwrap_err(), CLOSED);
    let other: Value = fetch(&state, "other", 10).await.unwrap();
    assert_eq!(numbers(&other), (11..=20).collect::<Vec<u32>>());

    kept(&state, db, Some("k"), "explained", &rows, 10)
        .await
        .unwrap();
    call(
        &state,
        "explain",
        json!({
            "database": db,
            "session": "k",
            "query_id": random(),
            "statement": "SELECT 1",
            "analyze": false,
        }),
    )
    .await
    .unwrap();
    assert_eq!(fetch(&state, "explained", 10).await.unwrap_err(), CLOSED);

    kept(&state, db, Some("k"), "ending", &rows, 10)
        .await
        .unwrap();
    call(&state, "end_session", json!({ "session": "k" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "ending", 10).await.unwrap_err(), CLOSED);
    selects(&state, db, "k", "3").await;

    kept(&state, db, Some("k"), "cancelled", &rows, 10)
        .await
        .unwrap();
    call(&state, "cancel", json!({ "query_id": "cancelled" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "cancelled", 10).await.unwrap_err(), CLOSED);
    selects(&state, db, "k", "4").await;
    selects(&state, db, "o", "5").await;
    assert_eq!(fetch(&state, "other", 10).await.unwrap_err(), CLOSED);
}

#[tokio::test]
async fn fetch_in_transaction() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    let state: State = connected(&server, &server.database).await;
    let db: &str = &server.database;
    execute(&state, db, Some("t"), "BEGIN TRANSACTION", 10)
        .await
        .unwrap();
    execute(
        &state,
        db,
        Some("t"),
        "CREATE TABLE #notes (id int); INSERT INTO #notes VALUES (1)",
        10,
    )
    .await
    .unwrap();
    let first: Value = kept(&state, db, Some("t"), "inside", &series(200_000), 100)
        .await
        .unwrap();
    assert_eq!(first["more"], true);
    let next: Value = fetch(&state, "inside", 100).await.unwrap();
    assert_eq!(numbers(&next), (101..=200).collect::<Vec<u32>>());

    let count: Value = execute(
        &state,
        db,
        Some("t"),
        "SELECT COUNT(*), @@TRANCOUNT FROM #notes",
        10,
    )
    .await
    .unwrap();
    assert_eq!(count["rows"], json!([["1", "1"]]));
    assert_eq!(fetch(&state, "inside", 100).await.unwrap_err(), CLOSED);
    execute(&state, db, Some("t"), "ROLLBACK", 10)
        .await
        .unwrap();

    let reader: State = State::default();
    let mut params: Value = connect_params(&server, db, "require");
    params["read_only"] = json!(true);
    call(&reader, "connect", params).await.unwrap();
    let first: Value = kept(&reader, db, Some("r"), "read", &series(2500), 1000)
        .await
        .unwrap();
    assert_eq!(first["more"], true);
    let next: Value = fetch(&reader, "read", 2000).await.unwrap();
    assert_eq!(next["more"], false);
    assert_eq!(numbers(&next), (1001..=2500).collect::<Vec<u32>>());
    selects(&reader, db, "r", "6").await;
}
