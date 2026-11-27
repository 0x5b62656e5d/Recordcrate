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
        connect_params(server, database, "disable"),
    )
    .await
    .expect("connect");

    state
}

fn people() -> Vec<Document> {
    vec![
        doc! { "_id": 1, "name": "Ada", "age": 36, "tags": ["math"], "address": { "zip": 1, "city": "London" } },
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
                { "name": "items", "kind": "table" },
                { "name": "people", "kind": "table" },
                { "name": "adults", "kind": "view" },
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
            json!(["1", "Ada", "36", "[\"math\"]", "{\"zip\":1,\"city\":\"London\"}", null, null])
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

async fn execute(state: &State, database: &str, statement: &str) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": database,
            "session": null,
            "query_id": random(),
            "statement": statement,
            "limit": 100,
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

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;

        let found: Value = execute(
            &state,
            &name,
            "db.people.find({ age: { $exists: true } }, { name: 1 }).sort({ age: -1 }).limit(5).skip(0);",
        )
        .await
        .expect("find");
        assert_eq!(names(&found), ["_id", "name"]);
        assert_eq!(found["rows"], json!([["2", "Grace"], ["1", "Ada"]]));
        assert!(found["columns"][0].get("nullable").is_none());
        assert_eq!(found["truncated"], false);

        let one: Value = execute(&state, &name, "db.getCollection('people').findOne({ _id: 3 })")
            .await
            .expect("findOne");
        assert_eq!(column(&one, 0, "name"), "Linus");

        let capped: Value = call(
            &state,
            "execute",
            json!({ "database": name, "session": null, "query_id": random(), "statement": "db.items.find()", "limit": 10 }),
        )
        .await
        .expect("capped find");
        assert_eq!(capped["rows"].as_array().unwrap().len(), 10);
        assert_eq!(capped["truncated"], true);

        let grouped: Value = execute(
            &state,
            &name,
            "db.items.aggregate([\n  { $group: { _id: null, total: { $sum: '$n' } } },\n  { $project: { _id: 0, total: 1 } },\n])",
        )
        .await
        .expect("aggregate");
        assert_eq!(grouped["rows"], json!([["300"]]));
        assert_eq!(described(&grouped, "total")["kind"], "integer");

        let documents: Value = execute(&state, &name, "db.aggregate([{ $documents: [{ a: 1 }, { a: 2 }] }])")
            .await
            .expect("database aggregate");
        assert_eq!(documents["rows"], json!([["1"], ["2"]]));

        let counted: Value = execute(&state, &name, "db.items.countDocuments({ n: { $lt: 5 } })")
            .await
            .expect("count");
        assert_eq!(counted["rows"], json!([["5"]]));

        let distinct: Value = execute(&state, &name, "db.people.distinct('name', { _id: { $lte: 2 } })")
            .await
            .expect("distinct");
        assert_eq!(names(&distinct), ["name"]);
        assert_eq!(distinct["rows"], json!([["Ada"], ["Grace"]]));

        let inserted: Value = execute(
            &state,
            &name,
            "db.people.insertOne({ _id: 10, name: 'Edsger', born: ISODate('1930-05-11'), big: NumberLong(9007199254740993), price: NumberDecimal('1.10'), id: ObjectId('64b7f0c2a1b2c3d4e5f60718'), pattern: /^e/i, at: new Date(0), ok: true, },)",
        )
        .await
        .expect("insertOne");
        assert_eq!(inserted["rows"], json!([["10"]]));
        assert_eq!(inserted["affected"], 1);
        let stored: Value = execute(&state, &name, "db.people.findOne({ _id: 10 })")
            .await
            .expect("stored");
        assert_eq!(column(&stored, 0, "born"), "1930-05-11 00:00:00+00:00");
        assert_eq!(described(&stored, "big")["type"], "long");
        assert_eq!(column(&stored, 0, "big"), "9007199254740993");
        assert_eq!(described(&stored, "price")["type"], "decimal");
        assert_eq!(column(&stored, 0, "price"), "1.10");
        assert_eq!(column(&stored, 0, "id"), "64b7f0c2a1b2c3d4e5f60718");
        assert_eq!(described(&stored, "pattern")["type"], "regex");
        assert_eq!(column(&stored, 0, "at"), "1970-01-01 00:00:00+00:00");

        let many: Value = execute(&state, &name, "db.people.insertMany([{ _id: 11 }, { _id: 12 }])")
            .await
            .expect("insertMany");
        assert_eq!(many["rows"], json!([["[11,12]"]]));
        assert_eq!(many["affected"], 2);

        let updated: Value = execute(&state, &name, "db.people.updateOne({ _id: 11 }, { $set: { name: \"Barbara\" } })")
            .await
            .expect("updateOne");
        assert_eq!(names(&updated), ["matchedCount", "modifiedCount", "upsertedId"]);
        assert_eq!(updated["rows"], json!([["1", "1", null]]));
        assert_eq!(updated["affected"], 1);

        let upserted: Value = execute(&state, &name, "db.people.updateOne({ _id: 13 }, { $set: { name: 'New' } }, { upsert: true })")
            .await
            .expect("upsert");
        assert_eq!(upserted["rows"], json!([["0", "0", "13"]]));

        let piped: Value = execute(&state, &name, "db.people.updateMany({ _id: { $gte: 11 } }, [{ $set: { flag: true } }])")
            .await
            .expect("updateMany");
        assert_eq!(piped["rows"], json!([["3", "3", null]]));

        let replaced: Value = execute(&state, &name, "db.people.replaceOne({ _id: 12 }, { name: 'Replaced' })")
            .await
            .expect("replaceOne");
        assert_eq!(replaced["affected"], 1);

        let deleted: Value = execute(&state, &name, "db.people.deleteOne({ _id: 13 })")
            .await
            .expect("deleteOne");
        assert_eq!(deleted["rows"], json!([["1"]]));
        let cleared: Value = execute(&state, &name, "db.people.deleteMany({ _id: { $gte: 10 } })")
            .await
            .expect("deleteMany");
        assert_eq!(cleared["affected"], 3);

        let index: Value = execute(&state, &name, "db.people.createIndex({ name: 1, age: -1 }, { unique: true })")
            .await
            .expect("createIndex");
        assert_eq!(index["rows"], json!([["name_1_age_-1"]]));
        let dropped: Value = execute(&state, &name, "db.people.dropIndex('name_1_age_-1')")
            .await
            .expect("dropIndex");
        assert_eq!(dropped["columns"], json!([]));

        let command: Value = execute(&state, &name, "db.runCommand({ ping: 1 })")
            .await
            .expect("runCommand");
        assert_eq!(column(&command, 0, "ok"), "1");

        let collections: Value = execute(&state, &name, "db.getCollectionNames()")
            .await
            .expect("getCollectionNames");
        assert_eq!(collections["rows"], json!([["adults"], ["items"], ["people"]]));
        let shown: Value = execute(&state, &name, "show collections")
            .await
            .expect("show collections");
        assert_eq!(shown["rows"], collections["rows"]);
        let databases: Value = execute(&state, &name, "show dbs").await.expect("show dbs");
        assert_eq!(names(&databases), ["name", "sizeOnDisk", "empty"]);
        assert!(databases["rows"].as_array().unwrap().iter().any(|row| row[0] == name.as_str()));

        execute(&state, &name, "db.items.drop()").await.expect("drop");
        let after: Value = execute(&state, &name, "show collections").await.expect("after drop");
        assert_eq!(after["rows"], json!([["adults"], ["people"]]));

        let unsupported: String = execute(&state, &name, "SELECT 1").await.unwrap_err();
        assert!(unsupported.starts_with("Supported statements are db.<collection>.find"), "{}", unsupported);
        let unknown: String = execute(&state, &name, "db.people.bulkWrite([])").await.unwrap_err();
        assert!(unknown.starts_with("Supported statements"), "{}", unknown);
        let chained: String = execute(&state, &name, "db.people.find().toArray()").await.unwrap_err();
        assert_eq!(chained, "find() can't be followed by .toArray(); use .sort(), .limit(), .skip()");
        let syntax: String = execute(&state, &name, "db.people.find({ name: 'x' ").await.unwrap_err();
        assert_eq!(syntax, "Expected '}' at the end");
        let server_error: String = execute(&state, &name, "db.people.find({ $bad: 1 })").await.unwrap_err();
        assert!(server_error.contains("$bad"), "{}", server_error);
    })
    .await;
}

