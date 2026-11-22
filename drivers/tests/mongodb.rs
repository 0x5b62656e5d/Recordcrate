use bson::{Bson, DateTime, Document, doc, oid::ObjectId};
use drivers::handler::{self, State};
use mongodb::{Client, Database};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;

struct Server {
    host: String,
    password: String,
    port: Option<u16>,
    url: String,
    user: String,
}

fn server() -> Option<Server> {
    dotenv::dotenv().ok();
    let url: String = match std::env::var("MONGODB_URL") {
        Ok(url) => url.trim().trim_matches('"').trim_matches('\'').to_string(),
        Err(_) => {
            println!("skipping: MONGODB_URL is not set");

            return None;
        }
    };
    let rest: &str = url.split_once("://").expect("scheme").1;
    let authority: &str = rest.split(['/', '?']).next().unwrap_or_default();
    let (credentials, address): (&str, &str) = authority.rsplit_once('@').expect("credentials");
    let (user, password): (&str, &str) = credentials.split_once(':').expect("password");
    let (host, port): (&str, Option<u16>) = match address.rsplit_once(':') {
        Some((host, port)) => (host, Some(port.parse().expect("port"))),
        None => (address, None),
    };
    assert!(
        host != "localhost" && !host.starts_with("127.") && host != "::1" && host != "[::1]",
        "refusing to test against a local server"
    );

    Some(Server {
        host: host.to_string(),
        password: decode(password),
        port,
        user: decode(user),
        url: url.clone(),
    })
}

fn decode(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut decoded: Vec<u8> = Vec::new();
    let mut index: usize = 0;
    while index < bytes.len() {
        let escaped: Option<u8> = match bytes[index] {
            b'%' if index + 3 <= bytes.len() => {
                u8::from_str_radix(&text[index + 1..index + 3], 16).ok()
            }
            _ => None,
        };
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }

    String::from_utf8(decoded).expect("utf-8")
}

