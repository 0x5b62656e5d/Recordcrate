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
    assert_eq!(result["protocol"], 10);
}

#[tokio::test]
async fn describe() {
    let mut result: Value = call("describe").await;
    for engine in result["engines"].as_array_mut().unwrap() {
        let types: Value = engine.as_object_mut().unwrap().remove("types").unwrap();
        let keys: bool = engine["features"]
            .as_array()
            .unwrap()
            .contains(&json!("keys"));
        assert_eq!(types.as_array().unwrap().is_empty(), keys);
    }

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
                    "dialect": "postgres",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "sessions",
                        "apply",
                        "structure",
                        "alter",
                        "comments",
                        "graph",
                        "explain",
                        "analyze",
                        "import",
                        "import_transaction",
                        "script_transaction",
                    ],
                },
                {
                    "id": "cockroachdb",
                    "name": "CockroachDB",
                    "connection": "network",
                    "default_port": 26257,
                    "tls": true,
                    "schemas": true,
                    "dialect": "postgres",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "sessions",
                        "apply",
                        "structure",
                        "alter",
                        "comments",
                        "graph",
                        "explain",
                        "analyze",
                        "import",
                        "import_transaction",
                    ],
                },
                {
                    "id": "mysql",
                    "name": "MySQL",
                    "connection": "network",
                    "default_port": 3306,
                    "tls": true,
                    "schemas": false,
                    "dialect": "mysql",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "sessions",
                        "apply",
                        "structure",
                        "alter",
                        "comments",
                        "graph",
                        "explain",
                        "analyze",
                        "import",
                        "import_transaction",
                    ],
                },
                {
                    "id": "mariadb",
                    "name": "MariaDB",
                    "connection": "network",
                    "default_port": 3306,
                    "tls": true,
                    "schemas": false,
                    "dialect": "mysql",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "sessions",
                        "apply",
                        "structure",
                        "alter",
                        "comments",
                        "graph",
                        "explain",
                        "analyze",
                        "import",
                        "import_transaction",
                    ],
                },
                {
                    "id": "sqlite",
                    "name": "SQLite",
                    "connection": "file",
                    "default_port": null,
                    "tls": false,
                    "schemas": false,
                    "dialect": "sqlite",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "apply",
                        "structure",
                        "alter",
                        "graph",
                        "explain",
                        "import",
                        "import_transaction",
                        "script_transaction",
                    ],
                },
                {
                    "id": "d1",
                    "name": "Cloudflare D1",
                    "connection": "fields",
                    "fields": [
                        {
                            "id": "account_id",
                            "label": "Account ID",
                            "kind": "text",
                            "placeholder": "32-character ID from the dashboard",
                            "required": true,
                            "default": null,
                        },
                        {
                            "id": "api_token",
                            "label": "API Token",
                            "kind": "secret",
                            "placeholder": "Token with D1 Read or Edit permission",
                            "required": true,
                            "default": null,
                        },
                        {
                            "id": "database",
                            "label": "Database",
                            "kind": "text",
                            "placeholder": "The first database when empty",
                            "required": false,
                            "default": null,
                        },
                    ],
                    "default_port": null,
                    "tls": false,
                    "schemas": false,
                    "dialect": "sqlite",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "apply",
                        "structure",
                        "alter",
                        "graph",
                        "explain",
                        "import",
                    ],
                },
                {
                    "id": "turso",
                    "name": "Turso",
                    "connection": "fields",
                    "fields": [
                        { "id": "url", "label": "URL", "kind": "text", "placeholder": "libsql://<db>-<org>.turso.io", "required": true, "default": null },
                        { "id": "auth_token", "label": "Auth Token", "kind": "secret", "placeholder": "Database token from turso db tokens create", "required": true, "default": null },
                    ],
                    "default_port": null,
                    "tls": false,
                    "schemas": false,
                    "dialect": "sqlite",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "sessions",
                        "apply",
                        "structure",
                        "alter",
                        "graph",
                        "explain",
                        "import",
                    ],
                },
                {
                    "id": "redis",
                    "name": "Redis",
                    "connection": "network",
                    "default_port": 6379,
                    "tls": true,
                    "schemas": false,
                    "dialect": "redis",
                    "features": ["browse", "execute", "keys"],
                },
                {
                    "id": "clickhouse",
                    "name": "ClickHouse",
                    "connection": "network",
                    "default_port": 8123,
                    "tls": true,
                    "schemas": false,
                    "dialect": "clickhouse",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "sessions",
                        "structure",
                        "alter",
                        "comments",
                        "explain",
                        "import",
                    ],
                },
                {
                    "id": "mssql",
                    "name": "Microsoft SQL Server",
                    "connection": "network",
                    "default_port": 1433,
                    "tls": true,
                    "schemas": true,
                    "dialect": "tsql",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "sessions",
                        "apply",
                        "structure",
                        "alter",
                        "comments",
                        "graph",
                        "explain",
                        "analyze",
                        "import",
                        "import_transaction",
                        "script_transaction",
                    ],
                },
                {
                    "id": "mongodb",
                    "name": "MongoDB",
                    "connection": "network",
                    "default_port": 27017,
                    "tls": true,
                    "schemas": false,
                    "dialect": "mongo",
                    "features": [
                        "browse",
                        "sort",
                        "execute",
                        "cancel",
                        "apply",
                        "structure",
                        "alter",
                        "explain",
                        "analyze",
                        "import",
                    ],
                },
                {
                    "id": "dynamodb",
                    "name": "Amazon DynamoDB",
                    "connection": "fields",
                    "fields": [
                        { "id": "region", "label": "Region", "kind": "text", "placeholder": "The profile's region when empty", "required": false, "default": "us-east-1" },
                        { "id": "endpoint", "label": "Endpoint", "kind": "text", "placeholder": "AWS when empty, or a DynamoDB Local URL", "required": false, "default": null },
                        { "id": "profile", "label": "Profile", "kind": "text", "placeholder": "Default chain when empty; keys below win", "required": false, "default": null },
                        { "id": "access_key_id", "label": "Access Key ID", "kind": "text", "placeholder": "Overrides the profile when set", "required": false, "default": null },
                        { "id": "secret_access_key", "label": "Secret Access Key", "kind": "secret", "placeholder": "Needed with the access key ID", "required": false, "default": null },
                    ],
                    "default_port": null,
                    "tls": false,
                    "schemas": false,
                    "dialect": "partiql",
                    "features": [
                        "browse",
                        "execute",
                        "cancel",
                        "apply",
                        "structure",
                        "alter",
                        "import",
                    ],
                },
            ]
        })
    );
}

#[tokio::test]
async fn unknown_method() {
    let result = handler::handle(State::default(), "nope".to_string(), None).await;
    assert!(result.is_none());
}