#[tokio::test]
async fn execute_read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &name, "disable");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");

        for statement in [
            "db.people.find()",
            "db.people.aggregate([{ $match: {} }])",
            "db.people.countDocuments()",
            "db.runCommand({ ping: 1 })",
            "show collections",
        ] {
            execute(&state, &name, statement)
                .await
                .unwrap_or_else(|err| panic!("{}: {}", statement, err));
        }
        for statement in [
            "db.people.insertOne({ _id: 9 })",
            "db.people.updateMany({}, { $set: { a: 1 } })",
            "db.people.deleteMany({})",
            "db.people.aggregate([{ $out: 'copy' }])",
            "db.runCommand({ drop: 'people' })",
            "db.people.createIndex({ a: 1 })",
            "db.people.drop()",
        ] {
            assert_eq!(
                execute(&state, &name, statement).await.unwrap_err(),
                "This connection is read-only",
                "{}",
                statement
            );
        }
    })
    .await;
}

#[tokio::test]
async fn execute_cancel() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;
        let query_id: String = random();
        let running = {
            let state: State = Arc::clone(&state);
            let name: String = name.clone();
            let query_id: String = query_id.clone();
            tokio::spawn(async move {
                call(
                    &state,
                    "execute",
                    json!({
                        "database": name,
                        "session": null,
                        "query_id": query_id,
                        "statement": "db.people.aggregate([{ $set: { a: { $range: [0, 20000] }, b: { $range: [0, 20000] } } }, { $unwind: '$a' }, { $unwind: '$b' }, { $count: 'n' }])",
                        "limit": 100,
                    }),
                )
                .await
            })
        };

        let client: Client = admin(&server).await;
        let comment: String = format!("recordcrate:{}", query_id);
        let filter: Document = doc! { "currentOp": 1, "command.comment": comment.as_str() };
        let mut seen: bool = false;
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let reply: Document = client.database("admin").run_command(filter.clone()).await.expect("currentOp");
            if !reply.get_array("inprog").expect("inprog").is_empty() {
                seen = true;

                break;
            }
        }
        assert!(seen, "the query never showed up on the server");

        let started: std::time::Instant = std::time::Instant::now();
        call(&state, "cancel", json!({ "query_id": query_id })).await.expect("cancel");
        let outcome: Result<Value, String> = running.await.expect("join");
        assert_eq!(outcome.unwrap_err(), "Query cancelled");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        let mut gone: bool = false;
        for _ in 0..30 {
            let reply: Document = client.database("admin").run_command(filter.clone()).await.expect("currentOp");
            if reply.get_array("inprog").expect("inprog").is_empty() {
                gone = true;

                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(gone, "the server kept running the cancelled query");

        call(&state, "cancel", json!({ "query_id": query_id })).await.expect("cancel again");
    })
    .await;
}

async fn apply(
    state: &State,
    database: &str,
    object: &str,
    preview: bool,
    changes: Value,
) -> Result<Value, String> {
    call(
        state,
        "apply",
        json!({ "database": database, "schema": null, "object": object, "preview": preview, "changes": changes }),
    )
    .await
}