fn connect_params(server: &Server, database: &str, mode: &str) -> Value {
    json!({
        "engine": "mongodb",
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

async fn admin(server: &Server) -> Client {
    Client::with_uri_str(&server.url)
        .await
        .expect("admin client")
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
        connect_params(server, database, "disable"),
    )
    .await
    .expect("connect");

    state
}

fn people() -> Vec<Document> {
    vec![
        doc! { "_id": 1, "name": "Ada", "age": 36, "tags": ["math"], "address": { "city": "London", "zip": 1 } },
        doc! { "_id": 2, "name": "Grace", "age": 85.5, "joined": DateTime::from_millis(1_762_768_812_000) },
        doc! { "_id": 3, "name": "Linus", "nick": Bson::Null },
    ]
}

async fn seed(database: &Database) {
    database
        .collection::<Document>("people")
        .insert_many(people())
        .await
        .expect("seed people");
    let items: Vec<Document> = (0..25)
        .map(|n| doc! { "_id": ObjectId::new(), "n": n })
        .collect();
    database
        .collection::<Document>("items")
        .insert_many(items)
        .await
        .expect("seed items");
    database
        .run_command(doc! {
            "create": "adults",
            "viewOn": "people",
            "pipeline": [{ "$match": { "age": { "$gte": 40 } } }],
        })
        .await
        .expect("seed view");
}

async fn with_scratch<F, Fut>(server: Server, body: F)
where
    F: FnOnce(Arc<Server>, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let name: String = format!("recordcrate_test_{}", random());
    assert!(name.starts_with("recordcrate_test_"));
    let client: Client = admin(&server).await;
    let database: Database = client.database(&name);
    seed(&database).await;

    let server: Arc<Server> = Arc::new(server);
    let outcome = tokio::spawn(body(Arc::clone(&server), name.clone())).await;

    database.drop().await.expect("drop scratch database");
    if let Err(err) = outcome {
        std::panic::resume_unwind(err.into_panic());
    }
}

fn browse(database: &str, object: &str, extra: Value) -> Value {
    let mut params: Value = json!({
        "database": database,
        "schema": null,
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

fn names(page: &Value) -> Vec<String> {
    page["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .map(|column| column["name"].as_str().expect("name").to_string())
        .collect()
}

#[tokio::test]
async fn catalog_and_browse() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = State::default();
        let connected: Value = call(&state, "connect", connect_params(&server, &name, "disable"))
            .await
            .expect("connect");
        assert_eq!(connected["database"], name.as_str());
        assert!(connected["server"].as_str().unwrap().starts_with("MongoDB "));

        let databases: Value = call(&state, "databases", Value::Null).await.expect("databases");
        assert!(databases.as_array().unwrap().contains(&json!({ "name": name })));
        assert!(!databases.as_array().unwrap().contains(&json!({ "name": "local" })));

        let objects: Value = call(&state, "objects", json!({ "database": name, "schema": null }))
            .await
            .expect("objects");
        assert_eq!(
            objects,
            json!([
                { "name": "adults", "kind": "view" },
                { "name": "items", "kind": "table" },
                { "name": "people", "kind": "table" },
            ])
        );

        let page: Value = call(&state, "browse", browse(&name, "people", json!({})))
            .await
            .expect("browse");
        assert_eq!(
            names(&page),
            ["_id", "name", "age", "tags", "address", "joined", "nick"]
        );
        assert_eq!(page["primary_key"], json!(["_id"]));
        assert_eq!(page["total"], json!({ "count": 3, "exact": true }));
        assert_eq!(page["next_page"], Value::Null);
        assert_eq!(
            described(&page, "_id"),
            json!({ "name": "_id", "type": "int", "kind": "integer", "nullable": false, "default": "ObjectId()", "values": null, "references": null })
        );
        assert_eq!(described(&page, "age")["type"], "int | double");
        assert_eq!(described(&page, "age")["kind"], "float");
        assert_eq!(described(&page, "age")["nullable"], true);
        assert_eq!(described(&page, "tags")["kind"], "json");
        assert_eq!(described(&page, "address")["type"], "object");
        assert_eq!(described(&page, "joined")["kind"], "timestamp");
        assert_eq!(described(&page, "nick")["type"], "null");
        assert_eq!(
            page["rows"][0],
            json!(["1", "Ada", "36", "[\"math\"]", "{\"city\":\"London\",\"zip\":1}", null, null])
        );
        assert_eq!(column(&page, 1, "age"), "85.5");
        assert_eq!(column(&page, 1, "joined"), "2025-11-10 10:00:12+00:00");
        assert_eq!(column(&page, 2, "nick"), Value::Null);
        assert_eq!(column(&page, 2, "age"), Value::Null);

        let view: Value = call(&state, "browse", browse(&name, "adults", json!({})))
            .await
            .expect("browse view");
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(view["total"], Value::Null);
        assert!(described(&view, "name").get("nullable").is_none());
        assert_eq!(column(&view, 0, "name"), "Grace");

        let missing: String = call(&state, "browse", browse(&name, "nothing", json!({})))
            .await
            .unwrap_err();
        assert_eq!(missing, "No such collection: nothing");
    })
    .await;
}

#[tokio::test]
async fn browse_filters_sorts_and_pages() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;

        let filtered: Value = call(
            &state,
            "browse",
            browse(&name, "people", json!({ "filter": "{age: {$gt: 40},}" })),
        )
        .await
        .expect("filter");
        assert_eq!(filtered["rows"].as_array().unwrap().len(), 1);
        assert_eq!(column(&filtered, 0, "name"), "Grace");
        assert_eq!(filtered["total"], json!({ "count": 1, "exact": true }));
        assert_eq!(names(&filtered), ["_id", "name", "age", "joined"]);

        let regex: Value = call(
            &state,
            "browse",
            browse(
                &name,
                "people",
                json!({ "filter": "{ name: /^li/i, 'nick': null }" }),
            ),
        )
        .await
        .expect("regex filter");
        assert_eq!(column(&regex, 0, "name"), "Linus");

        let empty: Value = call(
            &state,
            "browse",
            browse(&name, "people", json!({ "filter": "{ name: 'nobody' }" })),
        )
        .await
        .expect("empty filter");
        assert_eq!(names(&empty), ["_id"]);
        assert_eq!(empty["rows"], json!([]));

        let invalid: String = call(
            &state,
            "browse",
            browse(&name, "people", json!({ "filter": "{ age: }" })),
        )
        .await
        .unwrap_err();
        assert_eq!(invalid, "Expected a value at \"}\"");

        let operator: String = call(
            &state,
            "browse",
            browse(
                &name,
                "people",
                json!({ "filter": "{ age: { $nope: 1 } }" }),
            ),
        )
        .await
        .unwrap_err();
        assert!(operator.contains("$nope"), "{}", operator);

        let sorted: Value = call(
            &state,
            "browse",
            browse(
                &name,
                "people",
                json!({ "sort": [{ "column": "age", "descending": true }] }),
            ),
        )
        .await
        .expect("sort");
        let order: Vec<Value> = (0..3).map(|row| column(&sorted, row, "name")).collect();
        assert_eq!(order, [json!("Grace"), json!("Ada"), json!("Linus")]);

        let first: Value = call(
            &state,
            "browse",
            browse(&name, "items", json!({ "limit": 10 })),
        )
        .await
        .expect("first page");
        assert_eq!(first["rows"].as_array().unwrap().len(), 10);
        assert_eq!(first["next_page"], "10");
        assert_eq!(column(&first, 0, "n"), "0");
        assert_eq!(described(&first, "_id")["type"], "objectId");
        assert_eq!(column(&first, 0, "_id").as_str().unwrap().len(), 24);

        let last: Value = call(
            &state,
            "browse",
            browse(&name, "items", json!({ "limit": 10, "page": "20" })),
        )
        .await
        .expect("last page");
        assert_eq!(last["rows"].as_array().unwrap().len(), 5);
        assert_eq!(last["next_page"], Value::Null);
        assert_eq!(column(&last, 0, "n"), "20");
    })
    .await;
}

#[tokio::test]
async fn connection_settings() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    let state: State = State::default();
    let prefer: Value = call(&state, "connect", connect_params(&server, "", "prefer"))
        .await
        .expect("prefer falls back to plain");
    assert!(prefer["database"].is_string());

    let mut wrong: Value = connect_params(&server, "", "disable");
    wrong["password"] = json!("definitely-not-the-password");
    let failed: String = call(&state, "connect", wrong).await.unwrap_err();
    assert!(failed.contains("Authentication failed"), "{}", failed);

    let mut source: Value = connect_params(&server, "", "disable");
    source["options"] = json!({ "authSource": "nowhere" });
    assert!(call(&state, "connect", source).await.is_err());

    let mut explicit: Value = connect_params(&server, "", "disable");
    explicit["options"] = json!({ "authSource": "admin", "appName": "tests" });
    call(&state, "connect", explicit)
        .await
        .expect("explicit auth source");

    let mut tunnelled: Value = connect_params(&server, "", "verify-full");
    tunnelled["tls"]["server_name"] = json!("db.example.com");
    let refused: String = call(&state, "connect", tunnelled).await.unwrap_err();
    assert!(refused.contains("SSH tunnel"), "{}", refused);
}
