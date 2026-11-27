use aws_config::BehaviorVersion;
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::config::{Credentials, Region};
use aws_sdk_dynamodb::primitives::Blob;
use aws_sdk_dynamodb::types::{
    AttributeDefinition, AttributeValue, BillingMode, GlobalSecondaryIndex, KeySchemaElement,
    KeyType, LocalSecondaryIndex, Projection, ProjectionType, PutRequest, ScalarAttributeType,
    WriteRequest,
};
use drivers::handler::{self, State};
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

const REGION: &str = "us-east-1";

type Item = HashMap<String, AttributeValue>;

fn endpoint() -> Option<String> {
    dotenv::dotenv().ok();
    let url: String = match std::env::var("DYNAMODB_URL") {
        Ok(url) => url.trim().trim_matches('"').trim_matches('\'').to_string(),
        Err(_) => {
            println!("skipping: DYNAMODB_URL is not set");

            return None;
        }
    };
    let host: &str = url
        .split_once("://")
        .map_or(url.as_str(), |(_, rest)| rest)
        .split(['/', ':'])
        .next()
        .unwrap_or_default();
    assert!(
        host != "localhost" && !host.starts_with("127.") && !host.starts_with('[') && host != "::1",
        "refusing to test against a local server"
    );

    Some(url)
}

fn random() -> String {
    format!("{:08x}", RandomState::new().build_hasher().finish() as u32)
}

async fn admin(endpoint: &str) -> Client {
    let config = aws_config::defaults(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .endpoint_url(endpoint)
        .credentials_provider(Credentials::new("dummy", "dummy", None, None, "tests"))
        .load()
        .await;

    Client::new(&config)
}

fn connect_params(endpoint: &str, read_only: bool) -> Value {
    json!({
        "engine": "dynamodb",
        "fields": {
            "region": REGION,
            "endpoint": endpoint,
            "access_key_id": "dummy",
            "secret_access_key": "dummy",
        },
        "read_only": read_only,
    })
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

async fn connected(endpoint: &str, read_only: bool) -> State {
    let state: State = State::default();
    let result: Value = call(&state, "connect", connect_params(endpoint, read_only))
        .await
        .expect("connect");
    assert_eq!(
        result,
        json!({ "database": REGION, "import_limit": 100, "server": "Amazon DynamoDB" })
    );

    state
}

async fn execute(state: &State, statement: &str, limit: u32) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": REGION,
            "session": null,
            "query_id": random(),
            "statement": statement,
            "limit": limit,
        }),
    )
    .await
}

async fn browse(state: &State, object: &str, extra: Value) -> Result<Value, String> {
    let mut params: Value = json!({
        "database": REGION,
        "schema": null,
        "object": object,
        "sort": [],
        "filter": null,
        "limit": 50,
        "page": null,
    });
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }

    call(state, "browse", params).await
}

async fn apply(
    state: &State,
    object: &str,
    preview: bool,
    changes: Value,
) -> Result<Value, String> {
    call(
        state,
        "apply",
        json!({ "database": REGION, "schema": null, "object": object, "preview": preview, "changes": changes }),
    )
    .await
}

async fn alter(
    state: &State,
    object: &str,
    preview: bool,
    changes: Value,
) -> Result<Value, String> {
    call(
        state,
        "alter",
        json!({ "database": REGION, "schema": null, "object": object, "preview": preview, "changes": changes }),
    )
    .await
}

fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_string())
        .collect()
}

fn row(page: &Value, key: &str, value: &str) -> HashMap<String, Value> {
    let columns: Vec<String> = names(&page["columns"]);
    let index: usize = columns
        .iter()
        .position(|name| name == key)
        .expect("key column");
    let found: &Value = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row[index] == value)
        .expect("row");

    columns
        .into_iter()
        .enumerate()
        .map(|(position, name)| (name, found[position].clone()))
        .collect()
}