#[tokio::test]
async fn apply_changes() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let client: Client = admin(&server).await;
        let typed = client.database(&name).collection::<Document>("typed");
        let id: ObjectId = ObjectId::parse_str("64b7f0c2a1b2c3d4e5f60718").unwrap();
        let reference: ObjectId = ObjectId::parse_str("64b7f0c2a1b2c3d4e5f60719").unwrap();
        typed
            .insert_one(doc! {
                "_id": id,
                "i": 5,
                "l": 7_i64,
                "d": 1.5,
                "dec": "2.50".parse::<bson::Decimal128>().unwrap(),
                "b": true,
                "dt": DateTime::from_millis(0),
                "s": "text",
                "o": { "a": 1, "ref": reference },
                "arr": [1, 2],
                "n": Bson::Null,
                "gone": "x",
            })
            .await
            .expect("seed typed");
        let state: State = connected(&server, &name).await;

        let page: Value = call(&state, "browse", browse(&name, "typed", json!({})))
            .await
            .expect("browse typed");
        let object: String = column(&page, 0, "o").as_str().unwrap().replace("\"a\":1", "\"a\":2");
        assert!(object.contains("$oid"), "{}", object);

        let changes: Value = json!([
            {
                "op": "update",
                "match": { "_id": "64b7f0c2a1b2c3d4e5f60718" },
                "values": {
                    "i": "6", "l": "8", "d": "2", "dec": "3.75", "b": "false",
                    "dt": "2026-01-02 03:04:05+00:00", "s": "42", "o": object,
                    "arr": "[3, { x: 'y' }]", "n": "7", "gone": null,
                },
                "defaults": [],
            },
            { "op": "insert", "match": null, "values": { "i": "9", "s": "hello" }, "defaults": ["_id"] },
            { "op": "delete", "match": { "_id": "3" }, "values": {}, "defaults": [] },
        ]);
        let preview: Value = apply(&state, &name, "typed", true, json!([changes[0].clone()]))
            .await
            .expect("preview update");
        assert_eq!(preview["affected"], Value::Null);
        assert_eq!(
            preview["statements"][0],
            "db.typed.updateOne({ _id: ObjectId(\"64b7f0c2a1b2c3d4e5f60718\") }, { $set: { i: 6, l: NumberLong(8), d: 2.0, dec: NumberDecimal(\"3.75\"), b: false, dt: ISODate(\"2026-01-02T03:04:05Z\"), s: \"42\", o: { a: 2, ref: ObjectId(\"64b7f0c2a1b2c3d4e5f60719\") }, arr: [3, { x: \"y\" }], n: 7, gone: null } })"
        );
        assert_eq!(typed.find_one(doc! {}).await.unwrap().unwrap().get_i32("i").unwrap(), 5);

        let inserts: Value = apply(&state, &name, "typed", true, json!([changes[1].clone()]))
            .await
            .expect("preview insert");
        assert_eq!(inserts["statements"][0], "db.typed.insertOne({ i: 9, s: \"hello\" })");
        let deletes: Value = apply(&state, &name, "people", true, json!([changes[2].clone()]))
            .await
            .expect("preview delete");
        assert_eq!(deletes["statements"][0], "db.people.deleteOne({ _id: 3 })");

        let applied: Value = apply(&state, &name, "typed", false, json!([changes[0].clone(), changes[1].clone()]))
            .await
            .expect("apply");
        assert_eq!(applied["affected"], 2);
        let stored: Document = typed.find_one(doc! { "_id": id }).await.unwrap().unwrap();
        assert_eq!(stored.get("i"), Some(&Bson::Int32(6)));
        assert_eq!(stored.get("l"), Some(&Bson::Int64(8)));
        assert_eq!(stored.get("d"), Some(&Bson::Double(2.0)));
        assert_eq!(stored.get("dec"), Some(&Bson::Decimal128("3.75".parse().unwrap())));
        assert_eq!(stored.get("b"), Some(&Bson::Boolean(false)));
        assert_eq!(stored.get("dt"), Some(&Bson::DateTime(DateTime::parse_rfc3339_str("2026-01-02T03:04:05Z").unwrap())));
        assert_eq!(stored.get("s"), Some(&Bson::String("42".to_string())));
        assert_eq!(stored.get("o"), Some(&Bson::Document(doc! { "a": 2, "ref": reference })));
        assert_eq!(stored.get("arr"), Some(&Bson::Array(vec![Bson::Int32(3), Bson::Document(doc! { "x": "y" })])));
        assert_eq!(stored.get("n"), Some(&Bson::Int32(7)));
        assert_eq!(stored.get("gone"), Some(&Bson::Null));
        let added: Document = typed.find_one(doc! { "s": "hello" }).await.unwrap().unwrap();
        assert_eq!(added.get("i"), Some(&Bson::Int32(9)));
        assert!(matches!(added.get("_id"), Some(Bson::ObjectId(_))));

        apply(&state, &name, "people", false, json!([changes[2].clone()]))
            .await
            .expect("delete");
        let people = client.database(&name).collection::<Document>("people");
        assert_eq!(people.count_documents(doc! {}).await.unwrap(), 2);

        let missing: String = apply(
            &state,
            &name,
            "people",
            false,
            json!([{ "op": "update", "match": { "_id": "999" }, "values": { "name": "x" }, "defaults": [] }]),
        )
        .await
        .unwrap_err();
        assert_eq!(missing, "Change 1: No document has _id 999");

        let invalid: String = apply(
            &state,
            &name,
            "typed",
            false,
            json!([{ "op": "update", "match": { "_id": "64b7f0c2a1b2c3d4e5f60718" }, "values": { "i": "six" }, "defaults": [] }]),
        )
        .await
        .unwrap_err();
        assert_eq!(invalid, "Change 1: Invalid int: six");

        let defaults: String = apply(
            &state,
            &name,
            "typed",
            false,
            json!([{ "op": "insert", "match": null, "values": {}, "defaults": ["s"] }]),
        )
        .await
        .unwrap_err();
        assert!(defaults.starts_with("Change 1: MongoDB fields have no defaults"), "{}", defaults);

        let duplicate: Value = json!({ "op": "insert", "match": null, "values": { "_id": "50" }, "defaults": [] });
        let partial: String = apply(&state, &name, "people", false, json!([duplicate.clone(), duplicate]))
            .await
            .unwrap_err();
        let hello: Document = client.database("admin").run_command(doc! { "hello": 1 }).await.unwrap();
        assert!(partial.starts_with("Change 2: E11000"), "{}", partial);
        match hello.contains_key("setName") {
            true => assert!(!partial.contains("already applied"), "{}", partial),
            false => assert!(partial.ends_with("(change 1 already applied)"), "{}", partial),
        }
    })
    .await;
}

