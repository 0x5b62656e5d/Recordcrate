use drivers::handler::{self, State};
use serde_json::{Value, json};

async fn call(method: &str) -> Value {
    handler::handle(State::default(), method.to_string(), None)
        .await
        .expect("known method")
        .expect("success")
}

#[tokio::test]
async fn ping() {
    let result: Value = call("ping").await;
    assert_eq!(result["name"], "recordcrate-drivers");
    assert_eq!(result["protocol"], 3);
}

#[tokio::test]
async fn describe() {
    let result: Value = call("describe").await;
    assert_eq!(
        result,
        json!({
            "engines": [
                {
                    "id": "postgres",
                    "name": "PostgreSQL",
                    "connection": "network",
                    "default_port": 5432,
                    "tls": true,
                    "schemas": true,
                },
                {
                    "id": "sqlite",
                    "name": "SQLite",
                    "connection": "file",
                    "default_port": null,
                    "tls": false,
                    "schemas": false,
                },
                {
                    "id": "redis",
                    "name": "Redis",
                    "connection": "network",
                    "default_port": 6379,
                    "tls": true,
                    "schemas": false,
                },
            ]
        })
    );
}

#[tokio::test]
async fn unknown_method() {
    let result = handler::handle(State::default(), "explain".to_string(), None).await;
    assert!(result.is_none());
}
