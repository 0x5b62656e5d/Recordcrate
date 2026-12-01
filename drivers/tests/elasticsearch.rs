use drivers::engines::elasticsearch::browse::{self, Paging, Position};
use drivers::engines::elasticsearch::responses::{self, Shaped};
use drivers::engines::elasticsearch::{self, Flavor, console, mapping};
use drivers::handler::{self, State};
use futures_util::FutureExt;
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

const CANCEL_AFTER: Duration = Duration::from_millis(500);
const CANCEL_LIMIT: Duration = Duration::from_secs(5);
const SLOW_HEALTH: &str = "GET /_cluster/health?wait_for_nodes=99&timeout=20s";

struct Server {
    api_key: Option<String>,
    engine: &'static str,
    host: String,
    name: &'static str,
    password: Option<String>,
    port: u16,
    secure: bool,
    user: Option<String>,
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

fn server(engine: &'static str) -> Option<Server> {
    let (prefix, name): (&str, &'static str) = match engine {
        "opensearch" => ("OPENSEARCH", "OpenSearch"),
        _ => ("ELASTICSEARCH", "Elasticsearch"),
    };
    let named = |suffix: &str| -> String { format!("{}_{}", prefix, suffix) };
    let url: Url = match variable(&named("URL")).map(|url| Url::parse(&url)) {
        Some(Ok(url)) => url,
        Some(Err(_)) => panic!("{} isn't a URL", named("URL")),
        None => {
            println!("skipping: {} is not set", named("URL"));

            return None;
        }
    };
    let host: String = url.host_str().unwrap_or_default().to_string();
    let bare: &str = host.trim_start_matches('[').trim_end_matches(']');
    assert!(
        bare != "localhost" && !bare.starts_with("127.") && bare != "::1",
        "refusing to test against a local server"
    );
    let secure: bool = url.scheme() == "https";
    let user: Option<String> = variable(&named("USER"))
        .or_else(|| Some(url.username().to_string()).filter(|user| !user.is_empty()));
    let password: Option<String> =
        variable(&named("PASSWORD")).or_else(|| url.password().map(str::to_string));

    Some(Server {
        api_key: variable(&named("API_KEY")),
        engine,
        name,
        port: url.port().unwrap_or(if secure { 443 } else { 9200 }),
        host,
        password,
        secure,
        user,
    })
}

impl Server {
    fn connect_params(&self, engine: &str, read_only: bool) -> Value {
        let (user, password): (Option<&str>, Option<&str>) = match &self.api_key {
            Some(key) => (None, Some(key.as_str())),
            None => (self.user.as_deref(), self.password.as_deref()),
        };

        json!({
            "engine": engine,
            "host": self.host,
            "port": self.port,
            "user": user,
            "password": password,
            "database": null,
            "tls": { "mode": if self.secure { "verify-full" } else { "disable" }, "ca_file": null, "cert_file": null, "key_file": null, "server_name": null },
            "read_only": read_only,
        })
    }

    fn scrub(&self, text: &str) -> String {
        text.replace(&self.host, "<host>")
    }

    async fn call(&self, state: &State, method: &str, params: Value) -> Result<Value, String> {
        match Box::pin(handler::handle(
            Arc::clone(state),
            method.to_string(),
            Some(params),
        ))
        .await
        {
            Some(Ok(value)) => Ok(value),
            Some(Err(err)) => Err(self.scrub(&err.to_string())),
            None => panic!("unknown method {}", method),
        }
    }