#[tokio::test]
async fn apply_read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &name, "disable");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");

        let changes: Value =
            json!([{ "op": "delete", "match": { "_id": "1" }, "values": {}, "defaults": [] }]);
        let preview: Value = apply(&state, &name, "people", true, changes.clone())
            .await
            .expect("preview");
        assert_eq!(
            preview["statements"],
            json!(["db.people.deleteOne({ _id: 1 })"])
        );
        let refused: String = apply(&state, &name, "people", false, changes)
            .await
            .unwrap_err();
        assert_eq!(refused, "This connection is read-only");
    })
    .await;
}

async fn structure(state: &State, database: &str, object: &str) -> Value {
    call(
        state,
        "structure",
        json!({ "database": database, "schema": null, "object": object }),
    )
    .await
    .expect("structure")
}

async fn alter(
    state: &State,
    database: &str,
    object: &str,
    preview: bool,
    changes: Value,
) -> Result<Value, String> {
    call(
        state,
        "alter",
        json!({ "database": database, "schema": null, "object": object, "preview": preview, "changes": changes }),
    )
    .await
}

fn index_named(shape: &Value, name: &str) -> Option<Value> {
    shape["indexes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|index| index["name"] == name)
        .cloned()
}

#[tokio::test]
async fn structure_of_collection_and_view() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let client: Client = admin(&server).await;
        let database: Database = client.database(&name);
        database
            .run_command(doc! {
                "createIndexes": "people",
                "indexes": [
                    { "key": { "name": 1 }, "name": "name_1", "unique": true, "sparse": true },
                    { "key": { "age": -1, "name": 1 }, "name": "age_-1_name_1" },
                    { "key": { "joined": 1 }, "name": "joined_1", "expireAfterSeconds": 3600 },
                ],
            })
            .await
            .expect("indexes");
        database
            .run_command(doc! { "create": "validated", "validator": { "$jsonSchema": { "required": ["name"] } } })
            .await
            .expect("validated");
        let state: State = connected(&server, &name).await;

        let shape: Value = structure(&state, &name, "people").await;
        assert_eq!(shape["kind"], "table");
        assert_eq!(shape["primary_key"], json!(["_id"]));
        assert_eq!(
            shape["columns"],
            json!([
                { "name": "_id", "type": "int", "nullable": false, "default": null, "comment": null },
                { "name": "name", "type": "string", "nullable": false, "default": null, "comment": null },
                { "name": "age", "type": "int | double", "nullable": true, "default": null, "comment": null },
                { "name": "tags", "type": "array", "nullable": true, "default": null, "comment": null },
                { "name": "address", "type": "object", "nullable": true, "default": null, "comment": null },
                { "name": "joined", "type": "date", "nullable": true, "default": null, "comment": null },
                { "name": "nick", "type": "null", "nullable": true, "default": null, "comment": null },
            ])
        );
        assert_eq!(
            index_named(&shape, "_id_").unwrap(),
            json!({ "name": "_id_", "columns": ["_id"], "unique": true, "primary": true, "method": "ascending", "condition": null })
        );
        assert_eq!(
            index_named(&shape, "name_1").unwrap(),
            json!({ "name": "name_1", "columns": ["name"], "unique": true, "primary": false, "method": "ascending", "condition": "{ sparse: true }" })
        );
        assert_eq!(
            index_named(&shape, "age_-1_name_1").unwrap()["columns"],
            json!(["age descending", "name ascending"])
        );
        assert_eq!(index_named(&shape, "age_-1_name_1").unwrap()["method"], Value::Null);
        assert_eq!(
            index_named(&shape, "joined_1").unwrap()["condition"],
            "{ expireAfterSeconds: 3600 }"
        );
        let ddl: &str = shape["ddl"].as_str().unwrap();
        assert!(ddl.starts_with("db.createCollection(\"people\")\n"), "{}", ddl);
        assert!(ddl.contains("db.people.createIndex({ name: 1 }, { name: \"name_1\", unique: true, sparse: true })"), "{}", ddl);
        assert!(ddl.contains("db.people.createIndex({ age: -1, name: 1 }, { name: \"age_-1_name_1\" })"), "{}", ddl);
        assert!(!ddl.contains("_id_"), "{}", ddl);
        assert_eq!(shape["options"]["sections"], json!(["indexes"]));
        assert_eq!(shape["options"]["comments"], false);
        assert_eq!(
            shape["options"]["index_methods"],
            json!(["ascending", "descending", "hashed", "text", "2dsphere", "2d"])
        );
        assert!(shape["options"]["types"].as_array().unwrap().contains(&json!("objectId")));
        assert!(shape["size"]["total"].as_i64().unwrap() > 0);
        assert_eq!(shape["foreign_keys"], json!([]));

        let view: Value = structure(&state, &name, "adults").await;
        assert_eq!(view["kind"], "view");
        assert_eq!(view["primary_key"], json!([]));
        assert_eq!(view["indexes"], json!([]));
        assert_eq!(view["size"], Value::Null);
        assert_eq!(
            view["ddl"],
            "db.createView(\"adults\", \"people\", [{ $match: { age: { $gte: 40 } } }])"
        );

        let validated: Value = structure(&state, &name, "validated").await;
        assert_eq!(validated["columns"], json!([{ "name": "_id", "type": "null", "nullable": false, "default": null, "comment": null }]));
        assert!(
            validated["ddl"].as_str().unwrap().starts_with("db.createCollection(\"validated\", { validator: { $jsonSchema: { required: [\"name\"] } }"),
            "{}",
            validated["ddl"]
        );
    })
    .await;
}

