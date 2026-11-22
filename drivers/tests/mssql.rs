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
        let databases: Value = call(&state, "databases", json!({})).await.unwrap();
        assert!(!databases.as_array().unwrap().is_empty(), "{}", mode);
        println!("{}: connected", mode);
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