    async fn connected(&self, read_only: bool) -> (State, String) {
        let state: State = State::default();
        let result: Value = self
            .call(
                &state,
                "connect",
                self.connect_params(self.engine, read_only),
            )
            .await
            .unwrap_or_else(|err| panic!("connect failed: {}", err));
        let server: &str = result["server"].as_str().unwrap();
        assert!(
            server.starts_with(&format!("{} ", self.name)),
            "server was {}",
            server
        );
        assert_eq!(result["import_limit"], 0);

        (state, result["database"].as_str().unwrap().to_string())
    }
}

fn random() -> String {
    format!("{:08x}", RandomState::new().build_hasher().finish() as u32)
}

async fn execute(
    server: &Server,
    state: &State,
    database: &str,
    statement: &str,
    limit: u32,
    keep: bool,
) -> Result<Value, String> {
    let query_id: String = format!("q{}", random());

    server
        .call(
            state,
            "execute",
            json!({
                "database": database,
                "session": null,
                "query_id": query_id,
                "statement": statement,
                "limit": limit,
                "keep": keep,
            }),
        )
        .await
}

fn shaped(json: Value) -> Shaped {
    responses::shaped(&json)
}

fn names(shaped: &Shaped) -> Vec<&str> {
    shaped
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect()
}

fn cells(rows: &[&[Option<&str>]]) -> Vec<Vec<Option<String>>> {
    rows.iter()
        .map(|row| row.iter().map(|cell| cell.map(str::to_string)).collect())
        .collect()
}

#[test]
fn authorization() {
    assert_eq!(
        elasticsearch::authorization(Some("elastic"), Some("changeme")),
        Some("Basic ZWxhc3RpYzpjaGFuZ2VtZQ==".to_string())
    );
    assert_eq!(
        elasticsearch::authorization(Some("elastic"), None),
        Some("Basic ZWxhc3RpYzo=".to_string())
    );
    assert_eq!(
        elasticsearch::authorization(
            Some(""),
            Some("VnVhQ2ZHY0JDZGJrUW0tZTVhT3g6dWkybHAyYXhUTm1zeWFrdzl0dk5udw==")
        ),
        Some("ApiKey VnVhQ2ZHY0JDZGJrUW0tZTVhT3g6dWkybHAyYXhUTm1zeWFrdzl0dk5udw==".to_string())
    );
    assert_eq!(
        elasticsearch::authorization(None, Some("key")),
        Some("ApiKey key".to_string())
    );
    assert_eq!(elasticsearch::authorization(None, None), None);
    assert_eq!(elasticsearch::authorization(Some(""), Some("")), None);
}

#[test]
fn flavors() {
    let elastic: Value = json!({ "cluster_name": "c", "version": { "number": "8.19.10", "build_flavor": "default" } });
    let open: Value = json!({ "cluster_name": "c", "version": { "distribution": "opensearch", "number": "2.19.1" } });
    assert!(elasticsearch::flavor(&elastic) == Flavor::Elasticsearch);
    assert!(elasticsearch::flavor(&open) == Flavor::Opensearch);
    assert_eq!(elasticsearch::server(&elastic), "Elasticsearch 8.19.10");
    assert_eq!(elasticsearch::server(&open), "OpenSearch 2.19.1");

    assert_eq!(
        browse::paging(9_950, 50, 10_000),
        Paging::Plain {
            from: 9_950,
            size: 50
        }
    );
    assert_eq!(browse::paging(10_000, 50, 10_000), Paging::Deep);
    assert_eq!(browse::paging(9_990, 50, 10_000), Paging::Deep);
}

#[test]
fn console_requests() {
    let request: console::Request = console::parse(
        "# all of them\nget logs/_search\n{\n  \"query\": { \"match_all\": {} }\n}\n",
    )
    .unwrap();
    assert_eq!(request.method, Method::GET);
    assert_eq!(request.path, "/logs/_search");
    let body: console::Payload = request.body.unwrap();
    assert!(!body.ndjson);
    assert_eq!(body.bytes, br#"{"query":{"match_all":{}}}"#);

    let bulk: console::Request = console::parse(
        "POST _bulk\n{ \"index\": { \"_index\": \"a\" } }\n{ \"n\": 1 }\n// a comment\n{ \"delete\": { \"_index\": \"a\", \"_id\": \"2\" } }",
    )
    .unwrap();
    let body: console::Payload = bulk.body.unwrap();
    assert!(body.ndjson);
    assert_eq!(
        String::from_utf8(body.bytes).unwrap(),
        "{\"index\":{\"_index\":\"a\"}}\n{\"n\":1}\n{\"delete\":{\"_index\":\"a\",\"_id\":\"2\"}}\n"
    );

    let sql: console::Request = console::parse(
        "POST /_sql?format=json\n{ \"query\": \"\"\"\nSELECT \"a\"\n# kept\nFROM t\n\"\"\" }",
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(sql.body.unwrap().bytes).unwrap(),
        r#"{"query":"\nSELECT \"a\"\n# kept\nFROM t\n"}"#
    );

    assert_eq!(
        console::parse("GET _cat/indices").unwrap().path,
        "/_cat/indices?format=json"
    );
    assert_eq!(
        console::parse("GET _cat/indices?v").unwrap().path,
        "/_cat/indices?v&format=json"
    );
    assert_eq!(
        console::parse("GET _cat/indices?format=txt").unwrap().path,
        "/_cat/indices?format=txt"
    );
    assert!(console::parse("HEAD /logs").unwrap().body.is_none());

    assert_eq!(
        console::parse("FETCH /logs").err().unwrap().to_string(),
        "Start the request with GET, POST, PUT, DELETE, HEAD or PATCH"
    );
    assert_eq!(
        console::parse("GET").err().unwrap().to_string(),
        "A request starts with a method and a path, such as GET /_search"
    );
    assert_eq!(
        console::parse("POST /a/_doc\n{}\n{}")
            .err()
            .unwrap()
            .to_string(),
        "Only _bulk and _msearch take more than one JSON document"
    );
    assert!(
        console::parse("POST /a/_doc\n{ nope }")
            .err()
            .unwrap()
            .to_string()
            .starts_with("The body isn't valid JSON")
    );

    let reads = |statement: &str| console::reads(&console::parse(statement).unwrap());
    assert!(reads("GET /a/_doc/1"));
    assert!(reads("HEAD /a"));
    assert!(reads("POST /a,b/_search?size=0\n{}"));
    assert!(reads("POST _count"));
    assert!(reads("POST /_msearch\n{}\n{}"));
    assert!(reads("POST /a/_mget\n{\"ids\": [\"1\"]}"));
    assert!(reads("POST _sql?format=json\n{\"query\": \"SELECT 1\"}"));
    assert!(reads("POST _plugins/_sql\n{\"query\": \"SELECT 1\"}"));
    assert!(!reads("POST /a/_doc\n{}"));
    assert!(!reads("PUT /a"));
    assert!(!reads("DELETE /a"));
    assert!(!reads("POST /a/_update_by_query"));
    assert!(!reads("POST /_search/../_bulk\n{}"));
    assert!(!reads("POST _sql/close\n{\"cursor\": \"x\"}"));
    assert!(elasticsearch::reads("GET /_cluster/health"));
    assert!(!elasticsearch::reads("PATCH /a"));
    assert!(!elasticsearch::reads("nonsense"));
}

#[test]
fn hits_and_documents() {
    let search: Shaped = shaped(json!({
        "took": 1,
        "hits": {
            "total": { "value": 2, "relation": "eq" },
            "hits": [
                { "_index": "a", "_id": "1", "_score": 1.5, "_source": { "name": "Ada", "address": { "city": "London" }, "tags": ["x", "y"] } },
                { "_index": "a", "_id": "2", "_score": 0.5, "_source": { "name": "Grace", "n": 7 } },
            ],
        },
    }));
    assert_eq!(
        names(&search),
        ["_id", "_score", "name", "address.city", "tags", "n"]
    );
    assert_eq!(
        search.rows,
        cells(&[
            &[
                Some("1"),
                Some("1.5"),
                Some("Ada"),
                Some("London"),
                Some("[\"x\",\"y\"]"),
                None
            ],
            &[Some("2"), Some("0.5"), Some("Grace"), None, None, Some("7")],
        ])
    );
    let kinds: Vec<&str> = search
        .columns
        .iter()
        .map(|column| column.kind.as_str())
        .collect();
    assert_eq!(kinds, ["text", "float", "text", "text", "json", "integer"]);

    let unscored: Shaped = shaped(json!({
        "hits": { "hits": [
            { "_index": "a", "_id": "1", "_score": null, "_source": { "n": 1 } },
            { "_index": "b", "_id": "1", "_score": null, "_source": { "n": 2 } },
        ] },
    }));
    assert_eq!(names(&unscored), ["_index", "_id", "n"]);

    let empty: Shaped = shaped(json!({ "hits": { "hits": [] } }));
    assert_eq!(names(&empty), ["_id"]);
    assert!(empty.rows.is_empty());

    let document: Shaped = shaped(
        json!({ "_index": "a", "_id": "9", "_version": 1, "found": true, "_source": { "name": "Ada" } }),
    );
    assert_eq!(document.rows, cells(&[&[Some("9"), Some("Ada")]]));

    let missing: Shaped = shaped(json!({ "_index": "a", "_id": "9", "found": false }));
    assert_eq!(names(&missing), ["response"]);

    let mget: Shaped = shaped(json!({ "docs": [
        { "_index": "a", "_id": "1", "found": true, "_source": { "n": 1 } },
        { "_index": "a", "_id": "2", "found": false },
    ] }));
    assert_eq!(mget.rows, cells(&[&[Some("1"), Some("1")]]));

    let count: Shaped = shaped(json!({ "count": 42, "_shards": { "total": 1 } }));
    assert_eq!(names(&count), ["count"]);
    assert_eq!(count.rows, cells(&[&[Some("42")]]));
}

#[test]
fn aggregations() {
    let terms: Shaped = shaped(json!({
        "hits": { "total": { "value": 5 }, "hits": [] },
        "aggregations": {
            "total": { "value": 12.5 },
            "by_city": {
                "doc_count_error_upper_bound": 0,
                "buckets": [
                    { "key": "London", "doc_count": 3, "avg_age": { "value": 30.0 }, "stats": { "count": 3, "min": 1.0, "max": 5.0 } },
                    { "key": "Paris", "doc_count": 2, "avg_age": { "value": null } },
                ],
            },
        },
    }));
    assert_eq!(
        names(&terms),
        [
            "total",
            "by_city",
            "by_city.doc_count",
            "avg_age",
            "stats.count",
            "stats.min",
            "stats.max"
        ]
    );
    assert_eq!(
        terms.rows,
        cells(&[
            &[
                Some("12.5"),
                Some("London"),
                Some("3"),
                Some("30.0"),
                Some("3"),
                Some("1.0"),
                Some("5.0")
            ],
            &[
                Some("12.5"),
                Some("Paris"),
                Some("2"),
                None,
                None,
                None,
                None
            ],
        ])
    );

    let nested: Shaped = shaped(json!({
        "hits": { "hits": [] },
        "aggregations": {
            "per_day": { "buckets": [
                { "key": 1700000000000u64, "key_as_string": "2023-11-14", "doc_count": 4, "by_level": { "buckets": {
                    "errors": { "doc_count": 1 },
                    "warnings": { "doc_count": 3 },
                } } },
            ] },
            "percentiles": { "values": { "50.0": 2.0, "99.0": 9.0 } },
            "only_errors": { "doc_count": 7, "latest": { "value_as_string": "2023-11-15", "value": 1.0 } },
        },
    }));
    assert_eq!(
        names(&nested),
        [
            "percentiles.values.50.0",
            "percentiles.values.99.0",
            "only_errors.doc_count",
            "latest",
            "per_day",
            "per_day.doc_count",
            "by_level",
            "by_level.doc_count"
        ]
    );
    assert_eq!(
        nested.rows,
        cells(&[
            &[
                Some("2.0"),
                Some("9.0"),
                Some("7"),
                Some("2023-11-15"),
                Some("2023-11-14"),
                Some("4"),
                Some("errors"),
                Some("1")
            ],
            &[
                Some("2.0"),
                Some("9.0"),
                Some("7"),
                Some("2023-11-15"),
                Some("2023-11-14"),
                Some("4"),
                Some("warnings"),
                Some("3")
            ],
        ])
    );
}

#[test]
fn other_responses() {
    let elastic_sql: Shaped = shaped(json!({
        "columns": [{ "name": "name", "type": "text" }, { "name": "age", "type": "long" }, { "name": "born", "type": "datetime" }],
        "rows": [["Ada", 36, "1815-12-10T00:00:00.000Z"]],
        "cursor": "abc",
    }));
    assert_eq!(names(&elastic_sql), ["name", "age", "born"]);
    let kinds: Vec<&str> = elastic_sql
        .columns
        .iter()
        .map(|column| column.kind.as_str())
        .collect();
    assert_eq!(kinds, ["text", "integer", "timestamp"]);
    assert_eq!(elastic_sql.cursor.as_deref(), Some("abc"));

    let open_sql: Shaped = shaped(json!({
        "schema": [{ "name": "name", "type": "keyword" }, { "name": "COUNT(*)", "alias": "n", "type": "integer" }],
        "datarows": [["Ada", 1], [null, 2]],
        "total": 2,
        "size": 2,
        "status": 200,
    }));
    assert_eq!(names(&open_sql), ["name", "n"]);
    assert_eq!(
        open_sql.rows,
        cells(&[&[Some("Ada"), Some("1")], &[None, Some("2")]])
    );
    assert!(open_sql.cursor.is_none());

    let bulk: Shaped = shaped(json!({
        "errors": true,
        "items": [
            { "index": { "_index": "a", "_id": "1", "status": 201, "result": "created" } },
            { "create": { "_index": "a", "_id": "2", "status": 409, "error": { "type": "version_conflict_engine_exception", "reason": "[2]: version conflict, document already exists" } } },
        ],
    }));
    assert_eq!(bulk.affected, Some(1));
    assert_eq!(
        names(&bulk),
        ["action", "_index", "_id", "status", "result", "error"]
    );
    assert_eq!(
        bulk.rows[1][5].as_deref(),
        Some("version_conflict_engine_exception: [2]: version conflict, document already exists")
    );

    let cat: Shaped =
        shaped(json!([{ "index": "a", "docs.count": "3" }, { "index": "b", "docs.count": "0" }]));
    assert_eq!(names(&cat), ["index", "docs.count"]);
    assert_eq!(cat.rows.len(), 2);

    let created: Shaped =
        shaped(json!({ "_index": "a", "_id": "1", "result": "created", "_version": 1 }));
    assert_eq!(created.affected, Some(1));
    assert_eq!(names(&created), ["response"]);
    let noop: Shaped = shaped(json!({ "_index": "a", "_id": "1", "result": "noop" }));
    assert_eq!(noop.affected, Some(0));
    let by_query: Shaped = shaped(
        json!({ "took": 3, "total": 4, "updated": 3, "deleted": 0, "batches": 1, "failures": [] }),
    );
    assert_eq!(by_query.affected, Some(3));
    let health: Shaped = shaped(json!({ "cluster_name": "c", "status": "green" }));
    assert_eq!(health.affected, None);
    assert_eq!(health.columns[0].kind, "json");

    let head: Shaped = responses::shape(true, StatusCode::NOT_FOUND, b"").unwrap();
    assert_eq!(head.rows, cells(&[&[Some("404 Not Found")]]));
    let text: Shaped = responses::shape(false, StatusCode::OK, b"green\n").unwrap();
    assert_eq!(text.rows, cells(&[&[Some("green\n")]]));
    let timed_out: Shaped =
        responses::shape(false, StatusCode::REQUEST_TIMEOUT, br#"{"timed_out":true}"#).unwrap();
    assert_eq!(names(&timed_out), ["response"]);

    let missing: String = responses::shape(
        false,
        StatusCode::NOT_FOUND,
        br#"{"error":{"root_cause":[{"type":"index_not_found_exception","reason":"no such index [x]"}],"type":"index_not_found_exception","reason":"no such index [x]"},"status":404}"#,
    )
    .err()
    .unwrap()
    .to_string();
    assert_eq!(missing, "index_not_found_exception: no such index [x]");
    let alias: String = responses::shape(
        false,
        StatusCode::NOT_FOUND,
        br#"{"error":"alias [x] missing","status":404}"#,
    )
    .err()
    .unwrap()
    .to_string();
    assert_eq!(alias, "alias [x] missing");
    let gateway: String = responses::shape(false, StatusCode::BAD_GATEWAY, b"<html>bad</html>")
        .err()
        .unwrap()
        .to_string();
    assert_eq!(
        gateway,
        "The server answered 502 Bad Gateway: <html>bad</html>"
    );
}

#[test]
fn mappings() {
    let parsed: mapping::Mapping = mapping::parse(&json!({
        "people": { "mappings": {
            "dynamic": "strict",
            "properties": {
                "name": { "type": "text", "analyzer": "english", "fields": { "raw": { "type": "keyword" } } },
                "bio": { "type": "text" },
                "age": { "type": "integer" },
                "address": { "properties": { "city": { "type": "keyword" }, "geo": { "type": "geo_point" } } },
                "pets": { "type": "nested", "properties": { "name": { "type": "keyword" } } },
                "nickname": { "type": "alias", "path": "name" },
                "born": { "type": "date", "format": "yyyy-MM-dd" },
                "extra": { "type": "object", "enabled": false },
            },
        } },
    }));
    assert!(parsed.is_index("people"));
    assert!(!parsed.is_index("everyone"));
    let fields: Vec<(&str, &str, Option<&str>)> = parsed
        .fields
        .iter()
        .map(|field| {
            (
                field.name.as_str(),
                field.r#type.as_str(),
                field.sort.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        fields,
        [
            ("name", "text", Some("name.raw")),
            ("bio", "text", None),
            ("age", "integer", Some("age")),
            ("address.city", "keyword", Some("address.city")),
            ("address.geo", "geo_point", None),
            ("pets", "nested", None),
            ("born", "date", Some("born")),
            ("extra", "object", None),
        ]
    );
    assert_eq!(
        parsed.fields[0].detail.as_deref(),
        Some("analyzer english, fields raw (keyword)")
    );
    assert_eq!(parsed.fields[7].detail.as_deref(), Some("enabled false"));
    assert!(parsed.covers("address"));
    assert!(!parsed.covers("addr"));

    let sorted: Vec<Value> = browse::sorting(
        &Some(vec![
            serde_json::from_value(json!({ "column": "name", "descending": true })).unwrap(),
            serde_json::from_value(json!({ "column": "age", "descending": false })).unwrap(),
        ]),
        &parsed,
    )
    .unwrap();
    assert_eq!(
        sorted,
        vec![
            json!({ "name.raw": { "order": "desc" } }),
            json!({ "age": { "order": "asc" } })
        ]
    );
    let unsortable: String = browse::sorting(
        &Some(vec![
            serde_json::from_value(json!({ "column": "bio", "descending": false })).unwrap(),
        ]),
        &parsed,
    )
    .err()
    .unwrap()
    .to_string();
    assert_eq!(
        unsortable,
        "bio is a text field without a keyword sub-field, so it can't be sorted"
    );

    let source: Value = json!({ "address": { "city": "Paris" }, "a.b": 1, "pets": [{ "name": "Rex" }, { "name": "Tom" }] });
    assert_eq!(
        mapping::lookup(&source, "address.city"),
        Some(json!("Paris"))
    );
    assert_eq!(mapping::lookup(&source, "a.b"), Some(json!(1)));
    assert_eq!(
        mapping::lookup(&source, "pets.name"),
        Some(json!(["Rex", "Tom"]))
    );
    assert_eq!(mapping::lookup(&source, "address.zip"), None);

    assert_eq!(mapping::typed(Some("integer"), Some("42")), json!(42));
    assert_eq!(mapping::typed(Some("integer"), Some("x")), json!("x"));
    assert_eq!(mapping::typed(Some("double"), Some("1.5")), json!(1.5));
    assert_eq!(mapping::typed(Some("keyword"), Some("42")), json!("42"));
    assert_eq!(
        mapping::typed(Some("keyword"), Some("[\"a\", \"b\"]")),
        json!(["a", "b"])
    );
    assert_eq!(mapping::typed(Some("boolean"), Some("true")), json!(true));
    assert_eq!(
        mapping::typed(Some("geo_point"), Some("{\"lat\": 1, \"lon\": 2}")),
        json!({ "lat": 1, "lon": 2 })
    );
    assert_eq!(mapping::typed(None, Some("7")), json!(7));
    assert_eq!(mapping::typed(None, Some("hello")), json!("hello"));
    assert_eq!(mapping::typed(Some("text"), None), Value::Null);

    assert_eq!(
        mapping::unflatten(vec![
            ("address.city".to_string(), json!("Paris")),
            ("address.zip".to_string(), json!("75001")),
            ("name".to_string(), json!("Ada")),
        ]),
        json!({ "address": { "city": "Paris", "zip": "75001" }, "name": "Ada" })
    );
    assert_eq!(
        mapping::properties(&[
            ("a.b".to_string(), "keyword".to_string()),
            ("c".to_string(), "long".to_string())
        ]),
        json!({ "a": { "properties": { "b": { "type": "keyword" } } }, "c": { "type": "long" } })
    );
}

#[test]
fn filters_and_pages() {
    assert_eq!(browse::filter(&None).unwrap(), json!({ "match_all": {} }));
    assert_eq!(
        browse::filter(&Some("  ".to_string())).unwrap(),
        json!({ "match_all": {} })
    );
    assert_eq!(
        browse::filter(&Some("status:active AND age:>30".to_string())).unwrap(),
        json!({ "query_string": { "query": "status:active AND age:>30" } })
    );
    assert_eq!(
        browse::filter(&Some("{\"term\": {\"status\": \"active\"}}".to_string())).unwrap(),
        json!({ "term": { "status": "active" } })
    );
    assert_eq!(
        browse::filter(&Some(
            "{\"query\": {\"exists\": {\"field\": \"a\"}}}".to_string()
        ))
        .unwrap(),
        json!({ "exists": { "field": "a" } })
    );
    assert!(browse::filter(&Some("{ nope".to_string())).is_err());

    assert!(matches!(
        browse::position(&None).unwrap(),
        Position::Offset(0)
    ));
    assert!(matches!(
        browse::position(&Some("50".to_string())).unwrap(),
        Position::Offset(50)
    ));
    assert!(browse::position(&Some("-1".to_string())).is_err());
    let deep: Position = Position::After {
        after: vec![json!(1.0), json!(12)],
        offset: 10_050,
        pit: "abc==".to_string(),
    };
    let token: String = browse::token(&deep);
    match browse::position(&Some(token)).unwrap() {
        Position::After { after, offset, pit } => {
            assert_eq!(after, vec![json!(1.0), json!(12)]);
            assert_eq!(offset, 10_050);
            assert_eq!(pit, "abc==");
        }
        Position::Offset(_) => panic!("lost the point in time"),
    }

    let tasks: Value = json!({ "nodes": { "n1": { "tasks": {
        "n1:10": { "id": 10, "cancellable": true, "headers": { "X-Opaque-Id": "q1" } },
        "n1:11": { "id": 11, "cancellable": false, "headers": { "X-Opaque-Id": "q1" } },
        "n1:12": { "id": 12, "cancellable": true, "headers": {} },
    } } } });
    assert_eq!(
        elasticsearch::running(&tasks, "q1"),
        vec![("n1".to_string(), "10".to_string())]
    );
    assert_eq!(elasticsearch::segment("logs-2026.11"), "logs-2026.11");
    assert_eq!(elasticsearch::segment("a b/c"), "a%20b%2Fc");
}

#[tokio::test]
async fn cluster() {
    if let Some(server) = server("elasticsearch") {
        on_cluster(&server).await;
    }
}

#[tokio::test]
async fn opensearch_cluster() {
    if let Some(server) = server("opensearch") {
        on_cluster(&server).await;
    }
}

async fn on_cluster(server: &Server) {
    let (state, database): (State, String) = server.connected(false).await;
    let databases: Value = server.call(&state, "databases", json!({})).await.unwrap();
    assert_eq!(databases, json!([{ "name": database }]));
    let error: String = server
        .call(&state, "schemas", json!({ "database": database }))
        .await
        .unwrap_err();
    assert_eq!(error, "Elasticsearch has no schemas");

    let health: Value = execute(server, &state, &database, "GET _cluster/health", 100, false)
        .await
        .unwrap();
    assert_eq!(health["columns"][0]["name"], "response");
    let body: Value = serde_json::from_str(health["rows"][0][0].as_str().unwrap()).unwrap();
    assert_eq!(body["cluster_name"], database.as_str());

    let cat: Value = execute(server, &state, &database, "GET _cat/health", 100, false)
        .await
        .unwrap();
    assert!(
        cat["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|column| column["name"] == "status")
    );

    let pools: Value = execute(
        server,
        &state,
        &database,
        "GET _cat/thread_pool?h=name",
        3,
        true,
    )
    .await
    .unwrap();
    assert_eq!(pools["rows"].as_array().unwrap().len(), 3);
    assert_eq!(pools["truncated"], true);
    assert_eq!(pools["more"], true);

    let timed_out: Value = execute(
        server,
        &state,
        &database,
        "GET /_cluster/health?wait_for_nodes=99&timeout=1s",
        100,
        false,
    )
    .await
    .unwrap();
    let body: Value = serde_json::from_str(timed_out["rows"][0][0].as_str().unwrap()).unwrap();
    assert_eq!(body["timed_out"], true);

    let head: Value = execute(server, &state, &database, "HEAD /", 100, false)
        .await
        .unwrap();
    assert_eq!(head["rows"], json!([["200 OK"]]));

    let bad: String = execute(
        server,
        &state,
        &database,
        "GET /_cluster/health\n{ nope",
        100,
        false,
    )
    .await
    .unwrap_err();
    assert!(bad.starts_with("The body isn't valid JSON"), "{}", bad);

    let query_id: String = format!("c{}", random());
    let running = server.call(
        &state,
        "execute",
        json!({ "database": database, "session": null, "query_id": query_id, "statement": SLOW_HEALTH, "limit": 10 }),
    );
    let started: Instant = Instant::now();
    let cancelling = async {
        tokio::time::sleep(CANCEL_AFTER).await;
        server
            .call(&state, "cancel", json!({ "query_id": query_id }))
            .await
    };
    let (outcome, cancelled): (Result<Value, String>, Result<Value, String>) =
        tokio::join!(running, cancelling);
    assert_eq!(cancelled.unwrap(), json!({}));
    assert_eq!(outcome.unwrap_err(), "Query cancelled");
    assert!(started.elapsed() < CANCEL_LIMIT);

    let (reader, _): (State, String) = server.connected(true).await;
    for statement in [
        "PUT /recordcrate_test_never",
        "POST /recordcrate_test_never/_doc\n{}",
        "DELETE /recordcrate_test_never",
    ] {
        let refused: String = execute(server, &reader, &database, statement, 10, false)
            .await
            .unwrap_err();
        assert_eq!(refused, "This connection is read-only");
    }
    let allowed: Value = execute(server, &reader, &database, "GET _cluster/health", 10, false)
        .await
        .unwrap();
    assert_eq!(allowed["columns"][0]["name"], "response");

    let other: State = State::default();
    let opened: Value = server
        .call(
            &other,
            "connect",
            server.connect_params(
                if server.engine == "opensearch" {
                    "elasticsearch"
                } else {
                    "opensearch"
                },
                false,
            ),
        )
        .await
        .unwrap();
    assert!(
        opened["server"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{} ", server.name))
    );
}

async fn writable(server: &Server, state: &State, database: &str, index: &str) -> bool {
    if server.engine == "opensearch" {
        return true;
    }
    let check: String = format!(
        "POST /_security/user/_has_privileges\n{}",
        json!({ "index": [{ "names": [index], "privileges": ["create_index", "delete_index", "manage", "write", "read"] }] })
    );
    match execute(server, state, database, &check, 10, false).await {
        Ok(result) => {
            let reply: Value = serde_json::from_str(result["rows"][0][0].as_str().unwrap_or("{}"))
                .unwrap_or(Value::Null);

            reply["has_all_requested"] == true
        }
        Err(err) => err.contains("Security must be explicitly enabled"),
    }
}

#[tokio::test]
async fn documents() {
    if let Some(server) = server("elasticsearch") {
        on_documents(&server).await;
    }
}

#[tokio::test]
async fn opensearch_documents() {
    if let Some(server) = server("opensearch") {
        on_documents(&server).await;
    }
}

async fn on_documents(server: &Server) {
    let (state, database): (State, String) = server.connected(false).await;
    let index: String = format!("recordcrate_test_{}", random());
    if !writable(server, &state, &database, &index).await {
        println!("skipping: the test user can't create and write recordcrate_test_* indices");

        return;
    }

    let copy: String = format!("{}_copy", index);
    let outcome = AssertUnwindSafe(scenario(server, &state, &database, &index, &copy))
        .catch_unwind()
        .await;
    for name in [&index, &copy] {
        let statement: String = format!("DELETE /{}?ignore_unavailable=true", name);
        if let Err(err) = execute(server, &state, &database, &statement, 10, false).await {
            eprintln!("cleanup failed: {}", err);
        }
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

async fn browse(
    server: &Server,
    state: &State,
    database: &str,
    object: &str,
    extra: Value,
) -> Result<Value, String> {
    let mut params: Value = json!({
        "database": database,
        "schema": null,
        "object": object,
        "sort": [],
        "filter": null,
        "limit": 10,
        "page": null,
    });
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }

    server.call(state, "browse", params).await
}

fn column(page: &Value, row: usize, name: &str) -> Value {
    let position: usize = page["columns"]
        .as_array()
        .unwrap()
        .iter()
        .position(|column| column["name"] == name)
        .unwrap_or_else(|| panic!("no column {}", name));

    page["rows"][row][position].clone()
}

async fn scenario(server: &Server, state: &State, database: &str, index: &str, copy: &str) {
    let created: Value = server
        .call(
            state,
            "alter",
            json!({
                "database": database, "schema": null, "object": index, "preview": false,
                "changes": [{ "op": "create_table", "primary_key": ["_id"], "columns": [
                    { "name": "_id", "type": "keyword", "nullable": false, "default": null, "comment": null },
                    { "name": "n", "type": "integer", "nullable": true, "default": null, "comment": null },
                    { "name": "name", "type": "text", "nullable": true, "default": null, "comment": null },
                    { "name": "tag", "type": "keyword", "nullable": true, "default": null, "comment": null },
                    { "name": "address.city", "type": "keyword", "nullable": true, "default": null, "comment": null },
                ] }],
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        created["statements"][0].as_str().unwrap().lines().next(),
        Some(format!("PUT /{}", index).as_str())
    );
    let settings: String = format!(
        "PUT /{}/_settings\n{{ \"index\": {{ \"max_result_window\": 5 }} }}",
        index
    );
    execute(server, state, database, &settings, 10, false)
        .await
        .unwrap();

    let mut bulk: String = "POST _bulk?refresh=true\n".to_string();
    for n in 1..=12 {
        bulk.push_str(&format!(
            "{}\n{}\n",
            json!({ "index": { "_index": index, "_id": format!("d{:02}", n) } }),
            json!({ "n": n, "name": format!("item {}", n), "tag": if n % 2 == 0 { "even" } else { "odd" }, "address": { "city": "Paris" } })
        ));
    }
    let loaded: Value = execute(server, state, database, &bulk, 100, false)
        .await
        .unwrap();
    assert_eq!(loaded["affected"], 12);
    assert_eq!(loaded["rows"].as_array().unwrap().len(), 12);

    let objects: Value = server
        .call(
            state,
            "objects",
            json!({ "database": database, "schema": null }),
        )
        .await
        .unwrap();
    assert!(
        objects
            .as_array()
            .unwrap()
            .contains(&json!({ "name": index, "kind": "table" }))
    );

    let first: Value = browse(
        server,
        state,
        database,
        index,
        json!({ "sort": [{ "column": "n", "descending": false }], "limit": 4 }),
    )
    .await
    .unwrap();
    assert_eq!(first["total"], json!({ "count": 12, "exact": true }));
    assert_eq!(first["primary_key"], json!(["_id"]));
    assert_eq!(column(&first, 0, "_id"), "d01");
    assert_eq!(column(&first, 0, "address.city"), "Paris");
    assert_eq!(first["next_page"], "4");
    let mut seen: Vec<String> = first["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[0].as_str().unwrap().to_string())
        .collect();
    let mut page: Value = first;
    while let Some(token) = page["next_page"].as_str().map(str::to_string) {
        page = browse(
            server,
            state,
            database,
            index,
            json!({ "sort": [{ "column": "n", "descending": false }], "limit": 4, "page": token }),
        )
        .await
        .unwrap();
        seen.extend(
            page["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row[0].as_str().unwrap().to_string()),
        );
    }
    let expected: Vec<String> = (1..=12).map(|n| format!("d{:02}", n)).collect();
    assert_eq!(seen, expected, "deep paging past max_result_window");

    let filtered: Value = browse(server, state, database, index, json!({ "filter": "{\"term\": {\"tag\": \"even\"}}", "sort": [{ "column": "n", "descending": true }] }))
        .await
        .unwrap();
    assert_eq!(filtered["total"]["count"], 6);
    let lucene: Value = browse(
        server,
        state,
        database,
        index,
        json!({ "filter": "tag:odd AND n:>8" }),
    )
    .await
    .unwrap();
    assert_eq!(lucene["total"]["count"], 2);
    let unsortable: String = browse(
        server,
        state,
        database,
        index,
        json!({ "sort": [{ "column": "name", "descending": false }] }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        unsortable,
        "name is a text field without a keyword sub-field, so it can't be sorted"
    );

    let search: String = format!(
        "GET /{}/_search\n{{ \"size\": 0, \"aggs\": {{ \"tags\": {{ \"terms\": {{ \"field\": \"tag\" }}, \"aggs\": {{ \"top\": {{ \"max\": {{ \"field\": \"n\" }} }} }} }} }} }}",
        index
    );
    let aggregated: Value = execute(server, state, database, &search, 100, false)
        .await
        .unwrap();
    assert_eq!(
        aggregated["rows"],
        json!([["even", "6", "12.0"], ["odd", "6", "11.0"]])
    );

    let endpoint: &str = if server.engine == "opensearch" {
        "_plugins/_sql"
    } else {
        "_sql?format=json"
    };
    let quoted: String = if server.engine == "opensearch" {
        format!("`{}`", index)
    } else {
        format!("\\\"{}\\\"", index)
    };
    let sql: String = format!(
        "POST {}\n{{ \"query\": \"SELECT n FROM {} ORDER BY n\", \"fetch_size\": 5 }}",
        endpoint, quoted
    );
    let kept: Value = execute(server, state, database, &sql, 3, true)
        .await
        .unwrap();
    assert_eq!(kept["rows"], json!([["1"], ["2"], ["3"]]));
    assert_eq!(kept["more"], true);

    let query_id: String = format!("k{}", random());
    let kept: Value = server
        .call(state, "execute", json!({ "database": database, "session": null, "query_id": query_id, "statement": sql, "limit": 4, "keep": true }))
        .await
        .unwrap();
    assert_eq!(kept["rows"].as_array().unwrap().len(), 4);
    let rest: Value = server
        .call(
            state,
            "fetch",
            json!({ "query_id": query_id, "limit": 100 }),
        )
        .await
        .unwrap();
    assert_eq!(rest["rows"].as_array().unwrap().len(), 8);
    assert_eq!(rest["more"], false);

    let applied: Value = server
        .call(
            state,
            "apply",
            json!({
                "database": database, "schema": null, "object": index, "preview": false,
                "changes": [
                    { "op": "update", "match": { "_id": "d01" }, "values": { "n": "100", "address.city": "Lyon" }, "defaults": [] },
                    { "op": "insert", "match": null, "values": { "_id": "new", "n": "50", "tag": "[\"a\", \"b\"]" }, "defaults": [] },
                    { "op": "insert", "match": null, "values": { "n": "51" }, "defaults": ["_id"] },
                    { "op": "delete", "match": { "_id": "d02" }, "values": {}, "defaults": [] },
                ],
            }),
        )
        .await
        .unwrap();
    assert_eq!(applied["affected"], 4);
    let edited: Value = browse(server, state, database, index, json!({ "filter": "_id:d01 OR _id:new" , "sort": [{ "column": "n", "descending": false }] }))
        .await
        .unwrap();
    assert_eq!(column(&edited, 0, "n"), "50");
    assert_eq!(column(&edited, 0, "tag"), "[\"a\",\"b\"]");
    assert_eq!(column(&edited, 1, "address.city"), "Lyon");

    let partial: String = server
        .call(
            state,
            "apply",
            json!({
                "database": database, "schema": null, "object": index, "preview": false,
                "changes": [
                    { "op": "update", "match": { "_id": "d03" }, "values": { "n": "300" }, "defaults": [] },
                    { "op": "delete", "match": { "_id": "missing" }, "values": {}, "defaults": [] },
                ],
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(partial, "Change 2: matched no document (change 1 applied)");

    let imported: Value = server
        .call(
            state,
            "import",
            json!({ "database": database, "schema": null, "object": index, "columns": ["_id", "n", "name"], "rows": [["i1", "1", "one"], [null, "2", "two"], ["d03", "3", "dup"]], "transaction": null, "finish": null }),
        )
        .await
        .unwrap();
    assert_eq!(imported["inserted"], 2);
    assert!(
        imported["error"]
            .as_str()
            .unwrap()
            .starts_with("Row 3: version_conflict_engine_exception")
    );

    let structure: Value = server
        .call(
            state,
            "structure",
            json!({ "database": database, "schema": null, "object": index }),
        )
        .await
        .unwrap();
    assert_eq!(structure["kind"], "table");
    assert_eq!(structure["primary_key"], json!(["_id"]));
    assert_eq!(structure["options"]["sections"], json!(["columns"]));
    assert!(
        structure["ddl"]
            .as_str()
            .unwrap()
            .starts_with(&format!("PUT /{}\n", index))
    );
    assert_eq!(structure["columns"][0]["name"], "_id");

    let added: Value = server
        .call(
            state,
            "alter",
            json!({ "database": database, "schema": null, "object": index, "preview": false, "changes": [{ "op": "add_column", "column": { "name": "meta.score", "type": "float", "nullable": true, "default": null, "comment": null } }] }),
        )
        .await
        .unwrap();
    assert!(
        added["statements"][0]
            .as_str()
            .unwrap()
            .starts_with(&format!("PUT /{}/_mapping", index))
    );
    let refused: String = server
        .call(
            state,
            "alter",
            json!({ "database": database, "schema": null, "object": index, "preview": true, "changes": [{ "op": "drop_column", "name": "n" }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        "Change 1: Elasticsearch can't change or remove a mapped field; only new fields can be added"
    );

    let copied: Value = server
        .call(
            state,
            "alter",
            json!({ "database": database, "schema": null, "object": index, "preview": false, "changes": [{ "op": "copy_table", "name": copy, "data": true }] }),
        )
        .await
        .unwrap();
    assert_eq!(copied["statements"].as_array().unwrap().len(), 2);
    let counted: Value = execute(
        server,
        state,
        database,
        &format!("GET /{}/_count", copy),
        10,
        false,
    )
    .await
    .unwrap();
    let original: Value = execute(
        server,
        state,
        database,
        &format!("GET /{}/_count", index),
        10,
        false,
    )
    .await
    .unwrap();
    assert_eq!(counted["rows"], original["rows"]);

    let alias: String = format!("{}_alias", index);
    let aliased: String = format!(
        "POST /_aliases\n{{ \"actions\": [{{ \"add\": {{ \"index\": \"{}\", \"alias\": \"{}\" }} }}] }}",
        index, alias
    );
    execute(server, state, database, &aliased, 10, false)
        .await
        .unwrap();
    let view: Value = browse(server, state, database, &alias, json!({}))
        .await
        .unwrap();
    assert_eq!(view["primary_key"], json!([]));
    let definition: Value = server
        .call(state, "definition", json!({ "database": database, "schema": null, "object": alias, "kind": "view", "signature": null }))
        .await
        .unwrap();
    assert!(
        definition["ddl"]
            .as_str()
            .unwrap()
            .starts_with("POST /_aliases\n")
    );

    let truncated: Value = server
        .call(state, "alter", json!({ "database": database, "schema": null, "object": copy, "preview": false, "changes": [{ "op": "truncate_table" }] }))
        .await
        .unwrap();
    assert_eq!(truncated["statements"].as_array().unwrap().len(), 1);
}