#[tokio::test]
async fn alter_indexes_and_collections() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;

        let changes: Value = json!([
            { "op": "add_index", "index": { "name": "nick_idx", "columns": ["name"], "unique": true, "method": "descending", "condition": "{ sparse: true }" } },
            { "op": "add_index", "index": { "name": "mixed_idx", "columns": ["age descending", "nick"], "unique": false, "method": "ascending", "condition": null } },
        ]);
        let preview: Value = alter(&state, &name, "people", true, changes.clone()).await.expect("preview");
        assert_eq!(
            preview["statements"],
            json!([
                "db.people.createIndex({ name: -1 }, { name: \"nick_idx\", unique: true, sparse: true })",
                "db.people.createIndex({ age: -1, nick: 1 }, { name: \"mixed_idx\" })",
            ])
        );
        assert!(index_named(&structure(&state, &name, "people").await, "nick_idx").is_none());

        alter(&state, &name, "people", false, changes).await.expect("add indexes");
        let shape: Value = structure(&state, &name, "people").await;
        assert_eq!(index_named(&shape, "nick_idx").unwrap()["condition"], "{ sparse: true }");
        assert_eq!(index_named(&shape, "nick_idx").unwrap()["method"], "descending");
        assert_eq!(index_named(&shape, "mixed_idx").unwrap()["columns"], json!(["age descending", "nick ascending"]));

        let dropped: Value = alter(&state, &name, "people", false, json!([{ "op": "drop_index", "name": "mixed_idx" }]))
            .await
            .expect("drop index");
        assert_eq!(dropped["statements"], json!(["db.people.dropIndex(\"mixed_idx\")"]));
        assert!(index_named(&structure(&state, &name, "people").await, "mixed_idx").is_none());

        let partial: String = alter(
            &state,
            &name,
            "people",
            false,
            json!([
                { "op": "add_index", "index": { "name": "age_idx", "columns": ["age"], "unique": false, "method": null, "condition": null } },
                { "op": "drop_index", "name": "nope" },
            ]),
        )
        .await
        .unwrap_err();
        assert!(partial.starts_with("Change 2: "), "{}", partial);
        assert!(partial.ends_with("(change 1 already applied)"), "{}", partial);

        let column: String = alter(
            &state,
            &name,
            "people",
            false,
            json!([{ "op": "drop_column", "name": "age" }]),
        )
        .await
        .unwrap_err();
        assert_eq!(column, "Change 1: MongoDB fields come from the documents, so they can't be changed here");

        let created: Value = alter(&state, &name, "fresh", false, json!([{ "op": "create_table", "columns": [{ "name": "_id", "type": "objectId", "nullable": false, "default": null, "comment": null }], "primary_key": ["_id"] }]))
            .await
            .expect("create");
        assert_eq!(created["statements"], json!(["db.createCollection(\"fresh\")"]));
        let objects: Value = call(&state, "objects", json!({ "database": name, "schema": null })).await.unwrap();
        assert!(objects.as_array().unwrap().contains(&json!({ "name": "fresh", "kind": "table" })));

        let truncated: Value = alter(&state, &name, "people", false, json!([{ "op": "truncate_table" }]))
            .await
            .expect("truncate");
        assert_eq!(truncated["statements"], json!(["db.people.deleteMany({})"]));
        let page: Value = call(&state, "browse", browse(&name, "people", json!({}))).await.unwrap();
        assert_eq!(page["rows"], json!([]));

        alter(&state, &name, "fresh", false, json!([{ "op": "drop_table" }])).await.expect("drop");
        let objects: Value = call(&state, "objects", json!({ "database": name, "schema": null })).await.unwrap();
        assert!(!objects.as_array().unwrap().contains(&json!({ "name": "fresh", "kind": "table" })));

        let alone: String = alter(&state, &name, "people", false, json!([{ "op": "drop_table" }, { "op": "drop_index", "name": "x" }]))
            .await
            .unwrap_err();
        assert_eq!(alone, "drop_table must be the only change");

        let odd: Value = alter(&state, &name, "odd name", true, json!([{ "op": "drop_table" }])).await.unwrap();
        assert_eq!(odd["statements"], json!(["db.getCollection(\"odd name\").drop()"]));
    })
    .await;
}

#[tokio::test]
async fn alter_read_only() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = State::default();
        let mut params: Value = connect_params(&server, &name, "disable");
        params["read_only"] = json!(true);
        call(&state, "connect", params).await.expect("connect");

        let changes: Value = json!([{ "op": "drop_table" }]);
        alter(&state, &name, "people", true, changes.clone())
            .await
            .expect("preview");
        let refused: String = alter(&state, &name, "people", false, changes)
            .await
            .unwrap_err();
        assert_eq!(refused, "This connection is read-only");
        assert_eq!(structure(&state, &name, "people").await["kind"], "table");
    })
    .await;
}