fn column(page: &Value, name: &str) -> Value {
    page["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|column| column["name"] == name)
        .cloned()
        .expect("column")
}

fn s(text: &str) -> AttributeValue {
    AttributeValue::S(text.to_string())
}

fn n(number: &str) -> AttributeValue {
    AttributeValue::N(number.to_string())
}

fn item(fields: Vec<(&str, AttributeValue)>) -> Item {
    fields
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

fn definition(name: &str, r#type: ScalarAttributeType) -> AttributeDefinition {
    AttributeDefinition::builder()
        .attribute_name(name)
        .attribute_type(r#type)
        .build()
        .unwrap()
}

fn key(name: &str, r#type: KeyType) -> KeySchemaElement {
    KeySchemaElement::builder()
        .attribute_name(name)
        .key_type(r#type)
        .build()
        .unwrap()
}

async fn put(client: &Client, table: &str, item: Item) {
    client
        .put_item()
        .table_name(table)
        .set_item(Some(item))
        .send()
        .await
        .expect("put item");
}

async fn get(client: &Client, table: &str, id: &str) -> Option<Item> {
    client
        .get_item()
        .table_name(table)
        .key("id", s(id))
        .consistent_read(true)
        .send()
        .await
        .expect("get item")
        .item
}

async fn seed(client: &Client, prefix: &str) {
    client
        .create_table()
        .table_name(format!("{}_mixed", prefix))
        .attribute_definitions(definition("id", ScalarAttributeType::S))
        .key_schema(key("id", KeyType::Hash))
        .billing_mode(BillingMode::PayPerRequest)
        .send()
        .await
        .expect("create mixed");
    let mixed: String = format!("{}_mixed", prefix);
    put(
        client,
        &mixed,
        item(vec![
            ("id", s("a")),
            ("s", s("hello")),
            ("n", n("12.5")),
            ("big", n("123456789012345678901234567890")),
            ("flag", AttributeValue::Bool(true)),
            ("nothing", AttributeValue::Null(true)),
            ("blob", AttributeValue::B(Blob::new(vec![0, 255]))),
            (
                "map",
                AttributeValue::M(item(vec![
                    ("a", n("1")),
                    (
                        "b",
                        AttributeValue::L(vec![s("x"), AttributeValue::Bool(true)]),
                    ),
                ])),
            ),
            ("list", AttributeValue::L(vec![n("1"), s("two")])),
            (
                "ss",
                AttributeValue::Ss(vec!["a".to_string(), "b".to_string()]),
            ),
            (
                "ns",
                AttributeValue::Ns(vec!["1".to_string(), "2.5".to_string()]),
            ),
            ("bs", AttributeValue::Bs(vec![Blob::new(vec![1, 2])])),
        ]),
    )
    .await;
    put(
        client,
        &mixed,
        item(vec![
            ("id", s("b")),
            ("extra", s("only here")),
            ("n", n("3")),
        ]),
    )
    .await;

    let events: String = format!("{}_events", prefix);
    client
        .create_table()
        .table_name(&events)
        .attribute_definitions(definition("user", ScalarAttributeType::S))
        .attribute_definitions(definition("at", ScalarAttributeType::N))
        .attribute_definitions(definition("kind", ScalarAttributeType::S))
        .attribute_definitions(definition("score", ScalarAttributeType::N))
        .key_schema(key("user", KeyType::Hash))
        .key_schema(key("at", KeyType::Range))
        .global_secondary_indexes(
            GlobalSecondaryIndex::builder()
                .index_name("by_kind")
                .key_schema(key("kind", KeyType::Hash))
                .key_schema(key("at", KeyType::Range))
                .projection(
                    Projection::builder()
                        .projection_type(ProjectionType::Include)
                        .non_key_attributes("note")
                        .build(),
                )
                .build()
                .unwrap(),
        )
        .local_secondary_indexes(
            LocalSecondaryIndex::builder()
                .index_name("by_score")
                .key_schema(key("user", KeyType::Hash))
                .key_schema(key("score", KeyType::Range))
                .projection(
                    Projection::builder()
                        .projection_type(ProjectionType::KeysOnly)
                        .build(),
                )
                .build()
                .unwrap(),
        )
        .billing_mode(BillingMode::PayPerRequest)
        .send()
        .await
        .expect("create events");
    for index in 0..30 {
        let mut event: Item = item(vec![
            ("user", s(["ada", "bob", "cy"][index % 3])),
            ("at", n(&index.to_string())),
            ("kind", s(if index % 3 == 0 { "click" } else { "view" })),
            ("score", n(&(index * 7 % 10).to_string())),
        ]);
        if index % 2 == 0 {
            event.insert("note".to_string(), s(&format!("note {}", index)));
        }
        put(client, &events, event).await;
    }
}

async fn cleanup(client: &Client, prefix: &str) {
    let tables: Vec<String> = client
        .list_tables()
        .send()
        .await
        .expect("list tables")
        .table_names
        .unwrap_or_default();
    for table in tables.iter().filter(|table| table.starts_with(prefix)) {
        client
            .delete_table()
            .table_name(table)
            .send()
            .await
            .expect("delete test table");
    }
}

#[tokio::test]
async fn dynamodb() {
    let endpoint: String = match endpoint() {
        Some(endpoint) => endpoint,
        None => return,
    };
    let client: Client = admin(&endpoint).await;
    let prefix: String = format!("recordcrate_test_{}", random());
    seed(&client, &prefix).await;

    let outcome = AssertUnwindSafe(scenario(&endpoint, &client, &prefix))
        .catch_unwind()
        .await;
    cleanup(&client, &prefix).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

async fn scenario(endpoint: &str, client: &Client, prefix: &str) {
    let state: State = connected(endpoint, false).await;

    catalog(&state, prefix).await;
    browsing(&state, prefix).await;
    paging(&state, prefix).await;
    statements(&state, client, prefix).await;
    cancelling(&state, client, prefix).await;
    applying(&state, client, prefix).await;
    batching(&state, prefix).await;
    importing(&state, endpoint, client, prefix).await;
    structure(&state, prefix).await;
    creating(&state, prefix).await;
    read_only(endpoint, prefix).await;
    errors(endpoint, &state, prefix).await;
}

async fn catalog(state: &State, prefix: &str) {
    let databases: Value = call(state, "databases", json!(null)).await.unwrap();
    assert_eq!(databases, json!([{ "name": REGION }]));

    let objects: Value = call(
        state,
        "objects",
        json!({ "database": REGION, "schema": null }),
    )
    .await
    .unwrap();
    let ours: Vec<&Value> = objects
        .as_array()
        .unwrap()
        .iter()
        .filter(|object| object["name"].as_str().unwrap().starts_with(prefix))
        .collect();
    assert_eq!(
        ours,
        [
            &json!({ "name": format!("{}_events", prefix), "kind": "table" }),
            &json!({ "name": format!("{}_mixed", prefix), "kind": "table" }),
        ]
    );
}

async fn browsing(state: &State, prefix: &str) {
    let mixed: String = format!("{}_mixed", prefix);
    let page: Value = browse(state, &mixed, json!({})).await.unwrap();
    assert_eq!(page["primary_key"], json!(["id"]));
    assert_eq!(page["next_page"], Value::Null);
    assert_eq!(page["total"]["exact"], false);
    assert!(page["total"]["count"].is_number());

    let columns: Vec<String> = names(&page["columns"]);
    assert_eq!(columns[0], "id");
    let expected: HashSet<&str> = [
        "id", "s", "n", "big", "flag", "nothing", "blob", "map", "list", "ss", "ns", "bs", "extra",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        columns
            .iter()
            .map(String::as_str)
            .collect::<HashSet<&str>>(),
        expected
    );

    let id: Value = column(&page, "id");
    assert_eq!(id["nullable"], false);
    assert_eq!(id["type"], "S");
    assert_eq!(column(&page, "n")["kind"], "decimal");
    assert_eq!(column(&page, "n")["type"], "N");
    assert_eq!(column(&page, "flag")["kind"], "boolean");
    assert_eq!(column(&page, "flag")["nullable"], true);
    assert_eq!(column(&page, "nothing")["type"], "NULL");
    assert_eq!(column(&page, "blob")["type"], "B");
    assert_eq!(column(&page, "blob")["kind"], "text");
    for name in ["map", "list", "ss", "ns", "bs"] {
        assert_eq!(column(&page, name)["kind"], "json", "{}", name);
    }
    assert_eq!(column(&page, "map")["type"], "M");
    assert_eq!(column(&page, "ss")["type"], "SS");

    let first: HashMap<String, Value> = row(&page, "id", "a");
    assert_eq!(first["s"], "hello");
    assert_eq!(first["n"], "12.5");
    assert_eq!(first["big"], "123456789012345678901234567890");
    assert_eq!(first["flag"], "true");
    assert_eq!(first["nothing"], Value::Null);
    assert_eq!(first["blob"], "AP8=");
    assert_eq!(first["map"], r#"{"a": 1, "b": ["x", true]}"#);
    assert_eq!(first["list"], r#"[1, "two"]"#);
    assert_eq!(first["extra"], Value::Null);
    let set: Value = serde_json::from_str(first["ss"].as_str().unwrap()).unwrap();
    let mut set: Vec<String> = set
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap().to_string())
        .collect();
    set.sort();
    assert_eq!(set, ["a", "b"]);
    let numbers: Value = serde_json::from_str(first["ns"].as_str().unwrap()).unwrap();
    assert_eq!(numbers.as_array().unwrap().len(), 2);
    assert_eq!(first["bs"], r#"["AQI="]"#);
    let second: HashMap<String, Value> = row(&page, "id", "b");
    assert_eq!(second["extra"], "only here");
    assert_eq!(second["map"], Value::Null);

    let filtered: Value = browse(state, &mixed, json!({ "filter": "\"n\" > 5" }))
        .await
        .unwrap();
    assert_eq!(filtered["rows"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["total"], Value::Null);

    let sorted: String = browse(
        state,
        &mixed,
        json!({ "sort": [{ "column": "n", "descending": false }] }),
    )
    .await
    .unwrap_err();
    assert_eq!(sorted, "DynamoDB can't sort items");

    let bad: String = browse(state, &mixed, json!({ "filter": "\"n\" >" }))
        .await
        .unwrap_err();
    assert!(bad.starts_with("Statement wasn't well formed"), "{}", bad);
}

async fn paging(state: &State, prefix: &str) {
    let events: String = format!("{}_events", prefix);
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut page: Option<String> = None;
    let mut pages: usize = 0;
    loop {
        let result: Value = browse(state, &events, json!({ "limit": 7, "page": page }))
            .await
            .unwrap();
        assert_eq!(result["primary_key"], json!(["user", "at"]));
        assert_eq!(names(&result["columns"])[..2], ["user", "at"]);
        assert_eq!(column(&result, "at")["kind"], "decimal");
        let rows: &Vec<Value> = result["rows"].as_array().unwrap();
        assert!(rows.len() <= 7);
        for row in rows {
            seen.insert((
                row[0].as_str().unwrap().to_string(),
                row[1].as_str().unwrap().to_string(),
            ));
        }
        pages += 1;
        page = result["next_page"].as_str().map(str::to_string);
        if page.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 30);
    assert!(pages >= 5);

    let mut clicks: usize = 0;
    let mut page: Option<String> = None;
    loop {
        let result: Value = browse(
            state,
            &events,
            json!({ "limit": 4, "page": page, "filter": "\"kind\" = 'click'" }),
        )
        .await
        .unwrap();
        let kind: usize = names(&result["columns"])
            .iter()
            .position(|name| name == "kind")
            .unwrap_or(0);
        for row in result["rows"].as_array().unwrap() {
            assert_eq!(row[kind], "click");
            clicks += 1;
        }
        page = result["next_page"].as_str().map(str::to_string);
        if page.is_none() {
            break;
        }
    }
    assert_eq!(clicks, 10);
}

async fn statements(state: &State, client: &Client, prefix: &str) {
    let events: String = format!("{}_events", prefix);
    let selected: Value = execute(
        state,
        &format!(
            "SELECT \"at\", \"kind\" FROM \"{}\" WHERE \"user\" = 'ada' AND \"at\" < 7",
            events
        ),
        1000,
    )
    .await
    .unwrap();
    assert_eq!(selected["rows"].as_array().unwrap().len(), 3);
    assert_eq!(names(&selected["columns"]), ["at", "kind"]);
    assert_eq!(selected["truncated"], false);
    assert_eq!(selected["affected"], Value::Null);
    assert!(selected["columns"][0].get("nullable").is_none());

    let limited: Value = execute(state, &format!("SELECT * FROM \"{}\"", events), 5)
        .await
        .unwrap();
    assert_eq!(limited["rows"].as_array().unwrap().len(), 5);
    assert_eq!(limited["truncated"], true);

    let empty: Value = execute(
        state,
        &format!("SELECT * FROM \"{}\" WHERE \"user\" = 'nobody'", events),
        100,
    )
    .await
    .unwrap();
    assert_eq!(empty["columns"], json!([]));
    assert_eq!(empty["rows"], json!([]));

    let mixed: String = format!("{}_mixed", prefix);
    let inserted: Value = execute(
        state,
        &format!("INSERT INTO \"{}\" VALUE {{'id': 'x', 'n': 1}}", mixed),
        100,
    )
    .await
    .unwrap();
    assert_eq!(inserted["columns"][0]["name"], "result");
    assert_eq!(inserted["rows"], json!([["INSERT succeeded"]]));

    let updated: Value = execute(
        state,
        &format!("UPDATE \"{}\" SET \"n\" = 2 WHERE \"id\" = 'x'", mixed),
        100,
    )
    .await
    .unwrap();
    assert_eq!(updated["rows"], json!([["UPDATE succeeded"]]));

    let returned: Value = execute(
        state,
        &format!(
            "UPDATE \"{}\" SET \"n\" = 3 WHERE \"id\" = 'x' RETURNING ALL NEW *",
            mixed
        ),
        100,
    )
    .await
    .unwrap();
    assert_eq!(row(&returned, "id", "x")["n"], "3");

    let script: Value = execute(
        state,
        &format!(
            "DELETE FROM \"{0}\" WHERE \"id\" = 'x';\n-- then\nSELECT * FROM \"{0}\" WHERE \"id\" = 'x';",
            mixed
        ),
        100,
    )
    .await
    .unwrap();
    assert_eq!(script["rows"], json!([]));
    assert!(get(client, &mixed, "x").await.is_none());

    let deleted: Value = execute(
        state,
        &format!("DELETE FROM \"{}\" WHERE \"id\" = 'x'", mixed),
        100,
    )
    .await
    .unwrap();
    assert_eq!(deleted["rows"], json!([["DELETE succeeded"]]));

    let invalid: String = execute(state, "SELEC * FROM nowhere", 100)
        .await
        .unwrap_err();
    assert!(
        invalid.starts_with("Statement wasn't well formed"),
        "{}",
        invalid
    );
}

async fn cancelling(state: &State, client: &Client, prefix: &str) {
    let mixed: String = format!("{}_mixed", prefix);
    let select: String = format!("SELECT * FROM \"{}\"", mixed);
    let mut script: Vec<String> = vec![select; 40];
    script.push(format!(
        "INSERT INTO \"{}\" VALUE {{'id': 'cancelled'}}",
        mixed
    ));
    let query_id: String = random();

    let running = {
        let state: State = Arc::clone(state);
        let query_id: String = query_id.clone();
        let statement: String = script.join(";\n");
        tokio::spawn(async move {
            call(
                &state,
                "execute",
                json!({ "database": REGION, "session": null, "query_id": query_id, "statement": statement, "limit": 100 }),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    call(state, "cancel", json!({ "query_id": query_id }))
        .await
        .expect("cancel");
    assert_eq!(running.await.expect("join").unwrap_err(), "Query cancelled");

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(get(client, &mixed, "cancelled").await.is_none());
    call(state, "cancel", json!({ "query_id": query_id }))
        .await
        .expect("cancel again");
    execute(state, &format!("SELECT * FROM \"{}\"", mixed), 10)
        .await
        .expect("runs after a cancel");
}

async fn applying(state: &State, client: &Client, prefix: &str) {
    let mixed: String = format!("{}_mixed", prefix);
    let changes: Value = json!([
        {
            "op": "update",
            "match": { "id": "a" },
            "values": {
                "n": "42",
                "map": "{\"a\": 2, \"c\": {\"d\": [1, 2.50]}}",
                "flag": "false",
                "ss": "[\"z\"]",
                "s": null,
            },
            "defaults": [],
        },
        { "op": "insert", "match": null, "values": { "id": "c", "n": "7", "fresh": "hello", "gone": null }, "defaults": [] },
        { "op": "delete", "match": { "id": "b" }, "values": {}, "defaults": [] },
    ]);

    let preview: Value = apply(state, &mixed, true, changes.clone()).await.unwrap();
    assert_eq!(preview["affected"], Value::Null);
    assert_eq!(
        preview["statements"],
        json!([
            format!(
                "UPDATE \"{}\" SET \"flag\" = false SET \"map\" = {{'a': 2, 'c': {{'d': [1, 2.50]}}}} SET \"n\" = 42 SET \"ss\" = <<'z'>> REMOVE \"s\" WHERE \"id\" = 'a'",
                mixed
            ),
            format!(
                "INSERT INTO \"{}\" VALUE {{'id': 'c', 'fresh': 'hello', 'n': 7}}",
                mixed
            ),
            format!("DELETE FROM \"{}\" WHERE \"id\" = 'b'", mixed),
        ])
    );
    assert_eq!(get(client, &mixed, "a").await.unwrap()["n"], n("12.5"));

    let applied: Value = apply(state, &mixed, false, changes).await.unwrap();
    assert_eq!(applied["affected"], 3);
    let updated: Item = get(client, &mixed, "a").await.unwrap();
    assert_eq!(updated["n"], n("42"));
    assert_eq!(updated["flag"], AttributeValue::Bool(false));
    assert_eq!(updated["ss"], AttributeValue::Ss(vec!["z".to_string()]));
    assert!(!updated.contains_key("s"));
    let map: &HashMap<String, AttributeValue> = updated["map"].as_m().unwrap();
    assert_eq!(map["a"], n("2"));
    let nested: &Vec<AttributeValue> = map["c"].as_m().unwrap()["d"].as_l().unwrap();
    assert_eq!(nested[0], n("1"));
    assert!(matches!(&nested[1], AttributeValue::N(number) if number.starts_with("2.5")));
    assert_eq!(updated["big"], n("123456789012345678901234567890"));
    let inserted: Item = get(client, &mixed, "c").await.unwrap();
    assert_eq!(inserted["n"], n("7"));
    assert_eq!(inserted["fresh"], s("hello"));
    assert!(!inserted.contains_key("gone"));
    assert!(get(client, &mixed, "b").await.is_none());

    let page: Value = browse(state, &mixed, json!({})).await.unwrap();
    let map: String = row(&page, "id", "a")["map"].as_str().unwrap().to_string();
    assert!(map.starts_with(r#"{"a": 2, "c": {"d": [1, 2.5"#), "{}", map);

    let blob: Value = apply(
        state,
        &mixed,
        false,
        json!([{ "op": "update", "match": { "id": "a" }, "values": { "blob": "AQID", "list": "[true]" }, "defaults": [] }]),
    )
    .await
    .unwrap();
    assert_eq!(blob["affected"], 1);
    let updated: Item = get(client, &mixed, "a").await.unwrap();
    assert_eq!(updated["blob"], AttributeValue::B(Blob::new(vec![1, 2, 3])));
    assert_eq!(
        updated["list"],
        AttributeValue::L(vec![AttributeValue::Bool(true)])
    );

    let failures: [(Value, &str); 7] = [
        (
            json!([{ "op": "update", "match": { "id": "a" }, "values": { "id": "z" }, "defaults": [] }]),
            "Change 1: Key attributes can't be changed; delete the item and insert a new one",
        ),
        (
            json!([{ "op": "update", "match": { "id": "a" }, "values": { "n": "abc" }, "defaults": [] }]),
            "Change 1: n: Not a number: abc",
        ),
        (
            json!([{ "op": "update", "match": { "id": "a" }, "values": { "map": "[1]" }, "defaults": [] }]),
            "Change 1: map: Expected a JSON object",
        ),
        (
            json!([{ "op": "update", "match": { "id": "a" }, "values": { "ss": "[]" }, "defaults": [] }]),
            "Change 1: ss: A DynamoDB set can't be empty",
        ),
        (
            json!([{ "op": "update", "match": { "id": "missing" }, "values": { "n": "1" }, "defaults": [] }]),
            "Change 1: No item has id = 'missing'",
        ),
        (
            json!([{ "op": "insert", "match": null, "values": { "n": "1" }, "defaults": [] }]),
            "Change 1: Missing key attribute id",
        ),
        (
            json!([{ "op": "insert", "match": null, "values": { "id": "d" }, "defaults": ["n"] }]),
            "Change 1: DynamoDB attributes have no defaults",
        ),
    ];
    for (changes, expected) in failures {
        assert_eq!(
            apply(state, &mixed, false, changes).await.unwrap_err(),
            expected
        );
    }

    let atomic: String = apply(
        state,
        &mixed,
        false,
        json!([
            { "op": "update", "match": { "id": "a" }, "values": { "n": "99" }, "defaults": [] },
            { "op": "insert", "match": null, "values": { "id": "c" }, "defaults": [] },
        ]),
    )
    .await
    .unwrap_err();
    assert!(atomic.starts_with("Change 2: "), "{}", atomic);
    assert_eq!(get(client, &mixed, "a").await.unwrap()["n"], n("42"));
}

async fn batching(state: &State, prefix: &str) {
    let mixed: String = format!("{}_mixed", prefix);
    let inserts = |name: &str, count: usize| -> Vec<Value> {
        (0..count)
            .map(|index| json!({ "op": "insert", "match": null, "values": { "id": format!("{}_{:03}", name, index), "n": index.to_string() }, "defaults": [] }))
            .collect()
    };
    let applied: Value = apply(state, &mixed, false, Value::Array(inserts("bulk", 120)))
        .await
        .unwrap();
    assert_eq!(applied["affected"], 120);
    assert_eq!(applied["statements"].as_array().unwrap().len(), 120);

    let mut changes: Vec<Value> = inserts("more", 100);
    changes.push(
        json!({ "op": "insert", "match": null, "values": { "id": "bulk_000" }, "defaults": [] }),
    );
    let failed: String = apply(state, &mixed, false, Value::Array(changes))
        .await
        .unwrap_err();
    assert!(failed.starts_with("Change 101: "), "{}", failed);
    assert!(
        failed.ends_with(" (changes 1–100 already applied)"),
        "{}",
        failed
    );

    let counted: Value = execute(
        state,
        &format!(
            "SELECT \"id\" FROM \"{}\" WHERE begins_with(\"id\", 'more_')",
            mixed
        ),
        1000,
    )
    .await
    .unwrap();
    assert_eq!(counted["rows"].as_array().unwrap().len(), 100);
}

async fn import(
    state: &State,
    object: &str,
    columns: Value,
    rows: Value,
    transaction: Option<&str>,
) -> Result<Value, String> {
    call(
        state,
        "import",
        json!({
            "database": REGION,
            "schema": null,
            "object": object,
            "columns": columns,
            "rows": rows,
            "transaction": transaction,
        }),
    )
    .await
}

async fn importing(state: &State, endpoint: &str, client: &Client, prefix: &str) {
    let mixed: String = format!("{}_mixed", prefix);
    let imported: Value = import(
        state,
        &mixed,
        json!([
            "id", "n", "s", "fresh", "code", "truth", "nested", "empty", "nothing"
        ]),
        json!([
            [
                "imp_1",
                "7",
                "5",
                "1.50",
                "007",
                "true",
                "{\"a\": [1]}",
                "",
                null
            ],
            [
                "imp_2",
                null,
                null,
                "word",
                "null",
                "maybe",
                "[1, \"x\"]",
                null,
                null
            ],
        ]),
        None,
    )
    .await
    .unwrap();
    assert_eq!(imported, json!({ "inserted": 2 }));
    let first: Item = get(client, &mixed, "imp_1").await.unwrap();
    assert_eq!(first["n"], n("7"));
    assert_eq!(first["s"], n("5"));
    assert!(matches!(&first["fresh"], AttributeValue::N(_)));
    assert_eq!(first["code"], s("007"));
    assert_eq!(first["truth"], AttributeValue::Bool(true));
    assert!(matches!(&first["nested"], AttributeValue::M(_)));
    assert_eq!(first["empty"], s(""));
    assert!(!first.contains_key("nothing"));
    let second: Item = get(client, &mixed, "imp_2").await.unwrap();
    assert!(!second.contains_key("n"));
    assert_eq!(second["fresh"], s("word"));
    assert_eq!(second["code"], s("null"));
    assert!(matches!(&second["nested"], AttributeValue::L(_)));

    let rows = |from: usize, count: usize| -> Vec<Value> {
        (from..from + count)
            .map(|index| json!([format!("load_{:04}", index), index.to_string()]))
            .collect()
    };
    let started: std::time::Instant = std::time::Instant::now();
    let imported: Value = import(
        state,
        &mixed,
        json!(["id", "n"]),
        json!(rows(0, 1000)),
        None,
    )
    .await
    .unwrap();
    println!("dynamodb imported 1000 rows in {:?}", started.elapsed());
    assert_eq!(imported, json!({ "inserted": 1000 }));

    let mut clashing: Vec<Value> = rows(2000, 120);
    clashing[110] = json!(["load_0000", "1"]);
    let failed: Value = import(state, &mixed, json!(["id", "n"]), json!(clashing), None)
        .await
        .unwrap();
    let error: &str = failed["error"].as_str().unwrap();
    assert!(error.starts_with("Row 111: "), "{}", error);
    assert_eq!(failed["inserted"], 100);
    clashing[5] = json!(["load_0000", "1"]);
    clashing.truncate(100);
    let failed: Value = import(state, &mixed, json!(["id", "n"]), json!(clashing), None)
        .await
        .unwrap();
    assert!(failed["error"].is_string());
    assert_eq!(failed["inserted"], 0);
    for (columns, rows, expected) in [
        (
            json!(["id", "n"]),
            json!([["x", "1"], ["y", "one"]]),
            "Row 2: n: Not a number: one",
        ),
        (
            json!(["n"]),
            json!([["1"]]),
            "Row 1: Missing key attribute id",
        ),
        (
            json!(["id", "n"]),
            json!([["x"]]),
            "Row 1 has 1 values for 2 columns",
        ),
        (json!([]), json!([]), "Pick at least one column to import"),
    ] {
        let err: String = import(state, &mixed, columns, rows, None)
            .await
            .unwrap_err();
        assert_eq!(err, expected);
    }
    let err: String = import(state, &mixed, json!(["id"]), json!([["z"]]), Some("t"))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "This database can't keep a transaction open between imports"
    );

    let read_only: State = connected(endpoint, true).await;
    let err: String = import(&read_only, &mixed, json!(["id"]), json!([["z"]]), None)
        .await
        .unwrap_err();
    assert_eq!(err, "This connection is read-only");
    let err: String = call(
        state,
        "explain",
        json!({ "database": REGION, "query_id": random(), "statement": "SELECT * FROM x" }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "DynamoDB can't explain statements");
}

async fn structure(state: &State, prefix: &str) {
    let events: String = format!("{}_events", prefix);
    let shape: Value = call(
        state,
        "structure",
        json!({ "database": REGION, "schema": null, "object": events }),
    )
    .await
    .unwrap();
    assert_eq!(shape["kind"], "table");
    assert_eq!(shape["primary_key"], json!(["user", "at"]));
    assert_eq!(
        shape["columns"].as_array().unwrap()[..5],
        [
            json!({ "name": "user", "type": "S", "nullable": false, "default": null, "comment": null }),
            json!({ "name": "at", "type": "N", "nullable": false, "default": null, "comment": null }),
            json!({ "name": "kind", "type": "S", "nullable": false, "default": null, "comment": null }),
            json!({ "name": "score", "type": "N", "nullable": false, "default": null, "comment": null }),
            json!({ "name": "note", "type": "S", "nullable": true, "default": null, "comment": null }),
        ]
    );
    let mut indexes: Vec<Value> = shape["indexes"].as_array().unwrap().clone();
    indexes.sort_by_key(|index| index["name"].as_str().unwrap().to_string());
    assert_eq!(
        indexes,
        [
            json!({ "name": "by_kind", "columns": ["kind", "at"], "unique": false, "primary": false, "method": "global", "condition": "projection INCLUDE (note), status ACTIVE" }),
            json!({ "name": "by_score", "columns": ["user", "score"], "unique": false, "primary": false, "method": "local", "condition": "projection KEYS_ONLY" }),
        ]
    );
    assert_eq!(shape["options"]["sections"], json!([]));
    assert_eq!(shape["options"]["types"], json!(["S", "N", "B"]));
    assert!(shape["size"]["total"].is_number());

    let ddl: Value = serde_json::from_str(shape["ddl"].as_str().unwrap()).expect("ddl is json");
    assert_eq!(ddl["TableName"], events);
    assert_eq!(
        ddl["KeySchema"],
        json!([{ "AttributeName": "user", "KeyType": "HASH" }, { "AttributeName": "at", "KeyType": "RANGE" }])
    );
    assert_eq!(ddl["BillingMode"], "PAY_PER_REQUEST");
    assert_eq!(ddl["GlobalSecondaryIndexes"][0]["IndexName"], "by_kind");
    assert_eq!(
        ddl["GlobalSecondaryIndexes"][0]["Projection"],
        json!({ "ProjectionType": "INCLUDE", "NonKeyAttributes": ["note"] })
    );
    assert_eq!(
        ddl["LocalSecondaryIndexes"][0]["Projection"],
        json!({ "ProjectionType": "KEYS_ONLY" })
    );

    let mixed: Value = call(
        state,
        "structure",
        json!({ "database": REGION, "schema": null, "object": format!("{}_mixed", prefix) }),
    )
    .await
    .unwrap();
    assert_eq!(mixed["columns"][0]["name"], "id");
    let number: &Value = mixed["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|column| column["name"] == "n")
        .unwrap();
    assert_eq!(number["type"], "N");
    assert_eq!(number["nullable"], false);
}

async fn creating(state: &State, prefix: &str) {
    let name: String = format!("{}_created", prefix);
    let create: Value = json!([{
        "op": "create_table",
        "columns": [
            { "name": "pk", "type": "S", "nullable": false, "default": null, "comment": null },
            { "name": "sk", "type": "n", "nullable": false, "default": null, "comment": null },
            { "name": "other", "type": "S", "nullable": true, "default": null, "comment": null },
        ],
        "primary_key": ["pk", "sk"],
    }]);
    let preview: Value = alter(state, &name, true, create.clone()).await.unwrap();
    let statement: &str = preview["statements"][0].as_str().unwrap();
    let request: Value =
        serde_json::from_str(statement.strip_prefix("CreateTable ").unwrap()).unwrap();
    assert_eq!(
        request,
        json!({
            "TableName": name,
            "AttributeDefinitions": [
                { "AttributeName": "pk", "AttributeType": "S" },
                { "AttributeName": "sk", "AttributeType": "N" },
            ],
            "KeySchema": [
                { "AttributeName": "pk", "KeyType": "HASH" },
                { "AttributeName": "sk", "KeyType": "RANGE" },
            ],
            "BillingMode": "PAY_PER_REQUEST",
        })
    );

    alter(state, &name, false, create).await.unwrap();
    let page: Value = browse(state, &name, json!({})).await.unwrap();
    assert_eq!(page["primary_key"], json!(["pk", "sk"]));
    assert_eq!(names(&page["columns"]), ["pk", "sk"]);
    assert_eq!(column(&page, "sk")["type"], "N");
    assert_eq!(page["rows"], json!([]));

    let three: String = alter(
        state,
        &format!("{}_bad", prefix),
        true,
        json!([{ "op": "create_table", "columns": [], "primary_key": ["a", "b", "c"] }]),
    )
    .await
    .unwrap_err();
    assert_eq!(
        three,
        "Change 1: A DynamoDB key is a partition key and an optional sort key"
    );
    let typed: String = alter(
        state,
        &format!("{}_bad", prefix),
        true,
        json!([{ "op": "create_table", "columns": [{ "name": "a", "type": "text", "nullable": false, "default": null, "comment": null }], "primary_key": ["a"] }]),
    )
    .await
    .unwrap_err();
    assert_eq!(typed, "Change 1: Key attribute a must be S, N or B");
    let column: String = alter(
        state,
        &name,
        false,
        json!([{ "op": "drop_column", "name": "other" }]),
    )
    .await
    .unwrap_err();
    assert_eq!(
        column,
        "Change 1: DynamoDB tables can only be created or dropped here"
    );
    let truncate: String = alter(state, &name, false, json!([{ "op": "truncate_table" }]))
        .await
        .unwrap_err();
    assert!(truncate.starts_with("DynamoDB can't truncate a table"));

    alter(state, &name, false, json!([{ "op": "drop_table" }]))
        .await
        .unwrap();
    let objects: Value = call(
        state,
        "objects",
        json!({ "database": REGION, "schema": null }),
    )
    .await
    .unwrap();
    assert!(!names(&objects).contains(&name));
}

async fn read_only(endpoint: &str, prefix: &str) {
    let state: State = connected(endpoint, true).await;
    let mixed: String = format!("{}_mixed", prefix);
    let selected: Value = execute(&state, &format!("SELECT * FROM \"{}\"", mixed), 10)
        .await
        .unwrap();
    assert_eq!(selected["rows"].as_array().unwrap().len(), 10);

    for statement in [
        format!("INSERT INTO \"{}\" VALUE {{'id': 'ro'}}", mixed),
        format!("UPDATE \"{}\" SET \"n\" = 1 WHERE \"id\" = 'a'", mixed),
        format!(
            "SELECT * FROM \"{0}\"; DELETE FROM \"{0}\" WHERE \"id\" = 'a'",
            mixed
        ),
    ] {
        assert_eq!(
            execute(&state, &statement, 10).await.unwrap_err(),
            "This connection is read-only"
        );
    }

    let change: Value =
        json!([{ "op": "delete", "match": { "id": "a" }, "values": {}, "defaults": [] }]);
    assert_eq!(
        apply(&state, &mixed, false, change.clone())
            .await
            .unwrap_err(),
        "This connection is read-only"
    );
    assert!(apply(&state, &mixed, true, change).await.is_ok());
    assert_eq!(
        alter(&state, &mixed, false, json!([{ "op": "drop_table" }]))
            .await
            .unwrap_err(),
        "This connection is read-only"
    );
}

async fn errors(endpoint: &str, state: &State, prefix: &str) {
    let missing: String = browse(state, &format!("{}_missing", prefix), json!({}))
        .await
        .unwrap_err();
    assert!(
        !missing.is_empty() && !missing.contains("service error"),
        "{}",
        missing
    );

    let other: State = State::default();
    let unreachable: String = call(
        &other,
        "connect",
        json!({
            "engine": "dynamodb",
            "fields": { "region": REGION, "endpoint": "https://recordcrate-missing.invalid", "access_key_id": "dummy", "secret_access_key": "dummy" },
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        unreachable,
        "Can't reach https://recordcrate-missing.invalid"
    );
    assert!(!unreachable.contains("DispatchFailure"), "{}", unreachable);

    let half: String = call(
        &other,
        "connect",
        json!({ "engine": "dynamodb", "fields": { "endpoint": endpoint, "access_key_id": "dummy" } }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        half,
        "Give both the access key ID and the secret access key"
    );
}

const CLOSED: &str = "This result is closed. Run the statement again.";
const NUMBER_COLUMN: usize = 1;

async fn kept(
    state: &State,
    session: Option<&str>,
    query_id: &str,
    statement: &str,
    limit: u32,
) -> Result<Value, String> {
    call(
        state,
        "execute",
        json!({
            "database": REGION,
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
    let index: usize = NUMBER_COLUMN;

    result["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| {
            row[index]
                .as_str()
                .expect("number")
                .parse()
                .expect("integer")
        })
        .collect()
}

async fn fill_numbers(client: &Client, table: &str) {
    client
        .create_table()
        .table_name(table)
        .attribute_definitions(definition("g", ScalarAttributeType::S))
        .attribute_definitions(definition("n", ScalarAttributeType::N))
        .key_schema(key("g", KeyType::Hash))
        .key_schema(key("n", KeyType::Range))
        .billing_mode(BillingMode::PayPerRequest)
        .send()
        .await
        .expect("create numbers table");
    let pad: String = "x".repeat(600);
    let mut puts: Vec<_> = Vec::new();
    for number in 1..=2500 {
        let mut fields: Vec<(&str, AttributeValue)> = vec![
            ("g", s("all")),
            ("n", n(&number.to_string())),
            ("pad", s(&pad)),
        ];
        if number == 2400 {
            fields.push(("late", s("yes")));
        }
        let request: WriteRequest = WriteRequest::builder()
            .put_request(
                PutRequest::builder()
                    .set_item(Some(item(fields)))
                    .build()
                    .unwrap(),
            )
            .build();
        puts.push(request);
    }
    for chunk in puts.chunks(25) {
        let mut pending: Vec<WriteRequest> = chunk.to_vec();
        while !pending.is_empty() {
            let output = client
                .batch_write_item()
                .request_items(table, pending)
                .send()
                .await
                .expect("write numbers");
            pending = output
                .unprocessed_items
                .unwrap_or_default()
                .remove(table)
                .unwrap_or_default();
        }
    }
}

#[tokio::test]
async fn fetch_pages() {
    let endpoint: String = match endpoint() {
        Some(endpoint) => endpoint,
        None => return,
    };
    let client: Client = admin(&endpoint).await;
    let prefix: String = format!("recordcrate_test_{}", random());
    let table: String = format!("{}_numbers", prefix);
    fill_numbers(&client, &table).await;

    let outcome = AssertUnwindSafe(fetching(&endpoint, &table))
        .catch_unwind()
        .await;
    cleanup(&client, &prefix).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

async fn fetching(endpoint: &str, table: &str) {
    let state: State = connected(endpoint, false).await;
    let all: String = format!("SELECT * FROM \"{}\" WHERE \"g\" = 'all'", table);
    let few: String = format!("{} AND \"n\" <= 50", all);

    let first: Value = kept(&state, Some("k"), "pages", &all, 1000).await.unwrap();
    assert_eq!(first["more"], true);
    assert_eq!(first["truncated"], true);
    assert_eq!(numbers(&first), (1..=1000).collect::<Vec<u32>>());
    let columns: Vec<String> = names(&first["columns"]);
    assert_eq!(columns, vec!["g", "n", "pad"]);
    let second: Value = fetch(&state, "pages", 1000).await.unwrap();
    assert_eq!(second["more"], true);
    assert_eq!(numbers(&second), (1001..=2000).collect::<Vec<u32>>());
    let mut rest: Vec<u32> = Vec::new();
    loop {
        let page: Value = fetch(&state, "pages", 1000).await.unwrap();
        assert_eq!(page["rows"][0].as_array().unwrap().len(), columns.len());
        rest.extend(numbers(&page));
        if page["more"] == false {
            break;
        }
    }
    assert_eq!(rest, (2001..=2500).collect::<Vec<u32>>());
    assert_eq!(fetch(&state, "pages", 1000).await.unwrap_err(), CLOSED);

    let unkept: Value = execute(&state, &few, 10).await.unwrap();
    assert_eq!(unkept["more"], false);
    assert_eq!(unkept["truncated"], true);

    let small: Value = kept(&state, None, "small", &few, 7).await.unwrap();
    assert_eq!(small["more"], true);
    let page: Value = fetch(&state, "small", 3).await.unwrap();
    assert_eq!(numbers(&page), vec![8, 9, 10]);
    let mut rest: Vec<u32> = Vec::new();
    loop {
        let page: Value = fetch(&state, "small", 100_000).await.unwrap();
        rest.extend(numbers(&page));
        if page["more"] == false {
            break;
        }
    }
    assert_eq!(rest, (11..=50).collect::<Vec<u32>>());

    kept(&state, Some("k"), "closing", &few, 10).await.unwrap();
    let closed: Value = call(&state, "close_result", json!({ "query_id": "closing" }))
        .await
        .unwrap();
    assert_eq!(closed, json!({}));
    assert_eq!(fetch(&state, "closing", 10).await.unwrap_err(), CLOSED);

    kept(&state, Some("k"), "replaced", &few, 10).await.unwrap();
    kept(&state, Some("o"), "other", &few, 10).await.unwrap();
    let next: Value = call(
        &state,
        "execute",
        json!({
            "database": REGION,
            "session": "k",
            "query_id": random(),
            "statement": format!("SELECT * FROM \"{}\" WHERE \"g\" = 'all' AND \"n\" = 1", table),
            "limit": 10,
        }),
    )
    .await
    .unwrap();
    assert_eq!(numbers(&next), vec![1]);
    assert_eq!(fetch(&state, "replaced", 10).await.unwrap_err(), CLOSED);
    let other: Value = fetch(&state, "other", 10).await.unwrap();
    assert_eq!(numbers(&other), (11..=20).collect::<Vec<u32>>());

    kept(&state, Some("k"), "ending", &few, 10).await.unwrap();
    call(&state, "end_session", json!({ "session": "k" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "ending", 10).await.unwrap_err(), CLOSED);

    kept(&state, Some("k"), "cancelled", &few, 10)
        .await
        .unwrap();
    call(&state, "cancel", json!({ "query_id": "cancelled" }))
        .await
        .unwrap();
    assert_eq!(fetch(&state, "cancelled", 10).await.unwrap_err(), CLOSED);
    let after: Value = execute(&state, &few, 5).await.unwrap();
    assert_eq!(numbers(&after), vec![1, 2, 3, 4, 5]);
    let other: Value = fetch(&state, "other", 10).await.unwrap();
    assert_eq!(numbers(&other), (21..=30).collect::<Vec<u32>>());
    call(&state, "close_result", json!({ "query_id": "other" }))
        .await
        .unwrap();
}