async fn explain(
    state: &State,
    database: &str,
    statement: &str,
    analyze: bool,
) -> Result<Value, String> {
    call(
        state,
        "explain",
        json!({
            "database": database,
            "session": null,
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

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;
        execute(&state, &name, "db.items.createIndex({ n: 1 })")
            .await
            .unwrap();

        let plan: Value = explain(
            &state,
            &name,
            "db.items.find({ n: { $gt: 5 } }, { n: 1 }).sort({ n: -1 }).limit(3);",
            false,
        )
        .await
        .unwrap();
        let nodes: Vec<Value> = flattened(&plan["nodes"]);
        assert!(nodes.iter().any(|node| node["title"] == "IXSCAN" && node["target"] == "n_1"));
        assert!(nodes.iter().all(|node| node["actual_rows"].is_null()));

        let plan: Value = explain(&state, &name, "db.people.find({ name: 'Ada' })", true)
            .await
            .unwrap();
        let root: &Value = &plan["nodes"][0];
        assert_eq!(root["title"], "COLLSCAN");
        assert_eq!(root["target"], "people");
        assert_eq!(root["actual_rows"], 1.0);
        assert!(root["time"].is_number());

        for statement in [
            "db.people.findOne()",
            "db.people.countDocuments({ age: 36 })",
            "db.people.distinct('name')",
            "db.people.aggregate([{ $group: { _id: '$name', n: { $sum: 1 } } }, { $sort: { n: 1 } }])",
            "db.people.aggregate([{ $facet: { a: [{ $match: { age: 36 } }] } }, { $unwind: '$a' }])",
            "db.people.updateMany({}, { $set: { touched: true } })",
            "db.people.replaceOne({ _id: 1 }, { name: 'x' })",
            "db.people.deleteMany({})",
            "db.people.deleteOne({ _id: 1 })",
            "db.runCommand({ find: 'people' })",
        ] {
            for analyze in [false, true] {
                let plan: Value = explain(&state, &name, statement, analyze)
                    .await
                    .unwrap_or_else(|err| panic!("{}: {}", statement, err));
                assert!(!plan["nodes"].as_array().unwrap().is_empty(), "{}", statement);
            }
        }
        let grouped: Value = explain(
            &state,
            &name,
            "db.people.aggregate([{ $group: { _id: '$name', n: { $sum: 1 } } }])",
            true,
        )
        .await
        .unwrap();
        let grouped: &Value = &grouped["nodes"][0];
        assert_eq!(grouped["title"], "GROUP");
        assert_eq!(grouped["actual_rows"], 3.0);
        assert_eq!(grouped["children"][0]["title"], "COLLSCAN");
        assert_eq!(grouped["children"][0]["actual_rows"], 3.0);

        let people: Value = call(&state, "browse", browse(&name, "people", json!({})))
            .await
            .unwrap();
        assert_eq!(people["rows"].as_array().unwrap().len(), 3);
        assert!(!names(&people).contains(&"touched".to_string()));

        for (statement, expected) in [
            ("db.people.insertOne({ _id: 9 })", "MongoDB can't explain insertOne()"),
            ("db.people.drop()", "MongoDB can't explain drop()"),
            ("show collections", "MongoDB can't explain getCollectionNames()"),
            (
                "db.runCommand({ explain: { find: 'people' } })",
                "Remove explain from the command first",
            ),
        ] {
            let err: String = explain(&state, &name, statement, false).await.unwrap_err();
            assert_eq!(err, expected);
        }
        let err: String = explain(&state, &name, "db.people.find({ $bad: 1 })", false)
            .await
            .unwrap_err();
        assert!(err.contains("$bad"), "{}", err);

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &name, "disable");
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        explain(&read_only, &name, "db.people.deleteMany({})", false)
            .await
            .unwrap();
        explain(&read_only, &name, "db.people.find()", true).await.unwrap();
        let err: String = explain(&read_only, &name, "db.people.deleteMany({})", true)
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
    })
    .await;
}

#[tokio::test]
async fn explain_cancel() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;
        let running = tokio::spawn({
            let state: State = Arc::clone(&state);
            let name: String = name.clone();
            async move {
                call(
                    &state,
                    "explain",
                    json!({
                        "database": name,
                        "session": null,
                        "query_id": "planner",
                        "statement": "db.items.find({ $where: 'sleep(2000) || true' })",
                        "analyze": true,
                    }),
                )
                .await
            }
        });

        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        call(&state, "cancel", json!({ "query_id": "planner" }))
            .await
            .unwrap();
        let err: String = running.await.unwrap().unwrap_err();
        assert_eq!(err, "Query cancelled");
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let running: Document = admin(&server)
            .await
            .database("admin")
            .run_command(doc! { "currentOp": 1, "command.comment": "recordcrate:planner" })
            .await
            .unwrap();
        assert!(running.get_array("inprog").unwrap().is_empty());
    })
    .await;
}

async fn import(
    state: &State,
    database: &str,
    object: &str,
    columns: Value,
    rows: Value,
) -> Result<Value, String> {
    call(
        state,
        "import",
        json!({
            "database": database,
            "schema": null,
            "object": object,
            "columns": columns,
            "rows": rows,
        }),
    )
    .await
}

#[tokio::test]
async fn import_rows() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;
        let imported: Value = import(
            &state,
            &name,
            "people",
            json!([
                "_id", "name", "age", "joined", "tags", "flag", "n", "code", "nested", "path"
            ]),
            json!([
                [
                    "10",
                    "true",
                    "40",
                    "2026-11-10 10:00:12",
                    "[\"x\"]",
                    "true",
                    "1.5",
                    "007",
                    "{\"a\": [1]}",
                    "/usr/"
                ],
                [
                    "11",
                    "null",
                    null,
                    null,
                    null,
                    "no",
                    "12345678901",
                    "null",
                    null,
                    null
                ],
            ]),
        )
        .await
        .unwrap();
        assert_eq!(imported, json!({ "inserted": 2 }));
        let database: Database = admin(&server).await.database(&name);
        let found: Document = database
            .collection::<Document>("people")
            .find_one(doc! { "_id": 10 })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.get_str("name").unwrap(), "true");
        assert!(found.get_datetime("joined").is_ok());
        assert!(found.get_array("tags").is_ok());
        assert!(found.get_bool("flag").unwrap());
        assert_eq!(found.get_f64("n").unwrap(), 1.5);
        assert_eq!(found.get_str("code").unwrap(), "007");
        assert!(found.get_document("nested").is_ok());
        assert_eq!(found.get_str("path").unwrap(), "/usr/");
        let found: Document = database
            .collection::<Document>("people")
            .find_one(doc! { "_id": 11 })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.get("age"), Some(&Bson::Null));
        assert_eq!(found.get_str("flag").unwrap(), "no");
        assert_eq!(found.get_i64("n").unwrap(), 12_345_678_901);
        assert_eq!(found.get_str("code").unwrap(), "null");

        let failed: Result<Value, String> = import(
            &state,
            &name,
            "people",
            json!(["_id", "name"]),
            json!([["20", "x"], ["21", "y"], ["10", "z"], ["22", "w"]]),
        )
        .await;
        let left: u64 = database
            .collection::<Document>("people")
            .count_documents(doc! { "_id": { "$in": [20, 21, 22] } })
            .await
            .unwrap();
        // A standalone server keeps the rows before the failing one.
        let (err, inserted): (String, u64) = match failed {
            Ok(failed) => (
                failed["error"].as_str().unwrap().to_string(),
                failed["inserted"].as_u64().unwrap(),
            ),
            Err(err) => (err, 0),
        };
        assert!(err.starts_with("Row 3: E11000 duplicate key"), "{}", err);
        assert_eq!(left, inserted);
        let err: String = import(
            &state,
            &name,
            "people",
            json!(["_id", "age"]),
            json!([["30", "1"], ["31", "old"]]),
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Row 2: age: Invalid "), "{}", err);
        let err: String = import(&state, &name, "nope", json!(["a"]), json!([["1"]]))
            .await
            .unwrap_err();
        assert_eq!(err, "No such collection: nope");
        let err: String = import(&state, &name, "people", json!(["a", "b"]), json!([["1"]]))
            .await
            .unwrap_err();
        assert_eq!(err, "Row 1 has 1 values for 2 columns");

        let many: Value = (0..5000)
            .map(|n| json!([null, n.to_string(), "some text"]))
            .collect();
        let started: std::time::Instant = std::time::Instant::now();
        let imported: Value = import(&state, &name, "items", json!(["_id", "n", "note"]), many)
            .await
            .unwrap();
        println!("mongodb imported 5000 rows in {:?}", started.elapsed());
        assert_eq!(imported, json!({ "inserted": 5000 }));

        let read_only: State = State::default();
        let mut params: Value = connect_params(&server, &name, "disable");
        params["read_only"] = json!(true);
        call(&read_only, "connect", params).await.expect("connect");
        let err: String = import(&read_only, &name, "people", json!(["a"]), json!([["1"]]))
            .await
            .unwrap_err();
        assert_eq!(err, "This connection is read-only");
    })
    .await;
}

async fn definition(
    state: &State,
    database: &str,
    object: &str,
    kind: &str,
) -> Result<String, String> {
    let result: Value = call(
        state,
        "definition",
        json!({ "database": database, "schema": null, "object": object, "kind": kind, "signature": null }),
    )
    .await?;

    Ok(result["ddl"].as_str().expect("ddl").to_string())
}

#[tokio::test]
async fn definitions_and_copies() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };

    with_scratch(server, |server, name| async move {
        let state: State = connected(&server, &name).await;

        let view: String = definition(&state, &name, "adults", "view").await.unwrap();
        assert_eq!(
            view,
            "db.runCommand({ collMod: \"adults\", viewOn: \"people\", pipeline: [{ $match: { age: { $gte: 40 } } }] })"
        );
        execute(&state, &name, &view).await.unwrap();
        assert_eq!(definition(&state, &name, "adults", "view").await.unwrap(), view);
        let err: String = definition(&state, &name, "people", "view").await.unwrap_err();
        assert_eq!(err, "No such view: people");
        let err: String = definition(&state, &name, "people", "function").await.unwrap_err();
        assert_eq!(err, "MongoDB has no function to show");
        let collection: String = definition(&state, &name, "people", "table").await.unwrap();
        assert!(collection.starts_with("db.createCollection(\"people\")"), "{collection}");

        alter(
            &state,
            &name,
            "people",
            false,
            json!([{ "op": "add_index", "index": { "name": "by_name", "columns": ["name"], "unique": false, "method": null, "condition": null } }]),
        )
        .await
        .expect("index");

        let empty: Value = alter(&state, &name, "people", false, json!([{ "op": "copy_table", "name": "people_empty", "data": false }]))
            .await
            .expect("copy");
        assert_eq!(
            empty["statements"],
            json!([
                "db.createCollection(\"people_empty\")",
                "db.people_empty.createIndex({ name: 1 }, { name: \"by_name\" })",
            ])
        );
        let page: Value = call(&state, "browse", browse(&name, "people_empty", json!({}))).await.unwrap();
        assert_eq!(page["rows"], json!([]));
        assert!(index_named(&structure(&state, &name, "people_empty").await, "by_name").is_some());

        let full: Value = alter(&state, &name, "people", false, json!([{ "op": "copy_table", "name": "people_full", "data": true }]))
            .await
            .expect("copy");
        assert_eq!(full["statements"][2], "db.people.aggregate([{ $out: \"people_full\" }])");
        let original: Value = call(&state, "browse", browse(&name, "people", json!({}))).await.unwrap();
        let copy: Value = call(&state, "browse", browse(&name, "people_full", json!({}))).await.unwrap();
        assert_eq!(copy["rows"], original["rows"]);
        assert!(index_named(&structure(&state, &name, "people_full").await, "by_name").is_some());

        let renamed: Value = alter(&state, &name, "people_full", false, json!([{ "op": "rename_table", "name": "people_moved" }]))
            .await
            .expect("rename");
        assert_eq!(renamed["statements"], json!(["db.people_full.renameCollection(\"people_moved\")"]));
        let objects: Value = call(&state, "objects", json!({ "database": name, "schema": null })).await.unwrap();
        assert!(objects.as_array().unwrap().contains(&json!({ "name": "people_moved", "kind": "table" })));
        assert!(!objects.as_array().unwrap().contains(&json!({ "name": "people_full", "kind": "table" })));

        let err: String = alter(&state, &name, "adults", true, json!([{ "op": "copy_table", "name": "x", "data": true }]))
            .await
            .unwrap_err();
        assert_eq!(err, "Views can't be copied");

        let reader: State = State::default();
        let mut params: Value = connect_params(&server, &name, "disable");
        params["read_only"] = json!(true);
        call(&reader, "connect", params).await.expect("connect");
        let refused: String = alter(&reader, &name, "people", false, json!([{ "op": "rename_table", "name": "x" }]))
            .await
            .unwrap_err();
        assert_eq!(refused, "This connection is read-only");
        let preview: Value = alter(&reader, &name, "people", true, json!([{ "op": "copy_table", "name": "x", "data": true }]))
            .await
            .unwrap();
        assert_eq!(preview["statements"].as_array().unwrap().len(), 3);
    })
    .await;
}

const CLOSED: &str = "This result is closed. Run the statement again.";
const SORTED: &str = "db.numbers.find({}).sort({ _id: 1 })";

async fn numbered(server: &Server, database: &str) {
    let documents: Vec<Document> = (1..=2500)
        .map(|n| match n {
            2400 => doc! { "_id": n, "label": format!("row {}", n), "late": true },
            n => doc! { "_id": n, "label": format!("row {}", n) },
        })
        .collect();
    admin(server)
        .await
        .database(database)
        .collection::<Document>("numbers")
        .insert_many(documents)
        .await
        .expect("seed numbers");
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

async fn counts(state: &State, database: &str, session: &str) {
    let result: Value = call(
        state,
        "execute",
        json!({
            "database": database,
            "session": session,
            "query_id": random(),
            "statement": "db.numbers.countDocuments({})",
            "limit": 10,
        }),
    )
    .await
    .unwrap();
    assert_eq!(result["rows"], json!([["2500"]]));
}

#[tokio::test]
async fn fetch_pages() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, |server, database| async move {
        numbered(&server, &database).await;
        let state: State = connected(&server, &database).await;
        let db: &str = &database;

        for statement in [SORTED, "db.numbers.aggregate([{ $sort: { _id: 1 } }])"] {
            let id: String = random();
            let first: Value = kept(&state, db, Some("k"), &id, statement, 1000)
                .await
                .unwrap();
            assert_eq!(first["more"], true);
            assert_eq!(first["truncated"], true);
            assert_eq!(names(&first), vec!["_id", "label"]);
            assert_eq!(numbers(&first), (1..=1000).collect::<Vec<u32>>());
            let second: Value = fetch(&state, &id, 1000).await.unwrap();
            assert_eq!(second["more"], true);
            assert_eq!(numbers(&second), (1001..=2000).collect::<Vec<u32>>());
            let last: Value = fetch(&state, &id, 1000).await.unwrap();
            assert_eq!(last["more"], false);
            assert_eq!(numbers(&last), (2001..=2500).collect::<Vec<u32>>());
            assert_eq!(last["rows"][399], json!(["2400", "row 2400"]));
            assert_eq!(last["rows"][499], json!(["2500", "row 2500"]));
            assert_eq!(fetch(&state, &id, 1000).await.unwrap_err(), CLOSED);
        }

        let capped: Value = kept(
            &state,
            db,
            Some("k"),
            "capped",
            "db.numbers.find({}).sort({ _id: 1 }).skip(10).limit(1500)",
            1000,
        )
        .await
        .unwrap();
        assert_eq!(capped["more"], true);
        let rest: Value = fetch(&state, "capped", 1000).await.unwrap();
        assert_eq!(rest["more"], false);
        assert_eq!(numbers(&rest), (1011..=1510).collect::<Vec<u32>>());

        let exact: Value = kept(
            &state,
            db,
            None,
            "exact",
            "db.numbers.find({ _id: { $lte: 1000 } })",
            1000,
        )
        .await
        .unwrap();
        assert_eq!(exact["more"], false);
        assert_eq!(exact["truncated"], false);
        assert_eq!(fetch(&state, "exact", 10).await.unwrap_err(), CLOSED);

        let unkept: Value = call(
            &state,
            "execute",
            json!({
                "database": db,
                "session": "k",
                "query_id": random(),
                "statement": SORTED,
                "limit": 1000,
            }),
        )
        .await
        .unwrap();
        assert_eq!(unkept["more"], false);
        assert_eq!(unkept["truncated"], true);

        let small: Value = kept(&state, db, None, "small", SORTED, 7).await.unwrap();
        assert_eq!(small["more"], true);
        let page: Value = fetch(&state, "small", 3).await.unwrap();
        assert_eq!(numbers(&page), vec![8, 9, 10]);
        let rest: Value = fetch(&state, "small", 100_000).await.unwrap();
        assert_eq!(rest["more"], false);
        assert_eq!(numbers(&rest), (11..=2500).collect::<Vec<u32>>());
    })
    .await;
}

#[tokio::test]
async fn fetch_releases() {
    let server: Server = match server() {
        Some(server) => server,
        None => return,
    };
    with_scratch(server, |server, database| async move {
        numbered(&server, &database).await;
        let state: State = connected(&server, &database).await;
        let db: &str = &database;

        kept(&state, db, Some("k"), "closing", SORTED, 10)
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
        counts(&state, db, "k").await;

        kept(&state, db, Some("k"), "replaced", SORTED, 10)
            .await
            .unwrap();
        kept(&state, db, Some("o"), "other", SORTED, 10)
            .await
            .unwrap();
        counts(&state, db, "k").await;
        assert_eq!(fetch(&state, "replaced", 10).await.unwrap_err(), CLOSED);
        let page: Value = fetch(&state, "other", 10).await.unwrap();
        assert_eq!(numbers(&page), (11..=20).collect::<Vec<u32>>());

        kept(&state, db, Some("k"), "ending", SORTED, 10)
            .await
            .unwrap();
        call(&state, "end_session", json!({ "session": "k" }))
            .await
            .unwrap();
        assert_eq!(fetch(&state, "ending", 10).await.unwrap_err(), CLOSED);
        counts(&state, db, "k").await;

        kept(&state, db, Some("k"), "cancelled", SORTED, 10)
            .await
            .unwrap();
        call(&state, "cancel", json!({ "query_id": "cancelled" }))
            .await
            .unwrap();
        assert_eq!(fetch(&state, "cancelled", 10).await.unwrap_err(), CLOSED);
        counts(&state, db, "k").await;
        counts(&state, db, "o").await;
        assert_eq!(fetch(&state, "other", 10).await.unwrap_err(), CLOSED);
    })
    .await;
}
